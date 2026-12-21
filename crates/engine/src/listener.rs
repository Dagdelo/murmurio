//! The session engine takes input only under an authenticated, renewable service lease.
use crate::{
    attribution::Attribution,
    capture,
    host::{Host, Output},
    native::Decoder,
    sessions,
    sidecar::Stream,
    sources::{self, Devices, Endpoint},
};
use anyhow::{Context, Result, anyhow, ensure};
use murmurio_protocol::{Envelope, Fault, Glossary, Instruction, RATE, Report, Settings, Source};
use murmurio_supervisor::{Engine, Permission};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

pub fn list_sources() -> Result<()> {
    serde_json::to_writer(std::io::stdout(), &discover()?)?;
    Ok(())
}

pub fn discover() -> Result<Vec<Source>> {
    let _com = sessions::init_com()?;
    let sources: Vec<_> = sources::available(None)
        .into_values()
        .map(|(s, _)| s)
        .take(256)
        .collect();
    Ok(sources)
}

struct Packet {
    samples: Vec<i16>,
    timestamp: Option<u64>,
    gap: bool,
}

struct Input {
    endpoint: Endpoint,
    stop: Arc<AtomicBool>,
    receiver: Receiver<Packet>,
    stream: Option<Stream>,
    last: Instant,
    closing: Option<Instant>,
    reader: thread::JoinHandle<()>,
    meter: Instant,
    received: u64,
    attribution: Option<Attribution>,
}

impl Drop for Input {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn capture(
    source: Source,
    endpoint: Endpoint,
    stop: Arc<AtomicBool>,
    sender: mpsc::SyncSender<Packet>,
    permission: Permission,
) -> Result<()> {
    let _com = sessions::init_com()?;
    let binding = endpoint.bind(&source)?;
    let valid = || permission.valid() && binding.as_ref().is_none_or(|h| h.alive());
    ensure!(valid(), "expired source");
    capture::run_timed(
        endpoint.target(),
        stop.clone(),
        valid,
        |input, timestamp, gap| {
            if stop.load(Ordering::Acquire) || !valid() {
                return Err("source closed".into());
            }
            let samples = input
                .iter()
                .map(|s| {
                    if !s.is_finite() {
                        return 0;
                    }
                    (s.clamp(-1.0, 1.0) * 32768.0).round() as i16
                })
                .collect();
            if valid() && !stop.load(Ordering::Acquire) {
                sender
                    .try_send(Packet {
                        samples,
                        timestamp,
                        gap,
                    })
                    .map_err(|_| "capture buffer overrun")?;
            }
            Ok(())
        },
    )
    .map_err(|_| anyhow!("capture unavailable"))?;
    Ok(())
}

impl Input {
    fn start(source: Source, endpoint: Endpoint, permission: Permission, titles: bool) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::sync_channel(64);
        let device = endpoint.clone();
        let attribution =
            (titles && source.name.eq_ignore_ascii_case("chrome.exe")).then(Attribution::default);
        let signal = stop.clone();
        let reader = thread::spawn(move || {
            let _ = capture(source, device, signal, sender, permission);
        });
        Self {
            endpoint,
            stop,
            receiver,
            stream: None,
            last: Instant::now(),
            closing: None,
            reader,
            meter: Instant::now(),
            received: 0,
            attribution,
        }
    }
}

struct Clock {
    unix_ms: i64,
    origin: Instant,
    qpc_ms: i64,
}

impl Clock {
    fn new() -> Result<Self> {
        let mut frequency = 0;
        let mut counter = 0;
        unsafe {
            QueryPerformanceFrequency(&mut frequency)?;
            QueryPerformanceCounter(&mut counter)?;
        }
        ensure!(frequency > 0, "invalid system clock");
        Ok(Self {
            unix_ms: SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64,
            origin: Instant::now(),
            qpc_ms: (counter as i128 * 1000 / frequency as i128) as i64,
        })
    }
    fn now(&self) -> i64 {
        self.unix_ms + self.origin.elapsed().as_millis() as i64
    }
    fn packet_time(&self, packet: &Packet) -> i64 {
        let now = self.now();
        packet
            .timestamp
            .map(|t| self.unix_ms + (t / 10_000) as i64 - self.qpc_ms)
            .filter(|ms| *ms <= now && now - *ms <= 2000)
            .unwrap_or(now - (packet.samples.len() * 1000 / RATE) as i64)
    }
}

