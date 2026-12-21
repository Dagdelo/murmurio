use crate::*;
use tempfile::TempDir;

fn store() -> (TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), dir.path()).unwrap();
    (dir, store)
}

fn input(n: i64) -> TurnInput {
    TurnInput {
        run: "run".into(),
        stream: "stream".into(),
        capture_generation: 1,
        utterance: n,
        source: "Microphone".into(),
        source_id: "mic".into(),
        language: "pt".into(),
        class: SourceClass::Mic,
        profile: Some(Profile::TurboCuda),
        start_ms: DAY + n * 1000,
        end_ms: DAY + n * 1000 + 500,
        revision: 1,
        text: Some("Um café, por favor! ☕".into()),
        words: Vec::new(),
        tab: Tab::Disabled,
        pcm: None,
        first_text_ms: Some(200),
        first_final_ms: Some(400),
    }
}

fn selection(t: &Turn) -> Selection {
    Selection {
        id: t.id.clone(),
        revision: t.revision,
    }
}

fn new() -> CopyRequest {
    CopyRequest {
        scope: CopyScope::New,
        search: Search::default(),
        selected: vec![],
    }
}

fn check(s: &Store) -> Result<()> {
    s.db.execute(
        "INSERT INTO words(words,rank) VALUES('integrity-check',1)",
        [],
    )?;
    let result: String = s.db.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    assert_eq!(result, "ok");
    assert!(!s.db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    Ok(())
}

#[test]
fn revisions_scopes_and_cursor_survive_restart() -> Result<()> {
    let (dir, mut s) = store();
    let mut i = input(3);
    let first = s.commit(&i)?;
    assert_eq!(first, s.commit(&i)?);
    let snapshot = s.copy(&new())?;
    assert_eq!(snapshot.rows, std::slice::from_ref(&first));
    let mut j = input(1);
    j.source = "Player".into();
    j.source_id = "app:1".into();
    let second = s.commit(&j)?;
    assert_eq!(s.advance(&snapshot.state)?, 1);
    let batch = s.copy(&new())?;
    assert_eq!(batch.rows, std::slice::from_ref(&second));
    assert_eq!(s.advance(&batch.state)?, 2);
    assert_eq!(s.advance(&snapshot.state)?, 2);
    i.text = Some("outra coisa".into());
    assert!(s.commit(&i).is_err());
    i.revision = 2;
    let corrected = s.commit(&i)?;
    assert_eq!(corrected.id, first.id);
    assert_eq!(corrected.final_seq, Some(1));
    assert!(s.advance(&batch.state).is_err());
    let mut req = new();
    req.scope = CopyScope::Selected;
    req.selected = vec![selection(&first)];
    assert!(s.copy(&req).is_err());
    req.selected = vec![selection(&corrected), selection(&second)];
    assert_eq!(s.copy(&req)?.rows, vec![second.clone(), corrected.clone()]);
    req.scope = CopyScope::Source;
    req.search.source_id = Some(j.source_id);
    let filtered = s.copy(&req)?;
    assert_eq!(filtered.rows, std::slice::from_ref(&second));
    assert!(!filtered.advance);
    req.scope = CopyScope::All;
    assert_eq!(s.copy(&req)?.rows, [second, corrected]);
    drop(s);
    let mut s = Store::open(dir.path(), dir.path())?;
    assert_eq!(s.state()?.cursor, 2);
    assert!(s.copy(&new())?.rows.is_empty());
    check(&s)
}

#[test]
fn fts_and_keyset_snapshot() -> Result<()> {
    let (_dir, mut s) = store();
    for n in 0..101 {
        s.commit(&input(n))?;
    }
    let mut search = Search {
        query: Some("cafe por".into()),
        ..Default::default()
    };
    let page = s.history(&search)?;
    assert_eq!(page.rows.len(), 100);
    let mut later = input(105);
    later.start_ms = DAY - 3;
    later.end_ms = DAY - 1;
    s.commit(&later)?;
    search.page = page.next;
    assert_eq!(s.history(&search)?.rows.len(), 1);
    let mut i = input(0);
    i.revision = 2;
    i.text = Some("na rua".into());
    s.commit(&i)?;
    assert!(s.history(&search).is_err());
    search.page = None;
    search.from_ms = Some(DAY);
    search.to_ms = Some(DAY + 2000);
    for term in ["cafe", "CAFÉ", "☕"] {
        search.query = Some(term.into());
        assert_eq!(s.history(&search)?.rows.len(), 1);
    }
    search.query = Some("café\" OR rua*".into());
    assert!(s.history(&search)?.rows.is_empty());
    check(&s)
}

#[test]
fn audio_first_recovery_and_integrity() -> Result<()> {
    let (dir, mut s) = store();
    let pcm = vec![17; 8000];
    let i = TurnInput {
        text: None,
        revision: 0,
        pcm: Some(pcm.clone()),
        ..input(1)
    };
    let clip = s.commit(&i)?;
    assert_eq!(clip.audio, "ready");
    assert_eq!(clip.final_seq, None);
    let t = s.commit(&input(1))?;
    assert_eq!(t.id, clip.id);
    assert_eq!(t.final_seq, Some(1));
    assert!(s.audio(&selection(&clip)).is_err());
    let bytes = s.audio(&selection(&t))?;
    assert_eq!(bytes, audio::encode(&pcm)?);
    let path = dir.path().join(format!("{}.wav", t.id));
    fs::rename(&path, path.with_extension("partial"))?;
    s.db.execute("UPDATE turns SET audio='pending'", [])?;
    drop(s);
    let mut s = Store::open(dir.path(), dir.path())?;
    assert_eq!(s.audio(&selection(&t))?, bytes);
    fs::write(path, b"damaged")?;
    assert!(s.audio(&selection(&t)).is_err());
    assert_eq!(s.recent(1)?[0].audio, "unavailable");
    assert_eq!(s.commit(&i)?.audio, "ready");
    check(&s)
}

#[test]
fn interrupted_purge_fences_replays_and_erases_search() -> Result<()> {
    let (dir, mut s) = store();
    let marker = "forgetme9014283";
    let i = TurnInput {
        text: Some(marker.into()),
        pcm: Some(vec![12; 8000]),
        ..input(1)
    };
    let t = s.commit(&i)?;
    let snapshot = s.copy(&new())?;
    s.ledger
        .execute("INSERT INTO fences VALUES(?1,3,1)", [&t.id])?;
    s.ledger.execute("UPDATE store SET privacy=1", [])?;
    drop(s);
    let mut s = Store::open(dir.path(), dir.path())?;
    assert!(s.commit(&i).is_err());
    assert!(s.advance(&snapshot.state).is_err());
    assert_eq!(s.state()?.unavailable, 1);
    assert_eq!(s.state()?.new_count, 0);
    assert!(s.history(&Search::default())?.rows.is_empty());
    assert!(!dir.path().join(format!("{}.wav", t.id)).exists());
    let fresh = s.commit(&input(2))?;
    assert_eq!(fresh.final_seq, Some(2));
    assert_eq!(s.delete(&[selection(&fresh)])?.privacy, 2);
    check(&s)?;
    drop(s);
    for entry in fs::read_dir(dir.path())? {
        assert!(
            !fs::read(entry?.path())?
                .windows(marker.len())
                .any(|w| w == marker.as_bytes())
        );
    }
    Ok(())
}

#[test]
fn independent_expiry_and_store_pairing() -> Result<()> {
    let (dir, mut s) = store();
    assert!(Store::open(dir.path(), dir.path()).is_err());
    let i = TurnInput {
        pcm: Some(vec![0; 8000]),
        ..input(3)
    };
    let t = s.commit(&i)?;
    s.maintain(3 * DAY, 30, 1)?;
    assert_eq!(s.recent(1)?[0].audio, "expired");
    assert!(s.audio(&selection(&t)).is_err());
    assert!(s.commit(&i).is_err());
    assert_eq!(s.commit(&input(3))?.final_seq, Some(1));
    let j = TurnInput {
        pcm: Some(vec![7; 8000]),
        start_ms: 3 * DAY,
        end_ms: 3 * DAY + 500,
        ..input(4)
    };
    s.commit(&j)?;
    // Start a new pressure interval so temporary volume capacity cannot expire the clip.
    s.db.execute("UPDATE meta SET tier=30,target=0", [])?;
    s.maintain(5 * DAY, 1, 7)?;
    let survivor = s.history(&Search::default())?.rows.remove(0);
    assert_eq!(survivor.text, None);
    assert_eq!(survivor.audio, "ready");
    s.audio(&selection(&survivor))?;
    assert!(s.commit(&input(4)).is_err());
    s.maintain(5 * DAY, 1, 0)?;
    assert!(s.history(&Search::default())?.rows.is_empty());
    check(&s)?;
    drop(s);
    let (other, t) = store();
    drop(t);
    assert!(Store::open(dir.path(), other.path()).is_err());
    Ok(())
}

#[test]
fn pooled_percentiles_missing_and_expiry() -> Result<()> {
    let (_dir, mut s) = store();
    let q = MetricQuery {
        from_ms: 0,
        to_ms: DAY,
        bin_minutes: 1440,
    };
    for n in 0..=20 {
        let sample = Sample {
            id: n.to_string(),
            at_ms: n * 1000,
            metric: Metric::Decode,
            class: SourceClass::Mic,
            profile: None,
            value: if n == 0 { None } else { Some(n as f64) },
        };
        s.record(&sample)?;
        s.record(&sample)?;
    }
    let bin = s.metrics(&q)?.remove(0);
    assert_eq!(
        (bin.count, bin.missing, bin.p50, bin.p95),
        (20, 1, Some(10.), Some(19.))
    );
    assert!(!bin.estimated);
    for day in [2, 9, 32, 33] {
        s.maintain(day * DAY, 30, 30)?;
        let bin = s.metrics(&q)?.remove(0);
        assert!(bin.estimated);
        assert_eq!((bin.count, bin.missing, bin.latest), (20, 1, Some(20.)));
        assert!((19.0..20.0).contains(&bin.p95.unwrap()));
    }
    s.maintain(367 * DAY, 30, 30)?;
    assert!(s.metrics(&q)?.is_empty());
    Ok(())
}

#[test]
fn contiguous_copy_ranges_preserve_future_gaps() -> Result<()> {
    let (_dir, mut s) = store();
    let mut copy = new();
    let mut expired = Vec::new();
    for n in 1..=132 {
        let t = s.commit(&TurnInput {
            text: Some("x".repeat(65_536)),
            ..input(133 - n)
        })?;
        if n == 2 || n == 131 {
            expired.push(selection(&t));
        }
    }
    s.delete(&expired)?;
    assert!(s.copy_range(&copy, Some(2)).is_err());
    let first = s.copy_range(&copy, None)?;
    assert_eq!(first.state.unavailable, 1);
    assert_eq!(
        first.rows.first().unwrap().final_seq,
        Some(first.state.high_water)
    );
    assert_eq!(first.rows.last().unwrap().final_seq, Some(1));
    assert!(first.state.high_water < 130);
    s.advance(&first.state)?;
    assert_eq!(s.state()?.unavailable, 1);
    let next = s.copy_range(&copy, Some(first.state.high_water + 1))?;
    assert_eq!(next.state.unavailable, 1);
    assert_eq!(next.state.high_water, 132);
    assert_eq!(next.rows.len() + first.rows.len(), 130);
    assert_eq!(s.advance(&next.state)?, 132);
    assert_eq!(s.state()?.unavailable, 0);
    assert_eq!(s.advance(&first.state)?, 132);
    assert_eq!(s.state()?.new_count, 0);
    copy.scope = CopyScope::Selected;
    assert!(s.copy_range(&copy, None).is_err());
    Ok(())
}

fn drain_hidden(s: &mut Store) -> Result<()> {
    let mut state = s.state()?;
    assert!(state.pending_deletes > 0);
    for _ in 0..100 {
        let outstanding: bool = s.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM turns,expiry WHERE
            (end_ms<=text_cut AND text IS NOT NULL) OR (end_ms<=audio_cut AND bytes>0))
            OR EXISTS(SELECT 1 FROM removals)",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(state.pending_deletes > 0, outstanding);
        if !outstanding {
            return Ok(());
        }
        state = s.periodic(4 * DAY, 30, 30)?;
    }
    panic!("retention cleanup failed to drain")
}

