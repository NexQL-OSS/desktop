//! The server configuration editor's model: `pg_settings` rows and the
//! scripts that change them (`ALTER SYSTEM`, `ALTER DATABASE … SET`,
//! `ALTER ROLE … SET`, `SET`). Scripts open in a tab; nothing here runs.

use nexql_desktop_engine::catalog::{quote_ident, quote_literal};

use crate::ddl::verified;

/// One row per setting, grouped the way pgAdmin shows them.
pub const SETTINGS_SQL: &str = "SELECT name, setting, coalesce(unit, ''), category, \
     coalesce(short_desc, ''), context, vartype, source, coalesce(boot_val, ''), \
     coalesce(reset_val, ''), pending_restart::text, \
     coalesce(array_to_string(enumvals, ','), ''), coalesce(min_val, ''), \
     coalesce(max_val, '') \
     FROM pg_settings ORDER BY category, name";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Setting {
    pub name: String,
    pub value: String,
    pub unit: String,
    pub category: String,
    pub description: String,
    /// `internal`, `postmaster`, `sighup`, `superuser-backend`, `backend`,
    /// `superuser` or `user`.
    pub context: String,
    /// `bool`, `enum`, `integer`, `real` or `string`.
    pub vartype: String,
    pub source: String,
    pub boot_value: String,
    pub reset_value: String,
    /// Changed in the config file, waiting for a restart.
    pub pending_restart: bool,
    pub enum_values: Vec<String>,
    pub min: String,
    pub max: String,
}

impl Setting {
    /// The value with its unit, as `SHOW` would print the base number.
    pub fn display_value(&self) -> String {
        if self.unit.is_empty() {
            self.value.clone()
        } else {
            format!("{} {}", self.value, self.unit)
        }
    }

    /// Set somewhere other than the built-in default.
    pub fn changed(&self) -> bool {
        !matches!(self.source.as_str(), "default" | "override")
    }

    /// Read-only: set when the server was built or initialised.
    pub fn read_only(&self) -> bool {
        self.context == "internal"
    }

    /// Takes effect only after a server restart.
    pub fn needs_restart(&self) -> bool {
        self.context == "postmaster"
    }

    /// Can be set per database, per role or per session.
    pub fn per_session(&self) -> bool {
        matches!(self.context.as_str(), "user" | "superuser")
    }

    /// When a change takes effect, in words.
    pub fn applies(&self) -> &'static str {
        match self.context.as_str() {
            "internal" => "Read-only: fixed when the server was built or initialised.",
            "postmaster" => "Needs a server restart.",
            "sighup" => "Applies on configuration reload.",
            "superuser-backend" | "backend" => "Applies to new sessions after a reload.",
            "superuser" => "Applies on reload; superusers can also SET it per session.",
            _ => "Applies on reload; any user can SET it per session.",
        }
    }

    /// The allowed values, for the script's comment.
    pub fn range(&self) -> Option<String> {
        if !self.enum_values.is_empty() {
            Some(format!("one of {}", self.enum_values.join(", ")))
        } else if !self.min.is_empty() || !self.max.is_empty() {
            let unit = if self.unit.is_empty() {
                String::new()
            } else {
                format!(" ({})", self.unit)
            };
            Some(format!("{} to {}{unit}", self.min, self.max))
        } else if self.vartype == "bool" {
            Some("on or off".into())
        } else {
            None
        }
    }

    /// Matches a search over the name, category and description.
    pub fn matches(&self, needle: &str) -> bool {
        let needle = needle.trim().to_lowercase();
        needle.is_empty()
            || self.name.to_lowercase().contains(&needle)
            || self.category.to_lowercase().contains(&needle)
            || self.description.to_lowercase().contains(&needle)
    }
}

/// Reads the rows of [`SETTINGS_SQL`].
pub fn parse_settings(rows: &[Vec<Option<String>>]) -> Vec<Setting> {
    rows.iter()
        .map(|row| {
            let col = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
            let enums = col(11);
            Setting {
                name: col(0),
                value: col(1),
                unit: col(2),
                category: col(3),
                description: col(4),
                context: col(5),
                vartype: col(6),
                source: col(7),
                boot_value: col(8),
                reset_value: col(9),
                pending_restart: col(10) == "true",
                enum_values: if enums.is_empty() {
                    Vec::new()
                } else {
                    enums.split(',').map(str::to_string).collect()
                },
                min: col(12),
                max: col(13),
            }
        })
        .collect()
}

