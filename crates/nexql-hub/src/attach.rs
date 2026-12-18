use std::path::Path;

#[cfg(unix)]
use tokio::io::copy_bidirectional;
use tokio::io::{AsyncRead, AsyncWrite};
#[cfg(unix)]
use tokio::net::UnixStream;

use crate::error::HubError;

/// Bridges an arbitrary stdio/stream pair into a running NexQL Desktop UDS hub.
#[cfg(unix)]
pub async fn attach_stream<S>(socket_path: impl AsRef<Path>, mut stdio: S) -> Result<(), HubError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut stream = UnixStream::connect(socket_path.as_ref()).await?;
    // Without a runtime directory the socket sits in a shared one, where
    // another user could be listening in the app's place.
    if stream.peer_cred()?.uid() != crate::ipc::current_uid() {
        return Err(HubError::Config(
            "the socket belongs to another user".into(),
        ));
    }
    let _ = copy_bidirectional(&mut stdio, &mut stream).await?;
    Ok(())
}

/// The same for the pipe of one chat answer. Windows has no hub to attach to
/// yet (see `McpHubServer`).
#[cfg(windows)]
pub async fn attach_stream<S>(socket_path: impl AsRef<Path>, stdio: S) -> Result<(), HubError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    crate::pipe::attach(socket_path.as_ref(), stdio).await
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::Arc;

    use nexql_conn::ConnectionParams;
    use nexql_policy::{AccessMode, PolicyCaps};
    use nexql_tools::{ConnectionInfo, ToolRouter, ToolSession, policy_from_profile};
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use super::*;
    use crate::ipc::{BackendFactory, ClientAllowlist, McpHubServer, current_uid};
    use crate::scoped::{McpSessionContext, ScopedToolBackend};

    async fn test_session() -> Arc<ToolSession> {
        let local_params = ConnectionParams {
            host: Some("127.0.0.1".into()),
            port: Some(5432),
            dbname: Some("claims".into()),
            user: Some("postgres".into()),
            ..Default::default()
        };
        let staging_params = ConnectionParams {
            host: Some("127.0.0.1".into()),
            port: Some(5432),
            dbname: Some("staging_db".into()),
            user: Some("postgres".into()),
            ..Default::default()
        };
        ToolSession::from_connections(
            vec![
                ConnectionInfo {
                    id: "prod".into(),
                    name: "prod".into(),
                    host: Some("127.0.0.1".into()),
                    port: Some(5432),
                    database: Some("claims".into()),
                    params: local_params,
                    policy: policy_from_profile(None, AccessMode::Read, PolicyCaps::default()),
                },
                ConnectionInfo {
                    id: "staging".into(),
                    name: "staging".into(),
                    host: Some("127.0.0.1".into()),
                    port: Some(5432),
                    database: Some("staging_db".into()),
                    params: staging_params,
                    policy: policy_from_profile(None, AccessMode::Read, PolicyCaps::default()),
                },
            ],
            Some("prod".into()),
        )
        .await
        .expect("build test ToolSession")
    }

    #[tokio::test]
    async fn uds_hub_round_trip_with_isolated_client_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("mcp.sock");
        let uid = current_uid();

        let allowlist = ClientAllowlist::new();
        let session = test_session().await;
        let factory: BackendFactory = Arc::new(move |client| {
            let ctx = McpSessionContext::new(
                client.id.clone(),
                Some("prod".into()),
                Some("claims".into()),
            );
            let router = ToolRouter::new(Arc::clone(&session));
            Arc::new(ScopedToolBackend::new(Arc::clone(&session), router, ctx))
        });

        let _hub =
            McpHubServer::bind(&sock_path, uid, allowlist.clone(), factory).expect("bind UDS hub");

        // Being the same user is not enough: an unapproved program is closed.
        let mut rejected = UnixStream::connect(&sock_path).await.unwrap();
        let mut rejected_line = String::new();
        rejected
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n")
            .await
            .unwrap();
        let read_res = BufReader::new(&mut rejected)
            .read_line(&mut rejected_line)
            .await;
        assert!(
            matches!(read_res, Ok(0))
                || matches!(
                    read_res,
                    Err(ref e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
                        )
                ),
            "unapproved client must be closed/reset before RPC, got: {read_res:?}"
        );

        // The rejected program shows up as a request; approve it, then connect
        // 2 concurrent clients via attach_stream.
        let pending = allowlist.pending();
        assert_eq!(pending.len(), 1, "{pending:?}");
        let me = std::env::current_exe().unwrap();
        assert_eq!(pending[0].key, me.to_string_lossy());
        allowlist.approve(pending[0].key.clone());
        assert!(allowlist.pending().is_empty());

        let (c1_local, c1_bridge) = tokio::io::duplex(16 * 1024);
        let (c2_local, c2_bridge) = tokio::io::duplex(16 * 1024);

        let sp1 = sock_path.clone();
        let b1 = tokio::spawn(async move { attach_stream(sp1, c1_bridge).await });
        let sp2 = sock_path.clone();
        let b2 = tokio::spawn(async move { attach_stream(sp2, c2_bridge).await });

        let (r1, mut w1) = tokio::io::split(c1_local);
        let (r2, mut w2) = tokio::io::split(c2_local);
        let mut lines1 = BufReader::new(r1).lines();
        let mut lines2 = BufReader::new(r2).lines();

        // Client 1 initializes and switches its own scoped connection to staging.
        w1.write_all(
            br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"switch_connection","arguments":{"connection_id":"staging","database":"staging_db"}}}
