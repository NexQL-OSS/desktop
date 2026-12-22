//! The Windows side of [`crate::ChildServer`]: a named pipe that serves only
//! processes this app started (ADR-012).
//!
//! Everything here fails closed: a process that cannot be read is refused.

use std::collections::HashMap;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use nexql_proto::ToolBackend;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
use tokio::task::JoinHandle;
use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, FILETIME, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::error::HubError;
use crate::ipc::serve_client;

const PIPE_PREFIX: &str = r"\\.\pipe\";

/// An MCP server for an agent this app started itself. Only processes that
/// descend from the app are served. Dropping it disconnects them.
pub struct ChildServer {
    accept_task: JoinHandle<()>,
}

impl ChildServer {
    /// Serves `address`, from [`crate::child_address`].
    pub fn bind(
        address: impl AsRef<Path>,
        backend: Arc<dyn ToolBackend>,
    ) -> Result<Self, HubError> {
        Self::bind_for(address.as_ref(), backend, std::process::id())
    }

    fn bind_for(
        address: &Path,
        backend: Arc<dyn ToolBackend>,
        ancestor: u32,
    ) -> Result<Self, HubError> {
        let name = address.as_os_str().to_owned();
        // Fails when someone else already has a pipe of this name. Clients on
        // other machines are refused by default.
        let mut waiting = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&name)?;
        let accept_task = tokio::spawn(async move {
            // Dropped with this task, which ends every connection.
            let mut clients = tokio::task::JoinSet::new();
            loop {
                let connected = waiting.connect().await;
                // The next one must exist before this one is handed over, or a
                // client could find no pipe.
                let next = match ServerOptions::new().create(&name) {
                    Ok(next) => next,
                    Err(err) => {
                        tracing::warn!("the agent pipe closed: {err}");
                        break;
                    }
                };
                let stream = std::mem::replace(&mut waiting, next);
                // It hung up before it was served.
                if connected.is_err() {
                    continue;
                }
                if !client_pid(&stream).is_some_and(|pid| descends_from(pid, ancestor)) {
                    tracing::warn!("rejecting a process this app did not start");
                    continue;
                }
                let backend = Arc::clone(&backend);
                clients.spawn(async move {
                    let (reader, writer) = tokio::io::split(stream);
                    serve_client(reader, writer, backend, "child").await;
                });
            }
            while clients.join_next().await.is_some() {}
        });
        Ok(Self { accept_task })
    }
}

impl Drop for ChildServer {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

/// Joins `stdio` to the app's pipe at `address` until either end closes.
pub(crate) async fn attach<S>(address: &Path, mut stdio: S) -> Result<(), HubError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if !address.to_string_lossy().starts_with(PIPE_PREFIX) {
        return Err(HubError::Config(
            "AI tools outside NexQL cannot attach to the app on Windows yet. NexQL Bot and the agents it starts work".into(),
        ));
    }
    let mut tries = 0;
    let mut stream = loop {
        match ClientOptions::new().open(address) {
            Ok(stream) => break stream,
            // Taken by another client; the server is opening the next one.
            Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && tries < 50 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(err) => return Err(err.into()),
        }
    };
    // Another program could be listening in the app's place.
    let mut server = 0;
    // SAFETY: the handle is open, and `server` is valid for writes.
    let known = unsafe { GetNamedPipeServerProcessId(stream.as_raw_handle(), &raw mut server) };
    if known == 0 || !descends_from(std::process::id(), server) {
        return Err(HubError::Config(
            "the pipe does not belong to the app that started this".into(),
        ));
    }
    // A pipe cannot close one direction only, so the server would never learn
    // that the agent is done: the first end to close ends both.
    let (mut from_agent, mut to_agent) = tokio::io::split(&mut stdio);
    let (mut from_app, mut to_app) = tokio::io::split(&mut stream);
    tokio::select! {
        done = tokio::io::copy(&mut from_agent, &mut to_app) => done?,
        done = tokio::io::copy(&mut from_app, &mut to_agent) => done?,
    };
    Ok(())
}

fn client_pid(stream: &NamedPipeServer) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: the handle is open, and `pid` is valid for writes.
    let known = unsafe { GetNamedPipeClientProcessId(stream.as_raw_handle(), &raw mut pid) };
    (known != 0 && pid != 0).then_some(pid)
}

/// Every running process and the number of the one that started it.
fn parents() -> Option<HashMap<u32, u32>> {
    // SAFETY: takes no pointers.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: just opened, and owned by nothing else.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    // SAFETY: the structure is plain numbers, for which zero is valid.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut found = HashMap::new();
    // SAFETY: the snapshot is open, and `entry` has its size filled in.
    let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle(), &raw mut entry) };
    while more != 0 {
        found.insert(entry.th32ProcessID, entry.th32ParentProcessID);
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot.as_raw_handle(), &raw mut entry) };
    }
    Some(found)
}

