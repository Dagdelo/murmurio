use crate::{
    access::Access,
    clipboard::{Copies, CopyFormat},
    now_ms,
    policy::Policy,
    random_id,
};
use anyhow::{Context, Result, anyhow, ensure};
use murmurio_protocol::{
    Backend, Envelope, Fault, Glossary, Instruction, Language, MAX_STREAMS, Model, Report,
    Settings, Source, SourceKind,
};
use murmurio_store::{Metric, Profile, Sample, Selection, SourceClass, Store, Turn, TurnInput};
use murmurio_supervisor::{Command, Event};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::mpsc::SyncSender,
    time::{Duration, Instant},
};
use tokio::sync::watch;

pub struct Playback {
    pub login: String,
    pub id: String,
    pub selection: Selection,
    pub privacy: i64,
    pub until: Instant,
}

pub struct Deletion {
    pub id: String,
    pub selected: Vec<Selection>,
    pub versions: (String, i64, i64),
    pub until: Instant,
}

#[derive(Debug, Copy, Clone)]
pub struct Notice {
    pub privacy: i64,
    pub purge: bool,
}

struct Lease {
    generation: u64,
    run: String,
    received: u64,
    slots: [Option<u64>; MAX_STREAMS],
    backend: Option<Backend>,
    adapter: Option<String>,
    stopping: bool,
    created: Instant,
}

#[derive(Clone, Copy, PartialEq)]
enum Pause {
    Send,
    Save,
    Reconcile,
}

pub struct Core {
    commands: SyncSender<Command>,
    control: PathBuf,
    epoch: String,
    session: Option<u32>,
    access_epoch: u64,
    pause_pending: Option<Pause>,
    lease: Option<Lease>,
    generation: u64,
    reason: Option<&'static str>,
    retry: Option<Instant>,
    failures: usize,
    partial: BTreeMap<u8, (u64, Turn)>,
    last_maintenance: Instant,
    pub notices: watch::Sender<Notice>,
    pub discovered: watch::Sender<()>,
    pub store: Store,
    pub policy: Policy,
    pub available: Vec<Source>,
    pub nemotron: bool,
    pub access: Access,
    pub copies: Copies,
    pub playback: Option<Playback>,
    pub playback_unconfirmed: bool,
    pub deletions: HashMap<String, Deletion>,
}

impl Core {
    pub fn new(data: &Path, control: &Path, commands: SyncSender<Command>) -> Result<Self> {
        let mut store = Store::open(data, control)?;
        let policy = Policy::open(control, store.versions()?.0)?;
        let state = store.maintain(
            now_ms(),
            policy.settings.text_days,
            policy.retained_audio_days,
        )?;
        let (notices, _) = watch::channel(Notice {
            privacy: state.privacy,
            purge: false,
        });
        Ok(Self {
            commands,
            control: control.to_owned(),
            epoch: random_id()?,
            session: None,
            access_epoch: 0,
            pause_pending: None,
            lease: None,
            generation: 0,
            reason: None,
            retry: None,
            failures: 0,
            partial: BTreeMap::new(),
            last_maintenance: Instant::now(),
            notices,
            discovered: watch::channel(()).0,
            store,
            policy,
            available: Vec::new(),
            nemotron: false,
            access: Access::default(),
            copies: Copies::default(),
            playback: None,
            playback_unconfirmed: false,
            deletions: HashMap::new(),
        })
    }

    fn command(&self, command: Command) -> Result<()> {
        self.commands
            .try_send(command)
            .map_err(|_| anyhow!("supervisor unavailable"))
    }

    pub fn notify(&self) {
        let privacy = self.notices.borrow().privacy;
        self.notices.send_replace(Notice {
            privacy,
            purge: false,
        });
    }

    pub fn invalidate(&mut self, privacy: i64) {
        self.copies.clear();
        self.deletions.clear();
        self.partial.clear();
        self.playback_unconfirmed |= self.playback.take().is_some();
        self.notices.send_replace(Notice {
            privacy,
            purge: true,
        });
    }

