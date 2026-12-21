//! Private messages between the authenticated capture engine and the Windows service.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

mod glossary;
pub use glossary::Glossary;

pub const RATE: usize = 16_000;
pub const MAX_STREAMS: usize = 9;
pub const MAX_TURN: usize = RATE * 16;
pub const MAX_FRAME: usize = 768 * 1024;
pub const MAX_TEXT: usize = 8192;

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(value, "{byte:02x}").unwrap();
    }
    value
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Pt,
    En,
}

impl Language {
    pub fn code(self) -> &'static str {
        match self {
            Self::Pt => "pt",
            Self::En => "en",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    Mic,
    App,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub kind: SourceKind,
    pub language: Language,
}

impl Source {
    pub fn microphone() -> Self {
        Self {
            id: "mic".into(),
            name: "Microphone".into(),
            kind: SourceKind::Mic,
            language: Language::Pt,
        }
    }

    pub fn validate(&self) -> Result<()> {
        match self.kind {
            SourceKind::Mic => ensure!(
                self.id == "mic" && self.name == "Microphone",
                "invalid microphone"
            ),
            SourceKind::App => {
                ensure!(
                    self.id
                        .strip_prefix("app:")
                        .is_some_and(|hash| hash.len() == 64
                            && hash
                                .bytes()
                                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())),
                    "invalid application"
                );
                ensure!(
                    !self.name.is_empty()
                        && self.name.len() <= 260
                        && !self.name.contains(['/', '\\'])
                        && !self.name.chars().any(char::is_control),
                    "invalid source name"
                );
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Model {
    Turbo,
    Small,
    Nemotron,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Device {
    Auto,
    Cuda,
    Gpu,
    Cpu,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Cuda,
    Vulkan,
    Cpu,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub sources: Vec<Source>,
    pub audio_days: u32,
    pub text_days: u32,
    pub model: Model,
    pub device: Device,
    pub lock_capture: bool,
    #[serde(default)]
    pub chrome_titles: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            audio_days: 0,
            text_days: 30,
            model: Model::Turbo,
            device: Device::Cuda,
            lock_capture: true,
            chrome_titles: false,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.model != Model::Nemotron || self.device == Device::Cuda,
            "the Nemotron test requires CUDA"
        );
        ensure!(
            matches!(self.audio_days, 0 | 1 | 7 | 30) && matches!(self.text_days, 1 | 7 | 30),
            "invalid retention"
        );
        ensure!(self.sources.len() <= MAX_STREAMS, "too many sources");
        let mut seen = HashSet::new();
        for source in &self.sources {
            source.validate()?;
            ensure!(seen.insert(&source.id), "duplicate source");
        }
        ensure!(
            self.sources
                .iter()
                .filter(|s| s.kind == SourceKind::App)
                .count()
                < MAX_STREAMS,
            "too many apps"
        );
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Instruction {
    Configure {
        settings: Settings,
        #[serde(default, skip_serializing_if = "Glossary::is_empty")]
        glossary: Glossary,
    },
    Receipt {
        seq: u64,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TurnKey {
    pub slot: u8,
    pub generation: u64,
    pub utterance: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Word {
    pub text: String,
    pub start_ms: u32,
    pub end_ms: u32,
    pub probability: f32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Tab {
    #[default]
    Disabled,
    Unknown,
    Mixed,
    Title {
        title: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Report {
    Ready {
        backend: Backend,
        adapter: String,
    },
    Stream {
        slot: u8,
        generation: u64,
        available: bool,
    },
    Preview {
        key: TurnKey,
        start_ms: i64,
        end_ms: i64,
        text: String,
        revision: i64,
    },
    Discard {
        key: TurnKey,
    },
    Clip {
        key: TurnKey,
        start_ms: i64,
        end_ms: i64,
    },
    Final {
        key: TurnKey,
        start_ms: i64,
        end_ms: i64,
        text: String,
        revision: i64,
        first_text_ms: Option<i64>,
        first_final_ms: Option<i64>,
        #[serde(default)]
        words: Vec<Word>,
        #[serde(default)]
        tab: Tab,
    },
    Timing {
        slot: u8,
        queue_ms: u32,
        decode_ms: u32,
        samples: usize,
        depth: usize,
    },
    Gap {
        slot: u8,
        duration_ms: Option<u64>,
    },
    Coverage {
        slot: u8,
        received: u64,
        elapsed_ms: u64,
    },
    Restart,
    Fault {
        reason: Fault,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fault {
    ModelUnavailable,
    DeviceUnavailable,
    WorkerStalled,
    CaptureLost,
    OutputBlocked,
}

// The supervisor authenticates the peer and binds the outer frame to a lease.
// Binary samples follow the metadata so a whole turn fits in one bounded send.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub seq: u64,
    pub report: Report,
}

impl Envelope {
    pub fn encode(&self, pcm: &[i16]) -> Result<Vec<u8>> {
        ensure!(
            pcm.len() <= MAX_TURN && matches!(self.report, Report::Clip { .. }) == !pcm.is_empty(),
            "invalid audio payload"
        );
        let mut buf = vec![0; 4];
        serde_json::to_writer(&mut buf, self)?;
        let len = buf.len() - 4;
        ensure!(
            len <= 256 * 1024 && 4 + len + pcm.len() * 2 <= MAX_FRAME,
            "oversized report"
        );
        buf[..4].copy_from_slice(&(len as u32).to_le_bytes());
        buf.reserve(pcm.len() * 2);
        for sample in pcm {
            buf.extend_from_slice(&sample.to_le_bytes());
        }
        Ok(buf)
    }

    pub fn decode(bytes: &[u8]) -> Result<(Self, Vec<i16>)> {
        ensure!((4..=MAX_FRAME).contains(&bytes.len()), "invalid envelope");
        let len = u32::from_le_bytes(bytes[..4].try_into()?) as usize;
        ensure!(
            len <= 256 * 1024 && 4 + len <= bytes.len(),
            "invalid metadata"
        );
        let (json, data) = bytes[4..].split_at(len);
        let item: Self = serde_json::from_slice(json)?;
        ensure!(
            item.seq > 0 && data.len().is_multiple_of(2) && data.len() <= 2 * MAX_TURN,
            "invalid report"
        );
        ensure!(
            matches!(item.report, Report::Clip { .. }) == !data.is_empty(),
            "invalid audio payload"
        );
        let pcm = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&x| i16::from_le_bytes(x))
            .collect();
        Ok((item, pcm))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_source_identity_and_caps() {
        let mut config = Settings::default();
        config.sources.push(Source::microphone());
        config.validate().unwrap();
        config.sources.push(Source::microphone());
        assert!(config.validate().is_err());
        config.sources.pop();
        config.sources[0].id = "app:unknown".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn reject_truncated_or_extra_pcm() {
        let envelope = Envelope {
            seq: 1,
            report: Report::Clip {
                key: TurnKey {
                    slot: 0,
                    generation: 1,
                    utterance: 2,
                },
                start_ms: 0,
                end_ms: 1,
            },
        };
        let samples = [i16::MIN, -1, 0, i16::MAX];
        let mut encoded = envelope.encode(&samples).unwrap();
        assert_eq!(Envelope::decode(&encoded).unwrap().1, samples);
        encoded.pop();
        assert!(Envelope::decode(&encoded).is_err());
        assert!(Envelope::decode(&[255; 8]).is_err());
        assert!(
            Envelope {
                seq: 2,
                report: Report::Restart
            }
            .encode(&samples)
            .is_err()
        );
    }
}
