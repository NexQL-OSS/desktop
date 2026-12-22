//! Local SQLite state store for NexQL Desktop (ADR-007).
//!
//! Stores query history, saved queries, workspace layouts, sidecar notebook
//! cell outputs, Welford query performance baselines, and the audit log.
//! All schema changes follow expand -> migrate -> contract so version N-1 can
//! safely read databases written by version N.

pub mod migrations;
pub mod models;
pub mod store;

pub use migrations::CURRENT_SCHEMA_VERSION;
pub use models::{
    AiSessionRecord, AiSessionSummary, AuditEntry, CellOutputRecord, HistoryEntry, NewAuditEntry,
    NewHistoryEntry, PrivacyMode, QueryBaseline, SavedQuery, WorkspaceLayout,
};
pub use store::{StateError, StateStore, latest_backup, sanitize_sql_for_storage};
