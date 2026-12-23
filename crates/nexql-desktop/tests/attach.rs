//! The real `nexql-desktop attach` process against a per-answer socket.
#![cfg(target_os = "linux")]

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use async_trait::async_trait;
use nexql_proto::{ToolBackend, ToolCallResult, ToolDescriptor};
use serde_json::{Value, json};

struct Ping;

#[async_trait]
impl ToolBackend for Ping {
    async fn list_tools(&self) -> Vec<ToolDescriptor> {
        vec![ToolDescriptor {
            name: "app_ping".into(),
            title: String::new(),
            output_schema: None,
            description: String::new(),
            input_schema: json!({"type": "object"}),
            annotations: None,
        }]
    }
    async fn call_tool(&self, name: &str, _: Value) -> ToolCallResult {
        ToolCallResult {
            text: name.into(),
            structured: None,
            is_error: false,
        }
    }
}

const ASK: &str = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\",\"params\":{}}\n";

fn bridge(socket: &Path) -> Vec<String> {
    vec![
        env!("CARGO_BIN_EXE_nexql-desktop").into(),
        "attach".into(),
        "--socket".into(),
        socket.to_string_lossy().into_owned(),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_processes_started_by_the_app_are_served() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("app.sock");
    let server = nexql_hub::ChildServer::bind(&socket, Arc::new(Ping)).unwrap();

    // Through a shell in between, as an agent CLI would start it.
    let args = bridge(&socket);
    let mut child = Command::new("sh")
        .args(["-c", "\"$@\"; true", "sh"])
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(ASK.as_bytes()).unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains("app_ping"), "{line}");
    drop(stdin);
    child.wait().unwrap();

    // The same program once its parent has gone belongs to someone else.
    let (input, output) = (dir.path().join("in"), dir.path().join("out"));
    let done = dir.path().join("done");
    std::fs::write(&input, ASK).unwrap();
    let script = "(sleep 0.5; \"$@\" <\"$IN\" >\"$OUT\" 2>/dev/null; touch \"$DONE\") &";
    let status = Command::new("sh")
        .args(["-c", script, "sh"])
        .args(&args)
        .envs([("IN", &input), ("OUT", &output), ("DONE", &done)])
        .status()
        .unwrap();
    assert!(status.success());
    for _ in 0..100 {
        if done.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(done.exists(), "the orphan ended");
    assert_eq!(std::fs::read_to_string(&output).unwrap(), "");

    drop(server);
    assert!(!socket.exists());
}