#[test]
fn retention_hides_backlog_before_reclaiming_rows() -> Result<()> {
    let (dir, mut s) = store();
    let i = TurnInput {
        pcm: Some(vec![1; 8000]),
        ..input(12)
    };
    let id = s.turn_id(&i.run, &i.stream, i.capture_generation, i.utterance)?;
    assert!(!s.fenced(&id, i.end_ms)?);
    s.db.execute_batch(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<4097)
        INSERT INTO turns(id,start_ms,end_ms,source,source_id,language,revision,text,final_seq)
        SELECT printf('%064x',x), x,x+1,'mic','mic','en',1,'expired',x FROM n;
        UPDATE meta SET high_water=4097;",
    )?;
    let last = s.commit(&i)?;
    assert_eq!(last.id, id);
    let snap = s.copy_range(&new(), None)?;
    let state = s.maintain(3 * DAY, 1, 1)?;
    assert_eq!(state.unavailable, 4098);
    assert!(state.pending_deletes > 0);
    let next = s.periodic(3 * DAY + 60_000, 1, 1)?;
    assert_eq!(
        state.privacy, next.privacy,
        "draining hidden rows should not reset the dashboard"
    );
    assert_eq!(next.unavailable, 4098);
    assert_eq!(state.new_count, 0);
    assert!(s.fenced(&id, i.end_ms)?);
    assert!(s.advance(&snap.state).is_err());
    assert!(s.recent(500)?.is_empty());
    assert!(s.history(&Search::default())?.rows.is_empty());
    let stale = Selection {
        id: format!("{:064x}", 4097),
        revision: 1,
    };
    assert!(s.preview(&[stale]).is_err());
    assert!(s.audio(&selection(&last)).is_err());
    assert!(s.db.query_row("SELECT count(*)>3000 FROM turns", [], |r| {
        r.get::<_, bool>(0)
    })?);
    drop(s);
    let mut s = Store::open(dir.path(), dir.path())?;
    let again = s.maintain(4 * DAY, 30, 30)?;
    assert_eq!(again.unavailable, 4098);
    drain_hidden(&mut s)?;
    assert!(s.copy_range(&new(), None)?.rows.is_empty());
    assert!(s.commit(&i).is_err());
    check(&s)
}

