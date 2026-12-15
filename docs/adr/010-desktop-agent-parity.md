# ADR-010: Desktop Agent window — parity with the NexQL extension bot

Status: Proposed · Date: 2026-12-11 · Scope: `desktop/` only (reuses `mcp/crates/*`)

## 1. Gap

| Capability | Extension (`pro/src/features/bot`) | Desktop today (`app/ai_view.rs`, `nexql-ai`) |
|---|---|---|
| Agentic tool loop | `AgentSession`, `TurnRunner`, `ToolRouter`, step cap | none: one `complete()` call per prompt |
| MCP | `McpHub` (nexql-mcp + external servers), tool profiles | none |
| Providers | 13 incl. streaming, prompt caching, reasoning | 6, non-streaming, no tool calling, 45s timeout |
| Model selection | grouped, searchable picker; per-provider memory | single `model` string in Settings |
| Multi-agent | sessions (500, jsonl) + external agents (Cursor/OpenCode) | single in-memory thread, lost on exit |
| @references | DB objects, notebooks, saved queries, files, drag-drop | none (active SQL + 40-table summary only) |
| Slash commands | built-ins + `.nexql/commands/*.md` | two quick buttons |
| Permissions | `PermissionPolicy`, allow-for-session, edit SQL before run | single approval card for index DDL |
| Cancel / regenerate / edit-resend / compact / rewind | yes | no |
| History, titles, usage labels | yes | no |

## 2. Principles

- Keep `PrivacyBoundary` as the only egress path. Every outbound message, **including tool results**, passes through `prepare_outbound` / `wrap_untrusted_db_content`. HIPAA-strict blocks cloud providers unless `allow_cloud_under_hipaa`.
- Tools execute through `nexql-tools` + `nexql-policy` (same gates as MCP). Write tools always require an approval card (reuse `ApprovalCard`, `validate_approval_gate`, `audit`).
- Engine lives in `nexql-ai` (no GPUI deps, testable headless); UI in `nexql-desktop/src/app/agent_*.rs`.
- Append-only transcript (as in the extension) so provider prompt caches stay valid.

## 3. Architecture

```mermaid
flowchart LR
  UI[agent_view.rs\ntabs · composer · picker] -->|UiEvent| Sess[AgentSession\nper tab, tokio task]
  Sess --> Prov[Provider trait\nstream + tools]
  Sess --> Router[ToolRouter]
  Router --> Local[nexql-tools in-process]
  Router --> Hub[McpHub\nstdio clients]
  Router --> Perm[PermissionPolicy\n+ approval cards]
  Sess --> Store[(nexql-state\nsessions)]
```

New modules in `nexql-ai`:
- `agent/types.rs` — `ToolDef`, `ToolCall`, `UserMessage{mentions,attachments,context}`, `AssistantMessage{tool_calls,native}`, `Usage`.
- `agent/session.rs` — loop: build context → stream → collect tool calls → route → append results → repeat until no calls or `agentic_max_steps`; `CancellationToken` aborts the HTTP stream.
- `agent/router.rs` — name → backend; unknown tools treated as writes.
- `agent/mcp_hub.rs` — stdio JSON-RPC client (`initialize`, `tools/list`, `tools/call`), servers from `~/.config/nexql/config.toml` `[mcp.servers.*]` (ADR-006 canonical file) plus `.nexql/config.toml`; lazy start, one process per server per window, restart on crash.
- `agent/permissions.rs` — `ask | allow-session | allow | deny` per tool, read-only auto-allow; Plan mode = read tools only.
- `provider/{openai_compat,anthropic,gemini}.rs` — extend current builders with `tools`, SSE streaming, tool-result turns, usage incl. cache tokens. Add DeepSeek/Moonshot/Mistral as `openai_compat` presets.
- `agent/mentions.rs` — parse `@kind:path` tokens → resolved context (schema text from `nexql-index`, notebook/saved-query body, file contents); size-capped (~2.5k tokens each) and privacy-scrubbed.
- `agent/commands.rs` — built-ins (`/explain /optimize /fix /indexes /health /plan /compact /clear /model /mcp`) + `.nexql/commands/*.md` (same format as extension).

## 4. UI (GPUI)

