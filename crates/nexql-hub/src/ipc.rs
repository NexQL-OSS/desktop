use std::collections::BTreeSet;
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use nexql_proto::ToolBackend;
#[cfg(unix)]
use nexql_proto::{McpHandler, StdioServer};
#[cfg(unix)]
use tokio::net::UnixListener;
#[cfg(unix)]
use tokio::task::JoinHandle;
#[cfg(unix)]
use uuid::Uuid;

use crate::error::HubError;
use crate::interop::write_private_atomic;

/// A process that tried to reach the hub and is waiting for the user's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingClient {
    /// Executable path; approval is granted to this.
    pub key: String,
    /// Command line, so the user can tell what is asking.
    pub command: String,
}

#[derive(Debug, Default)]
struct AllowState {
    approved: BTreeSet<String>,
    pending: Vec<PendingClient>,
    store: Option<PathBuf>,
}

/// Revocable allowlist of programs that may use the MCP Hub (ADR-005).
///
/// Nothing is approved until the user says so. With [`ClientAllowlist::load`]
/// the approvals survive restarts.
#[derive(Debug, Clone, Default)]
pub struct ClientAllowlist {
    state: Arc<Mutex<AllowState>>,
}

impl ClientAllowlist {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads approvals from `path` and writes later changes back to it.
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let approved = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        Self {
            state: Arc::new(Mutex::new(AllowState {
                approved,
                pending: Vec::new(),
                store: Some(path),
            })),
        }
    }

    fn with<T: Default>(&self, f: impl FnOnce(&mut AllowState) -> T) -> T {
        self.state.lock().map(|mut s| f(&mut s)).unwrap_or_default()
    }

    fn persist(state: &AllowState) {
        let Some(ref path) = state.store else { return };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match serde_json::to_vec_pretty(&state.approved) {
            Ok(bytes) => {
                if let Err(err) = write_private_atomic(path, &bytes) {
                    tracing::warn!("could not save MCP approvals: {err}");
                }
            }
            Err(err) => tracing::warn!("could not encode MCP approvals: {err}"),
        }
    }

    pub fn approve(&self, client_key: impl Into<String>) {
        let key = client_key.into();
        self.with(|s| {
            s.pending.retain(|p| p.key != key);
            s.approved.insert(key);
            Self::persist(s);
        });
    }

    pub fn revoke(&self, client_key: &str) -> bool {
        self.with(|s| {
            let removed = s.approved.remove(client_key);
            if removed {
                Self::persist(s);
            }
            removed
        })
    }

    /// Drops a waiting request without approving it.
    pub fn dismiss(&self, client_key: &str) {
        self.with(|s| s.pending.retain(|p| p.key != client_key));
    }

    pub fn is_approved(&self, client_key: &str) -> bool {
        self.with(|s| s.approved.contains(client_key))
    }

    pub fn approved(&self) -> Vec<String> {
        self.with(|s| s.approved.iter().cloned().collect())
    }

    pub fn pending(&self) -> Vec<PendingClient> {
        self.with(|s| s.pending.clone())
    }

    fn request(&self, client: PendingClient) {
        self.with(|s| {
            if !s.pending.iter().any(|p| p.key == client.key) && s.pending.len() < 8 {
                s.pending.push(client);
            }
        });
    }
}

#[cfg(unix)]
fn command_line(pid: i32) -> Vec<String> {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|raw| {
            raw.split(|b| *b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(unix)]
fn parent_pid(pid: i32) -> Option<i32> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("PPid:"))?
        .trim()
        .parse()
        .ok()
}

/// Works out which program is on the other end. When it is our own
/// `attach` bridge, the program that launched the bridge is the real client.
#[cfg(unix)]
fn identify_client(pid: i32) -> Option<PendingClient> {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let is_bridge = std::env::current_exe().is_ok_and(|own| own == exe)
        && command_line(pid).get(1).is_some_and(|a| a == "attach");
    let (pid, exe) = if is_bridge {
        let parent = parent_pid(pid)?;
        (
            parent,
            std::fs::read_link(format!("/proc/{parent}/exe")).ok()?,
        )
    } else {
        (pid, exe)
    };
    let mut command = command_line(pid).join(" ");
    // `str::floor_char_boundary` is newer than our minimum Rust version.
    let end = (0..=command.len().min(200))
        .rev()
        .find(|&i| command.is_char_boundary(i))
        .unwrap_or(0);
    command.truncate(end);
    Some(PendingClient {
        key: exe.to_string_lossy().into_owned(),
        command,
    })
}