/// When `pid` started.
fn started(pid: u32) -> Option<u64> {
    // SAFETY: takes no pointers.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    // SAFETY: just opened, and owned by nothing else.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: the handle is open, and all four are valid for writes.
    let read = unsafe {
        GetProcessTimes(
            process.as_raw_handle(),
            &raw mut created,
            &raw mut exited,
            &raw mut kernel,
            &raw mut user,
        )
    };
    (read != 0)
        .then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

/// Whether `pid` is `ancestor` or was started, directly or not, by it.
///
/// Windows keeps the parent's number after the parent ends, and may give that
/// number to a new process. A parent younger than its child is such a one.
fn descends_from(mut pid: u32, ancestor: u32) -> bool {
    if pid == ancestor {
        return true;
    }
    let Some(parents) = parents() else {
        return false;
    };
    let Some(mut born) = started(pid) else {
        return false;
    };
    // The limit only guards against a loop.
    for _ in 0..64 {
        let Some(&parent) = parents.get(&pid) else {
            return false;
        };
        match started(parent) {
            Some(at) if at <= born => born = at,
            _ => return false,
        }
        if parent == ancestor {
            return true;
        }
        pid = parent;
    }
    false
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use nexql_proto::{ToolCallResult, ToolDescriptor};
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    use super::*;

    struct Echo;

    #[async_trait::async_trait]
    impl ToolBackend for Echo {
        async fn list_tools(&self) -> Vec<ToolDescriptor> {
            Vec::new()
        }
        async fn call_tool(&self, name: &str, _arguments: Value) -> ToolCallResult {
            ToolCallResult {
                text: format!("called {name}"),
                structured: None,
                is_error: false,
            }
        }
    }

    /// A process that waits until it is killed.
    fn waiting_child() -> std::process::Child {
        Command::new("cmd")
            .args(["/c", "pause"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[tokio::test]
    async fn a_process_of_the_app_is_served_through_the_bridge() {
        let address = crate::child_address(Path::new("unused"));
        let _server = ChildServer::bind(&address, Arc::new(Echo)).unwrap();
        // Two at once: the next pipe opens as soon as one is taken.
        for _ in 0..2 {
            let (agent, bridge) = tokio::io::duplex(16 * 1024);
            let to = address.clone();
            let attached = tokio::spawn(async move { crate::attach_stream(to, bridge).await });
            let (reader, mut writer) = tokio::io::split(agent);
            let mut lines = BufReader::new(reader).lines();
            let calls = [
                json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                       "params": {"protocolVersion": "2025-06-18"}}),
                json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                       "params": {"name": "ping", "arguments": {}}}),
            ];
            for call in calls {
                writer
                    .write_all(format!("{call}\n").as_bytes())
                    .await
                    .unwrap();
            }
            assert!(lines.next_line().await.unwrap().is_some());
            let answer = lines.next_line().await.unwrap().unwrap();
            assert!(answer.contains("called ping"), "{answer}");
            // The agent going away ends the bridge.
            writer.shutdown().await.unwrap();
            tokio::time::timeout(Duration::from_secs(10), attached)
                .await
                .expect("the bridge ended")
                .unwrap()
                .unwrap();
        }
    }

    #[tokio::test]
    async fn a_process_the_app_did_not_start_is_hung_up_on() {
        let address = crate::child_address(Path::new("unused"));
        let mut other = waiting_child();
        // Served for `other`, which this process does not descend from.
        let _server = ChildServer::bind_for(&address, Arc::new(Echo), other.id()).unwrap();
        let mut stream = ClientOptions::new().open(&address).unwrap();
        let _ = stream
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n")
            .await;
        let mut line = String::new();
        let read = tokio::time::timeout(
            Duration::from_secs(10),
            BufReader::new(&mut stream).read_line(&mut line),
        )
        .await
        .expect("it was hung up on");
        assert!(matches!(read, Ok(0) | Err(_)), "{line}");
        other.kill().unwrap();
        other.wait().unwrap();
    }

    #[test]
    fn only_own_processes_count_as_children() {
        let me = std::process::id();
        let mut child = waiting_child();
        assert!(descends_from(me, me));
        assert!(descends_from(child.id(), me));
        assert!(!descends_from(me, child.id()));
        assert!(!descends_from(u32::MAX - 3, me), "no such process");
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
