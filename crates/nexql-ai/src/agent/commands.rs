//! Slash commands for the composer's `/` menu: built-ins plus project and user
//! commands from `commands/*.md` files (frontmatter `description:`, the body is
//! a prompt template, `$ARGS` is replaced by what the user typed after the
//! command). Same file format as the VS Code extension, so teams can commit
//! one set of commands and use it in both.

use std::path::Path;

/// What picking a command does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandKind {
    /// Sends `template` (with `$ARGS` filled in) as the user's message.
    Prompt,
    /// Handled by the app: change mode, clear, open a picker…
    Action(CommandAction),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandAction {
    Plan,
    Compact,
    Clear,
    Model,
    Mcp,
    Permissions,
    Rules,
    Notebook,
    Rewind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommand {
    pub name: String,
    pub description: String,
    pub group: &'static str,
    pub kind: CommandKind,
    pub template: String,
    /// The file a project or user command came from.
    pub source: Option<String>,
}

fn prompt(name: &str, description: &str, group: &'static str, template: &str) -> SlashCommand {
    SlashCommand {
        name: name.into(),
        description: description.into(),
        group,
        kind: CommandKind::Prompt,
        template: template.into(),
        source: None,
    }
}

fn action(
    name: &str,
    description: &str,
    group: &'static str,
    action: CommandAction,
) -> SlashCommand {
    SlashCommand {
        name: name.into(),
        description: description.into(),
        group,
        kind: CommandKind::Action(action),
        template: String::new(),
        source: None,
    }
}

pub fn builtin_commands() -> Vec<SlashCommand> {
    vec![
        prompt(
            "explain",
            "Explain a query's plan in plain words",
            "Database",
            "Explain what this query does and how it performs. Get its execution plan and walk me through the expensive parts:\n$ARGS",
        ),
        prompt(
            "optimize",
            "Rewrite a query to run faster",
            "Database",
            "Optimize this query. Look at its plan, suggest index or rewrite changes, and show the improved SQL:\n$ARGS",
        ),
        prompt(
            "fix",
            "Fix a SQL error",
            "Database",
            "Fix this SQL error and show the corrected query:\n$ARGS",
        ),
        prompt(
            "indexes",
            "Find missing or unused indexes",
            "Database",
            "Check the current database for missing indexes (including foreign keys without an index) and unused indexes. List the findings first, then the SQL to apply each change. $ARGS",
        ),
        prompt(
            "health",
            "Locks, bloat, vacuum and connections",
            "Database",
            "Run a health check on the current database: connections, blocking locks, long-running queries, bloat and vacuum status. Put problems first, with the fix for each. $ARGS",
        ),
        action(
            "plan",
            "Investigate first, change nothing (Plan mode)",
            "Session",
            CommandAction::Plan,
        ),
        action(
            "compact",
            "Summarize the chat to free context",
            "Session",
            CommandAction::Compact,
        ),
        action(
            "notebook",
            "Export this chat's SQL to a notebook",
            "Session",
            CommandAction::Notebook,
        ),
        action("clear", "Start a new chat", "Session", CommandAction::Clear),
        action(
            "mcp",
            "Servers and tools",
            "Tools & settings",
            CommandAction::Mcp,
        ),
        action(
            "model",
            "Switch model or provider",
            "Tools & settings",
            CommandAction::Model,
        ),
        action(
            "permissions",
            "What runs without asking",
            "Tools & settings",
            CommandAction::Permissions,
        ),
        action(
            "rules",
            "Edit .nexql/RULES.md for this project",
            "Tools & settings",
            CommandAction::Rules,
        ),
    ]
}

/// Parses a command file: optional `---` frontmatter with `description:`, then
/// the template body. Returns `None` for an empty file or a name that is taken
/// by a built-in.
pub fn parse_command_file(name: &str, raw: &str, source: &str) -> Option<SlashCommand> {
    let safe: String = name
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .chars()
        .take(32)
        .collect();
    if safe.is_empty() || builtin_commands().iter().any(|c| c.name == safe) {
        return None;
    }
    let mut body = raw.replace("\r\n", "\n");
    let mut description = String::new();
    if let Some(rest) = body.strip_prefix("---\n")
        && let Some(end) = rest.find("\n---")
    {
        for line in rest[..end].lines() {
            if let Some(v) = line.trim().strip_prefix("description:") {
                description = v.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
            }
        }
        let after = &rest[end + 4..];
        body = after.strip_prefix('\n').unwrap_or(after).to_string();
    }
    let body = body.trim().to_string();
    if body.is_empty() {
        return None;
    }
    if description.is_empty() {
        description = body
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(80)
            .collect();
    }
    let template = if body.contains("$ARGS") {
        body
    } else {
        format!("{body}\n\n$ARGS")
    };
    Some(SlashCommand {
        name: safe,
        description,
        group: "Project",
        kind: CommandKind::Prompt,
        template,
        source: Some(source.to_string()),
    })
}

/// Commands from every `*.md` in `dir` (at most 50, each at most 20 000 bytes).
pub fn load_commands_dir(dir: &Path) -> Vec<SlashCommand> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<SlashCommand> = Vec::new();
    for entry in entries.flatten().take(50) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let raw: String = raw.chars().take(20_000).collect();
        if let Some(cmd) = parse_command_file(stem, &raw, &path.display().to_string()) {
            out.push(cmd);
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Built-ins, then user commands, then project commands. A later command with
/// the same name replaces an earlier user or project one.
pub fn all_commands(user_dir: Option<&Path>, project_dir: Option<&Path>) -> Vec<SlashCommand> {
    let mut all = builtin_commands();
    for dir in [user_dir, project_dir].into_iter().flatten() {
        for cmd in load_commands_dir(dir) {
            all.retain(|c| c.name != cmd.name || c.group != "Project");
            all.push(cmd);
        }
    }
    all
}

/// The prompt a command sends, with `$ARGS` replaced.
pub fn expand_template(cmd: &SlashCommand, args: &str) -> String {
    cmd.template
        .replace("$ARGS", args.trim())
        .trim()
        .to_string()
}

/// Commands whose name (or description) matches `query`, best first.
pub fn filter_commands<'a>(commands: &'a [SlashCommand], query: &str) -> Vec<&'a SlashCommand> {
    let q = query.trim().to_lowercase();
    let mut scored: Vec<(u8, &SlashCommand)> = commands
        .iter()
        .filter_map(|c| {
            let name = c.name.to_lowercase();
            if q.is_empty() {
                Some((3, c))
            } else if name == q {
                Some((0, c))
            } else if name.starts_with(&q) {
                Some((1, c))
            } else if name.contains(&q) || c.description.to_lowercase().contains(&q) {
                Some((2, c))
            } else {
                None
            }
        })
        .collect();
    scored.sort_by_key(|(rank, _)| *rank);
    scored.into_iter().map(|(_, c)| c).collect()
}

