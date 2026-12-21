//! Interactive owner-only test. No SCM registration or machine certificate changes.
use super::*;
use anyhow::Context;
use murmurio_engine::listener;
use murmurio_supervisor::{Command, local::Session, unlocked_console};
use std::{
    io::{BufRead, Write},
    os::windows::process::CommandExt,
    process::{Child, Command as Process},
    time::Instant,
};

struct Dashboard(Child);

impl Drop for Dashboard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

struct Running {
    id: u64,
    session: Session,
    task: thread::JoinHandle<Result<()>>,
    stopping: Option<Instant>,
}

impl Running {
    fn stop(&mut self) {
        self.session.stop();
        self.stopping.get_or_insert_with(Instant::now);
    }
}

fn start_paused(core: &mut Core) -> Result<()> {
    core.policy.settings.lock_capture = false;
    core.event(Event::Session {
        session: 1,
        locked: false,
        rearm: true,
        access_epoch: 1,
    })?;
    ensure!(core.paused(), "Unable to confirm initial pause");
    Ok(())
}

pub fn run() -> Result<()> {
    ensure!(
        unlocked_console(),
        "Unlock the Windows console before starting MurmurIO."
    );
    let root = std::env::current_exe()?
        .parent()
        .context("Missing test directory")?
        .to_owned();
    let history = root.join("history");
    std::fs::create_dir_all(&history)?;
    let (tx, rx) = mpsc::sync_channel(64);
    let mut core = Core::new(&history, &history, tx)
        .context("Cannot open test history. Is another test already running?")?;
    start_paused(&mut core)?;
    if root.join("nemotron").exists() {
        println!("Checking optional Nemotron files…");
        core.nemotron = murmurio_engine::native::verify_nemotron(&root).is_ok();
        if !core.nemotron {
            eprintln!("Nemotron files failed verification. Choose Whisper in Settings.");
        }
    }
    let hostname = format!("murmurio-{}.localhost", random_id()?);
    let temp = tempfile::Builder::new()
        .prefix("session-")
        .tempdir_in(&root)?;
    let cert = Process::new(r"C:\Program Files\PowerShell\7\pwsh.exe")
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(root.join("scripts/test-browser.ps1"))
        .arg(&hostname)
        .current_dir(temp.path())
        .creation_flags(0x08000000)
        .output()?;
    ensure!(
        cert.status.success(),
        "Could not create the temporary dashboard certificate"
    );
    let pin = std::str::from_utf8(&cert.stdout)?.trim();
    ensure!(
        pin.len() == 44
            && pin
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || b"+/=".contains(&v)),
        "Invalid test certificate"
    );
    let fixture = temp.path().join("fixture");
    let tls = transport::tls(&fixture)?;
    std::fs::remove_file(fixture.join("tls-key.der"))?;
    let listener = transport::bind(0)?;
    let host = format!("{hostname}:{}", listener.local_addr()?.port());
    let (jobs, calls) = mpsc::sync_channel(24);
    let app = web::router(host.clone(), jobs, core.discovered.subscribe());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let _entered = runtime.enter();
    let server = runtime.spawn(transport::serve(listener, tls, hostname, app));
    core.event(Event::OpenDashboard)?;
    let mut browser = Dashboard(
        Process::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe")
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-mode",
                "--disable-sync",
                "--disable-extensions",
                "--disable-background-networking",
            ])
            .arg(format!("--ignore-certificate-errors-spki-list={pin}"))
            .arg(format!(
                "--user-data-dir={}",
                temp.path().join("profile").display()
            ))
            .arg(format!("--app=https://{host}/"))
            .spawn()?,
    );
    println!("MurmurIO local test  |  Starts paused  |  History stays on this PC");
    println!("Pair in Chrome, select sources in Settings and confirm Start capture.");
    println!("Enter = new code     P + Enter = pause     Q + Enter = stop and exit");
    println!("Locking Windows or closing the dashboard ends the test. Use Q to exit cleanly.");
    let (keys, actions) = mpsc::sync_channel(4);
    thread::spawn(move || {
        for line in std::io::stdin()
            .lock()
            .lines()
            .map_while(std::result::Result::ok)
        {
            if keys.send(line.trim().to_ascii_lowercase()).is_err() {
                break;
            }
        }
    });
    let mut running: Option<Running> = None;
    let mut next = Instant::now();
    let mut sample = Instant::now();
    let mut discovery = None;
    let prefix = random_id()?;
    loop {
        if Instant::now() >= next {
            if browser.0.try_wait()?.is_some() || !unlocked_console() || server.is_finished() {
                break;
            }
            if let Some(run) = &mut running
                && run.stopping.is_none()
                && (!core.can_renew() || !run.session.renew())
            {
                run.stop();
                core.pause()?;
            }
            core.tick()?;
            next = Instant::now() + Duration::from_millis(150);
        }
        if sample.elapsed() >= Duration::from_secs(5) {
            for s in resources::sample(now_ms(), &prefix) {
                let _ = core.store.record(&s);
            }
            sample = Instant::now();
        }
        if let Ok(key) = actions.try_recv() {
            match key.as_str() {
                "q" => break,
                "p" => core.pause()?,
                "" => core.event(Event::OpenDashboard)?,
                _ => println!("Use Enter, P or Q."),
            }
        }
        for command in rx.try_iter().take(32) {
            match command {
                Command::Discover if discovery.is_none() => {
                    discovery = Some(thread::spawn(listener::discover));
                }
                Command::Pair(code) => {
                    println!("\n  Pairing code    {code}    (60 seconds)\n");
                    std::io::stdout().flush()?;
                }
                Command::Start {
                    generation,
                    explicit: true,
                    ..
                } if running.is_none() && core.admits(generation) => {
                    let (session, engine) = Session::open(generation)?;
                    let task = thread::spawn(move || listener::run_session(engine));
                    running = Some(Running {
                        id: generation,
                        session,
                        task,
                        stopping: None,
                    });
                    core.event(Event::EngineReady(generation))?;
                    println!("Capture requested. Press P and Enter to pause.");
                }
                Command::Start { generation, .. } => {
                    core.pause()?;
                    core.event(Event::EngineStopped(generation))?;
                }
                Command::Stop | Command::Pause => {
                    if let Some(run) = &mut running {
                        run.stop();
                    }
                }
                Command::Control(id, bytes) => {
                    if let Some(run) = &mut running
                        && run.id == id
                        && run.stopping.is_none()
                        && run.session.control.try_send(bytes).is_err()
                    {
                        run.stop();
                    }
                }
                _ => {}
            }
        }
        if discovery.as_ref().is_some_and(|d| d.is_finished()) {
            let list = discovery
                .take()
                .unwrap()
                .join()
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            core.event(Event::Sources(serde_json::to_vec(&list)?))?;
        }
        if let Some(run) = &mut running {
            if run.stopping.is_none() {
                if let Ok(bytes) = run.session.faults.try_recv() {
                    core.event(Event::Control(run.id, bytes))?;
                    run.stop();
                }
                for frame in run.session.reports.try_iter().take(8) {
                    if run.stopping.is_none() && core.report(run.id, &frame).is_err() {
                        core.interrupt()?;
                        break;
                    }
                }
            }
            if run.task.is_finished() {
                let run = running.take().unwrap();
                match run.task.join() {
                    Ok(Err(error)) => eprintln!("Capture failed: {error}"),
                    Err(_) => eprintln!("Capture thread failed."),
                    Ok(Ok(())) => {}
                }
                core.event(Event::EngineStopped(run.id))?;
                if !core.paused() {
                    core.pause()?;
                }
                println!("Capture paused.");
            } else if run
                .stopping
                .is_some_and(|at| at.elapsed() > Duration::from_secs(2))
            {
                break;
            }
        }
        if let Ok(call) = calls.recv_timeout(Duration::from_millis(5)) {
            call.serve(&mut core, || unlocked_console().then_some(1));
        }
    }
    if let Some(run) = &mut running {
        run.stop();
    }
    core.pause()?;
    core.event(Event::Shutdown)?;
    Ok(())
}

#[test]
fn test_launcher_never_resumes_a_previous_recording() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (tx, rx) = mpsc::sync_channel(16);
    {
        let mut previous = Core::new(tmp.path(), tmp.path(), tx.clone())?;
        previous
            .policy
            .settings
            .sources
            .push(murmurio_protocol::Source::microphone());
        previous.policy.settings.lock_capture = true;
        previous.policy.listening = true;
        previous.policy.save(tmp.path())?;
    }
    let mut core = Core::new(tmp.path(), tmp.path(), tx)?;
    start_paused(&mut core)?;
    assert!(core.paused());
    assert!(!core.policy.settings.lock_capture);
    assert!(
        !rx.try_iter()
            .any(|cmd| matches!(cmd, Command::Start { .. }))
    );
    core.resume()?;
    assert!(rx.try_iter().any(|cmd| matches!(
        cmd,
        Command::Start {
            explicit: true,
            lock_capture: false,
            ..
        }
    )));
    Ok(())
}
