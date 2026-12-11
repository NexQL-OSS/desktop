# Running NexQL Desktop Against Protected Health Information (PHI)

NexQL Desktop defaults to **`HipaaStrict` privacy mode** (`privacy = "hipaa_strict"` in `settings.json`) so accidental leaks of database literals, comments, row values, or sensitive telemetry cannot leave your workstation unapproved.

## 1. Local State Encryption (SQLCipher + OS Keyring)

- Query history, saved queries, open tabs, and the write audit log live in `~/.local/share/nexql/state.db` encrypted via SQLCipher (`bundled-sqlcipher`).
- The encryption key is stored in your OS keyring (Secret Service / macOS Keychain / Windows Credential Manager) or a private `0600` key file fallback when headless.
- Under `HipaaStrict`:
  - SQL history strips literal constants and SQL comments before persisting.
  - Telemetry stays opt-out by default (`telemetry_opt_in = false`) and contains zero SQL, table names, hostnames, or credentials.

## 2. AI Planner PrivacyBoundary

- Every outbound prompt from the AI Planner passes through `nexql_ai::PrivacyBoundary`:
  - SQL literal values and string constants are scrubbed before leaving the app.
  - Row data from query results is never included in outbound model requests.
  - Redaction filters scrub common PHI patterns (SSN-like numbers, emails, phone numbers) in user prompts before transmission.
  - Cloud AI providers (`OpenAI`, `Anthropic`, `Gemini`, `OpenRouter`) are **blocked** under `HipaaStrict` unless you explicitly toggle `Cloud under HIPAA: Allowed` in Settings or switch to a local provider (`Ollama` / `Built-in Offline`).
- API keys are read strictly from environment variables (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `OPENROUTER_API_KEY`) and are never written to disk by NexQL Desktop.

## 3. Private Files & Diagnostics

- Device identity (`~/.local/share/nexql/device_id`), cached Ed25519 license tokens (`license.json`), crash-loop state (`.boot-pending`), and `.pgpass` temporary files for backup/restore are written atomically with `0600` Unix permissions.
- `nexql-desktop --diagnostics-bundle <path>` emits a secret-free `0600` JSON bundle covering binary version, theme count, PG CLI resolution, session type, `update_channel`, `keymap_preset`, and `telemetry_opt_in` without reading `config.toml` passwords, SSH keys, or SQL history.
