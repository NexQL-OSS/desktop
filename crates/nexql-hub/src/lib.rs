//! Embedded MCP hub, per-client scoped tool sessions, in-memory schema
//! index cache, and three-way interoperability contracts (ADR-005, ADR-006).

pub mod attach;
pub mod error;
pub mod importers;
pub mod index_cache;
pub mod interop;
pub mod ipc;
pub mod jsonc;
pub mod paths;
#[cfg(unix)]
mod peer;
#[cfg(windows)]
mod pipe;
pub mod resources;
pub mod scoped;

pub use attach::attach_stream;
pub use error::HubError;
pub use importers::{
    ImportSource, ImportedConnection, import_database_url, import_dbeaver_data_sources_json,
    import_env_file, import_pg_service_conf, import_pgadmin_servers_json, import_pgpass,
    import_vscode_settings, save_imported_profile,
};
pub use index_cache::{CachedDbIndex, FuzzyObjectHit, IndexCache};
pub use interop::{
    DesktopProfile, PgsqlCell, PgsqlNotebook, ProxyProfile, SharedProfileUpdate, SshProfile,
    load_and_update_profile_lossless, normalize_folder, parse_tags, read_desktop_profile,
    write_atomic_keeping_mode, write_private_atomic,
};
#[cfg(unix)]
pub use ipc::ChildServer;
pub use ipc::{
    BackendFactory, ClientAllowlist, HubClient, HubEvent, HubExtras, McpHubServer, PairedToken,
    PendingClient, child_address, current_uid,
};
pub use jsonc::{patch_jsonc, strip_jsonc};
#[cfg(windows)]
pub use pipe::ChildServer;
pub use resources::{HubPromptBackend, HubResourceBackend};
pub use scoped::{McpSessionContext, ScopedToolBackend};
