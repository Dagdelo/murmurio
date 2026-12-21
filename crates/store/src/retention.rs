use crate::*;

#[cfg(unix)]
pub(super) fn free(path: &Path) -> Result<u64> {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut data = MaybeUninit::uninit();
    // The path is NUL terminated and statvfs initializes data on success.
    if unsafe { libc::statvfs(path.as_ptr(), data.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let data = unsafe { data.assume_init() };
    Ok(data.f_bavail * data.f_frsize)
}

#[cfg(windows)]
pub(super) fn free(path: &Path) -> Result<u64> {
    use windows::{Win32::Storage::FileSystem::GetDiskFreeSpaceExW, core::HSTRING};
    let mut bytes = 0;
    // The output points to a live u64 for the duration of the synchronous call.
    unsafe {
        GetDiskFreeSpaceExW(
            &HSTRING::from(path.as_os_str()),
            Some(&mut bytes),
            None,
            None,
        )?;
    }
    Ok(bytes)
}

pub(super) fn tier(bytes: u64) -> i64 {
    if bytes >= 200 * GB {
        30
    } else if bytes >= 50 * GB {
        7
    } else {
        1
    }
}

fn pressure(current: i64, target: i64, since: i64, now: i64, bytes: u64) -> (i64, i64, i64) {
    let normal = tier(bytes);
    let pending = if normal > current {
        tier(bytes / 11 * 10).max(current)
    } else {
        normal
    };
    if pending == current {
        return (current, 0, 0);
    }
    if pending != target || now < since {
        return (current, pending, now);
    }
    let wait = if pending < current {
        30 * 60_000
    } else {
        6 * 3_600_000
    };
    if now - since >= wait {
        (pending, 0, 0)
    } else {
        (current, pending, since)
    }
}

fn retire(tx: &Connection, id: &str, mask: i64) -> Result<()> {
    if mask & AUDIO != 0 {
        tx.execute(
            "INSERT OR IGNORE INTO removals SELECT id,bytes FROM turns
                        WHERE id=?1 AND bytes>0",
            [id],
        )?;
        tx.execute(
            "UPDATE turns SET audio='expired',digest=NULL,bytes=0
                        WHERE id=?1 AND audio!='none'",
            [id],
        )?;
    }
    if mask & TEXT != 0 {
        tx.execute(
            "UPDATE meta SET unavailable=unavailable+1
                        WHERE (SELECT final_seq FROM visible WHERE id=?1)>cursor",
            [id],
        )?;
        tx.execute(
            "UPDATE turns SET text=NULL,word_data=NULL,tab_data=NULL,revision=0,final_seq=NULL,language=''
                        WHERE id=?1",
            [id],
        )?;
    }
    tx.execute(
        "DELETE FROM turns WHERE id=?1 AND text IS NULL AND bytes=0",
        [id],
    )?;
    Ok(())
}

impl Store {
    pub(super) fn init_expiry(&self) -> Result<()> {
        for db in [&self.ledger, &self.db] {
            db.execute_batch("CREATE TABLE IF NOT EXISTS expiry(
                singleton INTEGER PRIMARY KEY CHECK(singleton=1), text_cut INTEGER NOT NULL,audio_cut INTEGER NOT NULL
            ) STRICT;
            INSERT OR IGNORE INTO expiry VALUES(1,0,0);")?;
        }
        // Private readers use the durable cutoffs even while cleanup is still draining.
        self.db.execute_batch(
            "CREATE INDEX IF NOT EXISTS text_age ON turns(end_ms,final_seq) WHERE text IS NOT NULL;
            CREATE INDEX IF NOT EXISTS rollup_age ON rollups(minutes,at_ms);
            CREATE INDEX IF NOT EXISTS audio_age ON turns(end_ms) WHERE bytes>0;
            CREATE TEMP VIEW visible AS SELECT row_id,id,start_ms,end_ms,source,source_id,
                CASE WHEN end_ms>text_cut THEN language ELSE '' END AS language,
                CASE WHEN end_ms>text_cut THEN revision ELSE 0 END AS revision,
                CASE WHEN end_ms>text_cut THEN text END AS text,
                CASE WHEN end_ms>text_cut THEN final_seq END AS final_seq,
                CASE WHEN end_ms>text_cut AND text IS NOT NULL THEN word_data END AS word_data,
                CASE WHEN end_ms>text_cut AND text IS NOT NULL THEN tab_data END AS tab_data,
                CASE WHEN end_ms<=audio_cut AND bytes>0 THEN 'expired' ELSE audio END AS audio,
                bytes,digest,final_seq AS sequence
            FROM turns CROSS JOIN expiry
            WHERE (end_ms>text_cut AND text IS NOT NULL) OR (end_ms>audio_cut AND bytes>0);",
        )?;
        Ok(())
    }

    pub fn delete(&mut self, selection: &[Selection]) -> Result<State> {
        self.preview(selection)?;
        self.fence(
            None,
            selection.iter().map(|s| (s.id.as_str(), TEXT | AUDIO)),
        )?;
        self.state()
    }

    fn fence<'a>(
        &mut self,
        cutoffs: Option<(i64, i64)>,
        entries: impl Iterator<Item = (&'a str, i64)>,
    ) -> Result<()> {
        let tx = self.ledger.transaction()?;
        if let Some((text, audio)) = cutoffs {
            tx.execute("UPDATE expiry SET text_cut=?1,audio_cut=?2", [text, audio])?;
        }
        let version: i64 = tx.query_row(
            "UPDATE store SET privacy=privacy+1 RETURNING privacy",
            [],
            |r| r.get(0),
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO fences VALUES(?1,?2,?3) ON CONFLICT(id)
                DO UPDATE SET mask=mask|excluded.mask,version=excluded.version",
            )?;
            for (id, mask) in entries {
                stmt.execute(params![id, mask, version])?;
            }
        }
        // A failed or ambiguous ledger commit must prevent reads until recovery.
        self.blocked = true;
        tx.commit()?;
        self.replay()
    }

    pub(super) fn replay(&mut self) -> Result<()> {
        let target: i64 = self
            .ledger
            .query_row("SELECT privacy FROM store", [], |r| r.get(0))?;
        let current: i64 = self
            .db
            .query_row("SELECT privacy FROM meta", [], |r| r.get(0))?;
        ensure!(current <= target, "stale deletion ledger");
        if target > current {
            let (tc, ac): (i64, i64) =
                self.ledger
                    .query_row("SELECT text_cut,audio_cut FROM expiry", [], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?;
            let tx = self.db.transaction()?;
            tx.execute("UPDATE meta SET unavailable=unavailable+(
                SELECT count(*) FROM turns INDEXED BY text_age WHERE text IS NOT NULL AND final_seq>meta.cursor
                AND end_ms>(SELECT text_cut FROM expiry) AND end_ms<=?1)",[tc])?;
            tx.execute("UPDATE expiry SET text_cut=?1,audio_cut=?2", [tc, ac])?;
            let mut stmt = self
                .ledger
                .prepare("SELECT id,mask FROM fences WHERE version>?1")?;
            let mut rows = stmt.query([current])?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let mask: i64 = row.get(1)?;
                retire(&tx, &id, mask)?;
            }
            tx.execute("UPDATE meta SET privacy=?1,mutation=mutation+1", [target])?;
            tx.commit()?;
            self.db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        }
        self.blocked = false;
        self.remove_audio()
    }

    pub fn maintain(&mut self, now_ms: i64, text_days: u32, audio_days: u32) -> Result<State> {
        self.sweep(now_ms, now_ms, text_days, audio_days)
    }

    pub fn periodic(&mut self, now_ms: i64, text_days: u32, audio_days: u32) -> Result<State> {
        // Group routine expiry by hour so it cannot reset a reader's selection every minute.
        // Explicit policy changes and manual deletion take effect immediately.
        self.sweep(
            now_ms,
            now_ms / 3_600_000 * 3_600_000,
            text_days,
            audio_days,
        )
    }

    fn sweep(
        &mut self,
        now_ms: i64,
        cutoff_ms: i64,
        text_days: u32,
        audio_days: u32,
    ) -> Result<State> {
        self.available()?;
        ensure!(
            now_ms >= 0 && (1..=365).contains(&text_days) && audio_days <= 365,
            "invalid retention"
        );
        let free_bytes = free(&self.data)?;
        let (level, target, since, last): (i64, i64, i64, i64) =
            self.db
                .query_row("SELECT tier,target,since,last_trim FROM meta", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?;
        let (level, target, since) = pressure(level, target, since, now_ms, free_bytes);
        self.db.execute(
            "UPDATE meta SET tier=?1,target=?2,since=?3,audio_days=?4",
            params![level, target, since, audio_days],
        )?;
        let (prev_text, prev_audio): (i64, i64) =
            self.db
                .query_row("SELECT text_cut,audio_cut FROM expiry", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
        let text_cut = prev_text.max(cutoff_ms - i64::from(text_days) * DAY);
        let audio_cut = prev_audio.max(if audio_days == 0 {
            self.db.query_row(
                "SELECT coalesce(max(end_ms),0) FROM turns WHERE bytes>0",
                [],
                |r| r.get(0),
            )?
        } else {
            cutoff_ms - i64::from(audio_days) * DAY
        });
        let pressure_cut = if free_bytes >= AUDIO_FLOOR && now_ms - last >= 600_000 {
            cutoff_ms - level * DAY
        } else {
            0
        };
        let mut trimmed = 0;
        let mut expired = Vec::new();
        {
            // Bound physical work independently of the number of newly hidden rows.
            let mut stmt = self.db.prepare(
                "SELECT id,text IS NOT NULL,bytes,end_ms FROM turns WHERE row_id IN (
                    SELECT row_id FROM (SELECT row_id FROM turns INDEXED BY text_age
                        WHERE end_ms<=?1 AND text IS NOT NULL ORDER BY end_ms LIMIT 128)
                    UNION SELECT row_id FROM (SELECT row_id FROM turns INDEXED BY audio_age
                        WHERE end_ms<=?2 AND bytes>0 ORDER BY end_ms LIMIT 128)
                ) ORDER BY end_ms,row_id",
            )?;
            let mut rows = stmt.query(params![text_cut, audio_cut.max(pressure_cut)])?;
            while let Some(row) = rows.next()? {
                let text: bool = row.get(1)?;
                let bytes = u64::from(row.get::<_, u32>(2)?);
                let end: i64 = row.get(3)?;
                let mut mask = if text && end <= text_cut { TEXT } else { 0 };
                if bytes > 0 {
                    if end <= audio_cut {
                        mask |= AUDIO;
                    } else if end <= pressure_cut && trimmed + bytes <= GB {
                        mask |= AUDIO;
                        trimmed += bytes;
                    }
                }
                if mask != 0 {
                    if !text || bytes == 0 {
                        mask = TEXT | AUDIO;
                    }
                    expired.push((row.get::<_, String>(0)?, mask));
                }
            }
        }
        if !expired.is_empty() {
            if trimmed > 0 {
                // Early pressure trims fall outside the durable time cutoffs.
                self.fence(
                    Some((text_cut, audio_cut)),
                    expired.iter().map(|(id, mask)| (id.as_str(), *mask)),
                )?;
                self.db.execute("UPDATE meta SET last_trim=?1", [now_ms])?;
            } else {
                if (text_cut, audio_cut) != (prev_text, prev_audio) {
                    self.fence(Some((text_cut, audio_cut)), std::iter::empty())?;
                }
                // These rows are already hidden in the paired expiry ledger. Reclaiming
                // later batches must not invalidate a fresh copy or renew the privacy epoch.
                let tx = self.db.transaction()?;
                for (id, mask) in expired {
                    retire(&tx, &id, mask)?;
                }
                tx.commit()?;
            }
        }
        self.remove_audio()?;
        self.age_metrics(
            now_ms,
            free_bytes < 50 * GB || self.data.join("records.sqlite").metadata()?.len() >= 4 * GB,
        )?;
        self.db.execute_batch("PRAGMA wal_checkpoint(PASSIVE);")?;
        self.state()
    }
}

#[test]
fn tier_delays() {
    assert_eq!(tier(200 * GB), 30);
    assert_eq!(tier(50 * GB), 7);
    assert_eq!(pressure(30, 0, 0, 50, 49 * GB), (30, 1, 50));
    assert_eq!(pressure(30, 1, 50, 1_800_050, 49 * GB), (1, 0, 0));
    assert_eq!(pressure(1, 0, 0, 200, 52 * GB), (1, 0, 0));
    assert_eq!(pressure(1, 7, 100, 21_600_100, 60 * GB), (7, 0, 0));
}
