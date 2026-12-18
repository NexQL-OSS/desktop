# ADR-012: Agents outside the app may control it

- **Status:** Accepted (2026-12-16). Extends ADR-005.
- **Context:** The MCP hub gave outside agents read-only database tools. Only the built-in assistant could drive the window (`app_command_tools`), and its agent-CLI models could not.
- **Decision:** The hub offers the same commands to outside agents behind a second permission.

## Rules

| Subject | Rule |
|---|---|
| Permission | Separate from the read-only approval, off by default, given per program in Settings > Integrations. Ends when the app closes; never written to `mcp-clients.json` |
| Why it expires | Approval is keyed by executable path. Approving `node` approves every script `node` runs, which is too broad to remember for control |
| Names | Every command starts with `app_`, so none clashes with a database tool. Without the permission they are neither listed nor callable |
| Changes | A command that changes something shows a card in the window: agent, connection, access mode, and the SQL or connection details it acts on. Hidden and direction-changing characters are written out. "Allow once" is the only yes, and only for the card it was drawn on. It expires after 120 s |
| What was shown is what runs | The decision and the action are one step on the window's thread. A different connection, mode, tab, SQL (for Run: the selection or statement at the caret), connection dialog, saved profile, running query or result since the card appeared cancels it. A notebook cell only runs when its connection is the one on screen. Other outside commands are refused while a card is open in any window |
| Withdrawal | Checked on every call and again on "Allow once": permission, HIPAA mode, and that the agent's process (and its `attach` bridge) still runs. Revoking a program's approval also cuts its open connections |
| HIPAA strict | No control at all. Switching to it ends every permission |
| Place | Calls go to the window last focused. Each connection remembers the window and database it last saw, and is told to look again when the person moved |
| Audit | `mcp_app:<command>` with the agent's name; also when declined, expired, stale or refused. SQL literals and comments are masked, and arguments the command does not have are dropped |
| Unchanged limits | No secrets in or out, no raising the access mode, no result rows from window commands. The database tools refuse the ones that read or write connection profiles (`save_profile`, `import_profile`, `add_database`, ...) |

## Agent CLIs used as the assistant's model

Each answer gets its own socket in the run's private folder (`0700`), serving the database tools (read-only, over the window's live connection) and the window's commands. The CLI reaches it with `nexql-desktop attach --socket <path>`. Only processes of this user descending from the app are served, so there is no token to leak. `attach` in turn only talks to a socket served by this user. Ask and Plan get only the commands that run without asking. On Windows it is a named pipe with a random name instead of a socket. Where none can be served the CLI uses `nexql-mcp` as before, without window commands.

## Platforms

Who is on the other end of a socket is read in `nexql-hub/src/peer.rs`. It fails closed.

| Platform | Peer and parent chain | State |
|---|---|---|
| Linux | `SO_PEERCRED`, `/proc` | Tested |
| macOS | `getpeereid`, `LOCAL_PEERPID`, `libproc`, `KERN_PROCARGS2` | **Unverified**: type-checked for Apple targets, never run on a Mac |
| Windows, an answer's own pipe | `GetNamedPipeClientProcessId`, Toolhelp, process creation times | Tested under Wine; **unverified** on Windows itself |
| Windows, outside agents | none | Not supported |

`LOCAL_PEERPID` names the process that last used the other end, not the one that connected as `SO_PEERCRED` does. It differs only if an outside process hands its socket to one of the app's own processes, which has to cooperate. macOS reparents orphans to `launchd` and offers no way to choose a parent, so the chain means what it does on Linux.

On Windows a process records its parent's number once, and the number can be reused after the parent ends. A parent younger than its child is therefore refused. One gap stays: a program of the same user may name the app as the parent of a process it starts (`PROC_THREAD_ATTRIBUTE_PARENT_PROCESS`). To do that it must be able to open the app's process, and a program that can do so can usually write to the app's memory too, so this gives it little it did not have. Other users, other machines and unrelated processes are refused, and changes still need "Allow once". Outside agents are approved by executable path and keep that approval across restarts, so the same gap would matter more there: they stay unsupported.

## Residual risk

- Approval and control are granted to an executable path. A same-user program that connects and at once replaces itself with an approved one can race the lookup.
- Every descendant of the app can reach an answer's socket if it learns its path, including a configured MCP server. Changes still need "Allow once".

## Consequences

- An outside agent's reads (editor text, connection names) go to whatever model it uses, not through `PrivacyBoundary`. That is what the permission grants.
- A program that is already connected must reconnect to list the new tools: `nexql-proto` does not send `tools/list_changed`.
- The MCP transport handles one call at a time per connection, so a waiting card holds up that agent's other calls.

- **Revisit Trigger / Kill Date:** With ADR-005, before v1.0 GA during the STRIDE security review; sooner if clients get a stronger identity than a path.
