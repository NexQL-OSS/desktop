//! Opt-in usage telemetry, ported from the extension's `TelemetryService`.
//!
//! Nothing is queued or sent unless the person turned "Usage telemetry" on in
//! Settings, `DO_NOT_TRACK` is unset and HIPAA strict is off. Events come from
//! a fixed allowlist; every property is allowlisted per event, bucketed or
//! truncated, and keys that look sensitive are redacted. Never SQL, results,
//! hostnames, credentials or PHI.
//!
//! Environment overrides: `NEXQL_POSTHOG_KEY` and `NEXQL_POSTHOG_HOST`
//! (an empty key keeps events local).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{Value, json};
use tokio::runtime::Runtime;

/// Public PostHog project key (write-only), the same project as the extension.
const DEFAULT_API_KEY: &str = "phc_ok5KcqPzWKC52rJHJV8Q9ALQWPKQYukgPFJj56WP8s9N";
const DEFAULT_HOST: &str = "https://us.i.posthog.com";
const FLUSH_INTERVAL: Duration = Duration::from_secs(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_BATCH: usize = 25;
/// Oldest events are dropped first so a burst cannot grow memory unbounded.
const MAX_QUEUED: usize = 500;
const MAX_VALUE_LEN: usize = 200;
const REDACTED: &str = "[redacted]";
const SENSITIVE_KEYS: &[&str] = &[
    "password",
    "secret",
    "token",
    "authorization",
    "cookie",
    "sql",
    "query",
    "database",
    "schema",
    "host",
    "user",
    "email",
    "name",
    "credential",
    "connection",
];

/// Event name → properties it may carry.
fn allowed_props(event: &str) -> Option<&'static [&'static str]> {
    Some(match event {
        "app_started" => &[],
        "app_closed" => &["durationBucket"],
        "daily_active_user" => &[],
        "connection_opened" => &["connectionKind"],
        "connection_error" => &["errorCategory"],
        "query_executed" => &["success", "durationBucket", "resultSizeBucket"],
        "feature_used" => &["feature"],
        "ai_request" => &["provider", "success"],
        "error_captured" => &["errorType"],
        _ => return None,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    pub event: String,
    pub timestamp: String,
    pub properties: BTreeMap<String, Value>,
}

pub fn duration_bucket(ms: u128) -> &'static str {
    match ms {
        0..=99 => "lt_100ms",
        100..=499 => "100_500ms",
        500..=999 => "500ms_1s",
        1_000..=4_999 => "1_5s",
        5_000..=29_999 => "5_30s",
        _ => "gte_30s",
    }
}

pub fn row_bucket(rows: u64) -> &'static str {
    match rows {
        0 => "0",
        1..=99 => "lt_100",
        100..=9_999 => "100_10k",
        10_000..=999_999 => "10k_1m",
        _ => "gte_1m",
    }
}

fn sanitize(event: &str, props: &[(&str, Value)]) -> Option<BTreeMap<String, Value>> {
    let allowed = allowed_props(event)?;
    let mut out = BTreeMap::new();
    for (key, value) in props {
        if !allowed.contains(key) {
            continue;
        }
        let lower = key.to_ascii_lowercase();
        if SENSITIVE_KEYS.iter().any(|s| lower.contains(s)) {
            out.insert((*key).to_string(), json!(REDACTED));
            continue;
        }
        let value = match value {
            Value::String(s) => Value::String(s.trim().chars().take(MAX_VALUE_LEN).collect()),
            Value::Bool(_) | Value::Number(_) => value.clone(),
            _ => continue,
        };
        out.insert((*key).to_string(), value);
    }
    Some(out)
}

fn batch_payload(api_key: &str, distinct_id: &str, events: &[Envelope]) -> Value {
    json!({
        "api_key": api_key,
        "batch": events.iter().map(|e| {
            let mut props = e.properties.clone();
            props.insert("timestamp".into(), json!(e.timestamp));
            json!({"event": e.event, "distinct_id": distinct_id, "properties": props})
        }).collect::<Vec<_>>(),
    })
}