/// How many settings differ from the default and wait for a restart.
pub fn counts(settings: &[Setting]) -> (usize, usize) {
    (
        settings.iter().filter(|s| s.changed()).count(),
        settings.iter().filter(|s| s.pending_restart).count(),
    )
}

/// What the settings view shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SettingsFilter {
    #[default]
    All,
    Changed,
    PendingRestart,
}

impl SettingsFilter {
    pub fn keeps(self, s: &Setting) -> bool {
        match self {
            Self::All => true,
            Self::Changed => s.changed(),
            Self::PendingRestart => s.pending_restart,
        }
    }
}

/// A script for one setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigScript {
    /// `ALTER SYSTEM SET`, then reload.
    AlterSystem,
    /// `ALTER SYSTEM RESET`, then reload.
    ResetSystem,
    /// `ALTER DATABASE … SET` for the connected database.
    SetDatabase,
    /// `ALTER ROLE CURRENT_USER SET`.
    SetRole,
    /// `SET` for this session.
    SetSession,
}

impl ConfigScript {
    pub const ALL: [ConfigScript; 5] = [
        Self::AlterSystem,
        Self::ResetSystem,
        Self::SetDatabase,
        Self::SetRole,
        Self::SetSession,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::AlterSystem => "Edit with ALTER SYSTEM",
            Self::ResetSystem => "Reset with ALTER SYSTEM",
            Self::SetDatabase => "Set for this database",
            Self::SetRole => "Set for my role",
            Self::SetSession => "Set for this session",
        }
    }

    /// Whether the script makes sense for `s`.
    pub fn applies_to(self, s: &Setting) -> bool {
        match self {
            Self::AlterSystem | Self::ResetSystem => !s.read_only(),
            Self::SetDatabase | Self::SetRole | Self::SetSession => s.per_session(),
        }
    }
}

/// A GUC name: plain words stay bare (`work_mem`, `pg_stat_statements.max`),
/// anything else is quoted.
fn guc_name(name: &str) -> String {
    let plain = !name.is_empty()
        && name.split('.').all(|part| {
            part.chars()
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        });
    if plain {
        name.to_string()
    } else {
        quote_ident(name)
    }
}

/// The script `which` for setting `s`; `database` is the connected one.
pub fn config_script(which: ConfigScript, s: &Setting, database: &str) -> Result<String, String> {
    if !which.applies_to(s) {
        return Err(format!("{} cannot be changed that way.", s.name));
    }
    let name = guc_name(&s.name);
    let value = quote_literal(&s.value);
    let mut head = format!("-- {}: {}\n", s.name, s.description);
    head.push_str(&format!(
        "-- Now {} (source: {}). {}\n",
        if s.value.is_empty() {
            "empty".to_string()
        } else {
            s.display_value()
        },
        s.source,
        s.applies()
    ));
    if let Some(range) = s.range() {
        head.push_str(&format!("-- Allowed: {range}.\n"));
    }
    if !s.unit.is_empty() {
        head.push_str(&format!(
            "-- A bare number is in {}; a unit such as '64MB' or '30s' works too.\n",
            s.unit
        ));
    }
    let check = format!(
        "SELECT name, setting, unit, source, pending_restart FROM pg_settings WHERE name = {};",
        quote_literal(&s.name)
    );
    let (body, kinds): (String, &[&str]) = match which {
        ConfigScript::AlterSystem => {
            head.push_str(
                "-- ALTER SYSTEM writes postgresql.auto.conf. It needs a superuser or the ALTER SYSTEM privilege.\n",
            );
            if s.needs_restart() {
                head.push_str("-- The reload records it; restart the server to apply it.\n");
            }
            (
                format!("ALTER SYSTEM SET {name} = {value};\nSELECT pg_reload_conf();\n{check}\n"),
                &["ALTER SYSTEM", "SELECT", "SELECT"],
            )
        }
        ConfigScript::ResetSystem => {
            head.push_str(&format!(
                "-- Removes it from postgresql.auto.conf; the default is {}.\n",
                if s.boot_value.is_empty() {
                    "empty"
                } else {
                    &s.boot_value
                }
            ));
            (
                format!("ALTER SYSTEM RESET {name};\nSELECT pg_reload_conf();\n{check}\n"),
                &["ALTER SYSTEM", "SELECT", "SELECT"],
            )
        }
        ConfigScript::SetDatabase => {
            head.push_str("-- New sessions on this database pick it up.\n");
            (
                format!(
                    "ALTER DATABASE {} SET {name} = {value};\n-- ALTER DATABASE {} RESET {name};\n",
                    quote_ident(database),
                    quote_ident(database)
                ),
                &["ALTER DATABASE SET"],
            )
        }
        ConfigScript::SetRole => {
            head.push_str("-- Your new sessions pick it up.\n");
            (
                format!(
                    "ALTER ROLE CURRENT_USER SET {name} = {value};\n-- ALTER ROLE CURRENT_USER RESET {name};\n"
                ),
                &["ALTER ROLE SET"],
            )
        }
        ConfigScript::SetSession => (
            format!("SET {name} = {value};\nSHOW {name};\n"),
            &["SET", "SHOW"],
        ),
    };
    verified(format!("{head}{body}"), kinds)
}