    fn locked(&mut self) {
        self.access_epoch = 0;
        self.access.revoke();
        self.available.clear();
        self.invalidate(self.store.versions().map_or(i64::MAX, |v| v.1));
    }

    // The supervisor can receive lock/offline while a database operation is in progress.
    pub fn check_access(&mut self, epoch: Option<u64>) -> bool {
        if self.access.unlocked && (self.access_epoch == 0 || Some(self.access_epoch) != epoch) {
            self.locked();
        }
        self.access.unlocked
    }

    pub fn can_renew(&self) -> bool {
        self.pause_pending != Some(Pause::Send)
    }

    pub fn logout(&mut self, login: &str) {
        self.access.logout(login);
        self.copies.forget(login);
        self.deletions.remove(login);
        if self.playback.as_ref().is_some_and(|p| p.login == login) {
            self.playback = None;
            self.playback_unconfirmed = true;
        }
    }

    pub fn discover(&self) -> Result<()> {
        if self.access.unlocked {
            self.command(Command::Discover)?;
        }
        Ok(())
    }

    pub fn paused(&self) -> bool {
        !self.policy.listening && self.lease.is_none() && self.pause_pending.is_none()
    }

    pub fn state(&self) -> Result<Value> {
        let lease = self.lease.as_ref();
        let status = if self.pause_pending.is_some() {
            "fault"
        } else if lease.is_some_and(|l| l.stopping) {
            "stopping"
        } else if self.reason.is_some() {
            "fault"
        } else if self.paused() {
            "paused"
        } else if let Some(active) = lease {
            if active.backend.is_none() {
                "starting"
            } else if active.slots.iter().all(Option::is_none) {
                "waiting"
            } else {
                "listening"
            }
        } else {
            "waiting"
        };
        let previews = self.partial.values().map(|(_, t)| t).collect::<Vec<_>>();
        let rows = self.store.recent(500)?;
        let active: Vec<_> = self
            .policy
            .settings
            .sources
            .iter()
            .enumerate()
            .filter(|(index, _)| lease.is_some_and(|l| l.slots[*index].is_some()))
            .map(|(_, s)| &s.id)
            .collect();
        let glossary = &self.policy.glossary;
        Ok(json!({
            "epoch":self.epoch,"version":self.policy.version,"status":status,"reason":self.reason,
            "settings":self.policy.settings,"available":self.available,"active":active,
            "nemotron":self.nemotron,
            "glossary": {
                "enabled":glossary.enabled,"en":glossary.en.len(),"pt":glossary.pt.len(),
                "whisper_en":glossary.whisper_terms(Language::En).len(),
                "whisper_pt":glossary.whisper_terms(Language::Pt).len()
            },
            "retained_audio_days":self.policy.retained_audio_days,
            "store":self.store.state()?,"rows":rows,"previews":previews,
            "backend":lease.and_then(|l|l.backend),"adapter":lease.and_then(|l|l.adapter.as_ref())
        }))
    }

    fn restrict(&mut self) -> Result<()> {
        self.partial.clear();
        if let Some(lease) = &mut self.lease
            && !lease.stopping
        {
            lease.stopping = true;
            self.command(Command::Stop)?;
        }
        Ok(())
    }

    pub fn interrupt(&mut self) -> Result<()> {
        self.reason = Some("An engine report could not be saved. Capture will retry.");
        self.failures = self.failures.saturating_add(1);
        self.restrict()?;
        self.notify();
        Ok(())
    }

    pub fn pause(&mut self) -> Result<()> {
        self.policy.listening = false;
        self.policy.version += 1;
        self.partial.clear();
        self.retry = None;
        if let Some(active) = self.lease.as_mut() {
            active.stopping = true;
        }
        self.pause_pending = Some(Pause::Send);
        self.try_pause();
        self.notify();
        Ok(())
    }

