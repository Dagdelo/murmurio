//! Which processes own audio sessions, reduced to process-tree roots so loopback never captures a tree twice.
use std::collections::{HashMap, HashSet};
use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Threading::*;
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
    discover(false)
}

pub fn individual_pids() -> Result<HashSet<u32>> {
    discover(true)
}

fn discover(individual_only: bool) -> Result<HashSet<u32>> {
    let me = std::process::id();
    let mut pids = HashSet::new();
    let mut shared = HashSet::new();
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
                // The generated Result<u32> hides AUDCLNT_S_NO_SINGLE_PROCESS.
                let mut pid = 0;
                let status = (ctl2.vtable().GetProcessId)(ctl2.as_raw(), &mut pid);
                if status.is_err() {
                    continue;
                }
                if individual_only && status.0 != 0 {
                    shared.insert(pid);
                    continue;
                }
                if pid != 0 && pid != me {
                    pids.insert(pid);
                }
            }
        }
    }
    pids.retain(|pid| !shared.contains(pid));
    Ok(pids)
}

/// One running process. `created` is its start time (FILETIME ticks), or None when Windows won't tell us.
#[derive(Debug, Clone)]
pub struct Proc {
    pub parent: u32,
    pub exe: String,
    pub created: Option<u64>,
}

/// Every running process by pid.
pub fn process_table() -> Result<HashMap<u32, Proc>> {
    let mut table = HashMap::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?;
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            let proc = Proc {
                parent: e.th32ParentProcessID,
                exe: String::from_utf16_lossy(&e.szExeFile[..len]),
                created: created_at(e.th32ProcessID),
            };
            table.insert(e.th32ProcessID, proc);
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    Ok(table)
}

fn created_at(pid: u32) -> Option<u64> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut c, mut x, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let ok = GetProcessTimes(h, &mut c, &mut x, &mut k, &mut u).is_ok();
        let _ = CloseHandle(h);
        ok.then_some(((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64)
    }
}

/// The real parent of `pid`, or None. Windows keeps a dead parent's pid in the child's entry, and pids get reused, so
/// the edge only counts when the parent provably started before the child. Unknown start times drop the edge: that
/// risks capturing a tree twice, never losing it.
fn parent_of(pid: u32, table: &HashMap<u32, Proc>) -> Option<u32> {
    let child = table.get(&pid)?;
    let parent = table.get(&child.parent)?;
    match (parent.created, child.created) {
        // Strictly earlier: start times are coarse, and a tie must not hide a tree.
        (Some(p), Some(c)) if child.parent != pid && p < c => Some(child.parent),
        _ => None,
    }
}

/// Keep only session pids with no session-owning ancestor: loopback with INCLUDE_TARGET_PROCESS_TREE on the
/// ancestor already captures them.
pub fn tree_roots(pids: &HashSet<u32>, table: &HashMap<u32, Proc>) -> Vec<App> {
    let mut roots: Vec<App> = pids
        .iter()
        .filter(|&&pid| !has_ancestor_in(pid, pids, table))
        .map(|&pid| App { pid, exe: table.get(&pid).map(|p| p.exe.clone()).unwrap_or_else(|| "?".into()) })
        .collect();
    roots.sort_by_key(|a| a.pid);
    roots
}

fn has_ancestor_in(pid: u32, set: &HashSet<u32>, table: &HashMap<u32, Proc>) -> bool {
    let mut cur = pid;
    // Start times strictly order real edges, so this walk can't cycle; the bound is only a backstop.
    for _ in 0..64 {
        match parent_of(cur, table) {
            Some(parent) if set.contains(&parent) => return true,
            Some(parent) => cur = parent,
            None => return false,
        }
    }
    false
}

