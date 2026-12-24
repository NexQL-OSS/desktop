# What stays the same from 0.3 on

You can update from 0.3, and go back to any version since then, without editing a
file or losing data. The last 0.2 can be used again too, see below.

| What | The promise | Checked by |
|---|---|---|
| Command ids in `keymap.json` | An id is never renamed or used for something else. One whose command is gone is ignored without a message | `every_command_id_of_0_3_is_still_known` |
| Default shortcuts | May change, and the changelog says so. Your own entries win | - |
| Keys in `settings.json` | A key keeps its name, type and meaning. New keys may come. One value the app cannot use does not affect the others | `every_setting_of_0_3_keeps_its_name_and_type` |
| Profiles in `config.toml` | The keys and tables described in ADR-006 stay. Keys the app does not know are kept when it saves | `interop-fixtures/`, tests of `nexql-hub` |
| `.pgsql` notebooks | Every notebook that 0.3 opens opens in every later version. Results are never written into one. Without changes, saving writes the same bytes | `interop-fixtures/`, tests of `notebook_text.rs` |
| Local data (`state.db`) | Changes only add to it, and an encrypted copy is made first. If an older version could ever not read it, that version says so and leaves the file alone | `scripts/test-downgrade.sh` |
| Snippet files | `*.code-snippets` in `~/.config/nexql/snippets` | tests of `snippets.rs` |
| Updates | Names of the release files, `update.json`, `SHA256SUMS.txt`, and the line that `--version` prints | `what_the_script_signs_is_accepted`, `asset_names_match_the_release_workflow` |

Not promised: the look and wording of the app, Rust crates of this repository
(including `nexql_desktop::ext` and `kit`), the format of the diagnostics
bundle, and files under `~/.local/share/nexql` other than `state.db` and
`dbindex/`.

The formats shared with the VS Code extension and nexql-mcp change only
together (ADR-006): first every product reads the new form, a release later one
writes it.

## Going back

- **After an update that does not start:** the version before it is kept until
  the new one has run for 30 seconds or was closed normally. After three failed
  starts NexQL offers to go back. `nexql-desktop --rollback` does it by hand.
- **Later:** install the older version over the newer one. On Windows, uninstall
  the .msi first; your data stays.
- **To 0.2:** works the same way. 0.2 does not know features that came later, but it keeps their
  data.
