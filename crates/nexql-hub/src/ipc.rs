use std::collections::{BTreeMap, BTreeSet};
#[cfg(unix)]
use std::os::fd::AsRawFd as _;
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[cfg(unix)]
use nexql_proto::{CallHandle, ToolCallResult, ToolDescriptor};
use nexql_proto::{McpHandler, PromptBackend, ResourceBackend, StdioServer, ToolBackend};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::sync::broadcast;
#[cfg(unix)]
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::error::HubError;
use crate::interop::write_private_atomic;
#[cfg(unix)]
use crate::peer::{self, Process};

/// Live hub change events forwarded as MCP `list_changed` notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubEvent {
    ToolsListChanged,
    ResourcesListChanged,
}

/// A paired per-client capability token (stored hashed at rest; never holds raw secret).
/// Solves identity for wrapper runtimes (`node`, `python`, `npx`) and Windows clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedToken {
    pub id: String,
    pub label: String,
    pub token_hash: String,
    pub allow_control: bool,
}

/// Optional MCP Resources / Prompts wired into [`McpHubServer::bind_with_extras`].
#[derive(Clone, Default)]
pub struct HubExtras {
    pub resources: Option<Arc<dyn ResourceBackend>>,
    pub prompts: Option<Arc<dyn PromptBackend>>,
}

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
    /// Paired per-client capability tokens keyed by `token.id`.
    tokens: BTreeMap<String, PairedToken>,
    store: Option<PathBuf>,
}

fn token_store_path(clients_path: &Path) -> PathBuf {
    clients_path.with_file_name("mcp-tokens.json")
}

