use serde::{Deserialize, Serialize};

/// Current parser version stored in `index_checkpoints` and `turns`.
/// Bump whenever decoding semantics change to trigger automatic re-indexing.
pub const PARSER_VERSION: i64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientType {
    Desktop,
    Ide,
    Cli,
    Vscode,
}

impl ClientType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Ide => "ide",
            Self::Cli => "cli",
            Self::Vscode => "vscode",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "desktop" => Some(Self::Desktop),
            "ide" => Some(Self::Ide),
            "cli" => Some(Self::Cli),
            "vscode" => Some(Self::Vscode),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    ConvDb,
    Transcript,
    LegacyPb,
    Rpc,
    CliUsage,
    GenMetadata,
    StepInfo,
    CliModels,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ConvDb => "conv_db",
            Self::Transcript => "transcript",
            Self::LegacyPb => "legacy_pb",
            Self::Rpc => "rpc",
            Self::CliUsage => "cli_usage",
            Self::GenMetadata => "gen_metadata",
            Self::StepInfo => "step_info",
            Self::CliModels => "cli_models",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "conv_db" => Some(Self::ConvDb),
            "transcript" => Some(Self::Transcript),
            "legacy_pb" => Some(Self::LegacyPb),
            "rpc" => Some(Self::Rpc),
            "cli_usage" => Some(Self::CliUsage),
            "gen_metadata" => Some(Self::GenMetadata),
            "step_info" => Some(Self::StepInfo),
            "cli_models" => Some(Self::CliModels),
            _ => None,
        }
    }

    /// Higher number = higher token accuracy priority.
    pub fn token_priority(self) -> u8 {
        match self {
            Self::ConvDb => 4,
            Self::Transcript => 3,
            Self::Rpc => 2,
            Self::LegacyPb => 1,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeasurementKind {
    Observed,
    Derived,
    Estimated,
    Unknown,
}

impl MeasurementKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Observed => "observed",
            Self::Derived => "derived",
            Self::Estimated => "estimated",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "observed" => Some(Self::Observed),
            "derived" => Some(Self::Derived),
            "estimated" => Some(Self::Estimated),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BillingChannel {
    Official,
    ExternalCustom,
    GeminiApi,
    VertexAi,
    Unknown,
}

impl BillingChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Official => "official",
            Self::ExternalCustom => "external_custom",
            Self::GeminiApi => "gemini_api",
            Self::VertexAi => "vertex_ai",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRecord {
    pub id: Option<i64>,
    pub client_type: ClientType,
    pub root_path: String,
    pub account_label: String,
    pub last_seen_at: i64,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRegistryEntry {
    pub model_key: String,
    pub enum_id: Option<u64>,
    pub raw_id: Option<String>,
    pub display_name: Option<String>,
    pub provider: Option<String>,
    pub billing_channel: BillingChannel,
    pub max_tokens: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub pricing_type: Option<String>,
    pub deprecated_by: Option<String>,
    pub source_kind: SourceKind,
    pub last_seen_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub conversation_id: String,
    pub primary_source_id: i64,
    pub client_surfaces: Vec<String>,
    pub account_label: String,
    pub title: Option<String>,
    pub workspace_uri: Option<String>,
    pub project_name: Option<String>,
    pub agent_name: Option<String>,
    pub parent_conversation_id: Option<String>,
    pub spawner_conversation_id: Option<String>,
    pub nesting_depth: i64,
    pub is_coordinator: bool,
    pub started_at: Option<i64>,
    pub last_activity_at: Option<i64>,
    pub dominant_model: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnRecord {
    pub conversation_id: String,
    pub step_index: i64,
    pub source_kind: SourceKind,
    pub timestamp_ms: Option<i64>,
    pub hour_bucket: Option<String>,
    pub model_raw: Option<String>,
    pub model_canonical: Option<String>,
    pub model_enum: Option<u64>,
    pub new_input_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_creation_tokens: Option<u64>,
    pub thinking_tokens: Option<u64>,
    pub candidate_tokens: Option<u64>,
    pub total_output_tokens: Option<u64>,
    pub context_max_tokens: Option<u64>,
    pub ttft_ns: Option<i64>,
    pub stream_ns: Option<i64>,
    pub total_ns: Option<i64>,
    pub decode_tps: Option<f64>,
    pub tps_reject_reason: Option<String>,
    pub is_checkpoint: bool,
    pub is_sidechain: bool,
    pub is_image_gen: bool,
    pub prompt_chars: Option<i64>,
    pub prompt_text: Option<String>,
    pub error_code: Option<String>,
    pub measurement_kind: MeasurementKind,
    pub parser_version: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallRecord {
    pub conversation_id: String,
    pub step_index: i64,
    pub use_id: Option<String>,
    pub timestamp_ms: Option<i64>,
    pub tool_name: String,
    pub mcp_server: Option<String>,
    pub target: Option<String>,
    pub is_error: bool,
    pub result_tokens: Option<i64>,
    pub is_sidechain: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointRecord {
    pub file_path: String,
    pub file_dev: u64,
    pub file_ino: u64,
    pub file_size: u64,
    pub mtime_ns: i128,
    pub wal_size: Option<u64>,
    pub wal_mtime_ns: Option<i128>,
    pub last_byte_offset: u64,
    pub last_step_index: i64,
    pub parser_version: i64,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaSnapshotRecord {
    pub account_label: String,
    pub timestamp_ms: i64,
    pub group_name: String,
    pub bucket_id: String,
    pub window_label: String,
    pub remaining_fraction: Option<f64>,
    pub reset_time_ms: Option<i64>,
    pub disabled: bool,
    pub tier_name: Option<String>,
    pub tier_multiplier: Option<String>,
    pub source_kind: SourceKind,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageTotals {
    pub new_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub thinking_tokens: u64,
    pub candidate_tokens: u64,
    pub total_output_tokens: u64,
}

impl UsageTotals {
    pub fn total_prompt(&self) -> u64 {
        self.new_input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_creation_tokens)
    }

    pub fn billable_new(&self) -> u64 {
        self.new_input_tokens
            .saturating_add(self.total_output_tokens)
    }

    pub fn total_tokens(&self) -> u64 {
        self.total_prompt().saturating_add(self.total_output_tokens)
    }

    pub fn cache_hit_ratio(&self) -> Option<f64> {
        let denom = self.total_prompt();
        if denom == 0 {
            None
        } else {
            Some(self.cache_read_tokens as f64 / denom as f64)
        }
    }

    pub fn add_assign(&mut self, other: &Self) {
        self.new_input_tokens = self.new_input_tokens.saturating_add(other.new_input_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.cache_creation_tokens = self
            .cache_creation_tokens
            .saturating_add(other.cache_creation_tokens);
        self.thinking_tokens = self.thinking_tokens.saturating_add(other.thinking_tokens);
        self.candidate_tokens = self.candidate_tokens.saturating_add(other.candidate_tokens);
        self.total_output_tokens = self
            .total_output_tokens
            .saturating_add(other.total_output_tokens);
    }
}
