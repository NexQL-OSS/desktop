//! Search across every connection, connected or not. Each database keeps a
//! small file of its object names once it has been read; nothing from the
//! rows themselves is ever written.

use std::path::Path;

use nexql_desktop_engine::{CatalogColumn, DbObject, PinnedSession, catalog};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Object {
    pub oid: u32,
    pub schema: String,
    pub name: String,
    pub kind: String,
}

/// What one database holds, by name.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Catalog {
    pub profile: String,
    pub database: String,
    /// The server's databases, as seen from this one.
    pub databases: Vec<String>,
    pub objects: Vec<Object>,
    /// `(schema, table, column, type)`.
    pub columns: Vec<(String, String, String, String)>,
    /// `(schema, table, index)`.
    pub indexes: Vec<(String, String, String)>,
    /// `(schema, routine, "(arguments) returns type")`.
    pub routines: Vec<(String, String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub profile: String,
    pub database: Option<String>,
    /// The object to show: `(oid, schema, name)`. A column or an index
    /// shows its table.
    pub object: Option<(u32, String, String)>,
    /// Connection, database, schema, object, then column or index.
    pub path: Vec<String>,
    pub kind: String,
    /// A column's type or a routine's signature.
    pub detail: String,
}

impl Hit {
    pub fn label(&self) -> String {
        self.path.join(" › ")
    }

    /// The label with long parents cut, so the name at its end stays in view.
    pub fn short_label(&self) -> String {
        const MAX: usize = 18;
        let last = self.path.len().saturating_sub(1);
        self.path
            .iter()
            .enumerate()
            .map(|(i, part)| match part.char_indices().nth(MAX) {
                Some((cut, _)) if i < last => format!("{}…", &part[..cut]),
                _ => part.clone(),
            })
            .collect::<Vec<_>>()
            .join(" › ")
    }
}

/// A catalog made from what the explorer has read.
pub fn of_schema(
    profile: String,
    database: String,
    objects: &[DbObject],
    columns: &[CatalogColumn],
) -> Catalog {
    Catalog {
        profile,
        database,
        objects: objects
            .iter()
            .map(|o| Object {
                oid: o.oid,
                schema: o.schema.clone(),
                name: o.name.clone(),
                kind: o.kind.label().into(),
            })
            .collect(),
        columns: columns
            .iter()
            .map(|c| {
                (
                    c.schema.clone(),
                    c.table.clone(),
                    c.name.clone(),
                    c.type_name.clone(),
                )
            })
            .collect(),
        ..Catalog::default()
    }
}

fn file_name(profile: &str, database: &str) -> String {
    let safe = |s: &str| {
        s.bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                    (b as char).to_string()
                } else {
                    format!("%{b:02x}")
                }
            })
            .collect::<String>()
    };
    format!("{}~{}.json", safe(profile), safe(database))
}

pub fn save(dir: &Path, catalog: &Catalog) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(file_name(&catalog.profile, &catalog.database));
    let part = path.with_extension("part");
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    serde_json::to_writer(open.open(&part)?, catalog)?;
    std::fs::rename(part, path)
}

pub fn has(dir: &Path, profile: &str, database: &str) -> bool {
    dir.join(file_name(profile, database)).exists()
}

/// Reads what the schema does not carry and writes the database's file.
pub async fn keep(
    session: &PinnedSession,
    dir: &Path,
    profile: String,
    database: String,
    objects: &[DbObject],
    columns: &[CatalogColumn],
) {
    let (indexes, routines) = catalog::search_extras(session).await.unwrap_or_default();
    let mut kept = of_schema(profile, database, objects, columns);
    kept.databases = catalog::list_databases(session).await.unwrap_or_default();
    kept.indexes = indexes;
    kept.routines = routines;
    // Search simply knows less when this cannot be written.
    let _ = save(dir, &kept);
}

pub fn load_all(dir: &Path) -> Vec<Catalog> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok())
        .collect()
}

/// Where each of `words` sits in `text`, merged and in order, for
/// highlighting. Matching ignores ASCII case.
pub fn marks(text: &str, words: &[String]) -> Vec<std::ops::Range<usize>> {
    let lower = text.to_ascii_lowercase();
    let mut found: Vec<std::ops::Range<usize>> = words
        .iter()
        .filter(|w| !w.is_empty())
        .flat_map(|w| lower.match_indices(w.as_str()).map(|(i, m)| i..i + m.len()))
        .collect();
    found.sort_by_key(|r| r.start);
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    for range in found {
        match out.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => out.push(range),
        }
    }
    out
}

pub fn words(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect()
}

