use std::collections::BTreeSet;
#[cfg(unix)]
use std::os::fd::AsRawFd as _;
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use nexql_proto::ToolBackend;
use nexql_proto::{McpHandler, StdioServer};
#[cfg(unix)]
use nexql_proto::{ToolCallResult, ToolDescriptor};
use tokio::io::{AsyncRead, AsyncWrite};
#[cfg(unix)]
use tokio::net::UnixListener;
#[cfg(unix)]
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::error::HubError;
use crate::interop::write_private_atomic;
#[cfg(unix)]
use crate::peer::{self, Process};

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
    /// Approved programs that may also drive the window (ADR-012). Never
    /// saved: the key is an executable path, and one like `node` stands for
    /// every script it runs.
    control: BTreeSet<String>,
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
                control: BTreeSet::new(),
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
            s.control.remove(client_key);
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

    /// Lets an approved program drive the window until the app closes.
    /// Returns false when the program is not approved.
    pub fn allow_control(&self, client_key: &str) -> bool {
        self.with(|s| {
            let approved = s.approved.contains(client_key);
            if approved {
                s.control.insert(client_key.to_string());
            }
            approved
        })
    }

    pub fn stop_control(&self, client_key: &str) {
        self.with(|s| {
            s.control.remove(client_key);
        });
    }

    pub fn stop_all_control(&self) {
        self.with(|s| s.control.clear());
    }

    pub fn may_control(&self, client_key: &str) -> bool {
        self.with(|s| s.control.contains(client_key))
    }

    /// Whether any program may drive the window now.
    pub fn any_control(&self) -> bool {
        self.with(|s| !s.control.is_empty())
    }

    pub fn approved(&self) -> Vec<String> {
        self.with(|s| s.approved.iter().cloned().collect())
    }

    pub fn pending(&self) -> Vec<PendingClient> {
        self.with(|s| s.pending.clone())
    }

    #[cfg(unix)]
    fn request(&self, client: PendingClient) {
        self.with(|s| {
            if !s.pending.iter().any(|p| p.key == client.key) && s.pending.len() < 8 {
                s.pending.push(client);
            }
        });
    }
}

/// Works out which program is on the other end. When it is our own
/// `attach` bridge, the program that launched the bridge is the real client.
#[cfg(unix)]
fn identify_client(pid: i32) -> Option<(PendingClient, Vec<Process>)> {
    let mut watched = vec![Process::find(pid)?];
    let exe = peer::exe_path(pid)?;
    // macOS reports resolved paths, `current_exe` may not.
    let resolved = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let is_bridge = std::env::current_exe().is_ok_and(|own| resolved(&own) == resolved(&exe))
        && peer::command_line(pid)
            .get(1)
            .is_some_and(|a| a == "attach");
    let (pid, exe) = if is_bridge {
        let parent = peer::parent_pid(pid)?;
        watched.push(Process::find(parent)?);
        (parent, peer::exe_path(parent)?)
    } else {
        (pid, exe)
    };
    let mut command = peer::command_line(pid).join(" ");
    // `str::floor_char_boundary` is newer than our minimum Rust version.
    let end = (0..=command.len().min(200))
        .rev()
        .find(|&i| command.is_char_boundary(i))
        .unwrap_or(0);
    command.truncate(end);
    let client = PendingClient {
        key: exe.to_string_lossy().into_owned(),
        command,
    };
    Some((client, watched))
}

/// An approved program on one connection to the hub.
#[derive(Debug, Clone)]
pub struct HubClient {
    /// Unique to this connection.
    pub id: String,
    /// What the approval was granted to: the executable path.
    pub key: String,
    /// The process holding the connection.
    pub pid: i32,
    /// That process and, behind an `attach` bridge, the program that started
    /// it.
    #[cfg(unix)]
    watched: Vec<Process>,
}

impl HubClient {
    /// False once the agent or its bridge has gone. The transport reads
    /// nothing while a call runs, so it cannot notice by itself.
    pub fn is_running(&self) -> bool {
        #[cfg(unix)]
        return !self.watched.is_empty() && self.watched.iter().all(Process::is_running);
        #[cfg(not(unix))]
        false
    }
}

/// Factory creating a fresh [`ToolBackend`] per accepted IPC client.
pub type BackendFactory = Arc<dyn Fn(&HubClient) -> Arc<dyn ToolBackend> + Send + Sync>;

/// Serves one client until it hangs up.
pub(crate) async fn serve_client(
    reader: impl AsyncRead + Unpin + Send + 'static,
    writer: impl AsyncWrite + Unpin + Send + 'static,
    backend: Arc<dyn ToolBackend>,
    id: &str,
) {
    let handler = McpHandler::new(backend).with_server_title("NexQL Desktop MCP Hub");
    if let Err(err) = StdioServer::from_handler(handler)
        .serve(reader, writer)
        .await
    {
        tracing::debug!(client_id = id, "MCP client disconnected: {err}");
    }
}

/// Ends a connection's use of the hub when its program's approval is revoked.
#[cfg(unix)]
struct Revocable {
    inner: Arc<dyn ToolBackend>,
    allowlist: ClientAllowlist,
    key: String,
}

#[cfg(unix)]
#[async_trait::async_trait]
impl ToolBackend for Revocable {
    async fn list_tools(&self) -> Vec<ToolDescriptor> {
        if !self.allowlist.is_approved(&self.key) {
            return Vec::new();
        }
        self.inner.list_tools().await
    }