- Replace the drawer with an **Agent window** (dockable panel and detachable window): tab strip of sessions, each with its own connection, model, mode (Ask / Plan / Agent).
- Composer: multiline, `@` popup (breadcrumb: connection → db → schema → object; also notebooks, saved queries, files, `Shift+drop` from Explorer), `/` popup, attachment chips, Stop button.
- Header chips: **model picker** (grouped by provider, searchable, last-used per provider), **Tools & MCP** (server status, tool counts, token cost, profile), **permissions**.
- Thread: streamed markdown, collapsible tool-step groups, approval cards with editable SQL, usage line (model · tokens · seconds · cost), regenerate / edit-resend / rewind.
- Multi-agent: (a) parallel session tabs; (b) `Task`-style delegation — the lead session may spawn a read-only sub-session with its own context and tool subset, returning a summary (depth 1, max 3 concurrent); (c) optional external agents (OpenCode, etc.) launched with the nexql MCP attached, via `ipc.rs` hub socket.

## 5. Persistence and config

- `nexql-state`: new migration `sessions(id, title, profile, model, created, updated)` + `messages(session_id, seq, json)`; SQLCipher-encrypted per ADR-007; 500-session cap.
- Settings: `ai.agentic_max_steps`, `ai.tool_profile`, `ai.permissions`, per-provider default model; keep `AiProviderConfig` backwards compatible (`#[serde(default)]`).
- API keys: keep env-var lookup; add OS keyring option later.

## 6. Phases (each shippable, gates: fmt, clippy -D warnings, test)

1. **Engine core** — types, `Provider` tool-calling + SSE for OpenAI-compat/Anthropic/Gemini, session loop, cancel, in-process tools, approval cards. Mock-provider tests for loop, step cap, cancel, privacy on tool results.
2. **MCP hub** — stdio client, config loading, Tools & MCP panel, tool profiles.
3. **Window + model picker + sessions/history** — tabs, persistence, usage labels, regenerate/edit/rewind/compact.
4. **@references + slash commands + attachments + drag-drop.**
5. **Multi-agent** — sub-session delegation, concurrency limits, external-agent launcher.
6. **Hardening** — offline fallback parity (keep `analyze_offline` as `Offline` provider), telemetry opt-in events, docs, screenshots tests (`screenshots.rs`).

## 7. Risks

- GPUI lacks a rich-text/markdown thread widget → budget a markdown renderer in `gpui_kit` (largest UI cost).
- Tool results can carry PHI → scrub before egress; local providers exempt only if loopback.
- Non-OSS split (ADR-001): keep engine OSS; gate quotas/cloud-free provider behind `--features pro`.
- Hyper client has no SSE helper → small in-crate parser (extension has `sse.ts` as reference).
- Policy drift vs extension → share tool defs from `nexql-tools::registry`, not copies.

## 8. Open questions

- Should sessions sync across extension and desktop (via ADR-006 interop dir) or stay per-app?
- Sub-agent budgets: separate or shared with the session's monthly cap?

## Status update: built-in assistant (2026-12-13)

The OSS desktop build now has the agent loop itself, so the pro extension is
no longer the only way to get tool calling. `AgentExtension` is unchanged and
still replaces the built-in drawer when present.

Done in `nexql-ai` / `nexql-desktop`:

- 11 providers (Anthropic, OpenAI, Gemini, DeepSeek, Moonshot, Mistral,
  OpenRouter, Ollama, LM Studio, custom OpenAI-compatible, offline), SSE
  streaming, prompt caching for Anthropic, model listing, connection test.
- Keys live in the OS keyring (encrypted-file fallback), never in
  `settings.json`; an env var still works as a fallback.
- Agent loop with `nexql-tools` in-process plus MCP servers from
  `[mcp_servers.*]`; Ask / Plan are read-only, Agent asks before any write and
  every approval or refusal is audited. Tools run with the window's access
  mode as a ceiling.
- Composer: `/` commands (built-in + `.nexql/commands/*.md`), `@` references
  (tables, views, saved queries, editor, plan, error, files), file attach and
  drop, model picker, saved chats, `.nexql/RULES.md`.

Known gaps: OpenAI Responses API (GPT-6 family) and native reasoning replay,
images in prompts, sub-agents / external agents (Claude Code, opencode),
notebook generation from a chat, separate chat vs notebook model scopes.
