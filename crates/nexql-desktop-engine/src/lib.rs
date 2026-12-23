//! Pinned PostgreSQL session engine, columnar streaming, encrypted disk spill,
//! transaction pooler support, and verified SSH tunnels for NexQL Desktop.

pub mod catalog;
pub mod columnar;
pub mod copy_stream;
pub mod dry_run;
pub mod edit;
pub mod error;
pub mod key_links;
pub mod pooler;
pub mod proxy;
pub mod session;
pub mod splitter;
pub mod ssh;
pub mod whole_table;

pub use catalog::{
    CatalogColumn, CatalogName, CatalogPart, ColumnInfo, DbObject, ForeignKeyEdge, NamedKind,
    ObjectKind, PartKind, TableInfo, quote_ident, quote_literal,
};
pub use columnar::{ColumnBuffer, ColumnSchema, PAGE_SIZE, ResultPage, SpillStore};
pub use copy_stream::{CopyChunk, CopyReader};
pub use dry_run::{DRY_RUN_LOCK_TIMEOUT_MS, DRY_RUN_ROWS, DRY_RUN_STATEMENT_TIMEOUT_MS, DryRun};
pub use edit::{
    ColumnRule, EditTarget, SourceTable, build_edit_target, column_rules, editable_source_table,
    editable_table_oid, infer_column_origins,
};
pub use error::{DbErrorInfo, EngineError, is_disconnect_sqlstate};
pub use key_links::{KeyLink, KeyPair, LinkDirection, key_links};
pub use pooler::{PoolerCapabilities, PoolerMode, detect_pooler_mode, resolve_pooler_capabilities};
pub use proxy::{ProxyConfig, ProxyKind, ProxyPassword, open_proxy_forward};
pub use session::{
    ActiveQueryRegistry, CommitMode, PARSER_MAJOR, PinnedSession, QueryEvent, ScriptOptions,
    ServerEvent, cannot_run_in_transaction, ensure_read_only, major_version,
};
pub use splitter::{SqlStatement, split_statements, statement_at};
pub use ssh::{
    HostFieldMatch, HostKeyCheck, SshAuthMethod, SshHop, SshPassphrase, SshTunnelConfig,
    TunnelHandle, default_known_hosts_path, match_host_field, open_ssh_tunnel, open_ssh_tunnel_via,
    verify_known_host_entry,
};
pub use whole_table::{WholeTableChange, WholeTableKind, whole_table_changes};
