//! Which processes own audio sessions, reduced to process-tree roots so loopback never captures a tree twice.
use std::collections::{HashMap, HashSet};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::core::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub pid: u32,
    /// Executable file name only, for example `chrome.exe`. Never a path or window title.
    pub exe: String,
}

/// Session-owning processes on every active render device, minus pid 0 and this process.
/// The caller must have initialised COM on this thread.
pub fn session_pids() -> Result<HashSet<u32>> {
    let me = std::process::id();
    let mut pids = HashSet::new();
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..devices.GetCount()? {
            let mgr: IAudioSessionManager2 = devices.Item(i)?.Activate(CLSCTX_ALL, None)?;
            let sessions = mgr.GetSessionEnumerator()?;
            for j in 0..sessions.GetCount()? {
                let ctl2: IAudioSessionControl2 = sessions.GetSession(j)?.cast()?;
                // Expired sessions belong to processes that have gone; skip them.
                if ctl2.GetState()? == AudioSessionStateExpired {
                    continue;
                }
                let pid = ctl2.GetProcessId().unwrap_or(0);
                if pid != 0 && pid != me {
                    pids.insert(pid);
                }
            }
        }
    }
    Ok(pids)
}

/// pid -> (parent pid, exe name) for every running process.
pub fn process_table() -> Result<HashMap<u32, (u32, String)>> {
    let mut table = HashMap::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?;
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            table.insert(e.th32ProcessID, (e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..len])));
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    Ok(table)
}

/// Keep only session pids with no session-owning ancestor: loopback with INCLUDE_TARGET_PROCESS_TREE on the
/// ancestor already captures them.
pub fn tree_roots(pids: &HashSet<u32>, table: &HashMap<u32, (u32, String)>) -> Vec<App> {
    let mut roots: Vec<App> = pids
        .iter()
        .filter(|&&pid| !has_ancestor_in(pid, pids, table))
        .map(|&pid| App { pid, exe: table.get(&pid).map(|(_, e)| e.clone()).unwrap_or_else(|| "?".into()) })
        .collect();
    roots.sort_by_key(|a| a.pid);
    roots
}

fn has_ancestor_in(pid: u32, set: &HashSet<u32>, table: &HashMap<u32, (u32, String)>) -> bool {
    let mut cur = pid;
    // Parent pids can be reused by unrelated processes and form cycles; bound the walk.
    for _ in 0..64 {
        let Some(&(parent, _)) = table.get(&cur) else { return false };
        if parent == 0 || parent == cur || parent == pid {
            return false;
        }
        if set.contains(&parent) {
            return true;
        }
        cur = parent;
    }
    false
}

/// Ensures COM is initialised (multithreaded) on the calling thread.
pub fn init_com() -> Result<()> {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_of_a_session_owner_is_not_a_root() {
        // 10 explorer -> 20 chrome (browser) -> 30 chrome (audio service); 40 discord, parent 10.
        let table: HashMap<u32, (u32, String)> = [
            (10, (1, "explorer.exe".into())),
            (20, (10, "chrome.exe".into())),
            (30, (20, "chrome.exe".into())),
            (40, (10, "Discord.exe".into())),
        ]
        .into();
        let pids: HashSet<u32> = [20, 30, 40].into();
        let roots = tree_roots(&pids, &table);
        assert_eq!(roots.iter().map(|a| a.pid).collect::<Vec<_>>(), vec![20, 40]);
        assert_eq!(roots[0].exe, "chrome.exe");
    }

    #[test]
    fn parent_cycle_terminates() {
        let table: HashMap<u32, (u32, String)> = [(5, (6, "a".into())), (6, (5, "b".into()))].into();
        let pids: HashSet<u32> = [5].into();
        assert_eq!(tree_roots(&pids, &table).len(), 1);
    }
}