    fn try_pause(&mut self) {
        if self.pause_pending == Some(Pause::Send) {
            if self.session.is_some() && self.command(Command::Pause).is_err() {
                self.reason = Some("Stop delivery pending. Use the tray to stop capture.");
                return;
            }
            self.pause_pending = Some(Pause::Save);
        }
        if self.pause_pending == Some(Pause::Save) {
            if self.policy.save(&self.control).is_err() {
                self.reason = Some("Pause has not been saved. Retrying. Check the control drive.");
                return;
            }
            self.pause_pending = Some(Pause::Reconcile);
        }
        if self.session.is_some()
            && self
                .command(Command::Reconciled(self.policy.version))
                .is_err()
        {
            self.reason = Some("Waiting for the guard to acknowledge the stop.");
            return;
        }
        self.pause_pending = None;
        self.reason = None;
    }

    fn start(&mut self, explicit: bool) -> Result<()> {
        ensure!(
            self.policy.settings.model != Model::Nemotron || self.nemotron,
            "Nemotron kit unavailable"
        );
        ensure!(
            self.policy.listening && !self.policy.settings.sources.is_empty(),
            "select at least one source"
        );
        ensure!(
            self.session.is_some() && self.lease.is_none(),
            "owner session unavailable"
        );
        ensure!(
            self.playback.is_none() && !self.playback_unconfirmed,
            "playback active"
        );
        let settings = &self.policy.settings;
        let names = settings
            .sources
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let days = if settings.audio_days == 0 {
            0
        } else {
            self.store.state()?.audio_days
        };
        let summary = format!(
            "{} days text · {days} days audio · {names}",
            settings.text_days
        );
        self.generation += 1;
        self.command(Command::Start {
            generation: self.generation,
            policy: self.policy.version,
            explicit,
            summary,
            lock_capture: settings.lock_capture,
        })?;
        self.lease = Some(Lease {
            generation: self.generation,
            run: format!("{}-{}", self.epoch, self.generation),
            received: 0,
            slots: [None; MAX_STREAMS],
            backend: None,
            adapter: None,
            stopping: false,
            created: Instant::now(),
        });
        self.reason = None;
        self.retry = None;
        self.notify();
        Ok(())
    }

    pub fn resume(&mut self) -> Result<()> {
        ensure!(
            self.policy.settings.model != Model::Nemotron || self.nemotron,
            "Nemotron kit unavailable"
        );
        ensure!(
            self.paused() && self.access.unlocked && !self.policy.settings.sources.is_empty(),
            "not ready"
        );
        let mut policy = self.policy.clone();
        policy.listening = true;
        policy.version += 1;
        policy.save(&self.control)?;
        self.policy = policy;
        self.failures = 0;
        if let Err(error) = self.start(true) {
            self.pause()?;
            return Err(error);
        }
        Ok(())
    }

    pub fn set_copy_format(&mut self, format: CopyFormat) -> Result<()> {
        let mut policy = self.policy.clone();
        policy.copy_format = format;
        policy.save(&self.control)?;
        self.policy = policy;
        Ok(())
    }

    pub fn set_glossary(&mut self, glossary: Glossary) -> Result<()> {
        ensure!(self.paused(), "pause before editing the glossary");
        let mut policy = self.policy.clone();
        policy.glossary = glossary;
        self.save_paused(policy)?;
        self.notify();
        Ok(())
    }

    fn save_paused(&mut self, mut policy: Policy) -> Result<()> {
        policy.version += 1;
        policy.save(&self.control)?;
        self.policy = policy;
        // A full command queue must not report a committed edit as failed or allow an early resume.
        self.pause_pending = Some(Pause::Reconcile);
        self.try_pause();
        Ok(())
    }

    pub fn configure(&mut self, settings: Settings) -> Result<()> {
        ensure!(self.paused(), "pause before changing sources");
        settings.validate()?;
        ensure!(
            settings.model != Model::Nemotron || self.nemotron,
            "Nemotron kit unavailable"
        );
        for s in &settings.sources {
            ensure!(
                self.available
                    .iter()
                    .chain(&self.policy.settings.sources)
                    .any(|v| v.id == s.id && v.name == s.name && v.kind == s.kind),
                "unknown source"
            );
        }
        let mut policy = self.policy.clone();
        if settings.audio_days > 0 {
            policy.retained_audio_days = settings.audio_days;
        }
        policy.settings = settings;
        self.save_paused(policy)?;
        self.maintain(true)?;
        self.notify();
        Ok(())
    }