fn sha256_hex(secret: &str) -> String {
    let digest = Sha256::digest(secret.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn generate_token_secret() -> String {
    let mut bytes = [0u8; 32];
    let _ = getrandom::fill(&mut bytes);
    let mut out = String::with_capacity(10 + 64);
    out.push_str("nexql_tok_");
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Revocable allowlist of programs and paired client tokens that may use the
/// MCP Hub (ADR-005 / ADR-012).
///
/// Nothing is approved until the user says so. With [`ClientAllowlist::load`]
/// the approvals and paired token hashes survive restarts.
#[derive(Debug, Clone)]
pub struct ClientAllowlist {
    state: Arc<Mutex<AllowState>>,
    events: broadcast::Sender<HubEvent>,
}

impl Default for ClientAllowlist {
    fn default() -> Self {
        let (events, _) = broadcast::channel(32);
        Self {
            state: Arc::new(Mutex::new(AllowState::default())),
            events,
        }
    }
}

impl ClientAllowlist {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads approvals (and sibling `mcp-tokens.json`) from `path` and writes
    /// later changes back to disk.
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let approved = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let tokens_vec: Vec<PairedToken> = std::fs::read_to_string(token_store_path(&path))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let tokens = tokens_vec.into_iter().map(|t| (t.id.clone(), t)).collect();
        let (events, _) = broadcast::channel(32);
        Self {
            state: Arc::new(Mutex::new(AllowState {
                approved,
                pending: Vec::new(),
                control: BTreeSet::new(),
                tokens,
                store: Some(path),
            })),
            events,
        }
    }

    /// Subscribe to live hub events (`tools/list_changed`, `resources/list_changed`).
    pub fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
        self.events.subscribe()
    }

    /// Notify all connected hub clients to re-query `tools/list`.
    pub fn notify_tools_changed(&self) {
        let _ = self.events.send(HubEvent::ToolsListChanged);
    }

    /// Notify all connected hub clients to re-query `resources/list`.
    pub fn notify_resources_changed(&self) {
        let _ = self.events.send(HubEvent::ResourcesListChanged);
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

    fn persist_tokens(state: &AllowState) {
        let Some(ref path) = state.store else { return };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let list: Vec<&PairedToken> = state.tokens.values().collect();
        match serde_json::to_vec_pretty(&list) {
            Ok(bytes) => {
                if let Err(err) = write_private_atomic(&token_store_path(path), &bytes) {
                    tracing::warn!("could not save MCP client tokens: {err}");
                }
            }
            Err(err) => tracing::warn!("could not encode MCP client tokens: {err}"),
        }
    }

    /// Issue a new paired client token. Returns `(metadata, raw_secret)`; the
    /// raw secret is shown once and only its SHA-256 hash is persisted.
    pub fn issue_token(
        &self,
        label: impl Into<String>,
        allow_control: bool,
    ) -> (PairedToken, String) {
        let secret = generate_token_secret();
        let entry = PairedToken {
            id: Uuid::new_v4().to_string(),
            label: label.into(),
            token_hash: sha256_hex(&secret),
            allow_control,
        };
        self.with(|s| {
            s.tokens.insert(entry.id.clone(), entry.clone());
            Self::persist_tokens(s);
        });
        (entry, secret)
    }

    /// Verify a presented bearer/capability token in constant time.
    pub fn verify_token(&self, secret: &str) -> Option<PairedToken> {
        let candidate = sha256_hex(secret);
        let candidate_bytes = candidate.as_bytes();
        self.with(|s| {
            s.tokens
                .values()
                .find(|t| constant_time_eq(t.token_hash.as_bytes(), candidate_bytes))
                .cloned()
        })
    }

    /// Revoke a paired client token by id and notify connected clients.
    pub fn revoke_token(&self, id: &str) -> bool {
        let removed = self.with(|s| {
            let removed = s.tokens.remove(id).is_some();
            if removed {
                Self::persist_tokens(s);
            }
            removed
        });
        if removed {
            self.notify_tools_changed();
        }
        removed
    }

    pub fn tokens(&self) -> Vec<PairedToken> {
        self.with(|s| s.tokens.values().cloned().collect())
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
        if let Some(token_id) = client_key.strip_prefix("token:") {
            return self.revoke_token(token_id);
        }
        let removed = self.with(|s| {
            s.control.remove(client_key);
            let removed = s.approved.remove(client_key);
            if removed {
                Self::persist(s);
            }
            removed
        });
        if removed {
            self.notify_tools_changed();
        }
        removed
    }

    /// Drops a waiting request without approving it.
    pub fn dismiss(&self, client_key: &str) {
        self.with(|s| s.pending.retain(|p| p.key != client_key));
    }

    pub fn is_approved(&self, client_key: &str) -> bool {
        if let Some(token_id) = client_key.strip_prefix("token:") {
            return self.with(|s| s.tokens.contains_key(token_id));
        }
        self.with(|s| s.approved.contains(client_key))
    }

    /// Lets an approved program drive the window until the app closes.
    /// Returns false when the program is not approved.
    pub fn allow_control(&self, client_key: &str) -> bool {
        let ok = if let Some(token_id) = client_key.strip_prefix("token:") {
            self.with(|s| {
                if let Some(tok) = s.tokens.get_mut(token_id) {
                    tok.allow_control = true;
                    Self::persist_tokens(s);
                    true
                } else {
                    false
                }
            })
        } else {
            self.with(|s| {
                let approved = s.approved.contains(client_key);
                if approved {
                    s.control.insert(client_key.to_string());
                }
                approved
            })
        };
        if ok {
            self.notify_tools_changed();
        }
        ok
    }

    pub fn stop_control(&self, client_key: &str) {
        if let Some(token_id) = client_key.strip_prefix("token:") {
            self.with(|s| {
                if let Some(tok) = s.tokens.get_mut(token_id) {
                    tok.allow_control = false;
                    Self::persist_tokens(s);
                }
            });
        } else {
            self.with(|s| {
                s.control.remove(client_key);
            });
        }
        self.notify_tools_changed();
    }

    pub fn stop_all_control(&self) {
        self.with(|s| {
            s.control.clear();
            let mut changed_tokens = false;
            for tok in s.tokens.values_mut() {
                if tok.allow_control {
                    tok.allow_control = false;
                    changed_tokens = true;
                }
            }
            if changed_tokens {
                Self::persist_tokens(s);
            }
        });
        self.notify_tools_changed();
    }

    pub fn may_control(&self, client_key: &str) -> bool {
        if let Some(token_id) = client_key.strip_prefix("token:") {
            return self.with(|s| s.tokens.get(token_id).is_some_and(|t| t.allow_control));
        }
        self.with(|s| s.control.contains(client_key))
    }

    /// Whether any program or paired token may drive the window now.
    pub fn any_control(&self) -> bool {
        self.with(|s| !s.control.is_empty() || s.tokens.values().any(|t| t.allow_control))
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
    let cmdline = peer::command_line(pid);
    let is_own_bridge = std::env::current_exe().is_ok_and(|own| resolved(&own) == resolved(&exe))
        && cmdline.get(1).is_some_and(|a| a == "attach");
    let is_mcp_bridge = exe
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| stem == "nexql-mcp")
        && cmdline
            .iter()
            .skip(1)
            .any(|a| a == "attach" || a == "--attach");
    let is_bridge = is_own_bridge || is_mcp_bridge;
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

/// Serves one client until it hangs up, forwarding hub `list_changed` events
/// when `events` is provided.
pub(crate) async fn serve_client(
    reader: impl AsyncRead + Unpin + Send + 'static,
    writer: impl AsyncWrite + Unpin + Send + 'static,
    backend: Arc<dyn ToolBackend>,
    id: &str,
) {
    serve_client_with_extras(reader, writer, backend, HubExtras::default(), None, id).await;
}

pub(crate) async fn serve_client_with_extras(
    reader: impl AsyncRead + Unpin + Send + 'static,
    writer: impl AsyncWrite + Unpin + Send + 'static,
    backend: Arc<dyn ToolBackend>,
    extras: HubExtras,
    events: Option<broadcast::Receiver<HubEvent>>,
    id: &str,
) {
    let mut handler = McpHandler::new(backend)
        .with_server_title("NexQL Desktop MCP Hub")
        .with_tools_list_changed(events.is_some());
    if let Some(res) = extras.resources {
        handler = handler
            .with_resources(res)
            .with_resources_list_changed(events.is_some());
    }
    if let Some(prompts) = extras.prompts {
        handler = handler.with_prompts(prompts);
    }

    let notifier_task = events.map(|mut rx| {
        let notify_handler = handler.clone();
        tokio::spawn(async move {
            while let Ok(ev) = rx.recv().await {
                match ev {
                    HubEvent::ToolsListChanged => {
                        let _ = notify_handler.notify_tools_list_changed().await;
                    }
                    HubEvent::ResourcesListChanged => {
                        let _ = notify_handler.notify_resources_list_changed().await;
                    }
                }
            }
        })
    });

    if let Err(err) = StdioServer::from_handler(handler)
        .serve(reader, writer)
        .await
    {
        tracing::debug!(client_id = id, "MCP client disconnected: {err}");
    }
    if let Some(task) = notifier_task {
        task.abort();
    }
}

/// Parses an optional `nexql/authenticate` JSON-RPC notification line and
/// returns the presented token if well-formed.
fn parse_auth_notification(line: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    if v.get("method").and_then(|m| m.as_str()) != Some("nexql/authenticate") {
        return None;
    }
    v.get("params")
        .and_then(|p| p.get("token"))
        .and_then(|t| t.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

#[cfg(unix)]
fn revoked() -> ToolCallResult {
    ToolCallResult {
        text: "the person revoked this program's approval.".into(),
        structured: None,
        is_error: true,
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
            return revoked();
        }
        self.inner.call_tool(name, arguments).await
    }

    fn has_tool(&self, name: &str) -> bool {
        self.inner.has_tool(name)
    }

    /// Passed on, so that a cancelled request reaches the backend that can
    /// stop its query.
    async fn call_tool_cancellable(
        &self,
        name: &str,
        arguments: serde_json::Value,
        handle: CallHandle,
    ) -> ToolCallResult {
        if !self.allowlist.is_approved(&self.key) {
            return revoked();
        }
        self.inner
            .call_tool_cancellable(name, arguments, handle)
            .await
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
        Self::bind_with_extras(
            _socket_path,
            _expected_uid,
            _allowlist,
            _backend_factory,
            HubExtras::default(),
        )
    }

    pub fn bind_with_extras(
        _socket_path: impl AsRef<Path>,
        _expected_uid: u32,
        _allowlist: ClientAllowlist,
        _backend_factory: BackendFactory,
        _extras: HubExtras,
    ) -> Result<Self, HubError> {
        Err(HubError::Config(
            "AI tools outside NexQL cannot attach to the app on Windows yet. NexQL Bot and the agents it starts work".into(),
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
        Self::bind_with_extras(
            socket_path,
            expected_uid,
            allowlist,
            backend_factory,
            HubExtras::default(),
        )
    }

    pub fn bind_with_extras(
        socket_path: impl AsRef<Path>,
        expected_uid: u32,
        allowlist: ClientAllowlist,
        backend_factory: BackendFactory,
        extras: HubExtras,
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

                let Some((pid, (pending_client, watched))) =
                    peer::peer_pid(stream.as_raw_fd(), cred.pid())
                        .and_then(|pid| Some((pid, identify_client(pid)?)))
                else {
                    tracing::warn!("rejecting UDS MCP client that cannot be identified");
                    continue;
                };
                let client_key = pending_client.key.clone();
                if allowlist.is_approved(&client_key) {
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
                    let extras = extras.clone();
                    let events = allowlist.subscribe();
                    tokio::spawn(async move {
                        let (reader, writer) = stream.into_split();
                        serve_client_with_extras(
                            reader,
                            writer,
                            backend,
                            extras,
                            Some(events),
                            &client.id,
                        )
                        .await;
                    });
                    continue;
                }

                // Not pre-approved by executable path: allow an immediate
                // `nexql/authenticate` frame carrying a paired client token.
                let allowlist_c = allowlist.clone();
                let backend_factory_c = Arc::clone(&backend_factory);
                let extras_c = extras.clone();
                tokio::spawn(async move {
                    let (read_half, write_half) = stream.into_split();
                    let mut buf_reader = BufReader::new(read_half);
                    let mut first_line = String::new();
                    let read_ok = tokio::time::timeout(
                        std::time::Duration::from_millis(250),
                        buf_reader.read_line(&mut first_line),
                    )
                    .await;
                    let paired = match read_ok {
                        Ok(Ok(n)) if n > 0 && n <= 4096 => parse_auth_notification(&first_line)
                            .and_then(|tok| allowlist_c.verify_token(&tok)),
                        _ => None,
                    };
                    let Some(paired) = paired else {
                        tracing::info!(
                            client_key = pending_client.key,
                            "MCP client is waiting for approval"
                        );
                        allowlist_c.request(pending_client);
                        return;
                    };
                    let token_key = format!("token:{}", paired.id);
                    let client = HubClient {
                        id: format!("{token_key}:{}", Uuid::new_v4()),
                        key: token_key.clone(),
                        pid,
                        watched,
                    };
                    let backend: Arc<dyn ToolBackend> = Arc::new(Revocable {
                        inner: (backend_factory_c)(&client),
                        allowlist: allowlist_c.clone(),
                        key: token_key,
                    });
                    let events = allowlist_c.subscribe();
                    serve_client_with_extras(
                        buf_reader,
                        write_half,
                        backend,
                        extras_c,
                        Some(events),
                        &client.id,
                    )
                    .await;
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

    #[test]
    fn paired_tokens_authenticate_persist_and_revoke() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp-clients.json");
        let list = ClientAllowlist::load(&path);

        let (meta, secret) = list.issue_token("Cursor via npx", true);
        let key = format!("token:{}", meta.id);
        assert!(secret.starts_with("nexql_tok_"));
        assert!(list.verify_token(&secret).is_some());
        assert!(list.verify_token("nexql_tok_wrong").is_none());
        assert!(list.is_approved(&key));
        assert!(list.may_control(&key));

        let reopened = ClientAllowlist::load(&path);
        assert!(reopened.verify_token(&secret).is_some());
        assert!(reopened.may_control(&key));

        assert!(list.revoke_token(&meta.id));
        assert!(!list.is_approved(&key));
        assert!(!list.may_control(&key));
        assert!(list.verify_token(&secret).is_none());
    }

    #[tokio::test]
    async fn paired_token_client_connects_and_receives_live_list_changed() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::UnixStream;

        struct EmptyTools;
        #[async_trait::async_trait]
        impl ToolBackend for EmptyTools {
            async fn list_tools(&self) -> Vec<ToolDescriptor> {
                vec![]
            }
            async fn call_tool(
                &self,
                _name: &str,
                _arguments: serde_json::Value,
            ) -> ToolCallResult {
                ToolCallResult {
                    text: "ok".into(),
                    structured: None,
                    is_error: false,
                }
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mcp.sock");
        let allowlist = ClientAllowlist::new();
        let (meta, secret) = allowlist.issue_token("Test Agent", false);
        let factory: BackendFactory = Arc::new(|_| Arc::new(EmptyTools));

        let _hub = McpHubServer::bind(&sock, current_uid(), allowlist.clone(), factory).unwrap();

        let stream = UnixStream::connect(&sock).await.unwrap();
        let (r, mut w) = stream.into_split();
        let mut lines = BufReader::new(r).lines();

        let auth = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "nexql/authenticate",
            "params": { "token": secret }
        });
        w.write_all(format!("{auth}\n").as_bytes()).await.unwrap();
        w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n")
            .await
            .unwrap();
        w.flush().await.unwrap();

        let init_line = tokio::time::timeout(std::time::Duration::from_secs(2), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let init_json: serde_json::Value = serde_json::from_str(&init_line).unwrap();
        assert_eq!(
            init_json["result"]["capabilities"]["tools"]["listChanged"],
            true
        );

        // Granting control broadcasts `notifications/tools/list_changed` live.
        assert!(allowlist.allow_control(&format!("token:{}", meta.id)));
        let notif_line = tokio::time::timeout(std::time::Duration::from_secs(2), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            notif_line.contains("notifications/tools/list_changed"),
            "expected tools/list_changed notification, got: {notif_line}"
        );
    }

    struct NoTools;
    #[async_trait::async_trait]
    impl ToolBackend for NoTools {
        async fn list_tools(&self) -> Vec<ToolDescriptor> {
            Vec::new()
        }
        async fn call_tool(&self, _name: &str, _arguments: serde_json::Value) -> ToolCallResult {
            ToolCallResult {
                text: "ok".into(),
                structured: None,
                is_error: false,
            }
        }
    }

    #[test]
    fn secrets_hash_and_compare_safely() {
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(constant_time_eq(b"ab", b"ab"));
        assert!(!constant_time_eq(b"ab", b"ac"));
        assert!(!constant_time_eq(b"ab", b"abc"));
        let secret = generate_token_secret();
        assert!(secret.starts_with("nexql_tok_"));
        assert_eq!(secret.len(), 74);
        assert_ne!(secret, generate_token_secret());
        assert_eq!(
            child_address(Path::new("/run/nexql")),
            PathBuf::from("/run/nexql/app.sock")
        );
    }

    #[test]
    fn change_events_reach_subscribers() {
        let list = ClientAllowlist::new();
        let mut rx = list.subscribe();
        list.notify_resources_changed();
        list.notify_tools_changed();
        assert_eq!(rx.try_recv().unwrap(), HubEvent::ResourcesListChanged);
        assert_eq!(rx.try_recv().unwrap(), HubEvent::ToolsListChanged);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn approvals_and_tokens_load_from_disk_and_bad_files_start_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp-clients.json");
        let secret = "nexql_tok_fixture";
        let stored = PairedToken {
            id: "tok-1".into(),
            label: "Fixture".into(),
            token_hash: sha256_hex(secret),
            allow_control: false,
        };
        std::fs::write(&path, r#"["/bin/fixture"]"#).unwrap();
        std::fs::write(
            token_store_path(&path),
            serde_json::to_vec(&vec![&stored]).unwrap(),
        )
        .unwrap();
        let list = ClientAllowlist::load(&path);
        assert!(list.is_approved("/bin/fixture"));
        assert_eq!(list.approved(), vec!["/bin/fixture".to_string()]);
        assert_eq!(
            list.verify_token(secret).map(|t| t.label),
            Some("Fixture".to_string())
        );
        assert_eq!(list.tokens().len(), 1);

        // A stored hash of the wrong length never matches and does not panic.
        let short = PairedToken {
            id: "tok-2".into(),
            label: "Short".into(),
            token_hash: "abc".into(),
            allow_control: true,
        };
        std::fs::write(
            token_store_path(&path),
            serde_json::to_vec(&vec![&short]).unwrap(),
        )
        .unwrap();
        let list = ClientAllowlist::load(&path);
        assert!(list.verify_token(secret).is_none());
        assert!(list.may_control("token:tok-2"));

        std::fs::write(&path, "{not json").unwrap();
        std::fs::write(token_store_path(&path), "[oops").unwrap();
        let list = ClientAllowlist::load(&path);
        assert!(list.approved().is_empty() && list.tokens().is_empty());
    }

    #[test]
    fn control_grants_pending_requests_and_revocations_bookkeep() {
        let list = ClientAllowlist::new();
        assert!(!list.allow_control("/bin/x"), "not approved");
        assert!(!list.allow_control("token:missing"));
        list.approve("/bin/a");
        list.approve("/bin/b");
        assert!(list.allow_control("/bin/a"));
        assert!(list.may_control("/bin/a") && !list.may_control("/bin/b"));
        list.stop_control("/bin/a");
        assert!(!list.may_control("/bin/a") && !list.any_control());

        let (tok, _) = list.issue_token("Ctl", true);
        let key = format!("token:{}", tok.id);
        assert!(list.any_control());
        list.stop_all_control();
        assert!(!list.may_control(&key) && !list.any_control());
        assert!(list.allow_control(&key));
        list.stop_control(&key);
        assert!(!list.may_control(&key));
        assert!(list.is_approved(&key));

        // Waiting requests are de-duplicated, capped at eight, and dismissable.
        for i in 0..10 {
            list.request(PendingClient {
                key: format!("/bin/p{i}"),
                command: "p".into(),
            });
        }
        list.request(PendingClient {
            key: "/bin/p0".into(),
            command: "again".into(),
        });
        let pending = list.pending();
        assert_eq!(pending.len(), 8);
        assert_eq!(pending[0].command, "p");
        list.dismiss("/bin/p0");
        assert_eq!(list.pending().len(), 7);
        list.approve("/bin/p1");
        assert_eq!(list.pending().len(), 6);
        assert!(list.is_approved("/bin/p1"));

        assert!(!list.revoke("/bin/none"));
        assert!(list.revoke("/bin/p1"));
        assert!(!list.is_approved("/bin/p1"));
        assert!(list.revoke(&key), "token keys revoke the paired token");
        assert!(list.tokens().is_empty());
        assert!(!list.revoke_token("missing"));
    }

    #[test]
    fn failed_saves_are_logged_and_changes_still_apply() {
        let dir = tempfile::tempdir().unwrap();
        // Both files are directories, so every write fails.
        let path = dir.path().join("mcp-clients.json");
        std::fs::create_dir(&path).unwrap();
        std::fs::create_dir(token_store_path(&path)).unwrap();
        let list = ClientAllowlist::load(&path);
        list.approve("/bin/kept");
        assert!(list.is_approved("/bin/kept"));
        let (tok, secret) = list.issue_token("Still works", false);
        assert!(list.verify_token(&secret).is_some());
        assert!(list.revoke_token(&tok.id));
    }

    #[tokio::test]
    async fn revoked_programs_lose_their_calls() {
        let allowlist = ClientAllowlist::new();
        let rev = Revocable {
            inner: Arc::new(NoTools),
            allowlist: allowlist.clone(),
            key: "/bin/agent".into(),
        };
        assert!(rev.call_tool("x", serde_json::json!({})).await.is_error);
        allowlist.approve("/bin/agent");
        assert!(!rev.call_tool("x", serde_json::json!({})).await.is_error);
        allowlist.revoke("/bin/agent");
        assert!(rev.call_tool("x", serde_json::json!({})).await.is_error);
    }

    #[tokio::test]
    async fn a_cancelled_request_reaches_the_backend_behind_the_approval() {
        use tokio::io::AsyncWriteExt as _;

        /// Runs until the client cancels, and says so.
        struct Endless(tokio::sync::mpsc::UnboundedSender<&'static str>);
        #[async_trait::async_trait]
        impl ToolBackend for Endless {
            async fn list_tools(&self) -> Vec<ToolDescriptor> {
                Vec::new()
            }
            async fn call_tool(&self, _: &str, _: serde_json::Value) -> ToolCallResult {
                self.0.send("not cancellable").unwrap();
                std::future::pending().await
            }
            async fn call_tool_cancellable(
                &self,
                _: &str,
                _: serde_json::Value,
                handle: CallHandle,
            ) -> ToolCallResult {
                self.0.send("started").unwrap();
                handle.cancelled().await;
                self.0.send("cancelled").unwrap();
                revoked()
            }
        }

        let (said, mut heard) = tokio::sync::mpsc::unbounded_channel();
        let allowlist = ClientAllowlist::new();
        allowlist.approve("/bin/agent");
        let backend = Arc::new(Revocable {
            inner: Arc::new(Endless(said)),
            allowlist,
            key: "/bin/agent".into(),
        });
        let (client, server) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(server);
        let serving = tokio::spawn(async move { serve_client(reader, writer, backend, "t").await });
        let (_answers, mut requests) = tokio::io::split(client);
        requests
            .write_all(
                br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"x","arguments":{}}}
"#,
            )
            .await
            .unwrap();
        let mut next = async || {
            tokio::time::timeout(std::time::Duration::from_secs(5), heard.recv())
                .await
                .expect("the backend hears of it")
        };
        assert_eq!(next().await, Some("started"));
        requests
            .write_all(
                br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2}}
"#,
            )
            .await
            .unwrap();
        assert_eq!(next().await, Some("cancelled"));
        serving.abort();
    }

    #[tokio::test]
    async fn hub_socket_refuses_a_second_server_and_replaces_stale_files() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("hub").join("mcp.sock");
        let factory: BackendFactory = Arc::new(|_| Arc::new(NoTools));

        let first = McpHubServer::bind(
            &sock,
            current_uid(),
            ClientAllowlist::new(),
            factory.clone(),
        )
        .unwrap();
        assert_eq!(first.socket_path(), sock.as_path());
        let second = McpHubServer::bind(
            &sock,
            current_uid(),
            ClientAllowlist::new(),
            factory.clone(),
        );
        assert!(matches!(second, Err(HubError::Config(ref m)) if m.contains("already serving")));
        drop(first);

        // A leftover file that nothing listens behind is replaced.
        std::fs::write(&sock, b"stale").unwrap();
        let third =
            McpHubServer::bind(&sock, current_uid(), ClientAllowlist::new(), factory).unwrap();
        drop(third);
    }

    #[tokio::test]
    async fn clients_from_another_uid_are_hung_up_on() {
        use tokio::net::UnixStream;

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mcp.sock");
        let factory: BackendFactory = Arc::new(|_| Arc::new(NoTools));
        let _hub = McpHubServer::bind(
            &sock,
            current_uid().wrapping_add(1),
            ClientAllowlist::new(),
            factory,
        )
        .unwrap();
        let stream = UnixStream::connect(&sock).await.unwrap();
        let mut lines = BufReader::new(stream).lines();
        let next = tokio::time::timeout(std::time::Duration::from_secs(2), lines.next_line())
            .await
            .unwrap()
            .unwrap();
        assert!(
            next.is_none(),
            "the hub must close a foreign UID's connection"
        );
    }

    #[tokio::test]
    async fn unpaired_client_waits_for_approval_and_long_hellos_are_not_tokens() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::UnixStream;

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mcp.sock");
        let allowlist = ClientAllowlist::new();
        let factory: BackendFactory = Arc::new(|_| Arc::new(NoTools));
        let _hub = McpHubServer::bind(&sock, current_uid(), allowlist.clone(), factory).unwrap();

        // An oversized first line cannot carry a token, so the client waits.
        let mut stream = UnixStream::connect(&sock).await.unwrap();
        let big = "x".repeat(5000);
        stream
            .write_all(format!("{big}\n").as_bytes())
            .await
            .unwrap();
        let mut waited = 0;
        while allowlist.pending().is_empty() && waited < 300 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            waited += 1;
        }
        assert_eq!(allowlist.pending().len(), 1);
        assert!(allowlist.approved().is_empty());
    }
}
