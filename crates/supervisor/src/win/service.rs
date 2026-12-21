use super::*;
use std::{ffi::c_void, sync::OnceLock};
use windows::Win32::System::Com::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{WTS_SESSION_LOCK, WTS_SESSION_UNLOCK};

type Main = fn(Service) -> io::Result<()>;
static MAIN: OnceLock<Main> = OnceLock::new();
static STOP: AtomicBool = AtomicBool::new(false);
static POWER: AtomicBool = AtomicBool::new(false);
static SESSION: AtomicBool = AtomicBool::new(false);
static ACTIVE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static FAILED: AtomicBool = AtomicBool::new(false);
static LOCK_EVENT: AtomicU64 = AtomicU64::new(0);
static LOCK_REVISION: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
pub(crate) struct Access {
    epoch: u64,
    revision: u64,
    until: u64,
}

impl Access {
    fn granted(&self, at: u64, revision: u64) -> Option<u64> {
        (at < self.until && self.revision == revision).then_some(self.epoch)
    }

    pub(crate) fn current(&self) -> Option<u64> {
        if !admissible(false) {
            return None;
        }
        self.granted(now(), LOCK_REVISION.load(Acquire))
    }

    fn observe(&mut self, at: u64, revision: u64, until: u64, locked: bool) -> io::Result<u64> {
        if locked {
            self.until = 0;
            return Ok(0);
        }
        require(at < until)?;
        if self.granted(at, revision).is_none() {
            self.epoch = self
                .epoch
                .checked_add(1)
                .ok_or(io::ErrorKind::InvalidData)?;
        }
        self.revision = revision;
        self.until = until;
        Ok(self.epoch)
    }
}

pub(crate) fn admissible(lock_capture: bool) -> bool {
    !STOP.load(Acquire)
        && !POWER.load(Acquire)
        && console_active(ACTIVE.load(Acquire))
        && (lock_capture || LOCK_EVENT.load(Acquire) == 0)
}

// A queued owner report cannot undo an intervening lock or an unconfirmed unlock.
fn confirm_unlock(stamp: u64) {
    let event = LOCK_EVENT.load(Acquire);
    if event != 0 && event & 1 == 0 && stamp > (event >> 1) {
        let _ = LOCK_EVENT.compare_exchange(event, 0, AcqRel, Acquire);
    }
}

pub fn dispatch(main: Main) -> io::Result<()> {
    require(MAIN.set(main).is_ok())?;
    let mut name = wide(SERVICE);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    unsafe {
        check(StartServiceCtrlDispatcherW(table.as_ptr()))?;
    }
    require(!FAILED.load(Acquire))
}

unsafe extern "system" fn handler(
    control: u32,
    event: u32,
    data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => STOP.store(true, Release),
        SERVICE_CONTROL_POWEREVENT if matches!(event, 4 | 6 | 7 | 18) => POWER.store(true, Release),
        SERVICE_CONTROL_SESSIONCHANGE => {
            let active = ACTIVE.load(Acquire);
            if !data.is_null()
                && active != 0
                && unsafe { (*data.cast::<WTSSESSION_NOTIFICATION>()).dwSessionId } == active
            {
                if matches!(event, WTS_SESSION_LOCK | WTS_SESSION_UNLOCK) {
                    LOCK_EVENT.store((now() << 1) | u64::from(event == WTS_SESSION_LOCK), Release);
                    // Clearing the signal on unlock must never revive the previous dashboard login.
                    LOCK_REVISION.fetch_add(1, AcqRel);
                    SESSION.store(true, Release);
                } else {
                    POWER.store(true, Release);
                }
            }
        }
        _ => {}
    }
    0
}

