//! What the assistant must never receive from the app, and never be able to
//! type into it.
//!
//! The assistant may drive the window (open pages, fill in a connection form,
//! run a query) but secrets stay between the person and the app. Three rules:
//!
//! 1. **No secret goes in.** A command argument whose name says it is a
//!    secret (`password`, `api_key`, `passphrase`, ...), or whose value looks
//!    like one (a URL with a password, a PEM key), is refused. The person
//!    types secrets into the app themselves.
//! 2. **No secret comes out.** Command results are scrubbed of URL passwords.
//!    The window never reports the content of a secret field at all.
//! 3. **No data rows.** Commands report counts, names and timings, not rows
//!    (PHI stays in the grid, see [`crate::privacy`]).

use serde_json::Value;

/// Words that mark a field as secret when they appear in its name.
const SECRET_WORDS: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "secret",
    "token",
    "apikey",
    "api_key",
    "api-key",
    "credential",
    "private_key",
    "privatekey",
    "identity_file",
    "identityfile",
    "ssh_key",
    "sshkey",
    "sslkey",
    "sslcert",
    "sslrootcert",
    "ssl_key",
    "ssl_cert",
    "client_key",
    "client_cert",
    "license",
    "keyring",
    "otp",
    "bearer",
];

/// True when a field of this name holds (or points at) a secret.
pub fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    // `author`, `authority` and the like are not secrets; `auth_token` is
    // caught by `token`.
    SECRET_WORDS.iter().any(|w| lower.contains(w)) || lower == "pwd" || lower == "pw"
}

/// Why `value` (a command's arguments) may not be sent to the app, if it may
/// not. The message is safe to show the model.
pub fn find_sensitive(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                if is_sensitive_key(key) {
                    return Some(format!(
                        "`{key}` is a secret. Assistants never enter secrets. Tell the person to type it into the form themselves."
                    ));
                }
                if let Some(why) = find_sensitive(inner) {
                    return Some(why);
                }
            }
            None
        }
        Value::Array(items) => items.iter().find_map(find_sensitive),
        Value::String(text) => looks_like_secret(text),
        _ => None,
    }
}

fn looks_like_secret(text: &str) -> Option<String> {
    if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY") {
        return Some("That looks like a private key. Assistants never handle keys.".into());
    }
    if url_password(text).is_some() {
        return Some(
            "That URL contains a password. Assistants never enter passwords: use the host, port, database and user fields and let the person type the password."
                .into(),
        );
    }
    if looks_like_api_key(text) {
        return Some("That looks like an API key. Assistants never handle keys.".into());
    }
    None
}

fn looks_like_api_key(text: &str) -> bool {
    let t = text.trim();
    // Common provider prefixes followed by a long token.
    [
        "sk-", "sk_live_", "sk_test_", "AKIA", "ghp_", "xoxb-", "AIza",
    ]
    .iter()
    .any(|p| t.starts_with(p) && t.len() >= 20 && !t.contains(char::is_whitespace))
}

/// The password range `(start, end)` of the first `scheme://user:pw@host` at
/// or after byte `from`, and where to resume scanning.
fn url_password_from(text: &str, mut from: usize) -> Option<(usize, usize, usize)> {
    while let Some(found) = text[from..].find("://") {
        let auth_start = from + found + 3;
        let rest = &text[auth_start..];
        let authority_end = rest
            .find(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
            .unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        if let Some(at) = authority.rfind('@')
            && let Some(colon) = authority[..at].find(':')
        {
            let pw_start = auth_start + colon + 1;
            let pw_end = auth_start + at;
            if pw_end > pw_start {
                return Some((pw_start, pw_end, auth_start + authority_end));
            }
        }
        from = auth_start;
    }
    None
}

fn url_password(text: &str) -> Option<(usize, usize)> {
    url_password_from(text, 0).map(|(start, end, _)| (start, end))
}

/// Replaces the password in any `scheme://user:password@host` with `***`.
pub fn mask_url_passwords(text: &str) -> String {
    let mut out = text.to_string();
    let mut from = 0;
    while let Some((start, end, _)) = url_password_from(&out, from) {
        out.replace_range(start..end, "***");
        // Resume after the masked password (the authority is now shorter).
        from = start + 3;
    }
    out
}

/// What a command result may show the model: no URL passwords, no key blocks.
pub fn scrub_output(text: &str) -> String {
    let masked = mask_url_passwords(text);
    if masked.contains("-----BEGIN ") && masked.contains("PRIVATE KEY") {
        return "[private key withheld]".into();
    }
    masked
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn secret_field_names_are_refused_at_any_depth() {
        for key in [
            "password",
            "Password",
            "db_password",
            "api_key",
            "apiKey",
            "ssh_passphrase",
            "sslkey",
            "identity_file",
            "license_key",
            "access_token",
        ] {
            assert!(is_sensitive_key(key), "{key}");
            assert!(find_sensitive(&json!({ key: "x" })).is_some(), "{key}");
            assert!(
                find_sensitive(&json!({"form": {"inner": [{ key: "x" }]}})).is_some(),
                "{key} nested"
            );
        }
        for key in ["host", "port", "database", "user", "name", "author", "page"] {
            assert!(!is_sensitive_key(key), "{key}");
        }
    }

    #[test]
    fn refuses_urls_with_passwords_and_keys_in_values() {
        assert!(find_sensitive(&json!({"name": "postgres://me:hunter2@db/x"})).is_some());
        assert!(
            find_sensitive(&json!({"sql": "-----BEGIN OPENSSH PRIVATE KEY-----\nabc"})).is_some()
        );
        assert!(find_sensitive(&json!({"note": "sk-abcdefghijklmnopqrstuvwxyz"})).is_some());
        // Ordinary values pass.
        assert!(find_sensitive(&json!({"host": "db.internal", "port": 5432})).is_none());
        assert!(find_sensitive(&json!({"url": "postgres://me@db/x"})).is_none());
        assert!(find_sensitive(&json!({"sql": "select 'a:b@c' from t"})).is_none());
    }

    #[test]
    fn output_hides_url_passwords() {
        assert_eq!(
            scrub_output("failed: postgres://me:hunter2@db:5432/x refused"),
            "failed: postgres://me:***@db:5432/x refused"
        );
        assert_eq!(scrub_output("no secrets here"), "no secrets here");
        assert_eq!(
            scrub_output("-----BEGIN RSA PRIVATE KEY-----\nabc"),
            "[private key withheld]"
        );
    }
}
