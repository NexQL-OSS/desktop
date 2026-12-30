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
    let (session, _) = tokio::task::spawn_blocking(load).await.ok().flatten()?;
    let now = gateway::now_secs();
    if !session.needs_renewal(now) {
        return Some(session.access_token);
    }
    match gateway::renew(&AiClient, &session).await {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_round_trips_through_secret_storage() {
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
