#![cfg(windows)]

use crate::{Core, now_ms, random_id, transport, web};
use anyhow::{Result, ensure};
use murmurio_protocol::{Backend, Envelope, RATE, Report, Settings, Source, TurnKey};
use murmurio_supervisor::{Command, Event};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command as Process, Stdio},
    sync::mpsc,
    time::Duration,
};

fn session(locked: bool) -> Event {
    Event::Session {
        session: 2,
        access_epoch: u64::from(!locked),
        locked,
        rearm: false,
    }
}

// Windows, PowerShell 7.4+, Node with playwright-core on NODE_PATH.
// Set MURMURIO_BROWSER to an absolute executable path for Edge (default Chrome).
// cargo test -p murmurio-service browser_test -- --ignored --nocapture
#[test]
#[ignore = "requires a local Windows browser"]
fn https_dashboard() -> Result<()> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tmp = tempfile::tempdir()?;
    let hostname = format!("murmurio-{}.localhost", random_id()?);
    let cert = Process::new("pwsh")
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(repo.join("scripts/test-browser.ps1"))
        .arg(&hostname)
        .current_dir(tmp.path())
        .stderr(Stdio::inherit())
        .output()?;
    ensure!(cert.status.success(), "test certificate creation failed");
    let root = tmp.path().join("fixture");
    let tls = transport::tls(&root)?;
    let listener = transport::bind(0)?;
    let host = format!("{hostname}:{}", listener.local_addr()?.port());
    let (commands, guard) = mpsc::sync_channel(24);
    let data = root.join("data");
    fs::create_dir(&data)?;
    let mut core = Core::new(&data, &root, commands)?;
    core.nemotron = true;
    core.event(session(false))?;
    let sources = vec![Source::microphone()];
    core.event(Event::Sources(serde_json::to_vec(&sources)?))?;
    core.configure(Settings {
        sources,
        audio_days: 7,
        ..Settings::default()
    })?;
    core.event(Event::OpenDashboard)?;
    let code = guard
        .try_iter()
        .find_map(|cmd| match cmd {
            Command::Pair(code) => Some(code),
            _ => None,
        })
        .expect("pairing code");

    let (jobs, calls) = mpsc::sync_channel(24);
    let app = web::router(host.clone(), jobs, core.discovered.subscribe());
    let runtime = tokio::runtime::Runtime::new()?;
    let _guard = runtime.enter();
    let server = runtime.spawn(transport::serve(listener, tls, hostname, app));
    let mut browser = Process::new("node")
        .arg(repo.join("dashboard/tests/integration.cjs"))
        .arg(format!("https://{host}"))
        .arg(std::str::from_utf8(&cert.stdout)?.trim())
        .current_dir(&root)
        .stdin(Stdio::piped())
        .spawn()?;
    browser.stdin.take().unwrap().write_all(code.as_bytes())?;

    let key = TurnKey {
        slot: 0,
        generation: 1,
        utterance: 1,
    };
    let frame = |seq, report, pcm: &[i16]| Envelope { seq, report }.encode(pcm);
    let mut generation = 0;
    let mut end_ms = 0;
    while browser.try_wait()?.is_none() {
        ensure!(!server.is_finished(), "HTTPS listener stopped");
        if let Ok(call) = calls.recv_timeout(Duration::from_millis(10)) {
            call.serve(&mut core, || Some(1));
        }
        for cmd in guard.try_iter() {
            match cmd {
                Command::Start { generation: id, .. } => {
                    generation = id;
                    core.event(Event::EngineReady(id))?;
                    end_ms = now_ms();
                    let ready = Report::Ready {
                        backend: Backend::Cuda,
                        adapter: "Test adapter".into(),
                    };
                    let stream = Report::Stream {
                        slot: 0,
                        generation: 1,
                        available: true,
                    };
                    let preview = Report::Preview {
                        key,
                        start_ms: end_ms - 3000,
                        end_ms,
                        text: "A entrega...".into(),
                        revision: 1,
                    };
                    for (seq, report) in [(1, ready), (2, stream), (3, preview)] {
                        core.report(id, &frame(seq, report, &[])?)?;
                    }
                }
                Command::Pause => core.event(Event::EngineStopped(generation))?,
                _ => {}
            }
        }
        // Only the local test driver can advance synthetic speech and session events.
        if root.join("final").exists() {
            fs::remove_file(root.join("final"))?;
            let start_ms = end_ms - 3000;
            let clip = Report::Clip {
                key,
                start_ms,
                end_ms,
            };
            let turn = Report::Final {
                key,
                start_ms,
                end_ms,
                text: "A entrega ficou para sexta.".into(),
                revision: 2,
                first_text_ms: Some(430),
                first_final_ms: Some(550),
                words: vec![murmurio_protocol::Word {
                    text: "A entrega ficou para sexta.".into(),
                    start_ms: 0,
                    end_ms: 3000,
                    probability: 0.85,
                }],
                tab: Default::default(),
            };
            core.report(generation, &frame(4, clip, &vec![0; 3 * RATE])?)?;
            core.report(generation, &frame(5, turn, &[])?)?;
        }
        if root.join("lock").exists() {
            fs::remove_file(root.join("lock"))?;
            core.event(session(true))?;
        }
    }
    ensure!(browser.wait()?.success(), "browser checks failed");
    assert!(!core.access.unlocked && core.paused());
    assert_eq!(core.store.state()?.cursor, 1);
    assert!(core.store.recent(1)?.is_empty());
    Ok(())
}
