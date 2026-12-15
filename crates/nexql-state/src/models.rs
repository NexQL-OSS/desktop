use serde::{Deserialize, Serialize};

/// Data-at-rest privacy posture (ADR-007).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyMode {
    /// Stores full SQL in history with 90-day retention. The default; HIPAA
    /// strict is something the person (or a profile flagged `hipaa`) turns on.
    #[default]
    Standard,
    /// Strips SQL literals via `pg_query::normalize`, 30-day retention, and
    /// suppresses automatic result snapshot persistence.
    HipaaStrict,
}

impl PrivacyMode {
    pub fn retention_secs(self) -> i64 {
        match self {
            Self::Standard => 90 * 24 * 60 * 60,
            Self::HipaaStrict => 30 * 24 * 60 * 60,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewHistoryEntry {
    pub profile_id: String,
    pub database_name: String,
    pub sql: String,
    pub statement_count: i64,
    pub duration_ms: i64,
    pub row_count: Option<i64>,
    pub succeeded: bool,
    pub error_code: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: String,
    pub profile_id: String,
    pub database_name: String,
    pub sql_text: String,
    pub statement_count: i64,
    pub duration_ms: i64,
    pub row_count: Option<i64>,
    pub succeeded: bool,
    pub error_code: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedQuery {
    pub id: String,
    pub title: String,
    pub profile_id: Option<String>,
    pub database_name: Option<String>,
    pub sql_text: String,
    pub tags_json: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceLayout {
    pub id: String,
    pub layout_json: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellOutputRecord {
    pub notebook_id: String,
    pub cell_id: String,
    pub payload_json: String,
    pub updated_at: i64,
}

/// Online Welford statistics for a normalized SQL hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryBaseline {
    pub sql_hash: String,
    pub sample_count: i64,
    pub mean_ms: f64,
    pub m2: f64,
    pub min_ms: f64,
    pub max_ms: f64,
    pub updated_at: i64,
}

impl QueryBaseline {
    /// Sample standard deviation in milliseconds (0.0 when fewer than 2 samples).
    pub fn stddev_ms(&self) -> f64 {
        if self.sample_count < 2 {
            0.0
        } else {
            (self.m2 / (self.sample_count - 1) as f64).sqrt()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewAuditEntry {
    pub actor: String,
    pub profile_id: String,
    pub database_name: String,
    pub access_mode: String,
    pub action: String,
    pub sql: String,
    pub approved_by: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: String,
    pub actor: String,
    pub profile_id: String,
    pub database_name: String,
    pub access_mode: String,
    pub action: String,
    pub sql_text: String,
    pub approved_by: Option<String>,
    pub created_at: i64,
}

/// One saved AI chat. The transcript is opaque to the store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiSessionRecord {
    pub id: String,
    pub title: String,
    pub profile_id: Option<String>,
    pub model: String,
    pub transcript_json: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A chat as listed, without its transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiSessionSummary {
    pub id: String,
    pub title: String,
    pub profile_id: Option<String>,
    pub model: String,
    pub updated_at: i64,
}
