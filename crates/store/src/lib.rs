//! A single owner serializes store operations and checks admission before commit.
mod audio;
mod metrics;
mod model;
mod query;
mod retention;

pub use model::*;

use anyhow::{Result, ensure};
use murmurio_protocol::{Tab, Word};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const GB: u64 = 1_000_000_000;
const AUDIO_FLOOR: u64 = 15 * GB + 10_000_000;
const DAY: i64 = 86_400_000;
const TEXT: i64 = 1;
const AUDIO: i64 = 2;
const FIELDS: &str =
    "id,source,source_id,language,start_ms,end_ms,revision,text,final_seq,audio,row_id";

pub struct Store {
    db: Connection,
    ledger: Connection,
    data: PathBuf,
    control: PathBuf,
    generation: String,
    blocked: bool,
    audio_cursor: Option<(i64, i64)>,
    hidden_items: i64,
    _lock: File,
}

fn metadata<T: serde::de::DeserializeOwned + Default>(
    row: &Row<'_>,
    column: usize,
) -> rusqlite::Result<T> {
    let Some(json) = row.get::<_, Option<String>>(column)? else {
        return Ok(T::default());
    };
    serde_json::from_str(&json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn valid_title(title: &str) -> bool {
    !title.trim().is_empty()
        && title.encode_utf16().count() <= 512
        && !title.contains(char::is_control)
}

fn validate_metadata(i: &TurnInput) -> Result<()> {
    if i.text.is_none() {
        ensure!(
            i.words.is_empty() && i.tab == Tab::Disabled,
            "metadata requires a final"
        );
    }
    ensure!(
        i.tab == Tab::Disabled || i.class == SourceClass::App,
        "tab metadata requires an application"
    );
    if let Tab::Title { title } = &i.tab {
        ensure!(valid_title(title), "invalid title");
    }
    ensure!(i.words.len() <= 2048, "too many words");
    let mut joined = String::new();
    for word in &i.words {
        ensure!(
            !word.text.trim().is_empty()
                && !word.text.contains(char::is_control)
                && word.text.encode_utf16().count() <= 256
                && word.start_ms <= word.end_ms
                && i64::from(word.end_ms) <= i.end_ms - i.start_ms
                && (0.0..=1.0).contains(&word.probability),
            "invalid word"
        );
        if !joined.is_empty() {
            joined.push(' ');
        }
        joined.push_str(&word.text);
    }
    ensure!(
        joined.is_empty()
            || (joined.encode_utf16().count() <= 8192 && i.text.as_deref() == Some(&joined)),
        "word alignment mismatch"
    );
    Ok(())
}

fn turn(row: &Row<'_>) -> rusqlite::Result<Turn> {
    Ok(Turn {
        id: row.get(0)?,
        source: row.get(1)?,
        source_id: row.get(2)?,
        language: row.get(3)?,
        start_ms: row.get(4)?,
        end_ms: row.get(5)?,
        revision: row.get(6)?,
        text: row.get(7)?,
        final_seq: row.get(8)?,
        audio: row.get(9)?,
        tab: metadata(row, 11)?,
        words: metadata(row, 12)?,
    })
}

fn checked_path(path: &Path) -> Result<()> {
    for item in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        {
            let meta = match item.symlink_metadata() {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            ensure!(!meta.is_symlink(), "link in storage path");
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    meta.file_attributes() & 0x400 == 0,
                    "reparse point in storage path"
                );
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn volume_id(data: &Path) -> Result<String> {
    use windows::{
        Win32::Storage::FileSystem::{GetVolumeNameForVolumeMountPointW, GetVolumePathNameW},
        core::{HSTRING, PCWSTR},
    };
    let mut mount = [0u16; 512];
    let mut guid = [0u16; 64];
    // The API supplies a terminated path on success and both buffers stay live.
    unsafe {
        GetVolumePathNameW(&HSTRING::from(data), &mut mount)?;
        GetVolumeNameForVolumeMountPointW(PCWSTR(mount.as_ptr()), &mut guid)?;
    }
    Ok(String::from_utf16(
        &guid[..guid.iter().position(|&c| c == 0).unwrap_or(guid.len())],
    )?)
}

#[cfg(unix)]
fn volume_id(data: &Path) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    Ok(data.metadata()?.dev().to_string())
}

fn database(path: &Path, create: bool) -> Result<Connection> {
    checked_path(path)?;
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    if create {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let db = Connection::open_with_flags(path, flags)?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    ensure!(
        version == if create { 0 } else { 1 },
        "incompatible database"
    );
    db.busy_timeout(Duration::from_secs(5))?;
    let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    ensure!(mode == "wal", "WAL unavailable");
    db.execute_batch(
        "PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;
                      PRAGMA secure_delete=ON; PRAGMA temp_store=MEMORY;",
    )?;
    Ok(db)
}

impl Store {
    pub fn open(data: &Path, control: &Path) -> Result<Self> {
        ensure!(rusqlite::version_number() >= 3_051_003, "SQLite too old");
        for path in [data, control] {
            checked_path(path)?;
            ensure!(path.is_dir(), "storage root unavailable");
        }
        let lock_path = control.join("writer.lock");
        checked_path(&lock_path)?;
        let initialized = lock_path.try_exists()?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(lock_path)?;
        lock.try_lock()?;

        let records = data.join("records.sqlite");
        let journal = control.join("deletion.sqlite");
        let volume = volume_id(data)?;
        let create = !records.try_exists()?;
        ensure!(
            !(create && initialized),
            "records missing from existing installation"
        );
        ensure!(create != journal.try_exists()?, "missing paired database");
        let mut db = database(&records, create)?;
        let mut ledger = database(&journal, create)?;
        if create {
            let tx = db.transaction()?;
            tx.execute_batch(include_str!("schema.sql"))?;
            let generation: String = tx.query_row(
                "INSERT INTO meta(generation,tier)
                VALUES(lower(hex(randomblob(16))),?1) RETURNING generation",
                [retention::tier(retention::free(data)?)],
                |r| r.get(0),
            )?;
            let intent = ledger.transaction()?;
            intent.execute_batch("CREATE TABLE store(generation TEXT PRIMARY KEY, privacy INTEGER NOT NULL, volume TEXT NOT NULL) STRICT;
                CREATE TABLE fences(id TEXT PRIMARY KEY, mask INTEGER NOT NULL, version INTEGER NOT NULL) STRICT;
                CREATE INDEX by_version ON fences(version);
                PRAGMA user_version=1;")?;
            intent.execute("INSERT INTO store VALUES(?1,0,?2)", [&generation, &volume])?;
            intent.commit()?;
            tx.commit()?;
        }
        let generation: String = db.query_row("SELECT generation FROM meta", [], |r| r.get(0))?;
        let paired: String = ledger.query_row(
            "SELECT generation FROM store WHERE volume=?1",
            [&volume],
            |r| r.get(0),
        )?;
        ensure!(
            generation == paired && generation.len() == 32,
            "wrong storage generation"
        );
        if !create {
            let migration = db.transaction()?;
            for column in ["word_data", "tab_data"] {
                let exists: bool = migration.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('turns') WHERE name=?1)",
                    [column],
                    |r| r.get(0),
                )?;
                if !exists {
                    migration
                        .execute_batch(&format!("ALTER TABLE turns ADD COLUMN {column} TEXT"))?;
                }
            }
            migration.commit()?;
        }
        let mut store = Self {
            db,
            ledger,
            generation,
            data: data.to_owned(),
            control: control.to_owned(),
            blocked: false,
            audio_cursor: None,
            hidden_items: 0,
            _lock: lock,
        };
        store.init_expiry()?;
        // Replay handles pending audio jobs. Scan ready files only on later maintenance passes.
        store.replay()?;
        store.audio_cursor = Some((0, 0));
        Ok(store)
    }

    fn available(&self) -> Result<()> {
        ensure!(!self.blocked, "pending deletion recovery");
        Ok(())
    }

    pub fn versions(&self) -> Result<(String, i64, i64)> {
        self.available()?;
        Ok(self
            .db
            .query_row("SELECT generation,privacy,mutation FROM meta", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?)
    }

    pub fn state(&self) -> Result<State> {
        self.available()?;
        let free_bytes = retention::free(&self.data)?;
        let wal = self.data.join("records.sqlite-wal");
        let disk = self.data.join("records.sqlite").metadata()?.len()
            + if wal.try_exists()? {
                wal.metadata()?.len()
            } else {
                0
            };
        let control_free = retention::free(&self.control)?;
        let ledger_bytes = self.control.join("deletion.sqlite").metadata()?.len();
        let pressure = free_bytes < 200 * GB
            || disk >= 4 * GB
            || control_free < 10 * GB
            || ledger_bytes >= 256_000_000;
        let sql = "SELECT generation,privacy,mutation,high_water,cursor,unavailable,
                 high_water-cursor-unavailable,min(audio_days,tier),(SELECT count(*) FROM removals),
                 clip_bytes FROM meta";
        Ok(self.db.query_row(sql, [], |r| {
            Ok(State {
                generation: r.get(0)?,
                privacy: r.get(1)?,
                mutation: r.get(2)?,
                high_water: r.get(3)?,
                cursor: r.get(4)?,
                unavailable: r.get(5)?,
                new_count: r.get(6)?,
                audio_days: if free_bytes < AUDIO_FLOOR {
                    0
                } else {
                    r.get(7)?
                },
                pending_deletes: self.hidden_items + r.get::<_, i64>(8)?,
                free_bytes,
                used_bytes: disk + r.get::<_, i64>(9)? as u64,
                pressure,
            })
        })?)
    }

    pub fn turn_id(
        &self,
        run: &str,
        stream: &str,
        capture_generation: i64,
        utterance: i64,
    ) -> Result<String> {
        let digest = Sha256::digest(serde_json::to_vec(&(
            &self.generation,
            run,
            stream,
            capture_generation,
            utterance,
        ))?);
        Ok(self
            .db
            .query_row("SELECT lower(hex(?1))", [digest.as_slice()], |r| r.get(0))?)
    }

    fn fence_mask(&self, id: &str) -> Result<i64> {
        let mask = self
            .ledger
            .query_row("SELECT mask FROM fences WHERE id=?1", [id], |r| {
                r.get::<_, i64>(0)
            })
            .optional()?
            .unwrap_or(0);
        let pending = self
            .db
            .query_row(
                "SELECT (end_ms<=text_cut) + 2*(end_ms<=audio_cut)
            FROM turns,expiry WHERE id=?1",
                [id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(0);
        Ok(mask | pending)
    }

    pub fn fenced(&self, id: &str, end_ms: i64) -> Result<bool> {
        self.available()?;
        // The time fence outlives the physical row and covers incoming late finals too.
        let expired: bool =
            self.db
                .query_row("SELECT ?1<=text_cut FROM expiry", [end_ms], |row| {
                    row.get(0)
                })?;
        Ok(expired || self.fence_mask(id)? & TEXT != 0)
    }

    pub fn commit_clip(&mut self, i: &TurnInput) -> Result<Option<Turn>> {
        ensure!(
            i.text.is_none() && i.pcm.is_some(),
            "expected audio-only turn"
        );
        self.write_turn(i)
    }

    pub fn commit(&mut self, i: &TurnInput) -> Result<Turn> {
        self.write_turn(i)?
            .ok_or_else(|| anyhow::anyhow!("audio suspended"))
    }

    fn write_turn(&mut self, i: &TurnInput) -> Result<Option<Turn>> {
        self.available()?;
        let start = Instant::now();
        for s in [&i.run, &i.stream, &i.source, &i.source_id, &i.language] {
            ensure!(
                !s.trim().is_empty() && s.len() <= 512 && !s.contains(char::is_control),
                "invalid turn field"
            );
        }
        ensure!(
            i.start_ms >= 0
                && i.end_ms > i.start_ms
                && i.end_ms - i.start_ms <= 300_000
                && i.capture_generation >= 0
                && i.utterance >= 0,
            "invalid turn bounds"
        );
        match &i.text {
            Some(t) => ensure!(
                i.revision > 0 && !t.trim().is_empty() && t.len() <= 65536 && !t.contains('\0'),
                "invalid final"
            ),
            None => ensure!(i.revision == 0 && i.pcm.is_some(), "empty turn"),
        }
        validate_metadata(i)?;
        let id = self.turn_id(&i.run, &i.stream, i.capture_generation, i.utterance)?;
        let fence = self.fence_mask(&id)?;
        let (text_cut, audio_cut): (i64, i64) =
            self.db
                .query_row("SELECT text_cut,audio_cut FROM expiry", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
        ensure!(
            (i.text.is_none() || (fence & TEXT == 0 && i.end_ms > text_cut))
                && (i.pcm.is_none() || fence & AUDIO == 0),
            "turn expired"
        );
        if let Some(pcm) = &i.pcm {
            ensure!(
                (1..=audio::MAX_SAMPLES).contains(&pcm.len()),
                "invalid clip length"
            );
        }
        let free = retention::free(&self.data)?;
        let audio_enabled = free >= AUDIO_FLOOR
            && self
                .db
                .query_row("SELECT audio_days>0 FROM meta", [], |r| r.get::<_, bool>(0))?;
        if i.text.is_none() && !audio_enabled {
            return Ok(None);
        }
        ensure!(i.pcm.is_none() || i.end_ms > audio_cut, "audio expired");
        ensure!(
            free >= GB + 10_000_000 && retention::free(&self.control)? >= GB,
            "writer reserve"
        );
        // Include space for one permanent fence per retained or admitted turn.
        let reserve: i64 = self
            .db
            .query_row("SELECT retained*256 FROM meta", [], |r| r.get(0))?;
        let ledger_bytes = self.control.join("deletion.sqlite").metadata()?.len();
        ensure!(
            ledger_bytes + reserve as u64 + 256 <= 512_000_000,
            "deletion reserve exhausted"
        );
        let wav = if audio_enabled {
            i.pcm.as_deref().map(audio::encode).transpose()?
        } else {
            None
        };
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT INTO turns(id,start_ms,end_ms,source,source_id,language)
            VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(id) DO NOTHING",
            params![id, i.start_ms, i.end_ms, i.source, i.source_id, i.language],
        )?;
        let old = tx.query_row(
            &format!("SELECT {FIELDS},tab_data,word_data FROM turns WHERE id=?1"),
            [&id],
            turn,
        )?;
        ensure!(
            old.start_ms == i.start_ms
                && old.end_ms == i.end_ms
                && old.source == i.source
                && old.source_id == i.source_id
                && old.language == i.language,
            "conflicting turn identity"
        );
        let first = i.text.is_some() && old.final_seq.is_none();
        if let Some(text) = &i.text {
            if first || i.revision > old.revision {
                if first {
                    tx.execute("UPDATE meta SET high_water=high_water+1", [])?;
                } else {
                    tx.execute("UPDATE meta SET mutation=mutation+1", [])?;
                }
                let words = (!i.words.is_empty())
                    .then(|| serde_json::to_string(&i.words))
                    .transpose()?;
                let tab = (i.tab != Tab::Disabled)
                    .then(|| serde_json::to_string(&i.tab))
                    .transpose()?;
                tx.execute(
                    "UPDATE turns SET revision=?2,text=?3,word_data=?4,tab_data=?5,
                        final_seq=coalesce(final_seq,(SELECT high_water FROM meta)) WHERE id=?1",
                    params![id, i.revision, text, words, tab],
                )?;
            } else {
                ensure!(
                    i.revision == old.revision
                        && i.text == old.text
                        && i.words == old.words
                        && i.tab == old.tab,
                    "stale or conflicting final"
                );
            }
        }
        if let Some(bytes) = &wav {
            let hash = Sha256::digest(bytes);
            if old.audio == "none" {
                tx.execute(
                    "UPDATE turns SET audio='pending',digest=?2,bytes=?3 WHERE id=?1",
                    params![id, hash.as_slice(), bytes.len() as i64],
                )?;
            } else {
                let prior: Vec<u8> =
                    tx.query_row("SELECT digest FROM turns WHERE id=?1", [&id], |r| r.get(0))?;
                ensure!(hash.as_slice() == prior, "conflicting clip");
            }
        }
        let timing = |metric: Metric, value| Sample {
            id: format!("{id}-{metric:?}"),
            at_ms: i.end_ms,
            metric,
            value,
            class: i.class,
            profile: i.profile,
        };
        if first {
            for (metric, ms) in [
                (Metric::FirstText, i.first_text_ms),
                (Metric::FirstFinal, i.first_final_ms),
            ] {
                let value = ms.filter(|&v| v >= 0).map(|v| v as f64);
                // Diagnostics may be expired or over budget. The text still commits.
                let _ = metrics::insert(&tx, &timing(metric, value));
            }
        }
        tx.commit()?;
        if first {
            let elapsed = start.elapsed().as_secs_f64() * 1000.;
            let _ = self.record(&timing(Metric::Commit, Some(elapsed)));
        }
        if let Some(bytes) = wav
            && old.audio != "ready"
        {
            self.publish_audio(&id, &bytes)?;
        }
        let mut row = self.db.query_row(
            &format!("SELECT {FIELDS},tab_data,word_data FROM visible WHERE id=?1"),
            [&id],
            turn,
        )?;
        if row.audio == "pending" {
            row.audio = "unavailable".into();
        }
        Ok(Some(row))
    }
}

#[cfg(test)]
mod tests;
