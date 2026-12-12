use std::error::Error as StdError;
use std::fmt;
use std::path::{Path, PathBuf};

use thiserror::Error;

fn ssh_key_passphrase_message(key_path: &Path, wrong: bool) -> String {
    if wrong {
        format!("the passphrase for SSH key {} is wrong", key_path.display())
    } else {
        format!(
            "SSH key {} is protected by a passphrase (enter it, or load the key with ssh-add)",
            key_path.display()
        )
    }
}

/// A server-reported PostgreSQL error with the fields a user needs to fix it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbErrorInfo {
    pub severity: String,
    /// Five-character SQLSTATE. Safe to persist: it never contains user data.
    pub code: String,
    pub message: String,
    pub detail: Option<String>,
    pub hint: Option<String>,
    /// 1-based character position in the failing statement.
    pub position: Option<u32>,
}

impl fmt::Display for DbErrorInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}: {}", self.severity, self.code, self.message)?;
        if let Some(detail) = &self.detail {
            write!(f, "\nDETAIL: {detail}")?;
        }
        if let Some(hint) = &self.hint {
            write!(f, "\nHINT: {hint}")?;
        }
        if let Some(pos) = self.position {
            write!(f, "\nAt character {pos}")?;
        }
        Ok(())
    }
}

/// Unified error type for `nexql-desktop-engine`.
#[derive(Debug, Error)]
pub enum EngineError {
    #[error("connection error: {0}")]
    Conn(#[from] nexql_conn::ConnError),
    #[error("policy error: {0}")]
    Policy(#[from] nexql_policy::PolicyError),
    #[error("{0}")]
    Database(Box<DbErrorInfo>),
    #[error("postgres error: {0}")]
    Postgres(String),
    #[error("blocked in READ mode: {0}")]
    ReadOnlyBlocked(String),
    #[error(
        "a transaction is still open on this connection. Switch to WRITE and run COMMIT or ROLLBACK first"
    )]
    TransactionOpen,
    #[error("edit not applied: {0}")]
    Edit(String),
    #[error("{0}")]
    Unsupported(String),
    #[error("sql parse/split error: {0}")]
    SqlSplit(String),
    #[error("ssh tunnel error: {0}")]
    Ssh(String),
    #[error("ssh host key verification failed: {0}")]
    SshHostKey(String),
    /// The server's key is not in `known_hosts`; the user must confirm it.
    #[error("unknown SSH host key for {host}:{port} ({fingerprint})")]
    SshUnknownHost {
        host: String,
        port: u16,
        fingerprint: String,
    },
    /// The private key is encrypted and no (or a wrong) passphrase was given.
    /// Carries the key's path only, never the passphrase.
    #[error("{}", ssh_key_passphrase_message(key_path, *wrong))]
    SshKeyPassphrase { key_path: PathBuf, wrong: bool },
    #[error("spill storage error: {0}")]
    Spill(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("query cancelled")]
    Cancelled,
}

impl EngineError {
    /// A short, data-free code suitable for local history.
    pub fn history_code(&self) -> String {
        match self {
            Self::Database(info) => info.code.clone(),
            Self::ReadOnlyBlocked(_) => "read_only_blocked".into(),
            Self::TransactionOpen => "transaction_open".into(),
            Self::Policy(_) => "policy".into(),
            Self::SqlSplit(_) => "parse".into(),
            Self::Cancelled => "cancelled".into(),
            _ => "client".into(),
        }
    }
}

impl From<tokio_postgres::Error> for EngineError {
    fn from(err: tokio_postgres::Error) -> Self {
        if let Some(db) = err.as_db_error() {
            let position = match db.position() {
                Some(tokio_postgres::error::ErrorPosition::Original(p)) => Some(*p),
                _ => None,
            };
            return Self::Database(Box::new(DbErrorInfo {
                severity: db.severity().to_string(),
                code: db.code().code().to_string(),
                message: db.message().to_string(),
                detail: db.detail().map(str::to_string),
                hint: db.hint().map(str::to_string),
                position,
            }));
        }
        // `tokio_postgres::Error`'s Display omits the cause, so walk the chain.
        let mut text = err.to_string();
        let mut source = err.source();
        while let Some(cause) = source {
            text.push_str(": ");
            text.push_str(&cause.to_string());
            source = cause.source();
        }
        Self::Postgres(text)
    }
}
