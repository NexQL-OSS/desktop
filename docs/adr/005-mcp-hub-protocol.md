# ADR-005: Embedded & Bridged Local MCP Hub Protocol

- **Status:** Accepted (2026-12-10)
- **Context:** External agents (`Claude Code`, `Antigravity`, `Cursor`, `Zed`) and the VS Code extension need access to NexQL Desktop's live connection pools, `russh` SSH tunnels, cloud IAM tokens, warm `IndexCache`, and native approval modals without duplicating credentials or clobbering each other's active database.
- **Decision:** NexQL Desktop hosts an in-process MCP Hub over a Unix Domain Socket (`$XDG_RUNTIME_DIR/nexql/mcp.sock`, mode `0600`, verified via `SO_PEERCRED` UID match) or Windows Named Pipe (user-SID ACL), plus optional loopback HTTP (`127.0.0.1`, off by default, bearer token + `Host` check + non-null `Origin` rejection). First attach from a new client binary requires one-time UI approval (revocable allowlist). Every attached client receives an isolated `McpSessionContext` (`CheckoutTarget::Scoped`) and a `PROTOCOL_VERSION` handshake. `nexql-mcp attach` bridges stdio <-> UDS/Pipe and falls back to standalone headless `nexql-mcp` when Desktop is closed.
- **Consequences:** Zero-config live sharing across Desktop, Extension, and CLI agents with hardened local IPC security.
- **Revisit Trigger / Kill Date:** Revisit before v1.0 GA during the STRIDE security review.
