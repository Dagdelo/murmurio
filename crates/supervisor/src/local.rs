//! In-process transport exclusively for the interactive test launcher.
use super::*;
use std::sync::mpsc::sync_channel;

pub struct Session {
    pub control: SyncSender<Vec<u8>>,
    pub reports: Receiver<Vec<u8>>,
    pub faults: Receiver<Vec<u8>>,
    permission: Permission,
    progress: Arc<AtomicU64>,
}

impl Session {
    pub fn open(generation: u64) -> io::Result<(Self, Engine)> {
        if !unlocked_console() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let (control, rx) = sync_channel(32);
        let (send_data, reports) = sync_channel(8);
        let (send_control, faults) = sync_channel(8);
        let pulse = Arc::new(AtomicU64::new(now()));
        let permission = Permission {
            deadline: Arc::new(AtomicU64::new(now() + 3000)),
            locked: Arc::new(AtomicBool::new(false)),
            lock_capture: false,
        };
        let session = Self {
            control,
            reports,
            faults,
            permission: permission.clone(),
            progress: pulse.clone(),
        };
        Ok((
            session,
            Engine {
                generation,
                control: rx,
                data: sync_channel(1).1,
                send_control,
                send_data,
                pulse,
                permission,
            },
        ))
    }
    pub fn renew(&self) -> bool {
        let at = now();
        let until = self.progress.load(Ordering::Acquire) + 3000;
        if !self.permission.valid() || at >= until || !unlocked_console() {
            self.stop();
            return false;
        }
        self.permission.deadline.store(until, Ordering::Release);
        true
    }
    pub fn stop(&self) {
        self.permission.locked.store(true, Ordering::Release);
        self.permission.deadline.store(0, Ordering::Release);
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

#[test]
#[ignore = "requires an unlocked Windows console"]
fn local_stop_revokes_all_readers_and_cannot_be_renewed() -> io::Result<()> {
    let (session, engine) = Session::open(1)?;
    let reader = engine.read_permission();
    engine.pulse();
    assert!(session.renew() && reader.valid());
    session.stop();
    assert!(!session.renew() && !reader.valid() && !engine.valid());
    let (session, engine) = Session::open(2)?;
    drop(session);
    assert!(!engine.valid());
    Ok(())
}