#[test]
fn suspended_clip_is_distinct_from_invalid_input() -> Result<()> {
    let (_dir, mut s) = store();
    let mut i = TurnInput {
        text: None,
        revision: 0,
        pcm: Some(vec![3; 8000]),
        ..input(1)
    };
    s.maintain(DAY, 30, 0)?;
    assert_eq!(s.state()?.audio_days, 0);
    assert_eq!(s.commit_clip(&i)?, None);
    i.pcm = Some(vec![]);
    assert!(s.commit_clip(&i).is_err());
    assert!(s.commit_clip(&input(1)).is_err());
    s.maintain(DAY, 30, 7)?;
    let t = s
        .commit_clip(&TurnInput {
            pcm: Some(vec![3; 8000]),
            ..i
        })?
        .unwrap();
    s.delete(&[selection(&t)])?;
    assert!(s.fenced(&t.id, t.end_ms)?);
    assert!(s.commit(&input(1)).is_err());
    Ok(())
}

fn generate_samples(s: &Store, start: i64, count: i64) -> Result<()> {
    let series = serde_json::to_string(&(Metric::Decode, SourceClass::Mic, None::<Profile>))?;
    s.db.execute(
        "WITH RECURSIVE n(i) AS (SELECT ?1 UNION ALL SELECT i+1 FROM n WHERE i+1<?1+?2)
        INSERT INTO samples(id,at_ms,series,value) SELECT CAST(i AS BLOB),i*600,?3,i%100 FROM n",
        params![start, count, series],
    )?;
    Ok(())
}

