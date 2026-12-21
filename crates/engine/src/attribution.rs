//! Chrome shares an audio process. A title is a private hint, never an authorization decision.
use crate::{
    sources::Endpoint,
    tabs::{self, Observation},
};
use anyhow::{Result, ensure};
use murmurio_protocol::{Source, SourceKind, Tab};
use murmurio_supervisor::{Permission, spawn_worker, unlocked_console};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, IsTerminal, Read, Write},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub fn observe_once() -> Result<()> {
    ensure!(
        !std::io::stdin().is_terminal() && !std::io::stdout().is_terminal() && unlocked_console(),
        "no active owner"
    );
    let mut line = Vec::new();
    BufReader::new(std::io::stdin().take(2048)).read_until(b'\n', &mut line)?;
    let (source, pid, created): (Source, u32, u64) = serde_json::from_slice(&line)?;
    source.validate()?;
    ensure!(
        source.kind == SourceKind::App && source.name.eq_ignore_ascii_case("chrome.exe"),
        "wrong application"
    );
    let observation = tabs::observe(&source, pid, created);
    ensure!(unlocked_console(), "owner session changed");
    serde_json::to_writer(std::io::stdout(), &observation)?;
    Ok(())
}

fn probe(source: Source, pid: u32, created: u64, permission: Permission) -> Result<Observation> {
    ensure!(permission.can_attribute(), "title collection unavailable");
    let mut child = spawn_worker(&std::env::current_exe()?, &["--observe-chrome".to_owned()])?;
    let deadline = Instant::now() + Duration::from_millis(400);
    let mut request = serde_json::to_vec(&(source, pid, created))?;
    request.push(b'\n');
    child.stdin.write_all(&request)?;
    while !child.try_wait()? {
        if !permission.can_attribute() || Instant::now() >= deadline {
            child.kill()?;
            return Ok(Observation::Unknown);
        }
        thread::sleep(Duration::from_millis(10));
    }
    ensure!(permission.can_attribute(), "title collection interrupted");
    Ok(serde_json::from_reader(child.stdout.take(4096))?)
}

#[derive(Default)]
pub struct Attribution {
    observations: VecDeque<(i64, Observation)>,
    pending: Option<Receiver<Observation>>,
    last_poll: Option<Instant>,
}

impl Attribution {
    pub fn update(
        &mut self,
        src: &Source,
        endpoint: &Endpoint,
        audible: bool,
        permission: &Permission,
    ) {
        let Endpoint::Process { pid, created } = *endpoint else {
            return;
        };
        if !permission.can_attribute() {
            self.clear();
            return;
        }
        if let Some(pending) = &self.pending {
            let result = match pending.try_recv() {
                Ok(observation) => observation,
                Err(mpsc::TryRecvError::Disconnected) => Observation::Unknown,
                Err(mpsc::TryRecvError::Empty) => return,
            };
            let at = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            self.observations.push_back((at, result));
            while self.observations.len() > 64
                || self
                    .observations
                    .front()
                    .is_some_and(|(t, _)| *t < at - 30_000)
            {
                self.observations.pop_front();
            }
            self.pending = None;
        }
        if !audible
            || self
                .last_poll
                .is_some_and(|t| t.elapsed() < Duration::from_millis(500))
        {
            return;
        }
        let (send, receive) = mpsc::sync_channel(1);
        self.pending = Some(receive);
        self.last_poll = Some(Instant::now());
        let source = src.clone();
        let permission = permission.clone();
        thread::spawn(move || {
            let observation =
                probe(source, pid, created, permission).unwrap_or(Observation::Unknown);
            let _ = send.send(observation);
        });
    }

    pub fn clear(&mut self) {
        self.observations.clear();
        self.pending = None;
    }

    pub fn label(&self, start: i64, end: i64) -> Tab {
        let mut previous = start;
        let mut first = None;
        let mut count = 0;
        for (at, observation) in self
            .observations
            .iter()
            .filter(|(at, _)| *at >= start && *at <= end)
        {
            if *at < previous || *at - previous > 750 {
                return Tab::Unknown;
            }
            previous = *at;
            match observation {
                Observation::Unknown => return Tab::Unknown,
                Observation::Mixed => return Tab::Mixed,
                Observation::Single { identity, title } => {
                    if title.trim().is_empty()
                        || title.contains(char::is_control)
                        || title.encode_utf16().count() > 512
                        || identity.is_empty()
                    {
                        return Tab::Unknown;
                    }
                    let candidate = (identity, title);
                    if first.is_some_and(|s| s != candidate) {
                        return Tab::Mixed;
                    }
                    first = Some(candidate);
                    count += 1;
                }
            }
        }
        match first {
            Some((_, title)) if count >= 2 && end - previous <= 750 => Tab::Title {
                title: title.clone(),
            },
            _ => Tab::Unknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_matching_observations_need_full_coverage_and_stable_identity() {
        let mut t = Attribution::default();
        let single = |id: &str| Observation::Single {
            identity: id.into(),
            title: "Example".into(),
        };
        t.observations.push_back((100, single("a")));
        assert_eq!(t.label(0, 500), Tab::Unknown);
        t.observations.push_back((600, single("a")));
        assert_eq!(
            t.label(0, 900),
            Tab::Title {
                title: "Example".into()
            }
        );
        assert_eq!(t.label(0, 1600), Tab::Unknown);
        t.observations.push_back((1100, single("b")));
        assert_eq!(t.label(0, 1200), Tab::Mixed);
        t.clear();
        assert_eq!(t.label(0, 900), Tab::Unknown);
    }
}