/// In supervised capture, a possible selected ancestor covers its entire tree.
/// An unavailable creation time cannot disprove overlap. A newer PID can.
pub fn disjoint_roots(pids: &HashSet<u32>, table: &HashMap<u32, Proc>) -> Vec<u32> {
    pids.iter().copied().filter(|pid| {
        let mut current = *pid;
        for _ in 0..64 {
            let Some(child) = table.get(&current) else { return false };
            if child.parent == 0 { return true; }
            let Some(parent) = table.get(&child.parent) else {
                return !pids.contains(&child.parent);
            };
            if let (Some(p), Some(c)) = (parent.created, child.created) && p > c {
                return true;
            }
            if pids.contains(&child.parent) { return false; }
            current = child.parent;
        }
        false
    }).collect()
}

/// COM on the calling thread (multithreaded) until the guard drops. Keep it declared before any COM object.
/// The pointer marker keeps it on its thread, where COM has to be released.
pub struct ComGuard(std::marker::PhantomData<*const ()>);

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

pub fn init_com() -> Result<ComGuard> {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    Ok(ComGuard(std::marker::PhantomData))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(parent: u32, exe: &str, created: Option<u64>) -> Proc {
        Proc { parent, exe: exe.into(), created }
    }

    #[test]
    fn supervised_selection_cannot_open_an_ambiguous_descendant_twice() {
        let mut table: HashMap<u32, Proc> = [
            (10,p(0,"parent",Some(5))),
            (20,p(10,"child",Some(5))),
            (30,p(20,"intermediate",None)),
            (40,p(30,"audio",Some(8))),
            (50,p(10,"unrelated",Some(1))),
        ].into();
        let mut roots=disjoint_roots(&[10,20,40,50].into(),&table);
        roots.sort_unstable();
        assert_eq!(roots,[10,50]);
        assert_eq!(disjoint_roots(&[40].into(),&table),[40]);
        table.get_mut(&10).unwrap().created=Some(9);
        let mut roots=disjoint_roots(&[10,20].into(),&table);
        roots.sort_unstable();
        assert_eq!(roots,[10,20]);
    }

    #[test]
    fn child_of_a_session_owner_is_not_a_root() {
        // 10 explorer -> 20 chrome (browser) -> 30 chrome (audio service); 40 discord, parent 10.
        let table: HashMap<u32, Proc> = [
            (10, p(1, "explorer.exe", Some(1))),
            (20, p(10, "chrome.exe", Some(2))),
            (30, p(20, "chrome.exe", Some(3))),
            (40, p(10, "Discord.exe", Some(4))),
        ]
        .into();
        let roots = tree_roots(&[20, 30, 40].into(), &table);
        assert_eq!(roots.iter().map(|a| a.pid).collect::<Vec<_>>(), vec![20, 40]);
        assert_eq!(roots[0].exe, "chrome.exe");
    }

    #[test]
    fn a_cycle_from_reused_pids_keeps_both() {
        // 5 says its parent is 6 and 6 says its parent is 5: one edge is a reused pid. Neither may hide the other.
        let table: HashMap<u32, Proc> = [(5, p(6, "a", Some(10))), (6, p(5, "b", Some(10)))].into();
        assert_eq!(tree_roots(&[5, 6].into(), &table).len(), 2, "a tie proves nothing, so neither hides the other");
        let table: HashMap<u32, Proc> = [(5, p(6, "a", Some(10))), (6, p(5, "b", Some(20)))].into();
        // Only 6 -> 5 is a real edge (5 started first), so 5 is the root and covers 6.
        assert_eq!(tree_roots(&[5, 6].into(), &table).iter().map(|a| a.pid).collect::<Vec<_>>(), vec![5]);
    }

    #[test]
    fn a_recycled_parent_pid_doesnt_hide_an_unrelated_app() {
        // 50's parent died; pid 60 was reused by a newer session owner. 50 must stay a root.
        let table: HashMap<u32, Proc> = [(50, p(60, "Zoom.exe", Some(5))), (60, p(1, "Spotify.exe", Some(9)))].into();
        assert_eq!(tree_roots(&[50, 60].into(), &table).len(), 2);
    }

    #[test]
    fn unknown_start_times_keep_both() {
        let table: HashMap<u32, Proc> = [(7, p(8, "a", None)), (8, p(1, "b", Some(1)))].into();
        assert_eq!(tree_roots(&[7, 8].into(), &table).len(), 2);
    }
}
