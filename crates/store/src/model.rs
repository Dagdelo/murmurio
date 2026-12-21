use murmurio_protocol::{Tab, Word};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnInput {
    pub run: String,
    pub stream: String,
    pub capture_generation: i64,
    pub utterance: i64,
    pub source: String,
    pub source_id: String,
    pub class: SourceClass,
    pub profile: Option<Profile>,
    pub language: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub revision: i64,
    pub text: Option<String>,
    #[serde(default)]
    pub words: Vec<Word>,
    #[serde(default)]
    pub tab: Tab,
    pub pcm: Option<Vec<i16>>,
    pub first_text_ms: Option<i64>,
    pub first_final_ms: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Turn {
    pub id: String,
    pub source: String,
    pub source_id: String,
    pub language: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub revision: i64,
    pub text: Option<String>,
    #[serde(default)]
    pub words: Vec<Word>,
    #[serde(default)]
    pub tab: Tab,
    pub final_seq: Option<i64>,
    pub audio: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct State {
    pub generation: String,
    pub privacy: i64,
    pub mutation: i64,
    pub high_water: i64,
    pub cursor: i64,
    pub unavailable: i64,
    pub new_count: i64,
    pub audio_days: i64,
    pub free_bytes: u64,
    pub used_bytes: u64,
    pub pressure: bool,
    pub pending_deletes: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub id: String,
    pub revision: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Search {
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub source: Option<String>,
    pub source_id: Option<String>,
    pub language: Option<String>,
    pub query: Option<String>,
    pub tab: Option<String>,
    pub page: Option<PageToken>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageToken {
    pub(crate) generation: String,
    pub(crate) privacy: i64,
    pub(crate) mutation: i64,
    pub(crate) last_row: i64,
    pub(crate) before_ms: i64,
    pub(crate) before_row: i64,
    pub(crate) high_water: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Page {
    pub rows: Vec<Turn>,
    pub next: Option<PageToken>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Preview {
    pub count: usize,
    pub clips: usize,
    pub start_ms: i64,
    pub end_ms: i64,
    pub sources: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyScope {
    New,
    All,
    Selected,
    Results,
    Source,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyRequest {
    pub scope: CopyScope,
    #[serde(default)]
    pub selected: Vec<Selection>,
    #[serde(default)]
    pub search: Search,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub state: State,
    pub rows: Vec<Turn>,
    pub advance: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    TurboCuda,
    TurboVulkan,
    TurboCpu,
    SmallCuda,
    SmallVulkan,
    SmallCpu,
    NemotronCuda,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceClass {
    Mic,
    App,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    FirstText,
    FirstFinal,
    Commit,
    Queue,
    Decode,
    Gap,
    Failure,
    Cpu,
    Memory,
    HostMemory,
    Gpu,
    FreeBytes,
    Rtf,
    QueueDepth,
    Vram,
    Restarts,
    Coverage,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub id: String,
    pub at_ms: i64,
    pub metric: Metric,
    pub value: Option<f64>,
    pub class: SourceClass,
    pub profile: Option<Profile>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricQuery {
    pub from_ms: i64,
    pub to_ms: i64,
    pub bin_minutes: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bin {
    pub at_ms: i64,
    pub bin_minutes: i64,
    pub metric: Metric,
    pub class: SourceClass,
    pub profile: Option<Profile>,
    pub count: i64,
    pub missing: i64,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub max: Option<f64>,
    pub latest: Option<f64>,
    pub estimated: bool,
}