/// Factory creating a fresh [`ToolBackend`] per accepted IPC client.
pub type BackendFactory = Arc<dyn Fn(&str) -> Arc<dyn ToolBackend> + Send + Sync>;

/// Unix Domain Socket MCP Hub listener (`0600` perms, `SO_PEERCRED` UID check,
/// and per-program approval).
#[cfg(unix)]
pub struct McpHubServer {
    socket_path: PathBuf,
    accept_task: JoinHandle<()>,
}

/// Windows has no hub listener yet (ADR-005 plans a named pipe with a user-SID
/// ACL); `bind` reports that instead of serving.
#[cfg(not(unix))]
pub struct McpHubServer {
    socket_path: PathBuf,
}

#[cfg(not(unix))]
impl McpHubServer {
    pub fn bind(
        _socket_path: impl AsRef<Path>,
        _expected_uid: u32,
        _allowlist: ClientAllowlist,
        _backend_factory: BackendFactory,
    ) -> Result<Self, HubError> {
        Err(HubError::Config(
            "the MCP hub is not available on Windows yet".into(),
        ))
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

#[cfg(unix)]
impl McpHubServer {
    pub fn bind(
        socket_path: impl AsRef<Path>,
        expected_uid: u32,
        allowlist: ClientAllowlist,
        backend_factory: BackendFactory,
    ) -> Result<Self, HubError> {
        let socket_path = socket_path.as_ref().to_path_buf();
        if let Some(parent) = socket_path.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        if socket_path.exists() {
            if std::os::unix::net::UnixStream::connect(&socket_path).is_ok() {
                return Err(HubError::Config(
                    "another NexQL Desktop is already serving MCP".into(),
                ));
            }
            std::fs::remove_file(&socket_path)?;
        }

        let listener = UnixListener::bind(&socket_path)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
        }

        let accept_task = tokio::spawn(async move {
            while let Ok((stream, _addr)) = listener.accept().await {
                let cred = match stream.peer_cred() {
                    Ok(c) => c,
                    Err(err) => {
                        tracing::warn!("rejecting UDS client with unreadable peer_cred: {err}");
                        continue;
                    }
                };
                if cred.uid() != expected_uid {
                    tracing::warn!(
                        peer_uid = cred.uid(),
                        expected_uid,
                        "rejecting UDS MCP client from mismatched UID"
                    );
                    continue;
                }

                let Some(client) = cred.pid().and_then(identify_client) else {
                    tracing::warn!("rejecting UDS MCP client that cannot be identified");
                    continue;
                };
                let client_key = client.key.clone();
                if !allowlist.is_approved(&client_key) {
                    tracing::info!(client_key, "MCP client is waiting for approval");
                    allowlist.request(client);
                    continue;
                }

                let client_id = format!("{client_key}:{}", Uuid::new_v4());
                let backend = (backend_factory)(&client_id);
                tokio::spawn(async move {
                    let (reader, writer) = stream.into_split();
                    let handler =
                        McpHandler::new(backend).with_server_title("NexQL Desktop MCP Hub");
                    let server = StdioServer::from_handler(handler);
                    if let Err(err) = server.serve(reader, writer).await {
                        tracing::debug!(client_id, "UDS MCP client disconnected: {err}");
                    }
                });
            }
        });

        Ok(Self {
            socket_path,
            accept_task,
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

#[cfg(unix)]
impl Drop for McpHubServer {
    fn drop(&mut self) {
        self.accept_task.abort();
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// Windows has no UIDs; the hub does not run there yet.
#[cfg(not(unix))]
pub fn current_uid() -> u32 {
    0
}

#[cfg(unix)]
pub fn current_uid() -> u32 {
    nix_uid_shim()
}

#[cfg(unix)]
fn nix_uid_shim() -> u32 {
    // Derive current effective UID cleanly from `/proc/self/status` (`Uid:`) on Linux
    // without adding a `libc` direct dependency.
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:")
                && let Some(euid) = rest.split_whitespace().nth(1)
                && let Ok(uid) = euid.parse::<u32>()
            {
                return uid;
            }
        }
    }
    0
}
