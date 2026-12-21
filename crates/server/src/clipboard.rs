//! Per-owner clipboard preparations. Only the final issued part can commit the saved cursor.
use anyhow::{Context, Result, ensure};
use murmurio_store::{CopyRequest, CopyScope, Search, Selection, State, Store};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use time::{OffsetDateTime, UtcOffset, macros::format_description};

const PART_BYTES: usize = 1024 * 1024;
const OWNER_BYTES: usize = 16 * PART_BYTES;
const IDLE: Duration = Duration::from_secs(300);
const LIFETIME: Duration = Duration::from_secs(900);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prepare {
    scope: CopyScope,
    offset_minutes: i32,
    from_seq: Option<i64>,
    #[serde(default)]
    selected: Vec<Selection>,
    #[serde(default)]
    search: Search,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    index: usize,
}

struct Prepared {
    id: String,
    state: State,
    advance: bool,
    parts: Vec<String>,
    next: usize,
    issued: bool,
    created: Instant,
    touched: Instant,
}

#[derive(Default)]
pub struct Copies {
    jobs: HashMap<String, Prepared>,
}

impl Copies {
    pub fn clear(&mut self) {
        self.jobs.clear();
    }

    pub fn forget(&mut self, login: &str) {
        self.jobs.remove(login);
    }

    pub fn expire(&mut self) {
        self.jobs
            .retain(|_, job| job.created.elapsed() < LIFETIME && job.touched.elapsed() < IDLE);
    }