unsafe extern "system" fn service_main(_: u32, _: *mut *mut u16) {
    let status =
        unsafe { RegisterServiceCtrlHandlerExW(wide(SERVICE).as_ptr(), Some(handler), null()) };
    if status.is_null() {
        FAILED.store(true, Release);
        return;
    }
    let mut checkpoint = 0;
    let mut report = |state, code| {
        let running = state == SERVICE_RUNNING;
        let pending = matches!(state, SERVICE_START_PENDING | SERVICE_STOP_PENDING);
        checkpoint = if pending { checkpoint + 1 } else { 0 };
        let info = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: if running {
                SERVICE_ACCEPT_STOP
                    | SERVICE_ACCEPT_SHUTDOWN
                    | SERVICE_ACCEPT_SESSIONCHANGE
                    | SERVICE_ACCEPT_POWEREVENT
            } else {
                0
            },
            dwWin32ExitCode: code,
            dwWaitHint: if pending { 10000 } else { 0 },
            dwCheckPoint: checkpoint,
            ..Default::default()
        };
        unsafe { check(SetServiceStatus(status, &info)) }
    };
    let result = (|| {
        report(SERVICE_START_PENDING, 0)?;
        let config = Install::load()?;
        secure_self(&config.service_sid, &config.owner_sid, false)?;
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(io::Error::other)?;
        }
        let (events, rx) = mpsc::sync_channel(128);
        let (tx, commands) = mpsc::sync_channel(64);
        let (data, drain) = mpsc::sync_channel(8);
        let pulse = Arc::new(AtomicU64::new(now()));
        let (startup, ready) = mpsc::sync_channel(1);
        let admission = Arc::new(Admission::default());
        let access = Arc::new(std::sync::Mutex::new(Access::default()));
        let main = *MAIN.get().unwrap();
        let service = Service {
            events: rx,
            commands: tx,
            data: drain,
            startup,
            access: Arc::downgrade(&access),
            admission: admission.clone(),
            pulse: pulse.clone(),
        };
        let server = thread::spawn(move || main(service));
        let end = now() + 30000;
        loop {
            match ready.recv_timeout(Duration::from_secs(1)) {
                Ok(()) if !server.is_finished() => break,
                Err(mpsc::RecvTimeoutError::Timeout) if now() < end => {
                    report(SERVICE_START_PENDING, 0)?;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(io::Error::from_raw_os_error(
                        ERROR_SERVICE_REQUEST_TIMEOUT as i32,
                    ));
                }
                _ => {
                    server
                        .join()
                        .map_err(|_| io::Error::other("service startup panicked"))??;
                    return Err(io::Error::other("server exited during startup"));
                }
            }
        }
        drop(ready);
        pulse.store(now(), Release);
        let mut host = Host {
            config,
            access,
            admission,
            events,
            commands,
            data,
            pulse: pulse.clone(),
            epoch: nonce()?,
            tick: Arc::new(AtomicU64::new(now())),
        };
        let tick = host.tick.clone();
        thread::spawn(move || {
            // Sleeping Windows clocks advance without giving either loop a chance to run.
            let mut previous = 0;
            let mut stalled = 0;
            loop {
                thread::sleep(Duration::from_millis(250));
                let latest = tick.load(Acquire).min(pulse.load(Acquire));
                stalled = if latest == previous { stalled + 1 } else { 0 };
                if stalled >= 40 {
                    std::process::abort();
                }
                previous = latest;
            }
        });
        report(SERVICE_RUNNING, 0)?;
        host.run(&server);
        report(SERVICE_STOP_PENDING, 0)?;
        let _ = host.events.try_send(Event::Shutdown);
        drop(host);
        unsafe {
            CoUninitialize();
        }
        server
            .join()
            .map_err(|_| io::Error::other("server stopped unexpectedly"))??;
        require(STOP.load(Acquire))
    })();
    FAILED.store(result.is_err(), Release);
    let _ = report(
        SERVICE_STOPPED,
        result.err().map_or(0, |error| {
            error
                .raw_os_error()
                .map_or(ERROR_PROCESS_ABORTED, |code| code as u32)
        }),
    );
}

