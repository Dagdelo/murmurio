use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use murmurio_protocol::{Envelope, Report, Settings, Source, TurnKey};
use murmurio_store::Search;
use murmurio_supervisor::Command;
use serde_json::{Value, json};
use tower::ServiceExt;

fn owner(core: &mut Core) -> Result<()> {
    core.event(Event::Session {
        session: 2,
        locked: false,
        access_epoch: 1,
        rearm: true,
    })?;
    core.event(Event::Sources(serde_json::to_vec(&[Source::microphone()])?))?;
    core.configure(Settings {
        sources: vec![Source::microphone()],
        audio_days: 1,
        ..Default::default()
    })
}

#[test]
fn a_saved_glossary_waits_for_the_guard_before_resume() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (tx, rx) = mpsc::sync_channel(12);
    let mut core = Core::new(dir.path(), dir.path(), tx.clone())?;
    owner(&mut core)?;
    while tx.try_send(Command::Discover).is_ok() {}
    let version = core.policy.version;
    core.set_glossary(murmurio_protocol::Glossary {
        enabled: true,
        pt: vec!["Fortaleza".into()],
        en: vec![],
    })?;
    assert!(core.resume().is_err());
    assert_eq!(core.policy.version, version + 1);
    assert_eq!(
        policy::Policy::open(dir.path(), core.policy.store_generation.clone())?
            .glossary
            .pt,
        ["Fortaleza"]
    );
    rx.try_iter().for_each(drop);
    core.tick()?;
    assert!(matches!(rx.try_recv(),Ok(Command::Reconciled(v)) if v==version+1));
    assert!(core.paused());
    core.resume()
}

#[test]
fn active_terms_follow_selected_languages_and_stay_out_of_status() -> Result<()> {
    use murmurio_protocol::{Glossary, Instruction};
    let data = tempfile::tempdir()?;
    let (tx, rx) = mpsc::sync_channel(64);
    let mut core = Core::new(data.path(), data.path(), tx)?;
    owner(&mut core)?;
    let g = Glossary {
        enabled: true,
        en: vec!["ExampleEnglish".into()],
        pt: vec!["Exemplo".into()],
    };
    core.set_glossary(g.clone())?;
    let state = core.state()?;
    assert_eq!(state["glossary"]["pt"], 1);
    assert!(!state.to_string().contains("Exemplo"));
    assert!(!state.to_string().contains("ExampleEnglish"));
    let reopened = policy::Policy::open(data.path(), core.policy.store_generation.clone())?;
    assert_eq!(reopened.glossary, g);
    core.resume()?;
    assert!(core.set_glossary(Glossary::default()).is_err());
    core.event(Event::EngineReady(1))?;
    let message = rx
        .try_iter()
        .find_map(|cmd| match cmd {
            Command::Control(1, bytes) => Some(bytes),
            _ => None,
        })
        .unwrap();
    let Instruction::Configure { glossary, .. } = serde_json::from_slice(&message)? else {
        panic!()
    };
    assert!(glossary.enabled && glossary.en.is_empty());
    assert_eq!(glossary.pt, ["Exemplo"]);
    core.pause()?;
    core.event(Event::EngineStopped(1))?;
    core.set_glossary(Glossary::default())?;
    let reopened = policy::Policy::open(data.path(), core.policy.store_generation.clone())?;
    assert!(reopened.glossary.is_empty());
    Ok(())
}

#[test]
fn nemotron_is_opt_in_and_requires_a_verified_cuda_kit() -> Result<()> {
    use murmurio_protocol::{Backend, Device, Model};
    let data = tempfile::tempdir()?;
    let (tx, _rx) = mpsc::sync_channel(64);
    let mut core = Core::new(data.path(), data.path(), tx)?;
    owner(&mut core)?;
    let mut settings = core.policy.settings.clone();
    assert_eq!(settings.model, Model::Turbo);
    settings.model = Model::Nemotron;
    assert!(core.configure(settings.clone()).is_err());
    core.nemotron = true;
    for device in [Device::Cpu, Device::Gpu, Device::Auto] {
        assert!(
            core.configure(Settings {
                device,
                ..settings.clone()
            })
            .is_err()
        );
    }
    core.configure(settings.clone())?;
    core.nemotron = false;
    assert!(core.resume().is_err());
    assert!(core.paused());
    core.nemotron = true;
    core.resume()?;
    let ready = |backend| {
        Envelope {
            seq: 1,
            report: Report::Ready {
                backend,
                adapter: "Test".into(),
            },
        }
        .encode(&[])
    };
    assert!(core.report(1, &ready(Backend::Cpu)?).is_err());
    core.report(1, &ready(Backend::Cuda)?)?;
    let state = core.state()?;
    assert_eq!(state["settings"]["model"], "nemotron");
    assert_eq!(state["backend"], "cuda");
    core.report(
        1,
        &Envelope {
            seq: 2,
            report: Report::Timing {
                slot: 0,
                queue_ms: 0,
                decode_ms: 20,
                samples: 0,
                depth: 0,
            },
        }
        .encode(&[])?,
    )?;
    let failure = Report::Fault {
        reason: murmurio_protocol::Fault::ModelUnavailable,
    };
    core.event(Event::Control(1, serde_json::to_vec(&failure)?))?;
    core.event(Event::EngineStopped(1))?;
    core.pause()?;
    assert_eq!(core.state()?["nemotron"], false);
    assert!(core.paused() && core.resume().is_err());
    core.configure(Settings {
        model: Model::Turbo,
        ..settings
    })?;
    assert_eq!(core.state()?["settings"]["model"], "turbo");
    Ok(())
}

