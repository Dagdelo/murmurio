//! One snapshot in a disposable worker. UIA labels are hints, never capture policy.
use crate::{sessions, sources::Endpoint};
use murmurio_protocol::{Source, SourceKind, hex};
use murmurio_supervisor::unlocked_console;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fmt};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM},
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            Variant::{VariantGetElementCount, VariantToInt32Array},
        },
        UI::{Accessibility::*, WindowsAndMessaging::*},
    },
    core::{BOOL, Interface},
};

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Observation {
    Unknown,
    Mixed,
    Single { identity: String, title: String },
}

impl fmt::Debug for Observation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unknown => "Unknown",
            Self::Mixed => "Mixed",
            Self::Single { .. } => "Single",
        })
    }
}

pub fn observe(source: &Source, pid: u32, created: u64) -> Observation {
    snapshot(source, pid, created).unwrap_or(Observation::Unknown)
}

fn snapshot(source: &Source, pid: u32, created: u64) -> Option<Observation> {
    if source.kind != SourceKind::App || !is_chrome(&source.name) || !unlocked_console() {
        return None;
    }
    let audio = Endpoint::Process { pid, created }.bind(source).ok()??;
    let (root, started) = browser(&sessions::process_table().ok()?, pid, created)?;
    let owner = Endpoint::Process {
        pid: root,
        created: started,
    }
    .bind(source)
    .ok()??;
    let _com = sessions::init_com().ok()?;
    let window = browser_window(root)?;
    if !audio.alive() || !owner.alive() || !unlocked_console() {
        return None;
    }
    let result = read_strip(root, started, window)?;
    (browser_window(root)? == window && audio.alive() && owner.alive() && unlocked_console())
        .then_some(result)
}

fn is_chrome(name: &str) -> bool {
    name.eq_ignore_ascii_case("chrome.exe")
}

// Only Chrome itself or its direct audio-service child. Reject a second instance
// or an uncertain edge, including a parent PID reused after the child started.
fn browser(table: &HashMap<u32, sessions::Proc>, pid: u32, created: u64) -> Option<(u32, u64)> {
    let audio = table.get(&pid)?;
    if !is_chrome(&audio.exe) || audio.created != Some(created) {
        return None;
    }
    let mut roots = table.iter().filter(|(_, p)| {
        is_chrome(&p.exe)
            && !table
                .get(&p.parent)
                .is_some_and(|parent| is_chrome(&parent.exe))
    });
    let (&root, process) = roots.next()?;
    let started = process.created?;
    if roots.next().is_some() || (pid != root && (audio.parent != root || started >= created)) {
        return None;
    }
    Some((root, started))
}

fn browser_window(root: u32) -> Option<HWND> {
    unsafe extern "system" fn visit(window: HWND, data: LPARAM) -> BOOL {
        // EnumWindows is synchronous and borrows the state for this call only.
        unsafe {
            let (root, found) = &mut *(data.0 as *mut (u32, Option<HWND>));
            let mut pid = 0;
            GetWindowThreadProcessId(window, Some(&mut pid));
            if pid == *root {
                let mut class = [0; 64];
                let len = GetClassNameW(window, &mut class) as usize;
                if len == 0 {
                    return BOOL(0);
                }
                if class[..len]
                    .iter()
                    .copied()
                    .eq("Chrome_WidgetWin_1".encode_utf16())
                    && (found.replace(window).is_some() || !IsWindowVisible(window).as_bool())
                {
                    return BOOL(0);
                }
            }
            BOOL(1)
        }
    }
    let mut state: (u32, Option<HWND>) = (root, None);
    unsafe { EnumWindows(Some(visit), LPARAM((&raw mut state) as isize)).ok()? };
    state.1
}

fn read_strip(pid: u32, started: u64, window: HWND) -> Option<Observation> {
    unsafe {
        let ui: IUIAutomation =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
        let root = ui.ElementFromHandle(window).ok()?;
        if root.CurrentProcessId().ok()? as u32 != pid
            || root.CurrentNativeWindowHandle().ok()? != window
        {
            return None;
        }
        let all = ui.CreateTrueCondition().ok()?;
        let cache = ui.CreateCacheRequest().ok()?;
        for property in [
            UIA_ProcessIdPropertyId,
            UIA_ControlTypePropertyId,
            UIA_ClassNamePropertyId,
        ] {
            cache.AddProperty(property).ok()?;
        }
        // Walk children explicitly so the document tree is never searched for tabs.
        let mut stack = vec![(root, false)];
        let mut budget = 512;
        let mut found_strip = false;
        let mut positions = Vec::new();
        let mut result = Observation::Unknown;
        while let Some((parent, inside)) = stack.pop() {
            let children = parent
                .FindAllBuildCache(TreeScope_Children, &all, &cache)
                .ok()?;
            let count = children.Length().ok()?;
            if !(0..=budget).contains(&count) {
                return None;
            }
            budget -= count;
            for i in 0..count {
                let child = children.GetElement(i).ok()?;
                let kind = child.CachedControlType().ok()?;
                if kind == UIA_DocumentControlTypeId {
                    continue;
                }
                if child.CachedProcessId().ok()? as u32 != pid {
                    return None;
                }
                let class = child.CachedClassName().ok()?;
                if class.len() > 128 {
                    return None;
                }
                let class = String::from_utf16(&class).ok()?;
                if kind == UIA_TabControlTypeId && class == "TabContainer" {
                    if found_strip {
                        return None;
                    }
                    found_strip = true;
                    stack.push((child, true));
                } else if kind == UIA_TabItemControlTypeId {
                    if !inside || class != "Tab" {
                        return None;
                    }
                    let tab = child.cast::<IUIAutomationElement4>().ok()?;
                    positions.push((
                        tab.CurrentPositionInSet().ok()?,
                        tab.CurrentSizeOfSet().ok()?,
                    ));
                    let culture = child.CurrentCulture().ok()?;
                    let name = child.CurrentName().ok()?;
                    if name.len() > 300 {
                        return None;
                    }
                    let name = String::from_utf16(&name).ok()?;
                    result.record(culture, &name, || runtime_id(&child, started))?;
                } else if kind != UIA_ButtonControlTypeId
                    && kind != UIA_TextControlTypeId
                    && class != "WebView"
                    && class != "Chrome_RenderWidgetHostHWND"
                {
                    stack.push((child, inside));
                }
            }
        }
        complete(&mut positions).then_some(result)
    }
}

