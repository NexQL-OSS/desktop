//! NexQL AI: the managed gateway at `nexql.astrx.dev/api`.
//!
//! The gateway answers chat requests on the OpenAI wire, so the provider
//! code in [`crate::provider`] needs no special case beyond the URL. What it
//! does need is a session instead of an API key. A session comes from a
//! NexQL license key (`POST /auth/session`) or from a GitHub login for free
//! users (`POST /auth/free-session`), lasts an hour, and is renewed with a
//! refresh token (`POST /auth/refresh`) that lasts ninety days.
//!
//! The gateway, not this crate, picks the model: the app sends one of three
//! aliases (`smart`, `engineer`, `architect`), checks the plan, and keeps the
//! per-user monthly token allowance. Nothing here stores a session; the
//! desktop app keeps it in the OS keyring (`nexql-desktop/src/ai_session.rs`).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::AiError;
use crate::provider::AiClient;

/// Where the gateway lives. `NEXQL_API_BASE` overrides it (local testing).
pub const DEFAULT_API_BASE: &str = "https://nexql.astrx.dev/api";

/// A session is renewed when less than this is left of its hour.
const RENEW_WITHIN_SECS: i64 = 300;

const QUICK: Duration = Duration::from_secs(20);

pub fn api_base() -> String {
    std::env::var("NEXQL_API_BASE")
        .ok()
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .filter(|v| v.starts_with("https://") || v.starts_with("http://localhost"))
        .unwrap_or_else(|| DEFAULT_API_BASE.to_string())
}

/// The GitHub OAuth app that free sign-in uses (device flow must be enabled
/// on it). The id is public. `NEXQL_GITHUB_CLIENT_ID` wins; release builds can
/// bake one in with the same variable at compile time.
pub fn github_client_id() -> Option<String> {
    std::env::var("NEXQL_GITHUB_CLIENT_ID")
        .ok()
        .or_else(|| option_env!("NEXQL_GITHUB_CLIENT_ID").map(str::to_string))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// A signed-in NexQL AI session.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewaySession {
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds at which the access token stops working.
    pub expires_at: i64,
    #[serde(default)]
    pub email: Option<String>,
    /// `free`, `sponsor` or `singularity`, as the gateway last said.
    #[serde(default)]
    pub tier: Option<String>,
}

// Tokens must never reach a log line.
impl std::fmt::Debug for GatewaySession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewaySession")
            .field("email", &self.email)
            .field("tier", &self.tier)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl GatewaySession {
    /// True when the access token is expired or about to be.
    pub fn needs_renewal(&self, now: i64) -> bool {
        self.expires_at - now < RENEW_WITHIN_SECS
    }

    /// "you@example.com (Free)", or just the plan.
    pub fn who(&self) -> String {
        let plan = match self.tier.as_deref() {
            Some("sponsor") => "Sponsor",
            Some("singularity") => "Singularity",
            _ => "Free",
        };
        match self.email.as_deref().filter(|e| !e.is_empty()) {
            Some(email) => format!("{email} ({plan})"),
            None => format!("{plan} plan"),
        }
    }
}

/// A session out of the gateway's token response. `previous` supplies what a
/// refresh response leaves out (the email and plan).
pub fn parse_session(
    raw: &str,
    now: i64,
    previous: Option<&GatewaySession>,
) -> Result<GatewaySession, AiError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| AiError::Json(e.to_string()))?;
    let text = |key: &str| v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty());
    let Some(access) = text("access_token") else {
        let why = text("error_description")
            .or_else(|| text("error"))
            .unwrap_or("the gateway sent no session");
        return Err(AiError::Http(format!("Sign-in failed: {why}")));
    };
    let refresh = text("refresh_token")
        .or_else(|| previous.map(|p| p.refresh_token.as_str()))
        .unwrap_or_default();
    let ttl = v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);
    Ok(GatewaySession {
        access_token: access.to_string(),
        refresh_token: refresh.to_string(),
        expires_at: now + ttl,
        email: text("email")
            .map(str::to_string)
            .or_else(|| previous.and_then(|p| p.email.clone())),
        tier: text("tier")
            .map(str::to_string)
            .or_else(|| previous.and_then(|p| p.tier.clone())),
    })
}