#[test]
fn acknowledged_audio_and_text_survive_a_worker_restart_and_stop_fences_the_lease() -> Result<()> {
    let data = tempfile::tempdir()?;
    let config = tempfile::tempdir()?;
    let (tx, rx) = mpsc::sync_channel(64);
    let mut core = Core::new(data.path(), config.path(), tx.clone())?;
    owner(&mut core)?;
    core.resume()?;
    let id = rx
        .try_iter()
        .find_map(|m| {
            if let Command::Start { generation, .. } = m {
                Some(generation)
            } else {
                None
            }
        })
        .unwrap();
    core.event(Event::EngineReady(id))?;
    let key = TurnKey {
        slot: 0,
        generation: 1,
        utterance: 7,
    };
    let end_ms = now_ms();
    let start_ms = end_ms - 1000;
    let seq = |seq, report, pcm: &[i16]| Envelope { seq, report }.encode(pcm);
    core.report(
        id,
        &seq(
            1,
            Report::Stream {
                slot: 0,
                generation: 1,
                available: true,
            },
            &[],
        )?,
    )?;
    core.report(
        id,
        &seq(
            2,
            Report::Clip {
                key,
                start_ms,
                end_ms,
            },
            &vec![0; 16000],
        )?,
    )?;
    core.report(id, &seq(3, Report::Restart, &[])?)?;
    let entry = Report::Final {
        key,
        start_ms,
        end_ms,
        revision: 2,
        text: "verificação".into(),
        first_text_ms: Some(495),
        first_final_ms: Some(510),
        words: vec![murmurio_protocol::Word {
            text: "verificação".into(),
            start_ms: 40,
            end_ms: 900,
            probability: 0.9,
        }],
        tab: Default::default(),
    };
    core.report(id, &seq(4, entry.clone(), &[])?)?;
    core.pause()?;
    core.report(id, &seq(5, entry, &[])?)?;
    core.event(Event::EngineStopped(id))?;
    assert!(core.paused());
    assert_eq!(
        rx.try_iter()
            .filter(|m| matches!(m, Command::Control(..)))
            .count(),
        5
    );
    drop(core);
    let mut reopened = Core::new(data.path(), config.path(), tx)?;
    assert!(reopened.paused());
    let rows = reopened
        .store
        .history(&Search {
            query: Some("verificacao".into()),
            ..Default::default()
        })?
        .rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text.as_deref(), Some("verificação"));
    assert_eq!(rows[0].audio, "ready");
    assert_eq!(rows[0].words[0].start_ms, 40);
    Ok(())
}

#[test]
fn lock_expires_access_but_leaves_authorized_capture_running() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (tx, _rx) = mpsc::sync_channel(32);
    let mut core = Core::new(dir.path(), dir.path(), tx)?;
    owner(&mut core)?;
    core.resume()?;
    let code = core.access.issue()?;
    let login = core.access.exchange(&code)?;
    core.event(Event::Session {
        session: 2,
        locked: true,
        access_epoch: 0,
        rearm: false,
    })?;
    assert!(!core.access.valid(&login));
    assert!(core.admits(1));
    core.event(Event::Offline)?;
    assert!(!core.admits(1));
    Ok(())
}