struct Telemetry {
    runtime: Arc<Runtime>,
    enabled: AtomicBool,
    queue: Mutex<Vec<Envelope>>,
    id_path: PathBuf,
    install_id: OnceLock<String>,
    version: String,
    api_key: String,
    host: String,
    started: Instant,
    last_active_day: Mutex<String>,
}

static INSTANCE: OnceLock<Arc<Telemetry>> = OnceLock::new();

/// Whether the person's choices allow sending anything.
pub fn allowed(opt_in: bool, hipaa_strict: bool) -> bool {
    opt_in
        && !hipaa_strict
        && std::env::var_os("DO_NOT_TRACK").is_none_or(|v| v.is_empty() || v == "0")
}

/// Starts the flush loop. Call once; later calls are ignored. `enabled` should
/// come from [`allowed`]. Smoke runs and tests pass `false`.
pub fn init(runtime: Arc<Runtime>, data_dir: &Path, version: &str, enabled: bool) {
    if !cfg!(feature = "telemetry") {
        return;
    }
    let api_key = std::env::var("NEXQL_POSTHOG_KEY").unwrap_or_else(|_| DEFAULT_API_KEY.into());
    let host = std::env::var("NEXQL_POSTHOG_HOST").unwrap_or_else(|_| DEFAULT_HOST.into());
    let t = Arc::new(Telemetry {
        runtime: runtime.clone(),
        enabled: AtomicBool::new(enabled),
        queue: Mutex::new(Vec::new()),
        id_path: data_dir.join("telemetry-id"),
        install_id: OnceLock::new(),
        version: version.to_string(),
        api_key,
        host,
        started: Instant::now(),
        last_active_day: Mutex::new(String::new()),
    });
    if INSTANCE.set(t.clone()).is_err() {
        return;
    }
    runtime.spawn(async move {
        let mut tick = tokio::time::interval(FLUSH_INTERVAL);
        loop {
            tick.tick().await;
            t.clone().flush().await;
        }
    });
}

/// Turns collection on or off. Turning it off drops anything still queued.
pub fn set_enabled(on: bool) {
    if let Some(t) = INSTANCE.get() {
        t.enabled.store(on, Ordering::Relaxed);
        if !on {
            t.queue.lock().expect("telemetry queue").clear();
        }
    }
}

/// Queues an event. A no-op when telemetry is off or the event is unknown.
pub fn track(event: &str, props: &[(&str, Value)]) {
    let Some(t) = INSTANCE.get() else { return };
    if !t.enabled.load(Ordering::Relaxed) {
        return;
    }
    let Some(mut properties) = sanitize(event, props) else {
        return;
    };
    properties.insert("platform".into(), json!("desktop"));
    properties.insert("os".into(), json!(std::env::consts::OS));
    properties.insert("version".into(), json!(t.version));
    let envelope = Envelope {
        event: event.to_string(),
        timestamp: chrono::Utc::now().to_rfc3339(),
        properties,
    };
    let full = {
        let mut q = t.queue.lock().expect("telemetry queue");
        q.push(envelope);
        if q.len() > MAX_QUEUED {
            let overflow = q.len() - MAX_QUEUED;
            q.drain(..overflow);
        }
        q.len() >= MAX_BATCH
    };
    if full {
        let t = t.clone();
        t.runtime.clone().spawn(async move { t.flush().await });
    }
}

/// Fires `daily_active_user` once per calendar day per run.
pub fn track_daily_active() {
    let Some(t) = INSTANCE.get() else { return };
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let mut last = t.last_active_day.lock().expect("telemetry day");
    if *last != today {
        *last = today;
        drop(last);
        track("daily_active_user", &[]);
    }
}

/// Sends what is queued, blocking up to the send timeout. For shutdown.
pub fn shutdown() {
    let Some(t) = INSTANCE.get() else { return };
    track(
        "app_closed",
        &[(
            "durationBucket",
            json!(duration_bucket(t.started.elapsed().as_millis())),
        )],
    );
    let t2 = t.clone();
    t.runtime.block_on(async move { t2.flush().await });
}