/// A friendly message for the gateway's own error codes, or `None` for any
/// other response.
pub fn gateway_error_message(status: u16, body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body.trim()).ok()?;
    let code = v.get("error")?.as_str()?;
    let reset = v
        .get("resetAt")
        .and_then(Value::as_str)
        .map(|r| format!(" It resets on {}.", r.split('T').next().unwrap_or(r)))
        .unwrap_or_default();
    let tier = v.get("requiredTier").and_then(Value::as_str);
    Some(match code {
        "quota_exceeded" => format!(
            "You have used this month's free NexQL AI allowance.{reset} Add your own API key in Settings → AI assistant to keep going, or upgrade your plan."
        ),
        "tier_required" => format!(
            "This model needs the {} plan. Pick another model.",
            tier.unwrap_or("paid")
        ),
        "rate_limited" => "Too many requests in a row. Wait a minute and try again.".into(),
        "free_ai_disabled" => {
            "NexQL AI is switched off for now. Try again later or use your own API key.".into()
        }
        "pool_exhausted" | "gateway_unavailable" => {
            "NexQL AI is busy or unavailable. Try again in a minute.".into()
        }
        "Unauthorized" if status == 401 => {
            "Your NexQL sign-in has expired. Sign in again in Settings → AI assistant.".into()
        }
        _ => return None,
    })
}

async fn post(client: &AiClient, path: &str, body: &Value) -> Result<String, AiError> {
    let url = format!("{}{path}", api_base());
    let headers = [("content-type".to_string(), "application/json".to_string())];
    client.post_json(&url, &headers, body, QUICK).await
}

/// Signs in with a NexQL license key.
pub async fn sign_in_with_license(
    client: &AiClient,
    license_key: &str,
    instance_id: &str,
    device_name: &str,
) -> Result<GatewaySession, AiError> {
    let raw = post(
        client,
        "/auth/session",
        &json!({
            "licenseKey": license_key.trim(),
            "instanceId": instance_id,
            "deviceId": instance_id,
            "deviceName": device_name,
        }),
    )
    .await
    .map_err(sign_in_error)?;
    parse_session(&raw, now_secs(), None)
}

/// Signs in a free user with the GitHub token from [`github_poll`].
pub async fn sign_in_with_github(
    client: &AiClient,
    github_token: &str,
    device_id: &str,
    device_name: &str,
) -> Result<GatewaySession, AiError> {
    let raw = post(
        client,
        "/auth/free-session",
        &json!({
            "provider": "github",
            "access_token": github_token,
            "deviceId": device_id,
            "deviceName": device_name,
        }),
    )
    .await
    .map_err(sign_in_error)?;
    parse_session(&raw, now_secs(), None)
}

/// Trades the refresh token for a new session. An `Err` whose text says
/// "rejected" means the refresh token is dead and the person must sign in again.
pub async fn renew(client: &AiClient, session: &GatewaySession) -> Result<GatewaySession, AiError> {
    let raw = post(
        client,
        "/auth/refresh",
        &json!({ "refresh_token": session.refresh_token }),
    )
    .await
    .map_err(|e| match e {
        AiError::Http(m) if m.starts_with("HTTP 401") => {
            AiError::Http("Sign-in rejected: it has expired.".into())
        }
        other => other,
    })?;
    parse_session(&raw, now_secs(), Some(session))
}

/// The gateway puts its reason in the body; show that, not the status line.
fn sign_in_error(err: AiError) -> AiError {
    let AiError::Http(msg) = &err else { return err };
    let body = msg.split_once(": ").map_or("", |(_, b)| b);
    match serde_json::from_str::<Value>(body) {
        Ok(v) => match v.get("error").and_then(Value::as_str) {
            Some(why) => AiError::Http(format!("Sign-in failed: {why}")),
            None => err,
        },
        Err(_) => err,
    }
}