    pub fn event(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Shutdown => {
                self.locked();
                self.restrict()?;
            }
            Event::Offline => {
                self.locked();
                self.session = None;
                self.partial.clear();
                // The supervisor closes admission before Offline. Count an unplanned loss
                // when its EngineStopped arrives, including across a guard reconnect.
            }
            Event::Session {
                session,
                locked,
                rearm,
                access_epoch,
            } => {
                if self.session != Some(session) || locked || self.access_epoch != access_epoch {
                    self.locked();
                }
                self.session = Some(session);
                self.access_epoch = access_epoch;
                self.access.unlocked = !locked && access_epoch != 0;
                if rearm || self.pause_pending.is_some() {
                    self.pause()?;
                } else if !self.policy.listening {
                    self.command(Command::Reconciled(self.policy.version))?;
                } else if locked && !self.policy.settings.lock_capture {
                    self.restrict()?;
                } else if !locked && self.lease.is_none() && self.retry.is_none() {
                    self.start(false)?;
                }
                if !locked {
                    self.discover()?;
                }
            }
            Event::OpenDashboard => {
                if let Ok(code) = self.access.issue() {
                    self.command(Command::Pair(code))?;
                }
            }
            Event::Stop => self.pause()?,
            Event::Sources(bytes) if self.access.unlocked => {
                let sources: Vec<Source> = serde_json::from_slice(&bytes).unwrap_or_default();
                ensure!(sources.len() <= 256, "oversized discovery");
                for source in &sources {
                    source.validate()?;
                }
                self.available = sources;
                self.discovered.send_replace(());
            }
            Event::EngineReady(id) if self.admits(id) => {
                let instruction = Instruction::Configure {
                    settings: self.policy.settings.clone(),
                    glossary: self
                        .policy
                        .glossary
                        .active(self.policy.settings.sources.iter().map(|s| s.language)),
                };
                self.command(Command::Control(id, serde_json::to_vec(&instruction)?))?;
            }
            Event::EngineStopped(id) if self.lease.as_ref().is_some_and(|l| l.generation == id) => {
                let prior = self.lease.take().unwrap();
                self.partial.clear();
                if self.policy.listening {
                    if !prior.stopping {
                        if prior.created.elapsed() > Duration::from_secs(180) {
                            self.failures = 0;
                        }
                        self.failures = self.failures.saturating_add(1);
                    }
                    let delay = match self.failures {
                        0 => 0,
                        1 => 1,
                        2 => 2,
                        _ => 300,
                    };
                    self.retry = Some(Instant::now() + Duration::from_secs(delay));
                    if self.failures > 0 {
                        self.reason
                            .get_or_insert("Engine interrupted. Waiting to retry.");
                    }
                }
            }
            Event::Control(id, bytes) if self.admits(id) => {
                let Report::Fault { reason } = serde_json::from_slice(&bytes)? else {
                    return Err(anyhow!("invalid engine control"));
                };
                // The local supervisor pauses after a fault. Keep the recovery action visible.
                if self.policy.settings.model == Model::Nemotron
                    && matches!(reason, Fault::ModelUnavailable | Fault::WorkerStalled)
                {
                    self.nemotron = false;
                }
                self.reason = Some(match reason {
                    Fault::ModelUnavailable => {
                        "Model or backend unavailable. Check the verified package and device."
                    }
                    Fault::OutputBlocked => "Transcription storage is unavailable.",
                    Fault::DeviceUnavailable => "Audio device unavailable.",
                    Fault::WorkerStalled => "Decoder recovery limit reached.",
                    Fault::CaptureLost => "Audio source interrupted.",
                });
                self.restrict()?;
                if matches!(
                    reason,
                    Fault::ModelUnavailable | Fault::OutputBlocked | Fault::WorkerStalled
                ) {
                    self.failures = 3;
                }
            }
            Event::StopUnconfirmed => {
                self.pause()?;
                self.reason = Some("Stop unconfirmed. Check the Windows tray.");
            }
            _ => {}
        }
        self.notify();
        Ok(())
    }

    pub fn admits(&self, id: u64) -> bool {
        self.policy.listening
            && self.session.is_some()
            && (self.access.unlocked || self.policy.settings.lock_capture)
            && self
                .lease
                .as_ref()
                .is_some_and(|l| l.generation == id && !l.stopping)
    }

    fn maintain(&mut self, immediate: bool) -> Result<()> {
        let days = self.policy.settings.text_days;
        let audio_days = self.policy.retained_audio_days;
        let state = if immediate {
            self.store.maintain(now_ms(), days, audio_days)?
        } else {
            self.store.periodic(now_ms(), days, audio_days)?
        };
        if state.privacy != self.notices.borrow().privacy {
            self.invalidate(state.privacy);
        }
        self.last_maintenance = Instant::now();
        Ok(())
    }

    pub fn tick(&mut self) -> Result<()> {
        if self.pause_pending.is_some() {
            self.try_pause();
            if self.pause_pending.is_none() {
                self.notify();
            }
        }
        if self.lease.as_ref().is_some_and(|l| {
            !l.stopping && l.backend.is_some() && l.created.elapsed() >= Duration::from_secs(180)
        }) {
            self.failures = 0;
        }
        for token in self.access.expired() {
            self.logout(&token);
        }
        self.copies.expire();
        self.deletions.retain(|_, d| d.until > Instant::now());
        if self
            .playback
            .as_ref()
            .is_some_and(|p| p.until <= Instant::now())
        {
            self.playback = None;
            self.playback_unconfirmed = true;
        }
        if self.last_maintenance.elapsed() >= Duration::from_secs(60) {
            self.maintain(false)?;
        }
        if self.policy.listening
            && self.access.unlocked
            && self.lease.is_none()
            && self.retry.is_some_and(|t| t <= Instant::now())
        {
            self.start(false)?;
        }
        Ok(())
    }

    pub fn report(&mut self, id: u64, data: &[u8]) -> Result<()> {
        if !self.admits(id) {
            return Ok(());
        }
        let (Envelope { seq, report }, pcm) = Envelope::decode(data)?;
        let lease = self.lease.as_mut().context("missing lease")?;
        ensure!(seq == lease.received + 1, "lost frame");
        let changed = !matches!(
            report,
            Report::Timing { .. } | Report::Gap { .. } | Report::Coverage { .. }
        );
        let config = &self.policy.settings;
        let source = |slot: u8| {
            config
                .sources
                .get(slot as usize)
                .context("unapproved source")
        };
        let profile = lease.backend.map(|b| profile(config.model, b));
        let at = now_ms();
        let run = lease.run.clone();
        let record = |store: &mut Store, metric: Metric, value: Option<f64>, class| {
            let sample = Sample {
                id: format!("{run}-{seq}-{metric:?}"),
                at_ms: at,
                metric,
                value,
                class,
                profile,
            };
            // A dropped resource sample cannot invalidate a committed transcript.
            let _ = store.record(&sample);
        };
        match report {
            Report::Ready { backend, adapter } => {
                ensure!(
                    config.model != Model::Nemotron || backend == Backend::Cuda,
                    "unexpected Nemotron backend"
                );
                ensure!(
                    adapter.len() <= 255 && !adapter.contains(char::is_control),
                    "invalid device name"
                );
                lease.backend = Some(backend);
                lease.adapter = Some(adapter);
                self.reason = None;
            }
            Report::Stream {
                slot,
                generation,
                available,
            } => {
                source(slot)?;
                ensure!(
                    generation > 0 && generation <= i64::MAX as u64,
                    "invalid stream"
                );
                let active = &mut lease.slots[slot as usize];
                ensure!(
                    if available {
                        active.is_none()
                    } else {
                        *active == Some(generation)
                    },
                    "wrong stream"
                );
                *active = available.then_some(generation);
                self.partial.remove(&slot);
            }
            Report::Timing {
                slot,
                queue_ms,
                decode_ms,
                samples,
                depth,
            } => {
                let class = class_of(source(slot)?);
                ensure!(
                    (samples > 0 || config.model == Model::Nemotron)
                        && samples <= murmurio_protocol::MAX_TURN
                        && depth <= 64,
                    "invalid timing"
                );
                record(&mut self.store, Metric::Queue, Some(queue_ms as f64), class);
                record(
                    &mut self.store,
                    Metric::Decode,
                    Some(decode_ms as f64),
                    class,
                );
                record(
                    &mut self.store,
                    Metric::Rtf,
                    (samples > 0).then(|| decode_ms as f64 * 16.0 / samples as f64),
                    class,
                );
                record(
                    &mut self.store,
                    Metric::QueueDepth,
                    Some(depth as f64),
                    class,
                );
            }
            Report::Gap { slot, duration_ms } => {
                let class = class_of(source(slot)?);
                record(
                    &mut self.store,
                    Metric::Gap,
                    duration_ms.map(|v| v as f64),
                    class,
                );
            }
            Report::Coverage {
                slot,
                received,
                elapsed_ms,
            } => {
                let class = class_of(source(slot)?);
                ensure!(
                    elapsed_ms > 0 && received <= murmurio_protocol::RATE as u64 * 60,
                    "invalid coverage"
                );
                let percent = 100. * received as f64 / (16. * elapsed_ms as f64);
                record(&mut self.store, Metric::Coverage, Some(percent), class);
            }
            Report::Restart => record(
                &mut self.store,
                Metric::Restarts,
                Some(1.0),
                SourceClass::System,
            ),
            Report::Fault { .. } => return Err(anyhow!("unexpected fault channel")),
            Report::Discard { key } => {
                source(key.slot)?;
                if self
                    .partial
                    .get(&key.slot)
                    .is_some_and(|(u, _)| *u == key.utterance)
                {
                    self.partial.remove(&key.slot);
                }
            }
            Report::Clip {
                key,
                start_ms,
                end_ms,
            }
            | Report::Preview {
                key,
                start_ms,
                end_ms,
                ..
            }
            | Report::Final {
                key,
                start_ms,
                end_ms,
                ..
            } => {
                let src = source(key.slot)?;
                ensure!(
                    lease.slots[key.slot as usize] == Some(key.generation)
                        && key.utterance > 0
                        && key.utterance <= i64::MAX as u64
                        && start_ms >= 0
                        && end_ms > start_ms
                        && end_ms - start_ms <= 16_000
                        && end_ms <= 253_402_300_799_999,
                    "invalid turn"
                );
                let mut entry = TurnInput {
                    run: run.clone(),
                    stream: key.slot.to_string(),
                    capture_generation: key.generation as i64,
                    utterance: key.utterance as i64,
                    source: src.name.clone(),
                    source_id: src.id.clone(),
                    class: class_of(src),
                    profile,
                    language: src.language.code().into(),
                    start_ms,
                    end_ms,
                    revision: 0,
                    text: None,
                    pcm: None,
                    first_text_ms: None,
                    first_final_ms: None,
                    words: vec![],
                    tab: Default::default(),
                };
                let row_id = self.store.turn_id(
                    &entry.run,
                    &entry.stream,
                    entry.capture_generation,
                    entry.utterance,
                )?;
                let invalid_text = match &report {
                    Report::Preview { text, revision, .. }
                    | Report::Final { text, revision, .. } => !valid_text(text, *revision),
                    _ => false,
                };
                if invalid_text {
                    self.partial.remove(&key.slot);
                    record(&mut self.store, Metric::Failure, Some(1.0), class_of(src));
                } else if !self.store.fenced(&row_id, end_ms)? {
                    match report {
                        Report::Clip { .. } => {
                            ensure!(
                                config.audio_days > 0
                                    && (pcm.len() as i64 - 16 * (end_ms - start_ms)).abs() <= 16,
                                "invalid clip"
                            );
                            entry.pcm = Some(pcm);
                            self.store.commit_clip(&entry)?;
                        }
                        Report::Final {
                            text,
                            revision,
                            first_text_ms,
                            first_final_ms,
                            words,
                            tab,
                            ..
                        } => {
                            ensure!(
                                [first_text_ms, first_final_ms]
                                    .into_iter()
                                    .flatten()
                                    .all(|v| (0..=120_000).contains(&v)),
                                "invalid latency"
                            );
                            entry.text = Some(text);
                            entry.revision = revision;
                            entry.first_text_ms = first_text_ms;
                            entry.first_final_ms = first_final_ms;
                            entry.words = words;
                            if config.chrome_titles
                                && self.access.unlocked
                                && src.kind == SourceKind::App
                                && src.name.eq_ignore_ascii_case("chrome.exe")
                            {
                                entry.tab = tab;
                            }
                            self.store.commit(&entry)?;
                            if self
                                .partial
                                .get(&key.slot)
                                .is_some_and(|(u, _)| *u == key.utterance)
                            {
                                self.partial.remove(&key.slot);
                            }
                        }
                        Report::Preview { text, revision, .. } => {
                            let row = Turn {
                                id: row_id,
                                source: entry.source,
                                source_id: entry.source_id,
                                language: entry.language,
                                start_ms,
                                end_ms,
                                text: Some(text),
                                revision,
                                final_seq: None,
                                words: vec![],
                                tab: Default::default(),
                                audio: "none".into(),
                            };
                            self.partial.insert(key.slot, (key.utterance, row));
                        }
                        _ => unreachable!(),
                    }
                }
            }
        }
        lease.received = seq;
        let ack = serde_json::to_vec(&Instruction::Receipt { seq })?;
        self.command(Command::Control(id, ack))?;
        if changed {
            self.notify();
        }
        Ok(())
    }
}

