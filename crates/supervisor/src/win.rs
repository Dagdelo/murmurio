use super::{Admission, Command, Engine, Event, Permission, Service, now, protocol::*};
use std::{
    fs::File,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::*},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::{Pipes::*, RemoteDesktop::*, Services::*, Threading::*},
};

mod client;
mod identity;
mod job;
mod pipe;
mod service;
mod tray;

pub use client::{agent, connect_engine};
use identity::*;
pub use job::{Worker, spawn_worker};
use pipe::{CONTROL, DATA, GUARD, Pipe};
pub use service::dispatch;
pub(super) use service::{Access, admissible};

pub fn unlocked_console() -> bool {
    process_session(std::process::id())
        .and_then(lock_state)
        .is_ok_and(|locked| !locked)
}

const SERVICE: &str = "MurmurIO";
const TICK: Duration = Duration::from_millis(10);

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Install {
    owner_sid: String,
    service_sid: String,
    hostname: String,
}

impl Install {
    fn load() -> io::Result<Self> {
        let config: Self = serde_json::from_slice(&std::fs::read(sibling("install.json")?)?)?;
        let host = config
            .hostname
            .strip_prefix("murmurio-")
            .and_then(|h| h.strip_suffix(".localhost"));
        require(host.is_some_and(|s| {
            s.len() == 32
                && s.bytes()
                    .all(|v| v.is_ascii_hexdigit() && !v.is_ascii_uppercase())
        }))?;
        require([&config.owner_sid, &config.service_sid].iter().all(|s| {
            s.starts_with("S-1-") && s[4..].bytes().all(|v| v.is_ascii_digit() || v == b'-')
        }))?;
        Ok(config)
    }
}

fn sibling(name: &str) -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(name))
}

fn nonce() -> io::Result<Nonce> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("OS randomness unavailable"))?;
    Ok(bytes)
}

fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}

fn enqueue<T>(sender: &SyncSender<T>, msg: T) -> io::Result<()> {
    sender
        .try_send(msg)
        .map_err(|_| io::Error::other("supervisor channel stalled"))
}