/// What is left of this month's allowance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allowance {
    pub tier: String,
    pub used: u64,
    pub limit: u64,
    pub reset_at: String,
}

impl Allowance {
    pub fn remaining(&self) -> u64 {
        self.limit.saturating_sub(self.used)
    }

    /// "412k of 600k tokens left this month".
    pub fn summary(&self) -> String {
        format!(
            "{} of {} tokens left this month",
            short_count(self.remaining()),
            short_count(self.limit)
        )
    }
}

fn short_count(n: u64) -> String {
    match n {
        1_000_000.. => format!("{:.1}M", n as f64 / 1_000_000.0),
        1_000.. => format!("{}k", n / 1_000),
        _ => n.to_string(),
    }
}

pub fn parse_allowance(raw: &str) -> Result<Allowance, AiError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| AiError::Json(e.to_string()))?;
    let num = |k: &str| v.get(k).and_then(Value::as_u64);
    Ok(Allowance {
        tier: v
            .get("tier")
            .and_then(Value::as_str)
            .unwrap_or("free")
            .to_string(),
        used: num("used").ok_or_else(|| AiError::Json("usage: no `used`".into()))?,
        limit: num("limit").ok_or_else(|| AiError::Json("usage: no `limit`".into()))?,
        reset_at: v
            .get("resetAt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

/// This month's usage for the signed-in account.
pub async fn allowance(client: &AiClient, session: &GatewaySession) -> Result<Allowance, AiError> {
    let url = format!("{}/ai/usage", api_base());
    let headers = [(
        "authorization".to_string(),
        format!("Bearer {}", session.access_token),
    )];
    let raw = client.get_text(&url, &headers, QUICK).await?;
    parse_allowance(&raw)
}

// ── GitHub device flow (free sign-in) ───────────────────────────────────────

const GITHUB_DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
const GITHUB_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";

/// The code the person types at `verification_uri`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubDevice {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    /// Seconds between polls.
    pub interval: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GithubPoll {
    Pending,
    /// Poll less often: add five seconds to the interval.
    SlowDown,
    Token(String),
    Failed(String),
}

fn github_headers() -> [(String, String); 2] {
    [
        ("content-type".to_string(), "application/json".to_string()),
        ("accept".to_string(), "application/json".to_string()),
    ]
}

pub fn parse_github_device(raw: &str) -> Result<GithubDevice, AiError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| AiError::Json(e.to_string()))?;
    let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let (Some(device_code), Some(user_code), Some(verification_uri)) = (
        text("device_code"),
        text("user_code"),
        text("verification_uri"),
    ) else {
        let why = text("error_description")
            .or_else(|| text("error"))
            .unwrap_or_else(|| "GitHub sent no device code".into());
        return Err(AiError::Http(format!(
            "GitHub sign-in could not start: {why}"
        )));
    };
    Ok(GithubDevice {
        device_code,
        user_code,
        verification_uri,
        expires_in: v.get("expires_in").and_then(Value::as_u64).unwrap_or(900),
        interval: v
            .get("interval")
            .and_then(Value::as_u64)
            .unwrap_or(5)
            .max(1),
    })
}

pub fn parse_github_poll(raw: &str) -> GithubPoll {
    let Ok(v) = serde_json::from_str::<Value>(raw) else {
        return GithubPoll::Failed("GitHub sent an answer that is not JSON".into());
    };
    if let Some(token) = v.get("access_token").and_then(Value::as_str) {
        return GithubPoll::Token(token.to_string());
    }
    match v.get("error").and_then(Value::as_str) {
        Some("authorization_pending") => GithubPoll::Pending,
        Some("slow_down") => GithubPoll::SlowDown,
        Some("expired_token") => GithubPoll::Failed("The code expired. Start again.".into()),
        Some("access_denied") => GithubPoll::Failed("Sign-in was cancelled on GitHub.".into()),
        Some(other) => GithubPoll::Failed(
            v.get("error_description")
                .and_then(Value::as_str)
                .unwrap_or(other)
                .to_string(),
        ),
        None => GithubPoll::Failed("GitHub sent no token".into()),
    }
}

/// Asks GitHub for a device code. No scope: the gateway only needs to know who
/// the person is.
pub async fn github_start(client: &AiClient, client_id: &str) -> Result<GithubDevice, AiError> {
    let raw = client
        .post_json(
            GITHUB_DEVICE_CODE_URL,
            &github_headers(),
            &json!({ "client_id": client_id }),
            QUICK,
        )
        .await?;
    parse_github_device(&raw)
}

/// One poll. Call it every `interval` seconds until it is not `Pending`.
pub async fn github_poll(
    client: &AiClient,
    client_id: &str,
    device_code: &str,
) -> Result<GithubPoll, AiError> {
    let raw = client
        .post_json(
            GITHUB_TOKEN_URL,
            &github_headers(),
            &json!({
                "client_id": client_id,
                "device_code": device_code,
                "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
            }),
            QUICK,
        )
        .await?;
    Ok(parse_github_poll(&raw))
}

/// True when the HTTP status says the session itself is bad.
pub fn is_session_rejected(status: StatusCode) -> bool {
    status == StatusCode::UNAUTHORIZED
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(expires_at: i64) -> GatewaySession {
        GatewaySession {
            access_token: "acc".into(),
            refresh_token: "ref".into(),
            expires_at,
            email: Some("ada@example.com".into()),
            tier: Some("free".into()),
        }
    }

    #[test]
    fn a_session_is_renewed_five_minutes_before_it_ends() {
        let s = session(10_000);
        assert!(!s.needs_renewal(10_000 - 301));
        assert!(s.needs_renewal(10_000 - 299));
        assert!(s.needs_renewal(10_001));
    }

    #[test]
    fn debug_output_never_holds_a_token() {
        let shown = format!("{:?}", session(1));
        assert!(!shown.contains("acc") && !shown.contains("ref\""));
        assert!(shown.contains("ada@example.com"));
    }

    #[test]
    fn parses_a_session_and_keeps_the_old_email_on_refresh() {
        let raw = r#"{"access_token":"a2","refresh_token":"r2","token_type":"Bearer","expires_in":3600,"email":"ada@example.com","tier":"sponsor"}"#;
        let s = parse_session(raw, 1_000, None).unwrap();
        assert_eq!(s.access_token, "a2");
        assert_eq!(s.expires_at, 4_600);
        assert_eq!(s.tier.as_deref(), Some("sponsor"));

        // A refresh response has neither email nor tier.
        let refreshed = parse_session(
            r#"{"access_token":"a3","refresh_token":"r3","expires_in":60}"#,
            2_000,
            Some(&s),
        )
        .unwrap();
        assert_eq!(refreshed.email.as_deref(), Some("ada@example.com"));
        assert_eq!(refreshed.tier.as_deref(), Some("sponsor"));
        assert_eq!(refreshed.expires_at, 2_060);

        // No new refresh token: keep the old one.
        let kept = parse_session(r#"{"access_token":"a4"}"#, 0, Some(&s)).unwrap();
        assert_eq!(kept.refresh_token, "r2");
    }

    #[test]
    fn a_response_without_a_token_says_why() {
        let err = parse_session(r#"{"error":"invalid_grant"}"#, 0, None).unwrap_err();
        assert!(err.to_string().contains("invalid_grant"));
    }

    #[test]
    fn who_names_the_plan() {
        assert_eq!(session(0).who(), "ada@example.com (Free)");
        let mut paid = session(0);
        paid.email = None;
        paid.tier = Some("singularity".into());
        assert_eq!(paid.who(), "Singularity plan");
    }

    #[test]
    fn gateway_codes_become_plain_sentences() {
        let quota = gateway_error_message(
            429,
            r#"{"error":"quota_exceeded","tier":"free","limit":600000,"resetAt":"2027-01-01T00:00:00.000Z"}"#,
        )
        .unwrap();
        assert!(quota.contains("2027-01-01") && quota.contains("own API key"));
        assert!(
            gateway_error_message(403, r#"{"error":"tier_required","requiredTier":"sponsor"}"#)
                .unwrap()
                .contains("sponsor")
        );
        assert!(
            gateway_error_message(401, r#"{"error":"Unauthorized"}"#)
                .unwrap()
                .contains("Sign in again")
        );
        // Another provider's error is left to the generic message.
        assert!(gateway_error_message(401, r#"{"error":"invalid_api_key"}"#).is_none());
        assert!(gateway_error_message(500, "not json").is_none());
    }

    #[test]
    fn status_message_uses_the_gateway_sentence() {
        let msg = crate::provider::status_message(
            StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":"quota_exceeded","resetAt":"2027-02-01T00:00:00.000Z"}"#,
        );
        assert!(msg.contains("allowance"), "{msg}");
    }

    #[test]
    fn allowance_reads_and_summarises() {
        let a = parse_allowance(
            r#"{"tier":"free","used":188000,"limit":600000,"remaining":412000,"resetAt":"2027-01-01T00:00:00.000Z"}"#,
        )
        .unwrap();
        assert_eq!(a.remaining(), 412_000);
        assert_eq!(a.summary(), "412k of 600k tokens left this month");
        assert_eq!(short_count(3_000_000), "3.0M");
        assert!(parse_allowance(r#"{"tier":"free"}"#).is_err());
    }

    #[test]
    fn github_device_response_is_read() {
        let d = parse_github_device(
            r#"{"device_code":"dc","user_code":"ABCD-1234","verification_uri":"https://github.com/login/device","expires_in":900,"interval":5}"#,
        )
        .unwrap();
        assert_eq!(d.user_code, "ABCD-1234");
        assert_eq!(d.interval, 5);
        let err = parse_github_device(r#"{"error":"device_flow_disabled","error_description":"Device Flow must be explicitly enabled for this App"}"#)
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("Device Flow must be explicitly enabled")
        );
    }

    #[test]
    fn github_poll_answers_map_to_next_steps() {
        assert_eq!(
            parse_github_poll(r#"{"error":"authorization_pending"}"#),
            GithubPoll::Pending
        );
        assert_eq!(
            parse_github_poll(r#"{"error":"slow_down","interval":10}"#),
            GithubPoll::SlowDown
        );
        assert_eq!(
            parse_github_poll(r#"{"access_token":"gho_x","token_type":"bearer"}"#),
            GithubPoll::Token("gho_x".into())
        );
        assert!(
            matches!(parse_github_poll(r#"{"error":"expired_token"}"#), GithubPoll::Failed(m) if m.contains("expired"))
        );
        assert!(
            matches!(parse_github_poll(r#"{"error":"access_denied"}"#), GithubPoll::Failed(m) if m.contains("cancelled"))
        );
        assert!(matches!(parse_github_poll("<html>"), GithubPoll::Failed(_)));
    }

    #[test]
    fn api_base_only_accepts_https_or_localhost() {
        // Reading the process environment: run in one test to avoid races.
        // SAFETY: no other test in this crate touches NEXQL_API_BASE.
        unsafe {
            std::env::set_var("NEXQL_API_BASE", "http://evil.example/api");
            assert_eq!(api_base(), DEFAULT_API_BASE);
            std::env::set_var("NEXQL_API_BASE", "http://localhost:3000/api/");
            assert_eq!(api_base(), "http://localhost:3000/api");
            std::env::remove_var("NEXQL_API_BASE");
        }
        assert_eq!(api_base(), DEFAULT_API_BASE);
    }
}