struct Host {
    config: Install,
    access: Arc<std::sync::Mutex<Access>>,
    admission: Arc<Admission>,
    events: SyncSender<Event>,
    commands: Receiver<Command>,
    data: SyncSender<(u64, Vec<u8>)>,
    epoch: Nonce,
    pulse: Arc<AtomicU64>,
    tick: Arc<AtomicU64>,
}

impl Host {
    fn emit(&self, event: Event) -> io::Result<()> {
        enqueue(&self.events, event)
    }

    fn revoke(&self) {
        ACTIVE.store(0, Release);
        self.access.lock().unwrap().until = 0;
        *self.admission.0.lock().unwrap() = None;
    }

    fn run(&mut self, server: &thread::JoinHandle<io::Result<()>>) {
        let mut stale = now() + 10000;
        let mut pending = None;
        let mut active: Option<Guard> = None;
        while !server.is_finished() && !STOP.load(Acquire) {
            self.tick.store(now(), Release);
            if let Some(guard) = active.as_mut() {
                if guard.step(self).is_err() {
                    self.revoke();
                    let _ = self.emit(Event::Offline);
                    guard.retire(self);
                    active = None;
                    stale = now() + 10000;
                }
            } else {
                while let Ok(command) = self.commands.try_recv() {
                    if let Command::Start { generation, .. } = command {
                        let _ = self.emit(Event::EngineStopped(generation));
                    }
                }
                ACTIVE.store(0, Release);
                LOCK_EVENT.store(0, Release);
                POWER.store(false, Release);
                SESSION.store(false, Release);
                if pending.is_none() {
                    pending = Pipe::listen(GUARD, &self.config, &self.config.owner_sid)
                        .ok()
                        .map(|pipe| (pipe, None));
                }
                if let Some((mut pipe, mut deadline)) = pending.take() {
                    let hello = (|| {
                        if !pipe.accept()? {
                            return Ok(None);
                        }
                        require(now() < *deadline.get_or_insert(now() + TTL))?;
                        pipe.accept_hello()
                    })();
                    if deadline.is_some() {
                        stale = now() + 10000;
                    }
                    match hello {
                        Ok(None) => pending = Some((pipe, deadline)),
                        Ok(Some((session, _, rearm))) => {
                            active = Guard::register(self, pipe, session, rearm).ok()
                        }
                        Err(_) => {}
                    }
                }
                if pending.is_none() {
                    stale = now() + 10000;
                }
                if active.is_none() && now() >= stale {
                    // Only stale-instance recovery requests cross-account session access. Denial leaves the task alone.
                    if let Ok(Some(pid)) = task_instance(None)
                        && let Ok(process) = Process::open(pid, "murmurio-agent.exe", true)
                        && let Ok(session) = process_session(pid)
                        && console_active(session)
                        && !process.exited(0).unwrap_or(true)
                        && task_instance(Some(pid)).ok() == Some(Some(pid))
                        && !process.exited(500).unwrap_or(false)
                    {
                        let _ = process.terminate_guard();
                    }
                    stale = now() + 10000;
                }
            }
            thread::sleep(TICK);
        }
        self.revoke();
        if let Some(mut guard) = active {
            guard.retire(self);
        }
    }
}

struct Guard {
    pipe: Pipe,
    admission: Arc<Admission>,
    announced: bool,
    process: Process,
    logon: String,
    session: u32,
    locked: bool,
    rearm: bool,
    contact: u64,
    beat: u64,
    run: Option<Run>,
}

struct Run {
    generation: u64,
    lock_capture: bool,
    child: Option<Process>,
    control: Option<Pipe>,
    data: Option<Pipe>,
    control_boot: Option<Nonce>,
    data_boot: Option<Nonce>,
    token: Nonce,
    until: u64,
    ack: u64,
    guard_progress: u64,
    started: u64,
    ready: bool,
    stopping: Option<u64>,
}

