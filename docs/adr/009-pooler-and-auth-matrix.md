# ADR-009: Connection Pooler & Authentication Support Matrix

- **Status:** Accepted (2026-12-10)
- **Context:** `tokio-postgres` prepares named statements by default, which fail on transaction-mode connection poolers (PgBouncer, Supabase `:6543`, Neon `-pooler`, RDS Proxy). `tokio-postgres` also lacks native GSSAPI/Kerberos and Windows SSPI bindings.
- **Decision:** Add `pooler_mode = "auto" | "session" | "transaction"` to profile config with automatic detection for known poolers (and UI warning banner). In `transaction` mode, use unnamed/typed queries (`query_typed`), `SET LOCAL` inside transactions instead of session `SET`, and disable `LISTEN`/`WITH HOLD`/advisory locks. Support password, SCRAM-SHA-256(-PLUS), client TLS certs, `.pgpass`, `pg_service.conf`, and Cloud IAM tokens (`CredentialRefresher`) at GA. Explicitly document GSSAPI/Kerberos and SSPI as unsupported at GA.
- **0.4.0:** `scripts/test-pooler.sh` runs the live tests through PgBouncer in transaction and in session mode, on every pull request. Detection goes by host and port: PgBouncer on 6432 counts as a transaction pooler, which also works with a session pool. Set `pooler_mode = "session"` there to get `LISTEN` and session settings, and `"transaction"` for a transaction pool on another port.
- **Consequences:** Reliable out-of-the-box behavior against modern serverless/pooled Postgres (Neon, Supabase, RDS Proxy) with honest auth boundaries.
- **Revisit Trigger / Kill Date:** Revisit GSSAPI/SSPI (`libpq` FFI fallback per profile) in v1.5 based on enterprise user demand.