/// `.nexql/RULES.md` from `workspace`, if there is one.
pub fn read_project_rules(workspace: &Path) -> Option<String> {
    let text = std::fs::read_to_string(workspace.join(".nexql").join("RULES.md")).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_and_appends_args() {
        let c = parse_command_file(
            "Top Slow",
            "---\ndescription: \"List the slowest queries\"\n---\nShow slow queries.\n",
            "x.md",
        )
        .unwrap();
        assert_eq!(c.name, "top-slow");
        assert_eq!(c.description, "List the slowest queries");
        assert_eq!(
            expand_template(&c, " last hour "),
            "Show slow queries.\n\nlast hour"
        );
        assert!(parse_command_file("explain", "x", "x.md").is_none());
        assert!(parse_command_file("empty", "  \n", "x.md").is_none());
    }

    #[test]
    fn filters_by_prefix_first() {
        let all = builtin_commands();
        let hits = filter_commands(&all, "ex");
        assert_eq!(hits[0].name, "explain");
        assert!(filter_commands(&all, "zzz").is_empty());
        assert_eq!(filter_commands(&all, "").len(), all.len());
    }

    #[test]
    fn project_commands_load_from_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("audit.md"), "Audit table $ARGS").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "ignored").unwrap();
        let all = all_commands(None, Some(dir.path()));
        assert!(
            all.iter()
                .any(|c| c.name == "audit" && c.group == "Project")
        );
        assert_eq!(all.len(), builtin_commands().len() + 1);
    }
}
