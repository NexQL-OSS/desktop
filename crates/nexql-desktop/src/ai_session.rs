//! The NexQL AI sign-in: a gateway session kept in the OS keyring next to the
//! API keys (`ai_keys`), renewed when it is about to end.
//!
//! The session is the credential the gateway checks, so it is handled like a
//! key: never in `settings.json`, logs or the state database. The functions
//! that touch the keyring block; call them from `spawn_blocking`.

use nexql_ai::AiClient;
use nexql_ai::gateway::{self, GatewaySession};

use crate::ai_keys::{self, KeyHome};

const ENTRY: &str = "ai-session-nexql-free";

pub fn save(session: &GatewaySession) -> Result<KeyHome, String> {
    let json = serde_json::to_string(session).map_err(|e| e.to_string())?;
    ai_keys::store_named(ENTRY, &json)
}

pub fn load() -> Option<(GatewaySession, KeyHome)> {
    let (json, home) = ai_keys::load_named(ENTRY)?;
    serde_json::from_str(&json).ok().map(|s| (s, home))
}

pub fn delete() {
    ai_keys::delete_named(ENTRY);
}

/// The id this install signs in with, and a name for the device list.
pub fn device() -> (String, String) {
    let id = nexql_account::load_or_create_device_id(&crate::diagnostics::nexql_data_dir())
        .unwrap_or_else(|_| "nexql-desktop".to_string());
    let name = ["HOSTNAME", "COMPUTERNAME"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .map(|host| format!("NexQL Desktop on {host}"))
        .unwrap_or_else(|| "NexQL Desktop".to_string());
    (id, name)
}

/// A token the gateway will accept now, or `None` when the person has to
/// sign in. Renews an ending session first; a session the gateway no longer
/// accepts is removed so the settings page shows "Sign in" again.
pub async fn access_token() -> Option<String> {
    access_token_at(&gateway::api_base()).await
}

/// [`access_token`] against the gateway at `base`.
pub async fn access_token_at(base: &str) -> Option<String> {
    let (session, _) = tokio::task::spawn_blocking(load).await.ok().flatten()?;
    let now = gateway::now_secs();
    if !session.needs_renewal(now) {
        return Some(session.access_token);
    }
    match gateway::renew(&AiClient, base, &session).await {
        Ok(next) => {
            let token = next.access_token.clone();
            let _ = tokio::task::spawn_blocking(move || save(&next)).await;
            Some(token)
        }
        Err(err) if err.to_string().contains("rejected") => {
            let _ = tokio::task::spawn_blocking(delete).await;
            None
        }
        // Offline or the gateway is down: an unexpired token still works.
        Err(_) if session.expires_at > now => Some(session.access_token),
        Err(_) => None,
    }
}

/// The tests share one stored session, and the UI tests point the gateway at
/// a local server through the environment; they take turns.
#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn run<T>(fut: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(fut)
    }

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A local gateway that answers every request with `status` and `body`.
    fn gateway_answering(status: u16, body: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let out = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(out.as_bytes());
            }
        });
        base
    }

    fn stored(expires_in: i64) -> GatewaySession {
        let session = GatewaySession {
            access_token: "old-access".into(),
            refresh_token: "old-refresh".into(),
            expires_at: gateway::now_secs() + expires_in,
            email: None,
            tier: None,
        };
        save(&session).unwrap();
        session
    }

    #[test]
    fn no_session_means_no_token_and_a_fresh_one_needs_no_network() {
        let _turn = lock();
        delete();
        assert_eq!(run(access_token_at("http://127.0.0.1:1")), None);
        stored(3600);
        // Nothing listens at that address: a fresh token never asks.
        assert_eq!(
            run(access_token_at("http://127.0.0.1:1")).as_deref(),
            Some("old-access")
        );
        delete();
    }

    #[test]
    fn an_ending_session_is_renewed_and_the_new_one_is_kept() {
        let _turn = lock();
        stored(60);
        let base = gateway_answering(
            200,
            r#"{"access_token":"new-access","refresh_token":"new-refresh","expires_in":3600}"#,
        );
        assert_eq!(run(access_token_at(&base)).as_deref(), Some("new-access"));
        let (kept, _) = load().unwrap();
        assert_eq!(kept.refresh_token, "new-refresh");
        delete();
    }

    #[test]
    fn a_refused_refresh_signs_the_person_out() {
        let _turn = lock();
        stored(60);
        let base = gateway_answering(401, r#"{"error":"invalid_grant"}"#);
        assert_eq!(run(access_token_at(&base)), None);
        assert!(load().is_none());
    }

    #[test]
    fn offline_an_unexpired_token_still_works_and_an_expired_one_does_not() {
        let _turn = lock();
        stored(60);
        assert_eq!(
            run(access_token_at("http://127.0.0.1:1")).as_deref(),
            Some("old-access")
        );
        stored(-10);
        assert_eq!(run(access_token_at("http://127.0.0.1:1")), None);
        // Not refused, so the session stays for the next try.
        assert!(load().is_some());
        delete();
    }

    #[test]
    fn the_device_has_an_id_and_a_name() {
        let (id, name) = device();
        assert!(!id.is_empty());
        assert!(name.starts_with("NexQL Desktop"));
    }

    #[test]
    fn a_session_round_trips_through_secret_storage() {
        let _turn = lock();
        let session = GatewaySession {
            access_token: "acc-test".into(),
            refresh_token: "ref-test".into(),
            expires_at: 4_102_444_800,
            email: Some("ada@example.com".into()),
            tier: Some("free".into()),
        };
        save(&session).unwrap();
        let (back, _) = load().unwrap();
        assert_eq!(back, session);
        delete();
        assert!(load().is_none());
    }
}