// A missing or stale tab could conceal a second playing marker.
fn complete(positions: &mut [(i32, i32)]) -> bool {
    positions.sort_unstable();
    !positions.is_empty()
        && positions
            .iter()
            .enumerate()
            .all(|(i, &(pos, size))| pos == i as i32 + 1 && size == positions.len() as i32)
}

fn runtime_id(tab: &IUIAutomationElement, started: u64) -> Option<String> {
    let mut values = [0; 32];
    let mut count = 0;
    unsafe {
        let id = tab.GetCurrentPropertyValue(UIA_RuntimeIdPropertyId).ok()?;
        let len = VariantGetElementCount(&id);
        if !(2..=32).contains(&len) {
            return None;
        }
        VariantToInt32Array(&id, &mut values, &mut count).ok()?;
        if count != len {
            return None;
        }
    }
    let mut hash = Sha256::new();
    hash.update(started.to_le_bytes());
    for value in &values[..count as usize] {
        hash.update(value.to_le_bytes());
    }
    Some(hex(&hash.finalize()))
}

impl Observation {
    fn record(
        &mut self,
        culture: i32,
        name: &str,
        identity: impl FnOnce() -> Option<String>,
    ) -> Option<()> {
        // Chromium IDS_TAB_AX_LABEL_AUDIO_PLAYING_FORMAT, en-US and pt-BR.
        const EN: &str = " - Audio playing";
        const PT: &str = " - Reprodução de áudio";
        let marker = match culture {
            0x0409 => EN,
            0x0416 => PT,
            _ => return None,
        };
        if name.trim().is_empty() || name.chars().any(char::is_control) {
            return None;
        }
        let title = name.strip_suffix(marker);
        let base = title.unwrap_or(name);
        if base.contains(EN) || base.contains(PT) {
            return None;
        }
        if let Some(title) = title {
            if title.trim().is_empty() || title.len() > 256 {
                return None;
            }
            *self = match self {
                Self::Unknown => Self::Single {
                    identity: identity()?,
                    title: title.to_owned(),
                },
                _ => Self::Mixed,
            };
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_locales_return_private_titles_only_for_one_marker() {
        for (locale, name) in [
            (0x0409, "Demo - Audio playing"),
            (0x0416, "Demo - Reprodução de áudio"),
        ] {
            let mut result = Observation::Unknown;
            result.record(locale, "Quiet", || unreachable!()).unwrap();
            assert!(matches!(result, Observation::Unknown));
            result
                .record(locale, name, || Some("first".into()))
                .unwrap();
            assert!(
                matches!(&result, Observation::Single { identity, title } if identity == "first" && title == "Demo")
            );
            assert_eq!(format!("{result:?}"), "Single");
            result
                .record(locale, name, || Some("second".into()))
                .unwrap();
            assert!(matches!(result, Observation::Mixed));
        }
    }

    #[test]
    fn reject_unrecognized_or_stale_data_even_after_a_match() {
        for (locale, name) in [
            (0x0407, "Test - Audio playing"),
            (0x0416, "Test - Audio playing"),
            (0x0409, "Test - Audio playing - Audio playing"),
            (0x0409, "Test - Audio playing extra"),
            (0x0409, " - Audio playing"),
            (0x0409, "Test\0 - Audio playing"),
            (0x0409, &format!("{} - Audio playing", "á".repeat(129))),
        ] {
            let mut result = Observation::Unknown;
            result
                .record(0x0409, "Demo - Audio playing", || Some("id".into()))
                .unwrap();
            assert!(result.record(locale, name, || Some("id".into())).is_none());
        }
        assert!(
            Observation::Unknown
                .record(0x0409, "Demo - Audio playing", || None)
                .is_none()
        );
        assert!(complete(&mut [(2, 2), (1, 2)]));
        assert!(!complete(&mut [(1, 2)]));
        assert!(!complete(&mut [(1, 2), (1, 2)]));
        assert!(!complete(&mut [(1, 1), (2, 2)]));
    }

    #[test]
    fn require_one_browser_with_a_verified_audio_parent() {
        let chrome = |parent, created| sessions::Proc {
            parent,
            exe: "Chrome.exe".into(),
            created,
        };
        let mut table = HashMap::from([(2, chrome(1, Some(10))), (3, chrome(2, Some(20)))]);
        assert_eq!(browser(&table, 3, 20), Some((2, 10)));
        assert_eq!(browser(&table, 3, 19), None);
        table.insert(4, chrome(1, Some(11)));
        assert_eq!(browser(&table, 3, 20), None);
        table.remove(&4);
        for started in [None, Some(20), Some(21)] {
            table.insert(2, chrome(1, started));
            assert_eq!(browser(&table, 3, 20), None);
        }
    }
}