#[test]
fn late_final_after_removing_an_audio_only_turn_cannot_resurrect_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (tx, _rx) = mpsc::sync_channel(32);
    let mut core = Core::new(dir.path(), dir.path(), tx)?;
    owner(&mut core)?;
    core.resume()?;
    let key = TurnKey {
        slot: 0,
        generation: 1,
        utterance: 1,
    };
    let end_ms = now_ms();
    let start_ms = end_ms - 500;
    let frame = |seq, report, pcm: &[i16]| Envelope { seq, report }.encode(pcm);
    core.report(
        1,
        &frame(
            1,
            Report::Stream {
                slot: 0,
                generation: 1,
                available: true,
            },
            &[],
        )?,
    )?;
    core.report(
        1,
        &frame(
            2,
            Report::Preview {
                key,
                start_ms,
                end_ms,
                revision: 1,
                text: "synthetic".into(),
            },
            &[],
        )?,
    )?;
    core.report(
        1,
        &frame(
            3,
            Report::Clip {
                key,
                start_ms,
                end_ms,
            },
            &vec![0; 8000],
        )?,
    )?;
    let row = core.store.history(&Search::default())?.rows.remove(0);
    let version = core.store.delete(&[murmurio_store::Selection {
        id: row.id,
        revision: 0,
    }])?;
    core.invalidate(version.privacy);
    assert!(core.state()?["previews"].as_array().unwrap().is_empty());
    let final_text = Report::Final {
        key,
        start_ms,
        end_ms,
        revision: 2,
        text: "synthetic".into(),
        first_text_ms: None,
        first_final_ms: None,
        words: Vec::new(),
        tab: Default::default(),
    };
    core.report(1, &frame(4, final_text, &[])?)?;
    assert!(core.store.recent(5)?.is_empty());
    assert!(core.admits(1));
    Ok(())
}

#[test]
fn a_worker_breaker_survives_replacing_the_process() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (tx, _rx) = mpsc::sync_channel(32);
    let mut core = Core::new(dir.path(), dir.path(), tx)?;
    owner(&mut core)?;
    core.resume()?;
    let fault = Report::Fault {
        reason: murmurio_protocol::Fault::WorkerStalled,
    };
    core.event(Event::Control(1, serde_json::to_vec(&fault)?))?;
    core.event(Event::EngineStopped(1))?;
    core.tick()?;
    assert!(!core.admits(2));
    assert_eq!(core.state()?["status"], "fault");
    Ok(())
}

#[test]
fn pause_retries_after_a_full_supervisor_queue_or_failed_write() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (tx, rx) = mpsc::sync_channel(12);
    let mut core = Core::new(dir.path(), dir.path(), tx.clone())?;
    owner(&mut core)?;
    core.resume()?;
    while tx.try_send(Command::Discover).is_ok() {}
    core.pause()?;
    assert!(!core.can_renew());
    assert!(!core.paused());
    assert_eq!(core.state()?["status"], "fault");
    rx.try_iter().for_each(drop);
    let obstacle = dir.path().join("pause.pending");
    std::fs::create_dir(&obstacle)?;
    core.tick()?;
    assert!(matches!(rx.try_recv(), Ok(Command::Pause)));
    core.event(Event::EngineStopped(1))?;
    assert!(!core.paused());
    assert!(core.resume().is_err());
    std::fs::remove_dir(obstacle)?;
    core.tick()?;
    assert!(core.paused());
    assert!(matches!(rx.try_recv(), Ok(Command::Reconciled(_))));
    Ok(())
}

#[test]
fn a_queued_lock_blocks_pairing_even_before_the_session_event() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (guard, _receiver) = mpsc::sync_channel(16);
    let mut core = Core::new(dir.path(), dir.path(), guard)?;
    owner(&mut core)?;
    let code = core.access.issue()?;
    assert!(core.check_access(Some(1)));
    assert!(!core.check_access(None));
    assert!(core.access.exchange(&code).is_err());
    assert!(!core.check_access(Some(2)));
    Ok(())
}