#[test]
fn partial_rollups_and_pressure_keep_totals() -> Result<()> {
    let (_dir, mut s) = store();
    generate_samples(&s, 0, 10_000)?;
    let mut q = MetricQuery {
        from_ms: 0,
        to_ms: DAY,
        bin_minutes: 1,
    };
    for (day, width) in [(2, 5), (2, 5), (9, 60), (32, 1440)] {
        s.maintain(day * DAY, 30, 30)?;
        let bins = s.metrics(&q)?;
        assert_eq!(bins[0].bin_minutes, width);
        assert_eq!(bins.iter().map(|b| b.count).sum::<i64>(), 10_000);
    }
    q.bin_minutes = 1440;
    assert_eq!(s.metrics(&q)?[0].max, Some(99.));
    let (_dir, mut s) = store();
    generate_samples(&s, 0, 65_600)?;
    s.age_metrics(DAY / 2, true)?;
    assert_eq!(
        s.db.query_row("SELECT count(*) FROM samples", [], |r| r.get::<_, i64>(0))?,
        65_536
    );
    let bin = s.metrics(&q)?.remove(0);
    assert!(bin.estimated);
    assert_eq!(bin.count, 65_600);
    Ok(())
}

#[test]
#[ignore = "writes a synthetic week of metrics to the local build volume"]
fn week_of_metrics() -> Result<()> {
    let exe = std::env::current_exe()?;
    let dir = tempfile::tempdir_in(exe.parent().unwrap())?;
    let mut s = Store::open(dir.path(), dir.path())?;
    let mut slowest = Duration::ZERO;
    for batch in 0..168 {
        generate_samples(&s, batch * 6000, 6000)?;
        let start = Instant::now();
        s.maintain((batch + 1) * 3_600_000, 30, 30)?;
        slowest = slowest.max(start.elapsed());
    }
    let start = Instant::now();
    let rows = s.metrics(&MetricQuery {
        from_ms: 0,
        to_ms: 7 * DAY,
        bin_minutes: 360,
    })?;
    assert_eq!(rows.iter().map(|b| b.count).sum::<i64>(), 1_008_000);
    eprintln!(
        "weekly query {:?}, slowest maintenance {:?}",
        start.elapsed(),
        slowest
    );
    assert!(slowest < Duration::from_secs(3));
    Ok(())
}