    pub fn prepare(&mut self, store: &mut Store, login: &str, request: Prepare) -> Result<Value> {
        self.expire();
        ensure!(
            self.jobs.contains_key(login) || self.jobs.len() < 2,
            "too many preparations"
        );
        let Prepare {
            scope,
            offset_minutes,
            from_seq,
            selected,
            search,
        } = request;
        ensure!((-840..=840).contains(&offset_minutes), "invalid UTC offset");
        let offset = UtcOffset::from_whole_seconds(offset_minutes * 60)?;
        let query = CopyRequest {
            scope,
            selected,
            search,
        };
        let (snapshot, first, high_water) = if matches!(scope, CopyScope::New | CopyScope::All) {
            let current = store.state()?;
            let first = from_seq.unwrap_or(if scope == CopyScope::New {
                current.cursor + 1
            } else {
                1
            });
            (
                store.copy_range(&query, from_seq)?,
                Some(first),
                current.high_water,
            )
        } else {
            ensure!(from_seq.is_none(), "unexpected sequence range");
            let snapshot = store.copy(&query)?;
            let through = snapshot.state.high_water;
            (snapshot, None, through)
        };
        let count = snapshot.rows.len();
        let start_ms = snapshot.rows.first().map(|row| row.start_ms);
        let end_ms = snapshot.rows.iter().map(|row| row.end_ms).max();
        let mut bytes: usize = self
            .jobs
            .iter()
            .filter(|(key, _)| key.as_str() != login)
            .flat_map(|(_, job)| &job.parts)
            .map(String::len)
            .sum();
        let mut parts = Vec::new();
        let mut part = String::new();
        for row in snapshot.rows {
            let date = OffsetDateTime::from_unix_timestamp_nanos(i128::from(row.start_ms) * 1_000_000)?
                .checked_to_offset(offset).context("invalid timestamp")?
                .format(format_description!("[year]-[month]-[day] [hour]:[minute]:[second] [offset_hour sign:mandatory]:[offset_minute]"))?;
            let text = row.text.context("missing text")?;
            let line = format!("{date} · {} · {text}", row.source);
            ensure!(line.len() <= PART_BYTES, "line too large");
            if part.len() + 1 + line.len() > PART_BYTES && !part.is_empty() {
                part.shrink_to_fit();
                parts.push(std::mem::take(&mut part));
            }
            bytes += line.len() + usize::from(!part.is_empty());
            ensure!(bytes <= OWNER_BYTES, "narrow the requested range");
            if !part.is_empty() {
                part.push('\n');
            }
            part.push_str(&line);
        }
        if !part.is_empty() {
            part.shrink_to_fit();
            parts.push(part);
        }
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("randomness unavailable"))?;
        let id = format!("{:032x}", u128::from_be_bytes(nonce));
        let state = snapshot.state;
        let result = json!({
            "id": id, "count": count, "parts": parts.len(), "start_ms":start_ms, "end_ms":end_ms,
            "unavailable": if snapshot.advance { state.unavailable } else { 0 }, "privacy":state.privacy,
            "from_seq": first, "through_seq": state.high_water, "high_water": high_water,
            "more": state.high_water < high_water
        });
        if parts.is_empty() {
            self.forget(login);
        } else {
            let created = Instant::now();
            self.jobs.insert(
                login.to_owned(),
                Prepared {
                    id,
                    state,
                    advance: snapshot.advance,
                    parts,
                    next: 0,
                    issued: false,
                    created,
                    touched: created,
                },
            );
        }
        Ok(result)
    }

    fn job(&mut self, store: &Store, login: &str, id: &str) -> Result<&mut Prepared> {
        self.expire();
        let job = self
            .jobs
            .get_mut(login)
            .filter(|job| job.id == id)
            .context("unknown preparation")?;
        let (generation, privacy, mutation) = store.versions()?;
        ensure!(
            job.state.generation == generation
                && job.state.privacy == privacy
                && job.state.mutation == mutation,
            "stale preparation"
        );
        Ok(job)
    }

    pub fn part(&mut self, store: &Store, login: &str, id: &str, request: Part) -> Result<Value> {
        let job = self.job(store, login, id)?;
        ensure!(
            request.index == job.next && job.next < job.parts.len(),
            "invalid part"
        );
        job.issued = true;
        job.touched = Instant::now();
        Ok(json!({"text": job.parts[job.next], "privacy":job.state.privacy}))
    }

    pub fn ack(
        &mut self,
        store: &mut Store,
        login: &str,
        id: &str,
        request: Part,
    ) -> Result<Value> {
        let job = self.job(store, login, id)?;
        if job.next.checked_sub(1) != Some(request.index) {
            ensure!(request.index == job.next && job.issued, "unissued part");
            if job.advance && job.next + 1 == job.parts.len() {
                store.advance(&job.state)?;
            }
            job.parts[job.next] = String::new();
            job.next += 1;
            job.issued = false;
        }
        job.touched = Instant::now();
        Ok(json!({"complete":job.next == job.parts.len(), "privacy":job.state.privacy}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmurio_store::{SourceClass, TurnInput};

    fn input(n: i64, text: &str) -> TurnInput {
        TurnInput {
            run: "fixture".into(),
            stream: "mic".into(),
            capture_generation: 1,
            utterance: n,
            source: "Microphone".into(),
            source_id: "mic".into(),
            language: "pt".into(),
            class: SourceClass::Mic,
            profile: None,
            start_ms: 86_400_000 + n * 1000,
            end_ms: 86_400_500 + n * 1000,
            revision: 1,
            text: Some(text.into()),
            words: vec![],
            tab: Default::default(),
            pcm: None,
            first_text_ms: None,
            first_final_ms: None,
        }
    }

    fn request() -> Prepare {
        serde_json::from_value(json!({"scope":"new","offset_minutes":-180})).unwrap()
    }

    #[test]
    fn ordered_receipts_pin_the_snapshot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(dir.path(), dir.path())?;
        let mut copies = Copies::default();
        let words = "é".repeat(32768);
        for n in 0..16 {
            store.commit(&input(n, &words))?;
        }
        let preview = copies.prepare(&mut store, "a", request())?;
        let id = preview["id"].as_str().unwrap();
        assert_eq!(preview["parts"], 2);
        store.commit(&input(16, "Só mais um café!"))?;
        assert!(copies.ack(&mut store, "a", id, Part { index: 0 }).is_err());
        assert!(copies.part(&store, "b", id, Part { index: 0 }).is_err());
        assert!(copies.part(&store, "a", id, Part { index: 1 }).is_err());
        let first = copies.part(&store, "a", id, Part { index: 0 })?;
        assert!(first["text"].as_str().unwrap().len() <= PART_BYTES);
        assert!(copies.ack(&mut store, "a", id, Part { index: 1 }).is_err());
        assert_eq!(
            copies.ack(&mut store, "a", id, Part { index: 0 })?["complete"],
            false
        );
        assert_eq!(store.state()?.cursor, 0);
        assert!(copies.ack(&mut store, "a", id, Part { index: 1 }).is_err());
        let last = copies.part(&store, "a", id, Part { index: 1 })?;
        assert_eq!(
            last["text"],
            format!("1970-01-01 21:00:15 -03:00 · Microphone · {words}")
        );
        for _ in 0..2 {
            assert_eq!(
                copies.ack(&mut store, "a", id, Part { index: 1 })?["complete"],
                true
            );
        }
        assert_eq!(store.state()?.cursor, 16);
        assert_eq!(store.state()?.new_count, 1);
        Ok(())
    }

    #[test]
    fn large_copy_requires_separate_contiguous_approvals() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(dir.path(), dir.path())?;
        let mut copies = Copies::default();
        let words = "é".repeat(32768);
        for n in 0..130 {
            store.commit(&input(n, &words))?;
        }
        let mut preview = copies.prepare(&mut store, "a", request())?;
        assert_eq!(preview["high_water"], 130);
        assert_eq!(preview["more"], true);
        assert_eq!(preview["from_seq"], 1);
        let next = preview["through_seq"].as_i64().unwrap() + 1;
        let continuation = || Prepare {
            from_seq: Some(next),
            ..request()
        };
        assert!(copies.prepare(&mut store, "b", continuation()).is_err());
        for range in 0..2 {
            let id = preview["id"].as_str().unwrap();
            for index in 0..preview["parts"].as_u64().unwrap() as usize {
                copies.part(&store, "a", id, Part { index })?;
                copies.ack(&mut store, "a", id, Part { index })?;
            }
            if range == 0 {
                assert_eq!(store.state()?.cursor, next - 1);
                preview = copies.prepare(&mut store, "a", continuation())?;
                assert_eq!(preview["more"], false);
                assert_eq!(preview["from_seq"], next);
            }
        }
        assert_eq!(store.state()?.cursor, 130);
        Ok(())
    }

    #[test]
    fn revisions_expiry_logout_and_scoped_copy_never_skip_new_rows() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(dir.path(), dir.path())?;
        let mut copies = Copies::default();
        store.commit(&input(0, "Olá!"))?;
        let filtered = Prepare {
            scope: CopyScope::Results,
            ..request()
        };
        let preview = copies.prepare(&mut store, "a", filtered)?;
        let id = preview["id"].as_str().unwrap();
        let part = copies.part(&store, "a", id, Part { index: 0 })?;
        assert_eq!(
            part["text"],
            "1970-01-01 21:00:00 -03:00 · Microphone · Olá!"
        );
        copies.ack(&mut store, "a", id, Part { index: 0 })?;
        copies.prepare(&mut store, "b", request())?;
        assert!(copies.prepare(&mut store, "third", request()).is_err());
        copies.forget("a");
        assert!(copies.ack(&mut store, "a", id, Part { index: 0 }).is_err());
        let preview = copies.prepare(&mut store, "a", request())?;
        let id = preview["id"].as_str().unwrap();
        copies.part(&store, "a", id, Part { index: 0 })?;
        store.commit(&TurnInput {
            revision: 2,
            ..input(0, "Olá outra vez!")
        })?;
        assert!(copies.ack(&mut store, "a", id, Part { index: 0 }).is_err());
        let preview = copies.prepare(&mut store, "a", request())?;
        let id = preview["id"].as_str().unwrap();
        copies.jobs.get_mut("a").unwrap().touched -= IDLE;
        assert!(copies.part(&store, "a", id, Part { index: 0 }).is_err());
        copies.clear();
        assert!(copies.jobs.is_empty());
        assert_eq!(store.state()?.cursor, 0);
        Ok(())
    }
}