impl Guard {
    fn register(host: &Host, mut pipe: Pipe, session: u32, rearm: bool) -> io::Result<Self> {
        let (process, logon) = authenticate(pipe.raw(), &host.config, session, None)?;
        ACTIVE.store(session, Release);
        pipe.send(Wire::Welcome {
            epoch: host.epoch,
            limit: LIMIT,
        })?;
        Ok(Self {
            pipe,
            admission: host.admission.clone(),
            announced: false,
            process,
            logon,
            session,
            locked: true,
            rearm,
            contact: now(),
            beat: 0,
            run: None,
        })
    }

    fn stop(&mut self, pause: bool) -> io::Result<()> {
        *self.admission.0.lock().unwrap() = None;
        if pause {
            self.rearm = true;
            self.pipe.send(Wire::Pause)?;
        }
        if let Some(run) = &mut self.run
            && run.stopping.is_none()
        {
            run.stopping = Some(now() + 1000);
            run.control = None;
            run.data = None;
            if !pause {
                self.pipe.send(Wire::Stop)?;
            }
        }
        Ok(())
    }

    fn retire(&mut self, host: &Host) {
        let _ = self.stop(false);
        while let Some(run) = self.run.as_ref() {
            if now() >= run.stopping.unwrap_or(0) {
                break;
            }
            match self.pipe.read() {
                Ok(None) => thread::sleep(TICK),
                Ok(Some(message)) => {
                    if self.message(host, message).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        if let Some(run) = self.run.take() {
            let exited = |ms| {
                run.child
                    .as_ref()
                    .is_some_and(|child| child.exited(ms).unwrap_or(false))
            };
            let remaining = run.stopping.unwrap_or(0).saturating_sub(now()).min(900);
            let confirmed = if exited(remaining as u32) {
                true
            } else {
                self.process.terminate_guard().is_ok() && (run.child.is_none() || exited(400))
            };
            if !confirmed {
                let _ = host.emit(Event::StopUnconfirmed);
                // Never lease a replacement while the old engine may still be alive.
                while !STOP.load(Acquire) && !exited(100) {
                    host.tick.store(now(), Release);
                    thread::sleep(TICK);
                }
            }
            if confirmed || exited(0) {
                let _ = host.emit(Event::EngineStopped(run.generation));
            }
        }
    }

    fn step(&mut self, host: &Host) -> io::Result<()> {
        require(admissible(true) && !self.process.exited(0)? && now() < self.contact + TTL)?;
        let changed = SESSION.swap(false, AcqRel);
        if changed && self.announced {
            self.observe_lock(host, true)?;
        }
        if now() >= self.beat + RENEW || changed {
            self.beat = now();
            self.pipe.send(Wire::Beat { stamp: self.beat })?;
        }
        for _ in 0..16 {
            let Some(message) = self.pipe.read()? else {
                break;
            };
            self.message(host, message)?;
        }
        if let Some(run) = &mut self.run {
            if let Some(deadline) = run.stopping {
                require(now() < deadline)?;
            } else if run
                .step(host, self.session, &self.logon, self.locked, self.contact)
                .is_err()
            {
                self.stop(false)?;
            }
        }
        for _ in 0..32 {
            let Ok(command) = host.commands.try_recv() else {
                break;
            };
            self.command(host, command)?;
        }
        Ok(())
    }

    fn observe_lock(&mut self, host: &Host, locked: bool) -> io::Result<()> {
        let revision = LOCK_REVISION.load(Acquire);
        let locked = locked || !admissible(false);
        let (access_epoch, rotated) = {
            let mut access = host.access.lock().unwrap();
            let prior = access.epoch;
            let epoch = access.observe(now(), revision, self.contact + TTL, locked)?;
            (epoch, access.epoch != prior)
        };
        if !self.announced || self.locked != locked || rotated {
            self.announced = true;
            self.locked = locked;
            if locked && self.run.as_ref().is_some_and(|run| !run.lock_capture) {
                self.stop(false)?;
            }
            host.emit(Event::Session {
                session: self.session,
                locked,
                rearm: self.rearm,
                access_epoch,
            })?;
        }
        Ok(())
    }

    fn message(&mut self, host: &Host, message: Wire) -> io::Result<()> {
        match message {
            Wire::OwnerState { .. } if ACTIVE.load(Acquire) == 0 => {}
            Wire::OwnerState { stamp, locked } => {
                require(stamp >= self.contact && stamp <= now() && now() - stamp < TTL)?;
                self.contact = stamp;
                if !locked {
                    confirm_unlock(stamp);
                }
                self.observe_lock(host, locked)?;
            }
            Wire::Open if !self.locked && admissible(false) => host.emit(Event::OpenDashboard)?,
            Wire::Sources(bytes) if !self.locked && admissible(false) => {
                host.emit(Event::Sources(bytes))?
            }
            Wire::Open | Wire::Sources(_) => {}
            Wire::Stop => {
                self.rearm = true;
                self.stop(false)?;
                host.emit(Event::Stop)?;
            }
            Wire::Child {
                generation,
                pid,
                created,
            } => {
                let run = self.run.as_mut().ok_or(io::ErrorKind::InvalidData)?;
                require(run.generation == generation && run.child.is_none())?;
                // The agent's child can exit between its creation report and OpenProcess.
                let Ok(child) = Process::open(pid, "murmurio-engine.exe", false) else {
                    return self.stop(false);
                };
                require(child.created == created)?;
                run.child = Some(child);
                if run.stopping.is_none() {
                    run.control = Some(Pipe::listen(CONTROL, &host.config, &self.logon)?);
                    run.data = Some(Pipe::listen(DATA, &host.config, &self.logon)?);
                }
            }
            Wire::Stopped(id) => {
                *self.admission.0.lock().unwrap() = None;
                let run = self.run.as_ref().ok_or(io::ErrorKind::InvalidData)?;
                require(
                    run.generation == id
                        && run
                            .child
                            .as_ref()
                            .is_none_or(|child| child.exited(0).unwrap_or(false)),
                )?;
                self.run = None;
                host.emit(Event::EngineStopped(id))?;
            }
            Wire::Unconfirmed => {
                host.emit(Event::StopUnconfirmed)?;
                self.stop(false)?;
            }
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
        Ok(())
    }

    fn command(&mut self, host: &Host, command: Command) -> io::Result<()> {
        match command {
            Command::Pair(code) if !self.locked && admissible(false) => {
                self.pipe.send(Wire::Pair(code))?
            }
            Command::Discover if !self.locked && admissible(false) => {
                self.pipe.send(Wire::Discover)?
            }
            Command::Start {
                generation,
                policy,
                explicit,
                summary,
                lock_capture,
            } => {
                if self.run.is_some()
                    || (self.rearm && !explicit)
                    || self.locked
                    || !admissible(false)
                {
                    return host.emit(Event::EngineStopped(generation));
                }
                self.run = Some(Run {
                    generation,
                    lock_capture,
                    child: None,
                    control: None,
                    data: None,
                    control_boot: None,
                    data_boot: None,
                    token: nonce()?,
                    until: 0,
                    ack: 0,
                    guard_progress: 0,
                    started: now(),
                    ready: false,
                    stopping: None,
                });
                self.pipe.send(Wire::Launch {
                    generation,
                    policy,
                    explicit,
                    summary,
                    lock_capture,
                })?;
                self.rearm = false;
            }
            Command::Stop => self.stop(false)?,
            Command::Pause => self.stop(true)?,
            Command::Reconciled(version) => {
                self.rearm = false;
                self.pipe.send(Wire::Reconciled(version))?;
            }
            Command::Control(generation, bytes) => {
                if let Some(run) = &mut self.run
                    && run.generation == generation
                    && run.ready
                    && let Some(pipe) = &mut run.control
                    && pipe.send(Wire::Control(bytes)).is_err()
                {
                    self.stop(false)?;
                }
            }
            Command::Data(generation, bytes) => {
                if let Some(run) = &mut self.run
                    && run.generation == generation
                    && run.ready
                    && let Some(pipe) = &mut run.data
                    && pipe.send_bytes(bytes).is_err()
                {
                    self.stop(false)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl Run {
    fn step(
        &mut self,
        host: &Host,
        session: u32,
        logon: &str,
        locked: bool,
        guard_progress: u64,
    ) -> io::Result<()> {
        require(now() < host.pulse.load(Acquire) + TTL)?;
        if !self.ready {
            require(now() < self.started + 5000)?;
        }
        let Some(child) = &self.child else {
            return Ok(());
        };
        require(!child.exited(0)?)?;
        let control = self.control.as_mut().ok_or(io::ErrorKind::NotConnected)?;
        let data = self.data.as_mut().ok_or(io::ErrorKind::NotConnected)?;
        for (pipe, boot) in [
            (&mut *control, &mut self.control_boot),
            (&mut *data, &mut self.data_boot),
        ] {
            if boot.is_none() {
                let Some((id, nonce, _)) = pipe.accept_hello()? else {
                    return Ok(());
                };
                require(id == session)?;
                authenticate(pipe.raw(), &host.config, session, Some((child, logon)))?;
                *boot = Some(nonce);
            }
        }
        require(self.data_boot == self.control_boot)?;
        if self.until != 0 {
            require(now() < self.until)?;
        }
        if self.until == 0
            || (self.ack == self.until
                && guard_progress > self.guard_progress
                && now() + TTL >= self.until + RENEW)
        {
            require(admissible(self.lock_capture) && (!locked || self.lock_capture))?;
            self.guard_progress = guard_progress;
            self.until = now() + TTL;
            control.send(Wire::Lease {
                generation: self.generation,
                token: self.token,
                until: self.until,
                locked,
                lock_capture: self.lock_capture,
            })?;
        }
        for _ in 0..16 {
            let Some(wire) = control.read()? else {
                break;
            };
            match wire {
                Wire::Progress { token, until }
                    if token == self.token && until == self.until && self.ack < until =>
                {
                    self.ack = until;
                    *host.admission.0.lock().unwrap() = Some((
                        self.generation,
                        until.min(guard_progress + TTL),
                        self.lock_capture,
                    ));
                    if !self.ready {
                        self.ready = true;
                        host.emit(Event::EngineReady(self.generation))?;
                    }
                }
                Wire::Control(bytes) if self.ready => {
                    host.emit(Event::Control(self.generation, bytes))?
                }
                _ => return Err(io::ErrorKind::InvalidData.into()),
            }
        }
        if self.ready
            && let Some(bytes) = data.read_bytes()?
        {
            enqueue(&host.data, (self.generation, bytes))?;
        }
        require(!locked || self.lock_capture)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_engine_during_delivery_keeps_guard_and_login() -> io::Result<()> {
        let (events, observed) = mpsc::sync_channel(4);
        let host = Host {
            config: Install {
                owner_sid: String::new(),
                service_sid: String::new(),
                hostname: String::new(),
            },
            events,
            commands: mpsc::sync_channel(1).1,
            data: mpsc::sync_channel(1).0,
            admission: Arc::new(Admission::default()),
            access: Arc::new(std::sync::Mutex::new(Access::default())),
            epoch: [0; 16],
            pulse: Arc::new(AtomicU64::new(now())),
            tick: Arc::new(AtomicU64::new(now())),
        };
        // Read-only NUL handles fail writes deterministically without starting an engine.
        let broken = || File::open("NUL").map(|handle| Pipe::new(handle.into(), None));
        let mut guard = Guard {
            pipe: Pipe::new(File::options().write(true).open("NUL")?.into(), None),
            admission: host.admission.clone(),
            announced: true,
            process: Process {
                handle: File::open("NUL")?.into(),
                pid: 1,
                created: 0,
            },
            logon: "owner".into(),
            session: 7,
            locked: false,
            rearm: false,
            contact: now(),
            beat: now(),
            run: None,
        };
        for (id, command) in [
            (1, Command::Data(1, vec![1])),
            (2, Command::Control(2, vec![2])),
        ] {
            guard.run = Some(Run {
                generation: id,
                lock_capture: false,
                child: None,
                control: Some(broken()?),
                data: Some(broken()?),
                control_boot: None,
                data_boot: None,
                token: [0; 16],
                until: now() + TTL,
                ack: 0,
                guard_progress: 0,
                started: now(),
                ready: true,
                stopping: None,
            });
            *host.admission.0.lock().unwrap() = Some((id, now() + TTL, false));
            guard.command(&host, command)?;
            assert!(guard.run.as_ref().unwrap().stopping.is_some());
            assert!(host.admission.0.lock().unwrap().is_none());
            guard.message(&host, Wire::Stopped(id))?;
            assert!(
                matches!(observed.try_recv(),Ok(Event::EngineStopped(generation)) if generation==id)
            );
            assert!(observed.try_recv().is_err());
            assert!(guard.announced && !guard.locked && !guard.rearm && guard.run.is_none());
        }
        Ok(())
    }

    #[test]
    fn owner_epoch_expires_and_never_reappears_after_reconnect() -> io::Result<()> {
        let mut window = Access::default();
        let first = window.observe(10, 1, 3010, false)?;
        assert_ne!(first, 0);
        assert_eq!(window.observe(1000, 1, 4000, false)?, first);
        assert_eq!(window.granted(4000, 1), None);
        let second = window.observe(4001, 1, 7001, false)?;
        assert!(second > first);
        assert_eq!(window.observe(4002, 1, 7001, true)?, 0);
        assert_eq!(window.granted(4002, 1), None);
        let third = window.observe(4100, 2, 7100, false)?;
        assert!(third > second);
        window.until = 0;
        assert_eq!(window.granted(4100, 2), None);
        assert!(window.observe(4101, 2, 7101, false)? > third);
        Ok(())
    }

    #[test]
    fn fast_unlock_requires_revocation_and_fresh_owner_query() {
        let mut data = WTSSESSION_NOTIFICATION {
            cbSize: size_of::<WTSSESSION_NOTIFICATION>() as _,
            dwSessionId: 17,
        };
        ACTIVE.store(17, Release);
        let mut window = Access::default();
        let old = window
            .observe(100, LOCK_REVISION.load(Acquire), 3100, false)
            .unwrap();
        unsafe {
            handler(
                SERVICE_CONTROL_SESSIONCHANGE,
                WTS_SESSION_LOCK,
                (&raw mut data).cast(),
                null_mut(),
            );
        }
        confirm_unlock(now() + 1);
        assert_ne!(LOCK_EVENT.load(Acquire), 0);
        unsafe {
            handler(
                SERVICE_CONTROL_SESSIONCHANGE,
                WTS_SESSION_UNLOCK,
                (&raw mut data).cast(),
                null_mut(),
            );
        }
        assert!(SESSION.swap(false, AcqRel));
        let stamp = LOCK_EVENT.load(Acquire) >> 1;
        confirm_unlock(stamp);
        assert_ne!(LOCK_EVENT.load(Acquire), 0);
        confirm_unlock(stamp + 1);
        assert_eq!(LOCK_EVENT.load(Acquire), 0);
        // Neither lock nor unlock has been consumed by the HTTP writer yet.
        let revision = LOCK_REVISION.load(Acquire);
        assert_eq!(window.granted(101, revision), None);
        let fresh = window.observe(102, revision, 3102, false).unwrap();
        assert!(fresh > old);
        ACTIVE.store(0, Release);
    }
}