#[test]
fn audio_cutoff_precedes_file_cleanup_and_preserves_text() -> Result<()> {
    let (dir, mut s) = store();
    s.db.execute_batch(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<4097)
        INSERT INTO turns(id,start_ms,end_ms,source,source_id,language,audio,bytes,digest)
        SELECT printf('%064x',x), x,x+1,'mic','mic','en','ready',128,zeroblob(32) FROM n; UPDATE meta SET clip_bytes=4097*128;",
    )?;
    let i = TurnInput {
        pcm: Some(vec![3; 8000]),
        ..input(9)
    };
    let t = s.commit(&i)?;
    assert_eq!(t.audio, "ready");
    let state = s.maintain(3 * DAY, 30, 1)?;
    assert_eq!(state.new_count, 1);
    assert!(state.pending_deletes > 0);
    assert!(!s.fenced(&t.id, t.end_ms)?);
    assert_eq!(s.history(&Search::default())?.rows.len(), 1);
    assert_eq!(s.recent(1)?[0].audio, "expired");
    assert!(dir.path().join(format!("{}.wav", t.id)).exists());
    assert!(s.audio(&selection(&t)).is_err());
    assert_eq!(s.copy_range(&new(), None)?.rows[0].text, i.text);
    drop(s);
    let mut s = Store::open(dir.path(), dir.path())?;
    assert!(s.audio(&selection(&t)).is_err());
    assert_eq!(s.recent(1)?[0].text, i.text);
    drain_hidden(&mut s)?;
    assert!(!dir.path().join(format!("{}.wav", t.id)).exists());
    assert_eq!(s.recent(1)?[0].text, i.text);
    Ok(())
}

fn with_metadata(n: i64) -> TurnInput {
    TurnInput {
        source: "Google Chrome".into(),
        source_id: "app:chrome".into(),
        class: SourceClass::App,
        tab: Tab::Title {
            title: "Aula 100%_! Café".into(),
        },
        text: Some("café agora".into()),
        words: vec![
            Word {
                text: "café".into(),
                start_ms: 15,
                end_ms: 220,
                probability: 0.973,
            },
            Word {
                text: "agora".into(),
                start_ms: 10,
                end_ms: 500,
                probability: 0.0,
            },
        ],
        ..input(n)
    }
}

