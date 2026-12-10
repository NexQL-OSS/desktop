use thiserror::Error;

#[derive(Debug, Error)]
pub enum HubError {
    #[error("index error: {0}")]
    Index(#[from] nexql_index::IndexError),
    #[error("connection error: {0}")]
    Conn(#[from] nexql_conn::ConnError),
    #[error("protocol error: {0}")]
    Proto(#[from] nexql_proto::ProtoError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("toml edit error: {0}")]
    Toml(#[from] toml_edit::TomlError),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("client unauthorized: {0}")]
    Unauthorized(String),
    #[error("config error: {0}")]
    Config(String),
}