"#,
        )
        .await
        .unwrap();

        let init1: Value =
            serde_json::from_str(&lines1.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(
            init1["result"]["serverInfo"]["title"],
            "NexQL Desktop MCP Hub"
        );
        let sw1: Value = serde_json::from_str(&lines1.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(
            sw1["result"]["structuredContent"]["connection_id"],
            "staging"
        );

        // Client 2 calls tools/list and switch_connection (should still start on prod/claims independently).
        w2.write_all(
            br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}
{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}
"#,
        )
        .await
        .unwrap();
        let _init2: Value =
            serde_json::from_str(&lines2.next_line().await.unwrap().unwrap()).unwrap();
        let tools2: Value =
            serde_json::from_str(&lines2.next_line().await.unwrap().unwrap()).unwrap();
        let tool_list = tools2["result"]["tools"].as_array().unwrap();
        assert!(tool_list.iter().any(|t| t["name"] == "search_schema"));
        assert!(json!(tool_list).to_string().contains("run_select"));
        let listed = |name: &str| tool_list.iter().any(|t| t["name"] == name);
        for name in ["save_profile", "import_profile", "export_profile"] {
            assert!(!listed(name), "{name}");
        }
        // Not listed is not enough: the router runs what it is asked for.
        w2.write_all(
            br#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"import_profile","arguments":{"content":""}}}
"#,
        )
        .await
        .unwrap();
        let refused = lines2.next_line().await.unwrap().unwrap();
        assert!(refused.contains("not offered here"), "{refused}");

        // Revoking ends what is already connected.
        allowlist.revoke(&me.to_string_lossy());
        w2.write_all(
            br#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"list_connections","arguments":{}}}
"#,
        )
        .await
        .unwrap();
        // Revoking emits `notifications/tools/list_changed` and rejects further calls.
        let mut revoked = lines2.next_line().await.unwrap().unwrap();
        if revoked.contains("notifications/tools/list_changed") {
            revoked = lines2.next_line().await.unwrap().unwrap();
        }
        assert!(revoked.contains("revoked"), "{revoked}");

        drop(lines1);
        drop(lines2);
        let _ = w1.shutdown().await;
        let _ = w2.shutdown().await;
        drop(w1);
        drop(w2);
        let _ = b1.await;
        let _ = b2.await;
    }
}