fn monitor(
    stop: Arc<AtomicBool>,
    updates: mpsc::SyncSender<Devices>,
    sources: Vec<Source>,
) -> Result<()> {
    let _com = sessions::init_com()?;
    while !stop.load(Ordering::Acquire) {
        let devices = sources::available(Some(&sources));
        if updates.send(devices).is_err() {
            break;
        }
        for _ in 0..50 {
            if stop.load(Ordering::Acquire) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(())
}

struct Inputs {
    tracks: Vec<Option<Input>>,
    devices: Devices,
    next_generation: u64,
    clock: Clock,
    next_scan: Instant,
    permission: Permission,
}

impl Inputs {
    fn scan(&mut self, host: &Host, settings: &Settings) {
        for (index, src) in settings.sources.iter().enumerate() {
            let endpoint = self
                .devices
                .get(&src.id)
                .filter(|(s, _)| s.name == src.name && s.kind == src.kind)
                .map(|(_, e)| e);
            let input = &mut self.tracks[index];
            if let Some(prev) = input.as_ref()
                && Some(&prev.endpoint) != endpoint
            {
                // Let the reader close its channel, then settle already accepted audio through EOF.
                prev.stop.store(true, Ordering::Release);
            }
        }
        // Do not overlap old and newly selected process trees during a reshuffle.
        if !self
            .tracks
            .iter()
            .flatten()
            .any(|t| t.stop.load(Ordering::Acquire))
        {
            for (index, src) in settings.sources.iter().enumerate() {
                if self.tracks[index].is_none()
                    && host.free(index)
                    && let Some((_, e)) = self.devices.get(&src.id)
                {
                    self.tracks[index] = Some(Input::start(
                        src.clone(),
                        e.clone(),
                        self.permission.clone(),
                        settings.chrome_titles,
                    ));
                }
            }
        }
        self.next_scan = Instant::now() + Duration::from_secs(5);
    }

    fn poll(
        &mut self,
        host: &mut Host,
        settings: &Settings,
        worker: Option<&Decoder>,
    ) -> Result<()> {
        for (index, track) in self.tracks.iter_mut().enumerate() {
            let Some(input) = track else { continue };
            if !self.permission.can_attribute()
                && let Some(history) = &mut input.attribution
            {
                history.clear();
            }
            if let Some(since) = input.closing {
                if !input.reader.is_finished() {
                    ensure!(
                        since.elapsed() < Duration::from_secs(1),
                        "capture thread stalled"
                    );
                    continue;
                }
                if input.stream.is_none() {
                    *track = None;
                } else if let (Some(stream), Some(worker)) = (input.stream, worker)
                    && host.ready_to_close(stream)
                {
                    worker.send(host.remove(stream))?;
                    *track = None;
                }
                continue;
            }
            let mut gap = input.last.elapsed() > Duration::from_secs(3);
            let mut audible = false;
            for _ in 0..16 {
                let packet = match input.receiver.try_recv() {
                    Ok(packet) => packet,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        gap = true;
                        break;
                    }
                };
                input.last = Instant::now();
                if gap || packet.gap {
                    gap = true;
                    break;
                }
                if input.stream.is_none() {
                    self.next_generation += 1;
                    let stream = Stream {
                        slot: index as u8,
                        generation: self.next_generation,
                    };
                    let open = host.open(
                        stream,
                        settings.sources[index].language,
                        self.clock.packet_time(&packet),
                        settings.audio_days > 0,
                    )?;
                    if let Some(worker) = worker {
                        worker.send(open)?;
                    }
                    input.stream = Some(stream);
                }
                let stream = input.stream.unwrap();
                input.received += packet.samples.len() as u64;
                if input.attribution.is_some() {
                    audible |= packet.samples.iter().any(|&v| v != 0);
                }
                let utc_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
                host.anchor(
                    stream,
                    self.clock.packet_time(&packet),
                    utc_ms - self.clock.now(),
                )?;
                if host.append(stream, &packet.samples, false).is_err() {
                    gap = true;
                    break;
                }
            }
            if let Some(probe) = &mut input.attribution {
                probe.update(
                    &settings.sources[index],
                    &input.endpoint,
                    audible,
                    &self.permission,
                );
            }
            let elapsed = input.meter.elapsed();
            if elapsed >= Duration::from_secs(5) {
                host.output.push_back(
                    Report::Coverage {
                        slot: index as u8,
                        received: input.received,
                        elapsed_ms: elapsed.as_millis() as u64,
                    }
                    .into(),
                );
                input.meter = Instant::now();
                input.received = 0;
            }
            if gap {
                host.output.push_back(
                    Report::Gap {
                        slot: index as u8,
                        duration_ms: None,
                    }
                    .into(),
                );
                input.stop.store(true, Ordering::Release);
                input.closing = Some(Instant::now());
                if let Some(stream) = input.stream
                    && host.append(stream, &[], true).is_err()
                {
                    let reset = host.remove(stream);
                    if let Some(worker) = worker {
                        worker.send(reset)?;
                    }
                    input.stream = None;
                }
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Delivery {
    pending: VecDeque<Output>,
    sequence: u64,
    acknowledged: u64,
    since: Option<Instant>,
}

impl Delivery {
    fn flush(&mut self, service: &Engine, output: &mut VecDeque<Output>) -> Result<()> {
        while let Ok(bytes) = service.control.try_recv() {
            let Instruction::Receipt { seq } = serde_json::from_slice(&bytes)? else {
                return Err(anyhow!("unexpected configuration"));
            };
            ensure!(
                seq <= self.sequence && seq >= self.acknowledged,
                "invalid receipt"
            );
            self.acknowledged = seq;
            self.since = (seq < self.sequence).then(Instant::now);
        }
        ensure!(
            self.since
                .is_none_or(|at| at.elapsed() < Duration::from_secs(5)),
            "service stopped accepting turns"
        );
        while let Some(item) = output.pop_front() {
            if let Report::Preview { key, .. } = &item.report {
                self.pending.retain(
                    |p| !matches!(p.report, Report::Preview{key:previous,..} if previous==*key),
                );
            }
            if self.pending.len() > 32
                && matches!(item.report, Report::Timing { .. } | Report::Preview { .. })
            {
                continue;
            }
            ensure!(self.pending.len() < 56, "output blocked");
            self.pending.push_back(item);
        }
        while self.sequence - self.acknowledged < 8 && service.valid() {
            let Some(item) = self.pending.pop_front() else {
                break;
            };
            let frame = Envelope {
                seq: self.sequence + 1,
                report: item.report,
            }
            .encode(&item.pcm)?;
            service
                .send_data
                .try_send(frame)
                .map_err(|_| anyhow!("service queue full"))?;
            self.sequence += 1;
            self.since.get_or_insert_with(Instant::now);
        }
        Ok(())
    }
}

fn launch(
    settings: Settings,
    glossary: Glossary,
    id: u64,
    permission: Permission,
) -> Receiver<Result<(Decoder, Report)>> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        // A paused in-process session may still be loading its model into VRAM.
        static LOADING: Mutex<()> = Mutex::new(());
        let _loading = LOADING.lock().unwrap_or_else(|err| err.into_inner());
        if !permission.valid() {
            return;
        }
        let launch = || {
            let image = std::env::current_exe()?;
            let root = image.parent().context("engine path")?;
            Decoder::launch(root, &settings, &glossary, id)
        };
        let _ = tx.send(launch());
    });
    rx
}

fn notify_fault(service: &Engine, reason: Fault) {
    if let Ok(bytes) = serde_json::to_vec(&Report::Fault { reason }) {
        let _ = service.send_control.try_send(bytes);
    }
}

pub fn run() -> Result<()> {
    run_session(murmurio_supervisor::connect_engine()?)
}

pub fn run_session(service: Engine) -> Result<()> {
    let cfg = service.control.recv_timeout(Duration::from_secs(2))?;
    let Instruction::Configure {
        settings,
        mut glossary,
    } = serde_json::from_slice(&cfg)?
    else {
        return Err(anyhow!("missing configuration"));
    };
    settings.validate()?;
    glossary.normalize()?;
    let glossary = glossary.active(settings.sources.iter().map(|source| source.language));
    ensure!(!settings.sources.is_empty(), "no sources");
    let mut streams = Inputs {
        tracks: settings.sources.iter().map(|_| None).collect(),
        devices: Devices::new(),
        next_generation: 0,
        permission: service.read_permission(),
        clock: Clock::new()?,
        next_scan: Instant::now(),
    };
    let mut delivery = Delivery::default();
    let mut host = Host::for_model(settings.model, &glossary);
    let mut decoder: Option<Decoder> = None;
    let mut starting = None;
    let mut worker_id = 0;
    let mut failures = VecDeque::new();
    let mut next = Instant::now();
    let (sender, device_updates) = mpsc::sync_channel(1);
    let end = Arc::new(AtomicBool::new(false));
    let signal = end.clone();
    let selected = settings.sources.clone();
    thread::spawn(move || {
        let _ = monitor(signal, sender, selected);
    });
    while service.valid() && (settings.lock_capture || !service.locked()) {
        service.pulse();
        if let Ok(devices) = device_updates.try_recv() {
            streams.devices = devices;
            streams.next_scan = Instant::now();
        }
        if decoder.is_none() && starting.is_none() && Instant::now() >= next {
            worker_id += 1;
            starting = Some(launch(
                settings.clone(),
                glossary.clone(),
                worker_id,
                service.read_permission(),
            ));
        }
        if let Some(rx) = &starting {
            match rx.try_recv() {
                Ok(Ok((worker, ready))) => {
                    host.output.push_back(ready.into());
                    if worker_id > 1 {
                        for open in host.restart() {
                            worker.send(open)?;
                        }
                    }
                    decoder = Some(worker);
                    starting = None;
                    streams.next_scan = Instant::now();
                }
                Err(TryRecvError::Empty) => {}
                _ => {
                    notify_fault(&service, Fault::ModelUnavailable);
                    thread::sleep(Duration::from_millis(60));
                    return Err(anyhow!("worker startup failed"));
                }
            }
        }
        if decoder.is_some() && Instant::now() >= streams.next_scan {
            streams.scan(&host, &settings);
        }
        streams.poll(&mut host, &settings, decoder.as_ref())?;
        if let Some(worker) = decoder.as_mut()
            && worker.step(&mut host, streams.clock.now()).is_err()
        {
            decoder = None;
            let now = Instant::now();
            failures.retain(|failure: &Instant| {
                now.duration_since(*failure) < Duration::from_secs(180)
            });
            failures.push_back(now);
            if failures.len() >= 3 {
                notify_fault(&service, Fault::WorkerStalled);
                thread::sleep(Duration::from_millis(60));
                return Err(anyhow!("recognizer unavailable"));
            }
            next = now + Duration::from_secs(failures.len() as u64);
        }
        for item in &mut host.output {
            if let Report::Final {
                key,
                start_ms,
                end_ms,
                tab,
                ..
            } = &mut item.report
                && let Some(input) = &streams.tracks[key.slot as usize]
                && input.stream.is_some_and(|s| s.generation == key.generation)
                && let Some(history) = &input.attribution
                && streams.permission.can_attribute()
            {
                *tab = history.label(*start_ms, *end_ms);
            }
        }
        if delivery.flush(&service, &mut host.output).is_err() {
            notify_fault(&service, Fault::OutputBlocked);
            return Err(anyhow!("service unavailable"));
        }
        thread::sleep(Duration::from_millis(5));
    }
    end.store(true, Ordering::Release);
    Ok(())
}
