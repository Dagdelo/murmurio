//! MurmurIO Windows service entry point.
mod access;
#[cfg(test)]
mod browser_test;
mod clipboard;
mod core;
#[cfg(all(windows, feature = "local"))]
mod local;
mod policy;
mod resources;
#[cfg(test)]
mod tests;
mod transport;
mod web;

use crate::core::Core;
use anyhow::{Result, ensure};
use murmurio_supervisor::{Event, Service};
use std::{
    path::Path,
    sync::mpsc,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn random_id() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("OS randomness unavailable"))?;
    Ok(murmurio_protocol::hex(&bytes))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn local_mode() -> bool {
    cfg!(all(windows, feature = "local"))
        && match std::env::args_os().nth(1) {
            Some(arg) => arg == "--local",
            None => std::env::current_exe().is_ok_and(|path| path.ends_with("MurmurIO Test.exe")),
        }
}

fn main() -> std::io::Result<()> {
    #[cfg(all(windows, feature = "local"))]
    {
        if std::env::args_os()
            .nth(1)
            .is_some_and(|arg| arg == "--observe-chrome")
        {
            return murmurio_engine::attribution::observe_once().map_err(std::io::Error::other);
        }
        if local_mode() {
            return local::run().map_err(std::io::Error::other);
        }
    }
    murmurio_supervisor::dispatch(|service| {
        run(service).map_err(|_| std::io::Error::other("service startup or storage failure"))
    })
}

fn run(service: Service) -> Result<()> {
    let control = Path::new(r"C:\ProgramData\MurmurIO");
    let (hostname, data) = transport::installation()?;
    let mut core = Core::new(data, control, service.commands.clone())?;
    let (send, calls) = mpsc::sync_channel(24);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    // Constructing the dashboard's SSE keepalive also needs a Tokio timer on the writer thread.
    let _entered = runtime.enter();
    let tls = transport::tls(control)?;
    let listener = transport::bind(47321)?;
    let app = web::router(
        format!("{hostname}:47321"),
        send,
        core.discovered.subscribe(),
    );
    let server = runtime.spawn(transport::serve(listener, tls, hostname, app));
    service.ready()?;
    let (metrics, samples) = mpsc::sync_channel(1);
    let prefix = random_id()?;
    thread::spawn(move || {
        while metrics.send(resources::sample(now_ms(), &prefix)).is_ok() {
            thread::sleep(Duration::from_secs(5));
        }
    });
    let mut last_tick = std::time::Instant::now();
    loop {
        if core.can_renew() {
            service.pulse();
        }
        ensure!(!server.is_finished(), "HTTPS listener unavailable");
        for _ in 0..64 {
            match service.events.try_recv() {
                Ok(Event::Shutdown) => return Ok(()),
                Ok(event) => core.event(event)?,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(anyhow::anyhow!("supervisor closed"));
                }
            }
        }
        core.check_access(service.access_epoch());
        if let Ok((generation, data)) = service.data.try_recv()
            && service.admits(generation)
            && core.report(generation, &data).is_err()
        {
            core.interrupt()?;
        }
        if let Ok(batch) = samples.try_recv() {
            for sample in batch {
                let _ = core.store.record(&sample);
            }
        }
        if last_tick.elapsed() >= Duration::from_millis(250) {
            core.tick()?;
            last_tick = std::time::Instant::now();
        }
        if let Ok(call) = calls.recv_timeout(Duration::from_millis(5)) {
            call.serve(&mut core, || service.access_epoch());
        }
    }
}
