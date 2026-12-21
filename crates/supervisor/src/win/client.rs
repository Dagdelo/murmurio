use super::*;
use std::io::{Read, Write};
use windows_sys::Win32::UI::Shell::{CSIDL_LOCAL_APPDATA, SHGetFolderPathW};

fn publish_progress(
    deadline: &AtomicU64,
    at: u64,
    offered: u64,
    previous: u64,
    pulse: u64,
) -> io::Result<bool> {
    require(at < deadline.load(Acquire) && at < offered)?;
    if pulse <= previous || at >= pulse + RENEW {
        return Ok(false);
    }
    deadline.store(offered.min(pulse + TTL), Release);
    Ok(true)
}

pub fn connect_engine() -> io::Result<Engine> {
    let session = process_session(std::process::id())?;
    lock_state(session)?;
    let boot = nonce()?;
    let end = now() + TTL;
    let open = |name| -> io::Result<Pipe> {
        while now() < end {
            if let Ok(mut pipe) = Pipe::connect(name) {
                pipe.hello(session, boot, false)?;
                return Ok(pipe);
            }
            thread::sleep(TICK);
        }
        Err(io::ErrorKind::TimedOut.into())
    };
    let mut control = open(CONTROL)?;
    let mut data = open(DATA)?;
    let (generation, token, until, locked, lock_capture) = loop {
        if let Some(wire) = control.read()? {
            let Wire::Lease {
                generation,
                token,
                until,
                locked,
                lock_capture,
            } = wire
            else {
                return Err(io::ErrorKind::InvalidData.into());
            };
            check_lease(now(), 0, until)?;
            require(lock_capture || (!locked && !lock_state(session)?))?;
            break (generation, token, until, locked, lock_capture);
        }
        require(now() < end)?;
        thread::sleep(TICK);
    };
    let (send_control, from_engine) = mpsc::sync_channel(32);
    let (to_engine, receive) = mpsc::sync_channel(32);
    let (send_data, from_data) = mpsc::sync_channel(8);
    let (to_data, receive_data) = mpsc::sync_channel(8);
    let pulse = Arc::new(AtomicU64::new(now()));
    let deadline = Arc::new(AtomicU64::new(until));
    let lock = Arc::new(AtomicBool::new(locked));
    let engine = Engine {
        generation,
        control: receive,
        data: receive_data,
        send_control,
        send_data,
        pulse: pulse.clone(),
        permission: Permission {
            deadline: deadline.clone(),
            locked: lock.clone(),
            lock_capture,
        },
    };
    thread::spawn(move || {
        let mut pump = || -> io::Result<()> {
            let mut until = until;
            let mut last_progress = 0;
            let mut ack = true;
            let mut check_at = 0;
            loop {
                require(now() < deadline.load(Acquire))?;
                if now() >= check_at {
                    let locked = lock_state(session)?;
                    lock.store(locked, Release);
                    require(!locked || lock_capture)?;
                    check_at = now() + 200;
                }
                if let Some(message) = control.read()? {
                    match message {
                        Wire::Lease {
                            generation: id,
                            token: lease,
                            until: next,
                            locked,
                            lock_capture: policy,
                        } => {
                            require(
                                generation == id
                                    && token == lease
                                    && policy == lock_capture
                                    && (policy || !locked),
                            )?;
                            require(!ack)?;
                            check_lease(now(), until, next)?;
                            until = next;
                            last_progress = pulse.load(Acquire);
                            ack = true;
                            if locked {
                                lock.store(true, Release);
                            }
                        }
                        Wire::Control(bytes) => enqueue(&to_engine, bytes)?,
                        _ => return Err(io::ErrorKind::InvalidData.into()),
                    }
                }
                let progress = pulse.load(Acquire);
                if ack && publish_progress(&deadline, now(), until, last_progress, progress)? {
                    control.send(Wire::Progress { token, until })?;
                    ack = false;
                }
                for _ in 0..8 {
                    match from_engine.try_recv() {
                        Ok(bytes) => control.send(Wire::Control(bytes))?,
                        Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                        Err(mpsc::TryRecvError::Empty) => break,
                    }
                }
                if let Some(bytes) = data.read_bytes()? {
                    enqueue(&to_data, bytes)?;
                }
                if let Ok(bytes) = from_data.try_recv() {
                    require(now() < deadline.load(Acquire))?;
                    data.send_bytes(bytes)?;
                }
                thread::sleep(TICK);
            }
        };
        let _ = pump();
        deadline.store(0, Release);
    });
    Ok(engine)
}