impl Telemetry {
    fn install_id(&self) -> &str {
        self.install_id.get_or_init(|| {
            if let Ok(existing) = std::fs::read_to_string(&self.id_path) {
                let existing = existing.trim();
                if !existing.is_empty() {
                    return existing.to_string();
                }
            }
            let id = uuid::Uuid::new_v4().to_string();
            if let Some(dir) = self.id_path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = nexql_hub::write_private_atomic(&self.id_path, id.as_bytes());
            id
        })
    }

    async fn flush(self: Arc<Self>) {
        if !self.enabled.load(Ordering::Relaxed) || self.api_key.trim().is_empty() {
            return;
        }
        let batch: Vec<Envelope> = {
            let mut q = self.queue.lock().expect("telemetry queue");
            let n = q.len().min(MAX_BATCH);
            q.drain(..n).collect()
        };
        if batch.is_empty() {
            return;
        }
        let payload = batch_payload(self.api_key.trim(), self.install_id(), &batch);
        if let Err(why) = post(&self.host, &payload).await {
            // Telemetry is best effort: drop the batch, never retry or surface.
            tracing::debug!("telemetry send failed: {why}");
        }
    }
}

async fn post(host: &str, payload: &Value) -> Result<(), String> {
    let url = format!("{}/batch/", host.trim_end_matches('/'));
    let https = hyper_rustls::HttpsConnectorBuilder::new()
        .with_native_roots()
        .map_err(|e| e.to_string())?
        .https_or_http()
        .enable_http1()
        .build();
    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(https);
    let body = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    let req = http::Request::post(url)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body)))
        .map_err(|e| e.to_string())?;
    let resp = tokio::time::timeout(SEND_TIMEOUT, client.request(req))
        .await
        .map_err(|_| "timed out".to_string())?
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let _ = resp.into_body().collect().await;
    if status.is_success() {
        Ok(())
    } else {
        Err(format!("PostHog responded with {status}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_events_are_dropped() {
        assert!(sanitize("sql_text_logged", &[]).is_none());
    }

    #[test]
    fn only_allowlisted_props_survive() {
        let out = sanitize(
            "query_executed",
            &[
                ("success", json!(true)),
                ("durationBucket", json!("lt_100ms")),
                ("sql", json!("select * from patients")),
                ("host", json!("db.internal")),
            ],
        )
        .unwrap();
        assert_eq!(out.len(), 2);
        assert!(!out.contains_key("sql") && !out.contains_key("host"));
    }

    #[test]
    fn values_are_trimmed_and_capped() {
        let long = "x".repeat(500);
        let out = sanitize("feature_used", &[("feature", json!(format!("  {long}  ")))]).unwrap();
        assert_eq!(out["feature"].as_str().unwrap().len(), MAX_VALUE_LEN);
    }

    #[test]
    fn nested_values_are_ignored() {
        let out = sanitize("feature_used", &[("feature", json!({"a": 1}))]).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn buckets() {
        assert_eq!(duration_bucket(99), "lt_100ms");
        assert_eq!(duration_bucket(100), "100_500ms");
        assert_eq!(duration_bucket(30_000), "gte_30s");
        assert_eq!(row_bucket(0), "0");
        assert_eq!(row_bucket(10_000), "10k_1m");
    }

    #[test]
    fn payload_matches_posthog_batch_shape() {
        let e = Envelope {
            event: "app_started".into(),
            timestamp: "2026-12-15T00:00:00Z".into(),
            properties: BTreeMap::new(),
        };
        let p = batch_payload("k", "id-1", &[e]);
        assert_eq!(p["api_key"], "k");
        assert_eq!(p["batch"][0]["distinct_id"], "id-1");
        assert_eq!(
            p["batch"][0]["properties"]["timestamp"],
            "2026-12-15T00:00:00Z"
        );
    }

    #[test]
    fn track_before_init_is_a_noop() {
        track("app_started", &[]);
    }

    fn block_rt() -> Arc<Runtime> {
        Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
        )
    }

    /// Reads one HTTP request and returns (request head, body).
    fn read_request(stream: &mut std::net::TcpStream) -> (String, String) {
        use std::io::Read as _;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = stream.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                let len = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(str::to_string)
                    })
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let start = head_end + 4;
                if buf.len() >= start + len {
                    let body = String::from_utf8_lossy(&buf[start..start + len]).into_owned();
                    return (head, body);
                }
            }
        }
        (String::from_utf8_lossy(&buf).into_owned(), String::new())
    }

    /// A local PostHog stand-in: answers one request with `status` and hands
    /// back what it received.
    fn one_shot_server(status: u16) -> (String, std::thread::JoinHandle<(String, String)>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let received = read_request(&mut stream);
            use std::io::Write as _;
            let reply =
                format!("HTTP/1.1 {status} test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(reply.as_bytes());
            received
        });
        (format!("http://{addr}"), handle)
    }

    fn telemetry_at(dir: &Path, host: String, enabled: bool, api_key: &str) -> Arc<Telemetry> {
        Arc::new(Telemetry {
            runtime: block_rt(),
            enabled: AtomicBool::new(enabled),
            queue: Mutex::new(Vec::new()),
            id_path: dir.join("telemetry-id"),
            install_id: OnceLock::new(),
            version: "0.0.0-test".into(),
            api_key: api_key.into(),
            host,
            started: Instant::now(),
            last_active_day: Mutex::new(String::new()),
        })
    }

    fn envelope(event: &str) -> Envelope {
        Envelope {
            event: event.into(),
            timestamp: "2026-12-22T00:00:00Z".into(),
            properties: BTreeMap::from([("platform".to_string(), json!("desktop"))]),
        }
    }

    #[test]
    fn opt_in_and_hipaa_strict_gate_everything() {
        assert!(!allowed(false, false));
        assert!(!allowed(true, true));
        assert!(!allowed(false, true));
        let dnt_clear = std::env::var_os("DO_NOT_TRACK").is_none_or(|v| v.is_empty() || v == "0");
        assert_eq!(allowed(true, false), dnt_clear);
    }

    #[test]
    fn every_allowlisted_event_is_known_and_others_are_not() {
        for event in [
            "app_started",
            "app_closed",
            "daily_active_user",
            "connection_opened",
            "connection_error",
            "query_executed",
            "feature_used",
            "ai_request",
            "error_captured",
        ] {
            assert!(allowed_props(event).is_some(), "{event}");
        }
        assert!(allowed_props("query_text").is_none());
        // Props that name a connection are redacted even when allowlisted.
        let out = sanitize(
            "connection_opened",
            &[("connectionKind", json!("postgres"))],
        )
        .unwrap();
        assert_eq!(out["connectionKind"], json!(REDACTED));
        // Bool and number values pass through untouched.
        let out = sanitize(
            "ai_request",
            &[
                ("success", json!(false)),
                ("provider", json!(" anthropic ")),
            ],
        )
        .unwrap();
        assert_eq!(out["success"], json!(false));
        assert_eq!(out["provider"], json!("anthropic"));
    }

    #[test]
    fn bucket_edges_are_inclusive_at_the_lower_bound() {
        assert_eq!(duration_bucket(100), "100_500ms");
        assert_eq!(duration_bucket(499), "100_500ms");
        assert_eq!(duration_bucket(500), "500ms_1s");
        assert_eq!(duration_bucket(999), "500ms_1s");
        assert_eq!(duration_bucket(1_000), "1_5s");
        assert_eq!(duration_bucket(5_000), "5_30s");
        assert_eq!(duration_bucket(29_999), "5_30s");
        assert_eq!(row_bucket(1), "lt_100");
        assert_eq!(row_bucket(99), "lt_100");
        assert_eq!(row_bucket(100), "100_10k");
        assert_eq!(row_bucket(999_999), "10k_1m");
        assert_eq!(row_bucket(1_000_000), "gte_1m");
    }

    #[test]
    fn install_id_is_read_back_or_created_once() {
        let dir = tempfile::tempdir().unwrap();
        let existing = telemetry_at(dir.path(), String::new(), false, "");
        std::fs::write(&existing.id_path, "  kept-id \n").unwrap();
        assert_eq!(existing.install_id(), "kept-id");

        let nested = dir.path().join("fresh").join("data");
        let fresh = telemetry_at(&nested, String::new(), false, "");
        let id = fresh.install_id().to_string();
        assert_eq!(id.len(), 36, "a v4 UUID: {id}");
        assert_eq!(std::fs::read_to_string(&fresh.id_path).unwrap(), id);
        // The same instance keeps its id.
        assert_eq!(fresh.install_id(), id);

        // An empty id file is replaced by a new id.
        let blank_dir = tempfile::tempdir().unwrap();
        let blank = telemetry_at(blank_dir.path(), String::new(), false, "");
        std::fs::write(&blank.id_path, "   ").unwrap();
        assert_eq!(blank.install_id().len(), 36);
    }

    #[test]
    fn post_sends_the_batch_to_the_batch_endpoint() {
        let rt = block_rt();
        let (host, server) = one_shot_server(200);
        let payload = batch_payload("key-1", "install-1", &[envelope("app_started")]);
        rt.block_on(post(&host, &payload)).unwrap();
        let (head, body) = server.join().unwrap();
        assert!(head.starts_with("POST /batch/ "), "{head}");
        assert!(
            head.to_ascii_lowercase()
                .contains("content-type: application/json")
        );
        let sent: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(sent, payload);
        assert!(!body.contains("sql"));
    }

    #[test]
    fn post_reports_a_refused_status_and_an_unreachable_host() {
        let rt = block_rt();
        let (host, server) = one_shot_server(503);
        let err = rt
            .block_on(post(&host, &json!({"api_key": "k", "batch": []})))
            .unwrap_err();
        assert_eq!(err, "PostHog responded with 503 Service Unavailable");
        server.join().unwrap();

        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        assert!(
            rt.block_on(post(&format!("http://127.0.0.1:{port}"), &json!({})))
                .is_err()
        );
    }

    #[test]
    fn flush_sends_at_most_one_batch_and_keeps_the_rest_queued() {
        let dir = tempfile::tempdir().unwrap();
        let (host, server) = one_shot_server(200);
        let t = telemetry_at(dir.path(), host, true, "  key-2  ");
        {
            let mut q = t.queue.lock().unwrap();
            q.extend((0..MAX_BATCH + 5).map(|_| envelope("feature_used")));
        }
        block_rt().block_on(t.clone().flush());
        let (_, body) = server.join().unwrap();
        let sent: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(sent["api_key"], "key-2", "the key is trimmed");
        assert_eq!(sent["batch"].as_array().unwrap().len(), MAX_BATCH);
        assert_eq!(t.queue.lock().unwrap().len(), 5);
        let install = std::fs::read_to_string(&t.id_path).unwrap();
        assert_eq!(sent["batch"][0]["distinct_id"], install.as_str());
    }

    #[test]
    fn a_failed_send_drops_the_batch_without_retrying() {
        let dir = tempfile::tempdir().unwrap();
        let (host, server) = one_shot_server(500);
        let t = telemetry_at(dir.path(), host, true, "key-3");
        t.queue.lock().unwrap().push(envelope("app_started"));
        block_rt().block_on(t.clone().flush());
        server.join().unwrap();
        assert!(t.queue.lock().unwrap().is_empty(), "best effort: no retry");
    }

    #[test]
    fn flush_does_nothing_when_off_keyless_or_empty() {
        let dir = tempfile::tempdir().unwrap();
        // The host is never contacted in these cases, so an unreachable one is fine.
        let off = telemetry_at(dir.path(), "http://127.0.0.1:9".into(), false, "key");
        off.queue.lock().unwrap().push(envelope("app_started"));
        block_rt().block_on(off.clone().flush());
        assert_eq!(off.queue.lock().unwrap().len(), 1);

        let keyless = telemetry_at(dir.path(), "http://127.0.0.1:9".into(), true, "   ");
        keyless.queue.lock().unwrap().push(envelope("app_started"));
        block_rt().block_on(keyless.clone().flush());
        assert_eq!(keyless.queue.lock().unwrap().len(), 1);

        let empty = telemetry_at(dir.path(), "http://127.0.0.1:9".into(), true, "key");
        block_rt().block_on(empty.clone().flush());
        assert!(empty.queue.lock().unwrap().is_empty());
    }
}
