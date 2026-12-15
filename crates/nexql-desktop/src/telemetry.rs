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
}