/// `connections` is `(profile, its own database)`. Names that match come
/// before matches found only in the path or the detail.
pub fn search(
    connections: &[(String, String)],
    catalogs: &[Catalog],
    query: &str,
    limit: usize,
) -> Vec<Hit> {
    let words = words(query);
    if words.is_empty() {
        return Vec::new();
    }
    let mut ranked: Vec<(u8, Hit)> = Vec::new();
    let mut offer = |hit: Hit| {
        let name = hit.path.last().map(String::as_str).unwrap_or_default();
        let name = name.to_ascii_lowercase();
        let all = format!("{} {}", hit.label(), hit.detail).to_ascii_lowercase();
        if !words.iter().all(|w| all.contains(w.as_str())) {
            return;
        }
        // Every hit under a matching parent would bury the parent itself.
        let in_name = words.iter().any(|w| name.contains(w.as_str()));
        let in_detail = words
            .iter()
            .any(|w| hit.detail.to_ascii_lowercase().contains(w.as_str()));
        if !in_name && !in_detail {
            return;
        }
        let rank = match () {
            () if words.contains(&name) => 0,
            () if in_name => 1,
            () => 2,
        };
        ranked.push((rank, hit));
    };
    let hit = |profile: &str, database: Option<&str>, path: Vec<&str>, kind: &str| Hit {
        profile: profile.into(),
        database: database.map(str::to_string),
        object: None,
        path: path.into_iter().map(str::to_string).collect(),
        kind: kind.into(),
        detail: String::new(),
    };

    for (profile, own) in connections {
        offer(hit(profile, None, vec![profile], "connection"));
        let mine: Vec<&Catalog> = catalogs.iter().filter(|c| c.profile == *profile).collect();
        let mut databases: Vec<&str> = mine
            .iter()
            .flat_map(|c| c.databases.iter().chain([&c.database]))
            .map(String::as_str)
            .chain([own.as_str()])
            .filter(|d| !d.is_empty())
            .collect();
        databases.sort_unstable();
        databases.dedup();
        for db in databases {
            offer(hit(profile, Some(db), vec![profile, db], "database"));
        }
        for catalog in mine {
            let db = catalog.database.as_str();
            let oid_of = |schema: &str, name: &str| {
                catalog
                    .objects
                    .iter()
                    .find(|o| o.schema == schema && o.name == name)
                    .map_or(0, |o| o.oid)
            };
            let mut schemas: Vec<&str> =
                catalog.objects.iter().map(|o| o.schema.as_str()).collect();
            schemas.sort_unstable();
            schemas.dedup();
            for schema in schemas {
                offer(hit(
                    profile,
                    Some(db),
                    vec![profile.as_str(), db, schema],
                    "schema",
                ));
            }
            for o in &catalog.objects {
                let mut h = hit(
                    profile,
                    Some(db),
                    vec![profile.as_str(), db, &o.schema, &o.name],
                    &o.kind,
                );
                h.object = Some((o.oid, o.schema.clone(), o.name.clone()));
                h.detail = catalog
                    .routines
                    .iter()
                    .filter(|r| r.0 == o.schema && r.1 == o.name)
                    .map(|r| r.2.as_str())
                    .next()
                    .unwrap_or_default()
                    .into();
                offer(h);
            }
            let parts = catalog
                .columns
                .iter()
                .map(|(s, t, n, ty)| (s, t, n, ty.as_str(), "column"))
                .chain(
                    catalog
                        .indexes
                        .iter()
                        .map(|(s, t, n)| (s, t, n, "", "index")),
                );
            for (schema, table, name, detail, kind) in parts {
                // Cheap to skip: most parts match nothing.
                let lower = format!("{name} {detail}").to_ascii_lowercase();
                if !words.iter().any(|w| lower.contains(w.as_str())) {
                    continue;
                }
                let mut h = hit(
                    profile,
                    Some(db),
                    vec![profile.as_str(), db, schema, table, name],
                    kind,
                );
                h.object = Some((oid_of(schema, table), schema.clone(), table.clone()));
                h.detail = detail.into();
                offer(h);
            }
        }
    }
    ranked.sort_by(|a, b| (a.0, a.1.path.len(), &a.1.path).cmp(&(b.0, b.1.path.len(), &b.1.path)));
    ranked.into_iter().take(limit).map(|(_, h)| h).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Catalog {
        Catalog {
            profile: "Local".into(),
            database: "shop".into(),
            objects: vec![
                Object {
                    oid: 1,
                    schema: "sales".into(),
                    name: "orders".into(),
                    kind: "table".into(),
                },
                Object {
                    oid: 2,
                    schema: "sales".into(),
                    name: "total".into(),
                    kind: "function".into(),
                },
            ],
            columns: vec![(
                "sales".into(),
                "orders".into(),
                "customer_id".into(),
                "bigint".into(),
            )],
            routines: vec![(
                "sales".into(),
                "total".into(),
                "(order_id bigint, OUT grand_sum numeric)".into(),
            )],
            ..Catalog::default()
        }
    }

    #[test]
    fn finds_columns_and_routine_fields_with_their_path() {
        let on = [("Local".to_string(), "postgres".to_string())];
        let found = search(&on, &[catalog()], "customer", 10);
        assert_eq!(
            found[0].label(),
            "Local › shop › sales › orders › customer_id"
        );
        assert_eq!(found[0].object, Some((1, "sales".into(), "orders".into())));
        let found = search(&on, &[catalog()], "grand_sum", 10);
        assert_eq!(found[0].label(), "Local › shop › sales › total");
        // A parent's name does not drag everything under it along.
        let found = search(&on, &[catalog()], "shop", 10);
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn saved_catalogs_come_back_and_marks_merge() {
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &catalog()).unwrap();
        assert_eq!(load_all(dir.path())[0].objects.len(), 2);
        assert_eq!(marks("Orders", &words("ord rde")), vec![0..4]);
    }
}