#[tokio::test]
async fn only_the_paired_origin_can_control_the_service() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (commands, _guard) = mpsc::sync_channel(32);
    let mut core = Core::new(dir.path(), dir.path(), commands)?;
    owner(&mut core)?;
    let version = core.policy.version;
    let generation = core.policy.store_generation.clone();
    let code = core.access.issue()?;
    let (tx, rx) = mpsc::sync_channel::<web::Call>(8);
    let host = "murmurio-test.localhost:47321";
    let app = web::router(host.to_owned(), tx, core.discovered.subscribe());
    let actor = thread::spawn(move || {
        for call in rx {
            call.serve(&mut core, || Some(1));
        }
    });
    let call = |method: &str, path: &str, origin: &str, token: &str, body: Value| {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", host)
            .header("origin", origin)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        app.clone().oneshot(req)
    };
    let origin = "https://murmurio-test.localhost:47321";
    let session = "/api/v1/session";
    let code = json!({"code":code});
    let res = call("POST", session, "https://other.invalid", "", code.clone()).await?;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let res = call("POST", session, origin, "", code.clone()).await?;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["cache-control"], "no-store");
    let body: Value = serde_json::from_slice(&to_bytes(res.into_body(), 512).await?)?;
    let token = body["token"].as_str().unwrap();
    assert_eq!(call("POST", session, origin, "", code).await?.status(), 401);
    assert_eq!(
        call("GET", "/api/v1/state", origin, token, Value::Null)
            .await?
            .status(),
        200
    );
    assert_eq!(
        call(
            "POST",
            "/api/v1/control",
            origin,
            token,
            json!({"action":"resume","version":0})
        )
        .await?
        .status(),
        409
    );
    let terms = "/api/v1/glossary";
    let enabled =
        json!({"version":version,"glossary":{"enabled":true,"en":["Rust", "rust"],"pt":[]}});
    for method in ["GET", "PUT"] {
        assert_eq!(
            call(method, terms, origin, "", enabled.clone())
                .await?
                .status(),
            401
        );
    }
    let invalid = json!({"version":version,"glossary":{"enabled":true,"en":["a\nb"],"pt":[]}});
    assert_eq!(
        call("PUT", terms, origin, token, invalid).await?.status(),
        400
    );
    let response = call("PUT", terms, origin, token, enabled.clone()).await?;
    assert_eq!(response.status(), 200);
    let result: Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await?)?;
    assert_eq!(result["glossary"]["en"], 1);
    assert!(!result.to_string().contains("Rust"));
    assert_eq!(
        call("PUT", terms, origin, token, enabled.clone())
            .await?
            .status(),
        409
    );
    let response = call("GET", terms, origin, token, Value::Null).await?;
    let result: Value = serde_json::from_slice(&to_bytes(response.into_body(), 4096).await?)?;
    assert_eq!(result["glossary"]["en"], json!(["Rust"]));
    let resume = json!({"action":"resume","version":version+1});
    assert_eq!(
        call("POST", "/api/v1/control", origin, token, resume)
            .await?
            .status(),
        200
    );
    let version = version + 2;
    assert_eq!(
        call("GET", terms, origin, token, Value::Null)
            .await?
            .status(),
        409
    );
    assert_eq!(
        call("PUT", terms, origin, token, enabled).await?.status(),
        409
    );
    let path = "/api/v1/copy-format";
    let saved = json!({"timestamp":"HH:mm","aliases":{"mic":"Eu"}});
    for method in ["GET", "PUT"] {
        assert_eq!(
            call(method, path, origin, "", saved.clone())
                .await?
                .status(),
            401
        );
    }
    let res = call("GET", path, origin, token, Value::Null).await?;
    let initial: Value = serde_json::from_slice(&to_bytes(res.into_body(), 512).await?)?;
    assert_eq!(
        initial,
        json!({"timestamp":"YYYY-MM-DD HH:mm:ss Z","aliases":{}})
    );
    let res = call(
        "PUT",
        path,
        origin,
        token,
        json!({"previous":initial,"format":{"timestamp":"HH:mm","aliases":{"mic":" Eu "}}}),
    )
    .await?;
    assert_eq!(res.status(), 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&to_bytes(res.into_body(), 512).await?)?,
        saved
    );
    let res = call(
        "PUT",
        path,
        origin,
        token,
        json!({"previous":initial,"format":{"timestamp":"HH","aliases":{}}}),
    )
    .await?;
    assert_eq!(res.status(), 409);
    let res = call(
        "PUT",
        path,
        origin,
        token,
        json!({"previous":saved,"format":{"timestamp":"X","aliases":{}}}),
    )
    .await?;
    assert_eq!(res.status(), 400);
    let res = call("GET", path, origin, token, Value::Null).await?;
    assert_eq!(
        serde_json::from_slice::<Value>(&to_bytes(res.into_body(), 512).await?)?,
        saved
    );
    let reopened = policy::Policy::open(dir.path(), generation)?;
    assert!(reopened.listening);
    assert_eq!(reopened.version, version);
    assert_eq!(json!(reopened.copy_format), saved);
    assert_eq!(
        call("DELETE", session, origin, token, Value::Null)
            .await?
            .status(),
        200
    );
    assert_eq!(
        call("GET", "/api/v1/state", origin, token, Value::Null)
            .await?
            .status(),
        401
    );
    drop(app);
    actor.join().unwrap();
    Ok(())
}
