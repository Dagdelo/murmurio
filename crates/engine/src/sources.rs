use crate::{capture::Target, sessions};
use anyhow::{Result, ensure};
use murmurio_protocol::{Language, Source, SourceKind};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};
use windows::{
    Win32::{
        Foundation::{FILETIME, HANDLE, LUID, WAIT_TIMEOUT},
        Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_STATISTICS, TokenStatistics},
        System::{RemoteDesktop::ProcessIdToSessionId, Threading::*},
    },
    core::{Owned, PWSTR},
};

#[derive(Clone, Debug, PartialEq)]
pub enum Endpoint {
    Mic(String),
    Process { pid: u32, created: u64 },
}

impl Endpoint {
    pub fn target(&self) -> Target {
        match self {
            Self::Mic(_) => Target::Mic,
            Self::Process { pid, .. } => Target::App { pid: *pid },
        }
    }

    pub fn bind(&self, source: &Source) -> Result<Option<Owner>> {
        match self {
            Self::Mic(id) => {
                ensure!(id == &mic_id()?, "default microphone changed");
                Ok(None)
            }
            Self::Process { pid, created } => {
                let owner = Owner::open(*pid, *created)?;
                ensure!(
                    owner.source.id == source.id && owner.source.name == source.name,
                    "process identity changed"
                );
                Ok(Some(owner))
            }
        }
    }
}

fn logon(process: HANDLE) -> Result<LUID> {
    let mut token = HANDLE::default();
    let mut details = TOKEN_STATISTICS::default();
    let mut size = 0;
    unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut token)?;
        let token = Owned::new(token);
        GetTokenInformation(
            *token,
            TokenStatistics,
            Some((&raw mut details).cast()),
            size_of::<TOKEN_STATISTICS>() as u32,
            &mut size,
        )?;
    }
    Ok(details.AuthenticationId)
}

pub struct Owner {
    handle: Owned<HANDLE>,
    source: Source,
}

impl Owner {
    fn open(pid: u32, created: u64) -> Result<Self> {
        let mut path = vec![0u16; 32768];
        let mut len = path.len() as u32;
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let mut current = 0;
        let mut target = 0;
        let handle = unsafe {
            ProcessIdToSessionId(GetCurrentProcessId(), &mut current)?;
            ProcessIdToSessionId(pid, &mut target)?;
            ensure!(target == current && current != 0, "wrong Windows session");
            let h = Owned::new(OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )?);
            ensure!(logon(*h)? == logon(GetCurrentProcess())?, "wrong logon");
            GetProcessTimes(*h, &mut creation, &mut exit, &mut kernel, &mut user)?;
            ensure!(
                (u64::from(creation.dwHighDateTime) << 32 | u64::from(creation.dwLowDateTime))
                    == created,
                "process has been replaced"
            );
            QueryFullProcessImageNameW(
                *h,
                PROCESS_NAME_FORMAT(0),
                PWSTR(path.as_mut_ptr()),
                &mut len,
            )?;
            h
        };
        let full = String::from_utf16(&path[..len as usize])?;
        let name = Path::new(&full)
            .file_name()
            .and_then(|x| x.to_str())
            .unwrap_or_default();
        ensure!(
            !name.to_ascii_lowercase().starts_with("murmurio-"),
            "excluded application"
        );
        let id = format!(
            "app:{}",
            murmurio_protocol::hex(&Sha256::digest(full.as_bytes()))
        );
        let source = Source {
            id,
            name: name.to_owned(),
            kind: SourceKind::App,
            language: Language::Pt,
        };
        source.validate()?;
        Ok(Self { handle, source })
    }
    pub fn alive(&self) -> bool {
        unsafe { WaitForSingleObject(*self.handle, 0) == WAIT_TIMEOUT }
    }
}

fn mic_id() -> Result<String> {
    Ok(wasapi::DeviceEnumerator::new()?
        .get_default_device(wasapi::Direction::Capture)?
        .get_id()?)
}

// A single executable path can own several unrelated roots. Never guess which
// root the owner selected or open multiple copies of the same tree.
pub type Devices = BTreeMap<String, (Source, Endpoint)>;

pub fn available(selected: Option<&[Source]>) -> Devices {
    let mut sources = BTreeMap::new();
    if let Ok(device) = mic_id() {
        sources.insert(
            "mic".to_string(),
            (Source::microphone(), Endpoint::Mic(device)),
        );
    }
    let (Ok(pids), Ok(table)) = (sessions::individual_pids(), sessions::process_table()) else {
        return sources;
    };
    let mut candidates = BTreeMap::new();
    for pid in pids {
        let Some(created) = table.get(&pid).and_then(|p| p.created) else {
            continue;
        };
        let Ok(owner) = Owner::open(pid, created) else {
            continue;
        };
        if selected.is_some_and(|list| {
            !list
                .iter()
                .any(|s| s.id == owner.source.id && s.name == owner.source.name)
        }) {
            continue;
        }
        candidates.insert(pid, (owner.source, created));
    }
    let chosen = candidates.keys().copied().collect();
    let roots: Vec<_> = if selected.is_some() {
        sessions::disjoint_roots(&chosen, &table)
    } else {
        // Expose independently selectable children even if another application
        // owns their ancestor. Collapse same-executable session trees first.
        let mut groups = BTreeMap::new();
        for (&pid, (source, _)) in &candidates {
            groups
                .entry(&source.id)
                .or_insert_with(std::collections::HashSet::new)
                .insert(pid);
        }
        groups
            .values()
            .flat_map(|group| sessions::tree_roots(group, &table))
            .map(|a| a.pid)
            .collect()
    };
    let mut ambiguous = Vec::new();
    for pid in roots {
        let Some((source, created)) = candidates.remove(&pid) else {
            continue;
        };
        let key = source.id.clone();
        if sources
            .insert(key.clone(), (source, Endpoint::Process { pid, created }))
            .is_some()
        {
            ambiguous.push(key);
        }
    }
    for key in ambiguous {
        sources.remove(&key);
    }
    sources
}