#[test]
fn v1_metadata_migration_keeps_prior_rows_and_wire_defaults() -> Result<()> {
    let (dir, mut s) = store();
    let old = s.commit(&input(1))?;
    let mut json = serde_json::to_value(&old)?;
    json.as_object_mut().unwrap().remove("words");
    json.as_object_mut().unwrap().remove("tab");
    assert_eq!(serde_json::from_value::<Turn>(json)?, old);
    let mut json = serde_json::to_value(input(1))?;
    json.as_object_mut().unwrap().remove("words");
    json.as_object_mut().unwrap().remove("tab");
    let old_input = serde_json::from_value::<TurnInput>(json)?;
    s.db.execute_batch("DROP VIEW visible; ALTER TABLE turns DROP COLUMN word_data; ALTER TABLE turns DROP COLUMN tab_data;")?;
    drop(s);
    let mut s = Store::open(dir.path(), dir.path())?;
    assert_eq!(s.commit(&old_input)?, old);
    let t = s.commit(&with_metadata(2))?;
    drop(s);
    let mut s = Store::open(dir.path(), dir.path())?;
    assert_eq!(s.history(&Search::default())?.rows, vec![t, old]);
    check(&s)
}

#[test]
fn metadata_bound_to_revision_and_tab_filter_is_literal() -> Result<()> {
    let (_dir, mut s) = store();
    let mut i = with_metadata(1);
    let mut clip = i.clone();
    clip.revision = 0;
    clip.text = None;
    clip.pcm = Some(vec![3; 8000]);
    assert!(s.commit_clip(&clip).is_err());
    clip.words.clear();
    assert!(s.commit_clip(&clip).is_err());
    clip.tab = Tab::Disabled;
    let audio = s.commit_clip(&clip)?.unwrap();
    assert_eq!(audio.tab, Tab::Disabled);
    assert!(audio.words.is_empty());
    let first = s.commit(&i)?;
    assert_eq!(first.id, audio.id);
    assert_eq!(first, s.commit(&i)?);
    assert_eq!(first.words, i.words);
    assert_eq!(s.recent(1)?[0].tab, first.tab);
    assert!(s.recent(1)?[0].words.is_empty());
    let mut other = with_metadata(2);
    other.tab = Tab::Title {
        title: "Aula 100abc! Café".into(),
    };
    s.commit(&other)?;
    let mut search = Search {
        tab: Some("100%_!".into()),
        ..Default::default()
    };
    assert_eq!(s.history(&search)?.rows, std::slice::from_ref(&first));
    search.tab = Some("%".into());
    assert_eq!(s.history(&search)?.rows, std::slice::from_ref(&first));
    let mut request = new();
    request.scope = CopyScope::Results;
    request.search = search.clone();
    let snapshot = s.copy(&request)?;
    assert_eq!(snapshot.rows.len(), 1);
    assert_eq!(snapshot.rows[0].tab, Tab::Disabled);
    assert!(snapshot.rows[0].words.is_empty());
    i.words[0].probability = 0.2;
    assert!(s.commit(&i).is_err());
    i.words = first.words.clone();
    i.tab = Tab::Mixed;
    assert!(s.commit(&i).is_err());
    i.revision += 1;
    i.words[0].probability = 0.9;
    let corrected = s.commit(&i)?;
    assert_eq!(corrected.final_seq, first.final_seq);
    assert_eq!(corrected.tab, Tab::Mixed);
    assert_eq!(corrected.words, i.words);
    assert!(s.history(&search)?.rows.is_empty());
    assert!(s.preview(&[selection(&first)]).is_err());
    i.revision += 1;
    i.tab = Tab::Unknown;
    i.words.clear();
    let latest = s.commit(&i)?;
    assert_eq!(latest.tab, Tab::Unknown);
    assert!(latest.words.is_empty());
    check(&s)
}

#[test]
fn reject_invalid_word_and_tab_data_before_final() -> Result<()> {
    let (_dir, mut s) = store();
    let mut i = with_metadata(0);
    for score in [f32::NAN, f32::INFINITY, -0.1, 1.01] {
        i.words[0].probability = score;
        assert!(s.commit(&i).is_err());
    }
    i = with_metadata(0);
    for end in [14, 501, u32::MAX] {
        i.words[0].end_ms = end;
        assert!(s.commit(&i).is_err());
    }
    i = with_metadata(0);
    i.words[0].text = "different".into();
    assert!(s.commit(&i).is_err());
    i.words = vec![i.words[0].clone(); 2049];
    assert!(s.commit(&i).is_err());
    i = with_metadata(0);
    i.class = SourceClass::Mic;
    assert!(s.commit(&i).is_err());
    i.class = SourceClass::App;
    for title in [
        " ".into(),
        "🎧".repeat(257),
        "invalid
name"
            .into(),
    ] {
        i.tab = Tab::Title { title };
        assert!(s.commit(&i).is_err());
    }
    i.tab = Tab::Title {
        title: "🎧".repeat(256),
    };
    assert_eq!(s.commit(&i)?.final_seq, Some(1));
    Ok(())
}

