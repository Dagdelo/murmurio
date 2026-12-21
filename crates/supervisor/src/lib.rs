//! Session 0 and owner processes exchange only generation-scoped messages.
//! Each pipe has one authenticated peer. Data backpressure never delays Stop.
use std::io;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{Receiver, SyncSender},
};

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::{Worker, agent, connect_engine, dispatch, spawn_worker, unlocked_console};
#[cfg(any(windows, test))]
mod protocol;

#[derive(Debug)]
pub enum Event {
    Shutdown,
    Session {
        session: u32,
        locked: bool,
        rearm: bool,
        access_epoch: u64,
    },
    Offline,
    OpenDashboard,
    Stop,
    Sources(Vec<u8>),
    EngineReady(u64),
    EngineStopped(u64),
    StopUnconfirmed,
    Control(u64, Vec<u8>),
}

pub enum Command {
    Pair(String),
    Discover,
    Start {
        generation: u64,
        policy: u64,
        explicit: bool,
        summary: String,
        lock_capture: bool,
    },
    Stop,
    Pause,
    Reconciled(u64),
    Control(u64, Vec<u8>),
    Data(u64, Vec<u8>),
}

pub struct Service {
    pub events: Receiver<Event>,
    pub commands: SyncSender<Command>,
    pub data: Receiver<(u64, Vec<u8>)>,
    startup: SyncSender<()>,
    admission: Arc<Admission>,
    #[cfg(windows)]
    access: std::sync::Weak<Mutex<win::Access>>,
    pulse: Arc<AtomicU64>,
}

#[derive(Default)]
struct Admission(Mutex<Option<(u64, u64, bool)>>);

impl Admission {
    fn allows(&self, generation: u64, at: u64, eligible: impl FnOnce(bool) -> bool) -> bool {
        self.0.lock().is_ok_and(|lease| {
            lease.is_some_and(|(id, deadline, lock_capture)| {
                id == generation && at < deadline && eligible(lock_capture)
            })
        })
    }
}

impl Service {
    pub fn ready(&self) -> io::Result<()> {
        self.startup
            .try_send(())
            .map_err(|_| io::Error::other("service startup already settled"))
    }

    pub fn access_epoch(&self) -> Option<u64> {
        #[cfg(windows)]
        {
            self.access.upgrade()?.lock().ok()?.current()
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    pub fn admits(&self, generation: u64) -> bool {
        #[cfg(windows)]
        let eligible = win::admissible;
        #[cfg(not(windows))]
        let eligible = |_| false;
        self.admission.allows(generation, now(), eligible)
    }

    pub fn pulse(&self) {
        self.pulse.store(now(), Ordering::Release);
    }
}

pub struct Engine {
    pub generation: u64,
    pub control: Receiver<Vec<u8>>,
    pub data: Receiver<Vec<u8>>,
    pub send_control: SyncSender<Vec<u8>>,
    pub send_data: SyncSender<Vec<u8>>,
    pulse: Arc<AtomicU64>,
    permission: Permission,
}

#[cfg(all(windows, feature = "local"))]
pub mod local;

#[derive(Clone)]
pub struct Permission {
    deadline: Arc<AtomicU64>,
    locked: Arc<AtomicBool>,
    lock_capture: bool,
}

impl Permission {
    pub fn can_attribute(&self) -> bool {
        self.valid() && !self.locked.load(Ordering::Acquire)
    }

    pub fn valid(&self) -> bool {
        self.valid_at(now())
    }

    fn valid_at(&self, at: u64) -> bool {
        (self.lock_capture || !self.locked.load(Ordering::Acquire))
            && at < self.deadline.load(Ordering::Acquire)
    }
}

impl Engine {
    pub fn read_permission(&self) -> Permission {
        self.permission.clone()
    }

    pub fn pulse(&self) {
        self.pulse.store(now(), Ordering::Release);
    }

    pub fn valid(&self) -> bool {
        self.permission.valid()
    }

    pub fn locked(&self) -> bool {
        self.permission.locked.load(Ordering::Acquire)
    }
}

#[cfg(windows)]
fn now() -> u64 {
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

#[cfg(not(windows))]
fn now() -> u64 {
    u64::MAX
}

#[cfg(not(windows))]
fn unsupported<T>() -> io::Result<T> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

#[cfg(not(windows))]
pub fn agent() -> io::Result<()> {
    unsupported()
}

#[cfg(not(windows))]
pub fn connect_engine() -> io::Result<Engine> {
    unsupported()
}

#[cfg(not(windows))]
pub fn dispatch(_: fn(Service) -> io::Result<()>) -> io::Result<()> {
    unsupported()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queued_audio_requires_live_matching_generation() {
        let gate = Admission::default();
        assert!(!gate.allows(3, 10, |_| true));
        *gate.0.lock().unwrap() = Some((3, 20, false));
        assert!(gate.allows(3, 19, |_| true));
        assert!(!gate.allows(3, 20, |_| true));
        assert!(!gate.allows(2, 19, |_| true));
        assert!(!gate.allows(3, 19, |allow_lock| allow_lock));
        *gate.0.lock().unwrap() = None;
        assert!(!gate.allows(3, 19, |_| true));
    }

    #[test]
    fn reader_clones_observe_lock_expiry_and_revocation() {
        let permission = Permission {
            deadline: Arc::new(AtomicU64::new(20)),
            locked: Arc::new(AtomicBool::new(false)),
            lock_capture: false,
        };
        let reader = permission.clone();
        assert!(reader.valid_at(19));
        assert!(!reader.valid_at(20));
        permission.locked.store(true, Ordering::Release);
        assert!(!reader.valid_at(19));
        let continuous = Permission {
            lock_capture: true,
            ..reader
        };
        assert!(continuous.valid_at(19));
        permission.deadline.store(0, Ordering::Release);
        assert!(!continuous.valid_at(19));
    }
}