fn class_of(src: &Source) -> SourceClass {
    if src.kind == SourceKind::Mic {
        SourceClass::Mic
    } else {
        SourceClass::App
    }
}

fn valid_text(text: &str, revision: i64) -> bool {
    revision > 0
        && !text.trim().is_empty()
        && !text.contains(char::is_control)
        && text.encode_utf16().count() <= murmurio_protocol::MAX_TEXT
}

fn profile(model: Model, backend: Backend) -> Profile {
    match (model, backend) {
        (Model::Turbo, Backend::Cuda) => Profile::TurboCuda,
        (Model::Turbo, Backend::Vulkan) => Profile::TurboVulkan,
        (Model::Turbo, Backend::Cpu) => Profile::TurboCpu,
        (Model::Small, Backend::Cuda) => Profile::SmallCuda,
        (Model::Small, Backend::Vulkan) => Profile::SmallVulkan,
        (Model::Small, Backend::Cpu) => Profile::SmallCpu,
        (Model::Nemotron, _) => Profile::NemotronCuda,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_healthy_lease_clears_the_fault_budget_before_a_planned_lock() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (tx, _rx) = std::sync::mpsc::sync_channel(32);
        let mut core = Core::new(dir.path(), dir.path(), tx)?;
        let session = |locked| Event::Session {
            session: 1,
            locked,
            rearm: false,
            access_epoch: if locked { 0 } else { 1 },
        };
        core.event(session(false))?;
        core.available.push(Source::microphone());
        core.configure(Settings {
            sources: core.available.clone(),
            lock_capture: false,
            ..Default::default()
        })?;
        core.resume()?;
        core.failures = 3;
        let lease = core.lease.as_mut().unwrap();
        lease.backend = Some(Backend::Cuda);
        lease.created -= Duration::from_secs(181);
        core.tick()?;
        assert_eq!(core.failures, 0);
        core.event(session(true))?;
        core.event(Event::EngineStopped(1))?;
        core.event(session(false))?;
        core.tick()?;
        assert!(core.admits(2));
        Ok(())
    }
}
