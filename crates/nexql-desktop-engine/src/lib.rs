//! Pinned PostgreSQL session engine, columnar streaming, encrypted disk spill,
//! transaction pooler support, and verified SSH tunnels for NexQL Desktop.

pub mod catalog;
pub mod columnar;
pub mod edit;
pub mod error;
pub mod pooler;
pub mod session;
pub mod splitter;
pub mod ssh;

pub use catalog::{
    CatalogColumn, CatalogName, CatalogPart, ColumnInfo, DbObject, ForeignKeyEdge, NamedKind,
    ObjectKind, PartKind, TableInfo, quote_ident, quote_literal,
};
pub use columnar::{ColumnBuffer, ColumnSchema, PAGE_SIZE, ResultPage, SpillStore};
pub use edit::{
    EditTarget, SourceTable, build_edit_target, editable_source_table, editable_table_oid,
    infer_column_origins,
};
pub use error::{DbErrorInfo, EngineError};
pub use pooler::{PoolerCapabilities, PoolerMode, detect_pooler_mode, resolve_pooler_capabilities};
pub use session::{ActiveQueryRegistry, PinnedSession, QueryEvent, ServerEvent, ensure_read_only};
pub use splitter::{SqlStatement, split_statements, statement_at};
pub use ssh::{
    HostFieldMatch, HostKeyCheck, SshAuthMethod, SshHop, SshPassphrase, SshTunnelConfig,
    TunnelHandle, default_known_hosts_path, match_host_field, open_ssh_tunnel,
    verify_known_host_entry,
};
