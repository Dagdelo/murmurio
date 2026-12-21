use crate::*;
use std::io::{Cursor, Read, Write};

pub(super) const MAX_SAMPLES: usize = 16_000 * 300;
const FORMAT: hound::WavSpec = hound::WavSpec {
    channels: 1,
    sample_rate: 16_000,
    bits_per_sample: 16,
    sample_format: hound::SampleFormat::Int,
};

pub(super) fn encode(pcm: &[i16]) -> Result<Vec<u8>> {
    ensure!(
        (1..=MAX_SAMPLES).contains(&pcm.len()),
        "invalid clip length"
    );
    let mut bytes = Vec::with_capacity(pcm.len() * 2 + 44);
    let mut writer = hound::WavWriter::new(Cursor::new(&mut bytes), FORMAT)?;
    for &s in pcm {
        writer.write_sample(s)?;
    }
    writer.finalize()?;
    Ok(bytes)
}

fn verified(path: &Path, len: u64, digest: &[u8]) -> Result<Vec<u8>> {
    ensure!(len <= MAX_SAMPLES as u64 * 2 + 44, "oversize clip");
    checked_path(path)?;
    let mut bytes = Vec::new();
    File::open(path)?.take(len + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == len && Sha256::digest(&bytes).as_slice() == digest,
        "clip changed"
    );
    let reader = hound::WavReader::new(Cursor::new(&bytes))?;
    ensure!(
        reader.spec() == FORMAT && reader.duration() as u64 * 2 + 44 == len,
        "invalid clip"
    );
    Ok(bytes)
}

fn remove(path: &Path) -> Result<()> {
    checked_path(path)?;
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

impl Store {
    fn paths(&self, id: &str) -> Result<(PathBuf, PathBuf)> {
        ensure!(
            id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()),
            "invalid clip identifier"
        );
        Ok((
            self.data.join(format!("{id}.partial")),
            self.data.join(format!("{id}.wav")),
        ))
    }

    pub(super) fn publish_audio(&mut self, id: &str, bytes: &[u8]) -> Result<()> {
        let (temp, path) = self.paths(id)?;
        let write = (|| -> Result<()> {
            remove(&temp)?;
            let mut f = File::options().create_new(true).write(true).open(&temp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            drop(f);
            verified(&temp, bytes.len() as u64, &Sha256::digest(bytes))?;
            if path.try_exists()? {
                remove(&path)?;
            }
            fs::rename(&temp, &path)?;
            Ok(())
        })();
        self.db.execute(
            "UPDATE turns SET audio=?1 WHERE id=?2",
            [
                if write.is_ok() {
                    "ready"
                } else {
                    "unavailable"
                },
                id,
            ],
        )?;
        if write.is_err() {
            let _ = remove(&temp);
        }
        Ok(())
    }

    pub fn audio(&mut self, selection: &Selection) -> Result<Vec<u8>> {
        self.available()?;
        let (length, hash): (u32, Vec<u8>) = self.db.query_row(
            "SELECT bytes,digest FROM visible
            WHERE id=?1 AND revision=?2 AND audio='ready'",
            params![selection.id, selection.revision],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let (_, path) = self.paths(&selection.id)?;
        let bytes = verified(&path, u64::from(length), &hash);
        if bytes.is_err() {
            self.db.execute(
                "UPDATE turns SET audio='unavailable' WHERE id=?1",
                [&selection.id],
            )?;
        }
        bytes
    }

    fn recover_audio(&mut self, cut: i64) -> Result<()> {
        let start = Instant::now();
        // Pending writes leave this index as soon as they settle. Skip the retained library at boot.
        let jobs = self
            .db
            .prepare(
                "SELECT id,bytes,digest FROM turns INDEXED BY by_audio
             WHERE audio='pending' AND start_ms>=?1 AND end_ms>?2
             ORDER BY start_ms,row_id LIMIT 16",
            )?
            .query_map([cut - 300_000, cut], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    u64::from(r.get::<_, u32>(1)?),
                    r.get::<_, Vec<u8>>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut changes = Vec::new();
        for (id, len, digest) in jobs {
            if !changes.is_empty() && start.elapsed() > Duration::from_millis(100) {
                break;
            }
            let (temp, path) = self.paths(&id)?;
            let ready = verified(&path, len, &digest).is_ok()
                || (verified(&temp, len, &digest).is_ok() && fs::rename(&temp, &path).is_ok());
            remove(&temp)?;
            changes.push((id, if ready { "ready" } else { "unavailable" }));
        }
        if let Some((at, row_id)) = self.audio_cursor {
            let mut check = self.db.prepare(
                "SELECT start_ms,row_id,id,bytes FROM turns INDEXED BY by_audio
             WHERE audio='ready' AND (start_ms,row_id)>(?1,?2) AND end_ms>?3
             ORDER BY start_ms,row_id LIMIT 64",
            )?;
            let mut rows = check.query(params![at.max(cut - 300_000), row_id, cut])?;
            let mut count = 0;
            while start.elapsed() < Duration::from_millis(100) && count < 64 {
                let Some(row) = rows.next()? else {
                    self.audio_cursor = Some((0, 0));
                    break;
                };
                let id: String = row.get(2)?;
                let (_, path) = self.paths(&id)?;
                let len = u64::from(row.get::<_, u32>(3)?);
                // Playback still verifies the complete digest before releasing any bytes.
                if !path
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file() && m.len() == len)
                {
                    changes.push((id, "unavailable"));
                }
                self.audio_cursor = Some((row.get(0)?, row.get(1)?));
                count += 1;
            }
        }
        if !changes.is_empty() {
            let tx = self.db.transaction()?;
            {
                let mut update = tx.prepare("UPDATE turns SET audio=?2 WHERE id=?1")?;
                for (id, status) in changes {
                    update.execute([id.as_str(), status])?;
                }
            }
            tx.commit()?;
        }
        Ok(())
    }

    pub(super) fn remove_audio(&mut self) -> Result<()> {
        // Count text and clip retirements separately. Only the cleanup pass changes these totals.
        let (cut,hidden):(i64,i64)=self.db.query_row(
            "SELECT audio_cut,
                (SELECT count(*) FROM turns INDEXED BY text_age WHERE text IS NOT NULL AND end_ms<=text_cut)
                +(SELECT count(*) FROM turns INDEXED BY audio_age WHERE bytes>0 AND end_ms<=audio_cut)
             FROM expiry",[],|r|Ok((r.get(0)?,r.get(1)?)))?;
        self.hidden_items = hidden;
        let mut stmt = self.db.prepare("SELECT id FROM removals LIMIT 128")?;
        let ids = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let start = Instant::now();
        let mut removed = Vec::new();
        for id in ids {
            if start.elapsed() > Duration::from_millis(250) {
                break;
            }
            let (temp, path) = self.paths(&id)?;
            if remove(&temp).is_ok() && remove(&path).is_ok() {
                removed.push(id);
            }
        }
        drop(stmt);
        if !removed.is_empty() {
            let tx = self.db.transaction()?;
            {
                let mut delete = tx.prepare("DELETE FROM removals WHERE id=?1")?;
                for id in removed {
                    delete.execute([id])?;
                }
            }
            tx.commit()?;
        }
        self.recover_audio(cut)
    }
}