#[test]
fn text_expiry_scrubs_metadata_while_audio_survives() -> Result<()> {
    let (dir, mut s) = store();
    let i = TurnInput {
        pcm: Some(vec![3; 8000]),
        ..with_metadata(0)
    };
    let t = s.commit(&i)?;
    s.db.execute("UPDATE meta SET tier=30,target=0", [])?;
    s.maintain(3 * DAY, 1, 30)?;
    assert!(s.preview(&[selection(&t)]).is_err());
    let audio = s.history(&Search::default())?.rows.remove(0);
    assert_eq!(audio.tab, Tab::Disabled);
    assert!(audio.words.is_empty());
    s.audio(&selection(&audio))?;
    assert!(s.db.query_row(
        "SELECT word_data IS NULL AND tab_data IS NULL FROM turns",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    let search = Search {
        tab: Some("Café".into()),
        ..Default::default()
    };
    assert!(s.history(&search)?.rows.is_empty());
    let search = Search {
        query: Some("agora".into()),
        ..Default::default()
    };
    assert!(s.history(&search)?.rows.is_empty());
    let row = s.commit(&TurnInput {
        start_ms: 3 * DAY,
        end_ms: 3 * DAY + 500,
        ..with_metadata(2)
    })?;
    s.delete(&[selection(&row)])?;
    check(&s)?;
    drop(s);
    for marker in ["Aula 100%_!", "agora"] {
        let db = fs::read(dir.path().join("records.sqlite"))?;
        assert!(!db.windows(marker.len()).any(|w| w == marker.as_bytes()));
    }
    Ok(())
}

#[test]
fn startup_recovers_interrupted_jobs_without_walking_retained_audio() -> Result<()> {
    let (dir, mut s) = store();
    let t = s.commit(&TurnInput {
        pcm: Some(vec![1; 8000]),
        ..input(0)
    })?;
    let path = dir.path().join(format!("{}.wav", t.id));
    fs::rename(&path, path.with_extension("partial"))?;
    s.db.execute_batch("UPDATE turns SET audio='pending';
        WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<10020)
        INSERT INTO turns(id,start_ms,end_ms,source,source_id,language,audio,bytes,digest)
        SELECT printf('%064x',x),90000000,90000100,'mic','mic','en',
            CASE WHEN x<=5000 THEN 'unavailable' WHEN x<=10000 THEN 'ready' ELSE 'pending' END,
            128,zeroblob(32) FROM n;
        UPDATE meta SET clip_bytes=clip_bytes+10020*128;
        CREATE TRIGGER no_unavailable_writes BEFORE UPDATE OF audio ON turns
            WHEN old.audio='unavailable' BEGIN SELECT raise(ABORT,'reprocessed unavailable clip'); END;")?;
    drop(s);
    let mut s = Store::open(dir.path(), dir.path())?;
    let count = |s: &Store, status: &str| {
        s.db.query_row("SELECT count(*) FROM turns WHERE audio=?1", [status], |r| {
            r.get::<_, i64>(0)
        })
    };
    assert_eq!(count(&s, "ready")?, 5001);
    assert!((5..=20).contains(&count(&s, "pending")?));
    assert_eq!(s.audio(&selection(&t))?, audio::encode(&[1; 8000])?);
    let missing = Selection {
        id: format!("{:064x}", 10000),
        revision: 0,
    };
    assert!(s.audio(&missing).is_err());
    assert_eq!(count(&s, "ready")?, 5000);
    for _ in 0..3 {
        s.periodic(DAY, 30, 30)?;
    }
    assert_eq!(count(&s, "pending")?, 0);
    assert!((5000 - 3 * 64..5000).contains(&count(&s, "ready")?));
    assert_eq!(
        s.db.query_row("SELECT audio FROM turns WHERE id=?1", [missing.id], |r| {
            r.get::<_, String>(0)
        })?,
        "unavailable"
    );
    Ok(())
}