fn latch_path(owner: &str) -> io::Result<PathBuf> {
    let mut path = [0; 260];
    unsafe {
        require(
            SHGetFolderPathW(
                null_mut(),
                CSIDL_LOCAL_APPDATA as _,
                null_mut(),
                0,
                path.as_mut_ptr(),
            ) == 0,
        )?;
        let n = path
            .iter()
            .position(|v| *v == 0)
            .ok_or(io::ErrorKind::InvalidData)?;
        let folder = PathBuf::from(String::from_utf16_lossy(&path[..n])).join("MurmurIO");
        let sd = Descriptor::new(&format!("D:P(A;OICI;GA;;;SY)(A;OICI;GA;;;{owner})"))?;
        let dir = wide(&folder);
        if CreateDirectoryW(dir.as_ptr(), &sd.attributes()) == 0
            && GetLastError() != ERROR_ALREADY_EXISTS
        {
            return Err(io::Error::last_os_error());
        }
        let attrs = GetFileAttributesW(dir.as_ptr());
        require(
            attrs & FILE_ATTRIBUTE_REPARSE_POINT == 0 && attrs & FILE_ATTRIBUTE_DIRECTORY != 0,
        )?;
        check(SetFileSecurityW(
            dir.as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            sd.0,
        ))?;
        Ok(folder.join("stop.json"))
    }
}