/// The statement the Reload button runs.
pub const RELOAD_SQL: &str = "SELECT pg_reload_conf()";

#[cfg(test)]
mod tests {
    use super::*;

    fn row(cols: &[&str]) -> Vec<Option<String>> {
        cols.iter().map(|c| Some(c.to_string())).collect()
    }

    fn work_mem() -> Setting {
        parse_settings(&[row(&[
            "work_mem",
            "4096",
            "kB",
            "Resource Usage / Memory",
            "Sets the maximum memory to be used for query workspaces.",
            "user",
            "integer",
            "default",
            "4096",
            "4096",
            "false",
            "",
            "64",
            "2147483647",
        ])])
        .remove(0)
    }

    #[test]
    fn rows_parse_into_settings() {
        let s = work_mem();
        assert_eq!(s.display_value(), "4096 kB");
        assert!(!s.changed());
        assert!(s.per_session());
        assert_eq!(s.range().unwrap(), "64 to 2147483647 (kB)");
        assert!(s.matches("MEMORY"));
        assert!(!s.matches("wal"));

        let mut level = s.clone();
        level.enum_values = vec!["minimal".into(), "replica".into()];
        assert_eq!(level.range().unwrap(), "one of minimal, replica");

        let mut file = s.clone();
        file.source = "configuration file".into();
        file.pending_restart = true;
        assert_eq!(counts(&[s.clone(), file.clone()]), (1, 1));
        assert!(SettingsFilter::PendingRestart.keeps(&file));
        assert!(!SettingsFilter::Changed.keeps(&s));
    }

    #[test]
    fn scripts_verify_and_quote() {
        let s = work_mem();
        let sql = config_script(ConfigScript::AlterSystem, &s, "shop").unwrap();
        assert!(sql.contains("ALTER SYSTEM SET work_mem = '4096';\nSELECT pg_reload_conf();"));
        assert!(sql.contains("WHERE name = 'work_mem'"));

        let sql = config_script(ConfigScript::ResetSystem, &s, "shop").unwrap();
        assert!(sql.contains("ALTER SYSTEM RESET work_mem;"));

        let sql = config_script(ConfigScript::SetDatabase, &s, "my db").unwrap();
        assert!(sql.contains("ALTER DATABASE \"my db\" SET work_mem = '4096';"));

        let sql = config_script(ConfigScript::SetRole, &s, "shop").unwrap();
        assert!(sql.contains("ALTER ROLE CURRENT_USER SET work_mem = '4096';"));

        let sql = config_script(ConfigScript::SetSession, &s, "shop").unwrap();
        assert!(sql.contains("SET work_mem = '4096';\nSHOW work_mem;"));

        let mut ext = s.clone();
        ext.name = "pg_stat_statements.max".into();
        let sql = config_script(ConfigScript::AlterSystem, &ext, "shop").unwrap();
        assert!(sql.contains("ALTER SYSTEM SET pg_stat_statements.max = '4096';"));

        let mut quoted = s.clone();
        quoted.value = "it's".into();
        let sql = config_script(ConfigScript::SetSession, &quoted, "shop").unwrap();
        assert!(sql.contains("SET work_mem = 'it''s';"));
    }

    #[test]
    fn scripts_follow_the_context() {
        let mut s = work_mem();
        s.context = "postmaster".into();
        assert!(config_script(ConfigScript::SetSession, &s, "shop").is_err());
        let sql = config_script(ConfigScript::AlterSystem, &s, "shop").unwrap();
        assert!(sql.contains("restart the server"));

        s.context = "internal".into();
        assert!(config_script(ConfigScript::AlterSystem, &s, "shop").is_err());
        assert!(ConfigScript::ALL.iter().all(|which| !which.applies_to(&s)));
    }
}
