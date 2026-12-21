use crate::clipboard::CopyFormat;
use anyhow::{Result, ensure};
use murmurio_protocol::{Glossary, Settings};
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, path::Path};

const MAX_POLICY: usize = 128 * 1024;

/// Listening requires both a committed policy and the owner agent's local latch.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub version: u64,
    pub settings: Settings,
    #[serde(default, skip_serializing_if = "CopyFormat::is_default")]
    pub copy_format: CopyFormat,
    #[serde(default, skip_serializing_if = "Glossary::is_empty")]
    pub glossary: Glossary,
    pub listening: bool,
    // Disabling new clips never silently purges previously recorded speech.
    pub retained_audio_days: u32,
    pub store_generation: String,
}

impl Policy {
    pub fn open(directory: &Path, generation: String) -> Result<Self> {
        let path = directory.join("policy.json");
        if !path.try_exists()? {
            let policy = Self {
                version: 1,
                settings: Settings::default(),
                copy_format: CopyFormat::default(),
                glossary: Glossary::default(),
                listening: false,
                retained_audio_days: 30,
                store_generation: generation,
            };
            policy.save(directory)?;
            return Ok(policy);
        }
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= MAX_POLICY as u64,
            "invalid policy"
        );
        let mut policy: Self = serde_json::from_slice(&fs::read(path)?)?;
        ensure!(
            policy.store_generation == generation
                && policy.version > 0
                && matches!(policy.retained_audio_days, 1 | 7 | 30),
            "invalid policy state"
        );
        policy.settings.validate()?;
        policy.copy_format.normalize()?;
        policy.glossary.normalize()?;
        // A failed restrictive write must never become an implicit start after reboot.
        if directory.join("pause.pending").try_exists()? {
            policy.listening = false;
            policy.version += 1;
            policy.save(directory)?;
        }
        Ok(policy)
    }

    pub fn save(&self, directory: &Path) -> Result<()> {
        let bytes = serde_json::to_vec(self)?;
        ensure!(bytes.len() <= MAX_POLICY, "policy too large");
        let intent = directory.join("pause.pending");
        if !self.listening {
            let marker = fs::File::options()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&intent)?;
            marker.sync_all()?;
        } else {
            ensure!(!intent.try_exists()?, "pause recovery needed");
        }
        let dest = directory.join("policy.json");
        let temp = directory.join(format!("policy-{}.tmp", crate::random_id()?));
        let mut file = fs::File::create_new(&temp)?;
        let saved = (|| -> Result<()> {
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            replace(&temp, &dest)?;
            if !self.listening {
                fs::remove_file(&intent)?;
            }
            #[cfg(unix)]
            fs::File::open(directory)?.sync_all()?;
            Ok(())
        })();
        if saved.is_err() {
            let _ = fs::remove_file(temp);
        }
        saved
    }
}

#[cfg(not(windows))]
fn replace(temp: &Path, dest: &Path) -> std::io::Result<()> {
    fs::rename(temp, dest)
}

#[cfg(windows)]
fn replace(temp: &Path, dest: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    if unsafe {
        MoveFileExW(
            wide(temp).as_ptr(),
            wide(dest).as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_copy_format_preserves_legacy_policies() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        Policy::open(tmp.path(), "store".into())?;
        let bytes = fs::read(tmp.path().join("policy.json"))?;
        let legacy: serde_json::Value = serde_json::from_slice(&bytes)?;
        assert!(legacy.get("copy_format").is_none());
        assert!(legacy.get("glossary").is_none());
        let policy = Policy::open(tmp.path(), "store".into())?;
        assert!(policy.copy_format.is_default());
        Ok(())
    }

    #[test]
    fn startup_cannot_override_a_failed_stop() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut policy = Policy::open(tmp.path(), "store".into())?;
        assert!(!policy.listening);
        policy.listening = true;
        policy.save(tmp.path())?;
        fs::File::create_new(tmp.path().join("pause.pending"))?;
        assert!(!Policy::open(tmp.path(), "store".into())?.listening);
        assert!(Policy::open(tmp.path(), "other".into()).is_err());
        Ok(())
    }
}