fn save(path: &Path, latch: &Latch) -> io::Result<()> {
    let tmp = path.with_extension(format!("{:032x}", u128::from_le_bytes(nonce()?)));
    let mut file = File::options().write(true).create_new(true).open(&tmp)?;
    let result = (|| {
        file.write_all(&serde_json::to_vec(latch)?)?;
        file.sync_all()?;
        drop(file);
        unsafe {
            check(MoveFileExW(
                wide(&tmp).as_ptr(),
                wide(path).as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            ))
        }
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

struct Agent {
    config: Install,
    tray: Arc<tray::Tray>,
    boot: Nonce,
    path: PathBuf,
    latch: Latch,
    reconciled: Option<u64>,
    child: Option<(u64, job::Job, bool)>,
    sources: Option<Receiver<Vec<u8>>>,
}

impl Agent {
    fn restore_permission(&mut self) -> bool {
        if self.child.is_some() || self.tray.stop.load(Acquire) {
            return false;
        }
        let permission = self.latch.after_exit(self.boot);
        if permission.rearm() {
            return false;
        }
        self.latch = permission;
        // A failed replacement leaves Active on disk. Only this surviving guard may retry.
        self.tray.status(if save(&self.path, &self.latch).is_err() {
            "Capture off · resume required after agent restart"
        } else {
            "Waiting"
        });
        true
    }

    fn stop(&mut self, manual: bool) -> io::Result<Option<u64>> {
        let mut generation = None;
        if manual {
            self.reconciled = None;
            self.latch = Latch::Unknown;
        }
        if let Some((id, child, _)) = &self.child {
            child.stop()?;
            generation = Some(*id);
            self.child = None;
            if !manual && !self.restore_permission() {
                self.latch = Latch::Unknown;
            }
        }
        if manual && let Err(error) = save(&self.path, &self.latch) {
            if generation.is_none() {
                // A full volume may still allow invalidation of an earlier clean permission.
                if let Ok(marker) = File::options().write(true).truncate(true).open(&self.path) {
                    marker.sync_all()?;
                }
            }
            self.latch = Latch::Unknown;
            return Err(error);
        }
        if manual || generation.is_none() || self.latch.rearm() {
            self.tray.status("Paused");
        }
        Ok(generation)
    }

    fn launch(
        &mut self,
        id: u64,
        policy: u64,
        explicit: bool,
        lock_capture: bool,
        summary: &str,
    ) -> io::Result<Wire> {
        require(self.child.is_none() && !self.tray.stop.load(Acquire))?;
        // Restore this boot's prior permission if persisting the launch marker fails.
        self.latch = self
            .latch
            .begin(policy, explicit, self.reconciled, self.boot)?;
        save(&self.path, &self.latch)?;
        self.reconciled = None;
        let job = job::Job::engine(&self.config)?;
        let created = creation(job.process.as_raw_handle());
        let pid = job.pid;
        self.child = Some((id, job, lock_capture));
        let created = created?;
        self.tray.status(&format!("Capture active · {summary}"));
        Ok(Wire::Child {
            generation: id,
            pid,
            created,
        })
    }

    fn discover(&mut self) {
        if self.sources.is_some() {
            return;
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.sources = Some(rx);
        thread::spawn(move || {
            let discover = || -> io::Result<Vec<u8>> {
                let worker =
                    spawn_worker(&sibling("murmurio-engine.exe")?, &["--list-sources".into()])?;
                drop(worker.stdin);
                let read = thread::spawn(move || {
                    let mut buf = Vec::new();
                    worker.stdout.take(256 * 1024 + 1).read_to_end(&mut buf)?;
                    require(buf.len() <= 256 * 1024)?;
                    Ok::<_, io::Error>(buf)
                });
                let deadline = now() + 5000;
                while !worker.job.exited()? && now() < deadline {
                    thread::sleep(TICK);
                }
                worker.job.stop()?;
                read.join()
                    .map_err(|_| io::Error::other("source discovery failed"))?
            };
            let _ = tx.send(discover().unwrap_or_default());
        });
    }

    fn connected(&mut self, session: u32) -> io::Result<()> {
        let mut pipe = Pipe::connect(GUARD)?;
        pipe.hello(session, self.boot, self.latch.rearm())?;
        let mut welcome = false;
        let mut contact = now();
        let mut last_check = 0;
        let mut locked = lock_state(session)?;
        let mut requested = 0;
        while !self.tray.quit.load(Acquire) && self.tray.visible.load(Acquire) {
            if self.tray.stop.swap(false, AcqRel) {
                let notify = pipe.send(Wire::Stop);
                let stopped = self.stop(true);
                notify?;
                match stopped {
                    Ok(Some(id)) => pipe.send(Wire::Stopped(id))?,
                    Ok(None) => {}
                    Err(err) => {
                        pipe.send(Wire::Unconfirmed)?;
                        return Err(err);
                    }
                }
            }
            require(!self.tray.power.swap(false, AcqRel) && now() < contact + TTL)?;
            if now() >= last_check + 200 {
                let current = lock_state(session)?;
                if welcome && current != locked {
                    pipe.send(Wire::OwnerState {
                        stamp: now(),
                        locked: current,
                    })?;
                }
                locked = current;
                if locked {
                    self.tray.clear();
                    requested = 0;
                }
                last_check = now();
            }
            if let Some((_, job, allow_lock)) = &self.child
                && (job.exited()? || (locked && !allow_lock))
                && let Some(id) = self.stop(false)?
            {
                pipe.send(Wire::Stopped(id))?;
            }
            if welcome && self.tray.open.swap(false, AcqRel) && !locked {
                requested = now() + 10000;
                pipe.send(Wire::Open)?;
            }
            if let Some(rx) = &self.sources
                && let Ok(bytes) = rx.try_recv()
            {
                if !locked {
                    pipe.send(Wire::Sources(bytes))?;
                }
                self.sources = None;
            }
            if let Some(message) = pipe.read()? {
                match message {
                    Wire::Welcome { limit: LIMIT, .. } if !welcome => {
                        welcome = true;
                        self.tray.status(if self.latch.rearm() {
                            "Paused · resume required"
                        } else {
                            "Waiting"
                        });
                    }
                    Wire::Beat { stamp } if welcome => {
                        require(stamp <= now() && now() - stamp < TTL)?;
                        contact = stamp;
                        locked = lock_state(session)?;
                        pipe.send(Wire::OwnerState {
                            stamp: now(),
                            locked,
                        })?;
                    }
                    Wire::Pair(code) if now() < requested && !lock_state(session)? => {
                        requested = 0;
                        self.tray.pair(code)?;
                    }
                    Wire::Pair(_) => {}
                    Wire::Discover if welcome && !locked => self.discover(),
                    Wire::Launch {
                        generation,
                        policy,
                        explicit,
                        summary,
                        lock_capture,
                    } if welcome => {
                        require(!lock_state(session)?)?;
                        match self.launch(generation, policy, explicit, lock_capture, &summary) {
                            Ok(reply) => pipe.send(reply)?,
                            Err(_) => {
                                if !self.restore_permission() {
                                    self.stop(true)?;
                                    pipe.send(Wire::Stop)?;
                                }
                                pipe.send(Wire::Stopped(generation))?;
                            }
                        }
                    }
                    Wire::Stop | Wire::Pause => {
                        if let Some(id) = self.stop(matches!(message, Wire::Pause))? {
                            pipe.send(Wire::Stopped(id))?;
                        }
                    }
                    Wire::Reconciled(version) if welcome && self.child.is_none() => {
                        self.latch = Latch::Stopped(version);
                        save(&self.path, &self.latch)?;
                        self.reconciled = Some(version);
                        self.tray.status("Paused");
                    }
                    _ => return Err(io::ErrorKind::InvalidData.into()),
                }
            }
            thread::sleep(TICK);
        }
        Ok(())
    }

    fn run(mut self) {
        while !self.tray.quit.load(Acquire) {
            if self.tray.visible.load(Acquire)
                && let Ok(session) = process_session(std::process::id())
                && lock_state(session).is_ok()
            {
                let _ = self.connected(session);
            }
            self.tray.clear();
            self.reconciled = None;
            self.sources = None;
            let stopped = self.stop(self.tray.stop.swap(false, AcqRel));
            self.tray.status(if stopped.is_ok() {
                "Service offline · capture off"
            } else {
                "Stop unconfirmed"
            });
            if stopped.is_err() {
                self.latch = Latch::Unknown;
            }
            for _ in 0..50 {
                if self.tray.quit.load(Acquire) {
                    break;
                }
                if self.tray.stop.swap(false, AcqRel) && self.stop(true).is_err() {
                    self.tray.status("Stop unconfirmed");
                }
                thread::sleep(TICK);
            }
        }
        self.tray.drained.store(true, Release);
    }
}

pub fn agent() -> io::Result<()> {
    let config = Install::load()?;
    secure_self(&config.owner_sid, &config.service_sid, true)?;
    let path = latch_path(&config.owner_sid)?;
    let latch = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let tray = Arc::new(tray::Tray::default());
    let hostname = config.hostname.clone();
    let worker = Agent {
        config,
        tray: tray.clone(),
        boot: nonce()?,
        path,
        latch,
        reconciled: None,
        child: None,
        sources: None,
    };
    let guard = thread::spawn(move || worker.run());
    let result = tray::run(tray.clone(), &hostname);
    tray.quit.store(true, Release);
    guard
        .join()
        .map_err(|_| io::Error::other("guard stopped"))?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_progress_never_extends_or_revives_expired_ingress() {
        let deadline = AtomicU64::new(4000);
        assert!(!publish_progress(&deadline, 2000, 5000, 1800, 1800).unwrap());
        assert!(!publish_progress(&deadline, 3900, 5000, 1800, 2100).unwrap());
        assert_eq!(deadline.load(Acquire), 4000);
        assert!(publish_progress(&deadline, 4000, 5000, 1800, 3999).is_err());
        assert_eq!(deadline.load(Acquire), 4000);
        let deadline = AtomicU64::new(4000);
        assert!(publish_progress(&deadline, 2100, 5000, 1800, 1900).unwrap());
        assert_eq!(deadline.load(Acquire), 4900);
        assert!(publish_progress(&deadline, 3200, 6000, 1900, 3100).unwrap());
        assert_eq!(deadline.load(Acquire), 6000);
    }

    #[test]
    fn only_the_surviving_guard_retries_a_cleanly_failed_launch() {
        let boot = [1; 16];
        let mut agent = Agent {
            config: Install {
                owner_sid: String::new(),
                service_sid: String::new(),
                hostname: String::new(),
            },
            tray: Arc::new(tray::Tray::default()),
            boot,
            path: PathBuf::from("invalid\0path\\stop.json"),
            latch: Latch::Allowed(5).begin(5, false, None, boot).unwrap(),
            reconciled: None,
            child: None,
            sources: None,
        };
        assert!(save(&agent.path, &agent.latch).is_err());
        assert!(agent.restore_permission());
        assert_eq!(agent.latch, Latch::Allowed(5));
        assert!(agent.launch(1, 5, false, false, "").is_err());
        assert!(agent.restore_permission());
        assert_eq!(agent.latch, Latch::Allowed(5));
        for marker in [
            Latch::Unknown,
            Latch::Stopped(5),
            Latch::Active {
                policy: 5,
                boot: [2; 16],
            },
        ] {
            agent.latch = marker;
            assert!(!agent.restore_permission());
            assert!(agent.latch.rearm());
        }
        agent.latch = Latch::Active { policy: 5, boot };
        agent.tray.stop.store(true, Release);
        assert!(!agent.restore_permission());
        assert!(agent.latch.rearm());
    }
}
