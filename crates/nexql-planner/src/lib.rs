//! PostgreSQL EXPLAIN (FORMAT JSON) analyzer, PlanDiff comparator,
//! `hypopg` what-if index sandbox, and plan-first human-approval gate.

pub mod agent;
pub mod diff;
pub mod hypopg;
pub mod locks;
pub mod plan;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum PlannerError {
    #[error("Failed to parse EXPLAIN JSON: {0}")]
    InvalidPlan(String),

    #[error("Unsafe or invalid candidate SQL: {0}")]
    UnsafeSql(String),

    #[error("PostgreSQL query error: {0}")]
    Engine(#[from] nexql_desktop_engine::EngineError),

    #[error("Approval required: {0}")]
    ApprovalBlocked(String),
}

pub use agent::{
    ApprovalCard, PlannerAdvice, analyze_offline, extract_candidate_index_ddl,
    validate_approval_gate,
};
pub use diff::{NodeChange, PlanDiff};
pub use hypopg::{
    WhatIfResult, check_hypopg_available, evaluate_what_if, to_concurrent_migration,
    validate_candidate_index_ddl,
};
pub use locks::{
    FORECAST_MAJORS, LockForecast, LockMode, Outcome, RelationKind, Rewrite, Scan, Target, forecast,
};
pub use plan::{DiagnosticSeverity, ExplainPlan, PlanDiagnostic, PlanNode, PlanOutlineRow};