    async fn call_tool(&self, name: &str, arguments: serde_json::Value) -> ToolCallResult {
        if !self.allowlist.is_approved(&self.key) {
            return ToolCallResult {
                text: "the person revoked this program's approval.".into(),
                structured: None,
                is_error: true,
            };
        }
        self.inner.call_tool(name, arguments).await
    }
}

/// Whether `pid` is `ancestor` or was started, directly or not, by it.
#[cfg(unix)]
fn descends_from(mut pid: i32, ancestor: i32) -> bool {
    // The limit only guards against a loop from reused process numbers.
    for _ in 0..64 {
        if pid == ancestor {
            return true;
        }
        match peer::parent_pid(pid) {
            Some(parent) if parent > 1 => pid = parent,
            _ => return false,
        }
    }
    false
}

/// An MCP server for an agent this app started itself. Only processes that
/// descend from the app are served, so it needs no approval and no secret.
/// Dropping it disconnects them.
#[cfg(unix)]
pub struct ChildServer {
    socket_path: PathBuf,
    accept_task: JoinHandle<()>,
}

#[cfg(unix)]
impl ChildServer {
    pub fn bind(
        socket_path: impl AsRef<Path>,
        backend: Arc<dyn ToolBackend>,
    ) -> Result<Self, HubError> {
        use std::os::unix::fs::PermissionsExt;
        if !peer::supported() {
            return Err(HubError::Config(
                "agents cannot be identified on this system".into(),
            ));
        }
        let socket_path = socket_path.as_ref().to_path_buf();
        let listener = UnixListener::bind(&socket_path)?;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
        let own_uid = current_uid();
        let own_pid = std::process::id() as i32;
        let accept_task = tokio::spawn(async move {
            // Dropped with this task, which ends every connection.
            let mut clients = tokio::task::JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                let ours = stream.peer_cred().is_ok_and(|c| {
                    c.uid() == own_uid
                        && peer::peer_pid(stream.as_raw_fd(), c.pid())
                            .is_some_and(|pid| descends_from(pid, own_pid))
                });
                if !ours {
                    tracing::warn!("rejecting a process this app did not start");
                    continue;
                }
                let backend = Arc::clone(&backend);
                clients.spawn(async move {
                    let (reader, writer) = stream.into_split();
                    serve_client(reader, writer, backend, "child").await;
                });
            }
        });
        Ok(Self {
            socket_path,
            accept_task,
        })
    }
}

#[cfg(unix)]
impl Drop for ChildServer {
    fn drop(&mut self) {
        self.accept_task.abort();
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// Where a [`ChildServer`] listens: a socket in `dir`, which must be private
/// to this user, or on Windows a pipe with a name of its own.
pub fn child_address(dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let _ = dir;
        PathBuf::from(format!(r"\\.\pipe\nexql-agent-{}", Uuid::new_v4()))
    }
    #[cfg(not(windows))]
    dir.join("app.sock")
}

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

                let Some((pid, (client, watched))) = peer::peer_pid(stream.as_raw_fd(), cred.pid())
                    .and_then(|pid| Some((pid, identify_client(pid)?)))
                else {
                    tracing::warn!("rejecting UDS MCP client that cannot be identified");
                    continue;
                };
                let client_key = client.key.clone();
                if !allowlist.is_approved(&client_key) {
                    tracing::info!(client_key, "MCP client is waiting for approval");
                    allowlist.request(client);
                    continue;
                }

                let client = HubClient {
                    id: format!("{client_key}:{}", Uuid::new_v4()),
                    key: client_key,
                    pid,
                    watched,
                };
                let backend: Arc<dyn ToolBackend> = Arc::new(Revocable {
                    inner: (backend_factory)(&client),
                    allowlist: allowlist.clone(),
                    key: client.key.clone(),
                });
                tokio::spawn(async move {
                    let (reader, writer) = stream.into_split();
                    serve_client(reader, writer, backend, &client.id).await;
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
    peer::effective_uid()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn control_needs_approval_and_is_never_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp-clients.json");
        let list = ClientAllowlist::load(&path);
        assert!(!list.allow_control("/bin/agent"), "not approved yet");
        assert!(!list.may_control("/bin/agent"));

        list.approve("/bin/agent");
        assert!(!list.may_control("/bin/agent"), "approval is read-only");
        assert!(list.allow_control("/bin/agent"));
        assert!(list.may_control("/bin/agent") && list.any_control());

        let reopened = ClientAllowlist::load(&path);
        assert!(reopened.is_approved("/bin/agent"));
        assert!(!reopened.may_control("/bin/agent"));

        list.revoke("/bin/agent");
        list.approve("/bin/agent");
        assert!(!list.may_control("/bin/agent"), "revoking ends control too");
    }

    #[test]
    fn only_own_processes_count_as_children() {
        let me = std::process::id() as i32;
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let running = HubClient {
            id: String::new(),
            key: String::new(),
            pid,
            watched: vec![Process::find(pid).unwrap()],
        };
        assert!(descends_from(me, me));
        assert!(descends_from(pid, me));
        assert!(!descends_from(me, pid));
        assert!(!descends_from(peer::parent_pid(me).unwrap(), me));
        assert!(running.is_running());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!running.is_running());
    }
}
