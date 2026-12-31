//! Saved queries as one JSON file, in the format the VS Code extension reads
//! and writes, so both tools can hand queries to each other.

use std::collections::HashSet;

use nexql_state::SavedQuery;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use crate::snippets;

/// The largest file an import reads.
pub const MAX_BYTES: u64 = 20 * 1024 * 1024;

const WORD_TAG: &str = "snippet:";

/// The file's times are milliseconds; Desktop stores seconds.
const MS_PER_SEC: i64 = 1000;

/// A time beyond this much past `now` means seconds and milliseconds were
/// mixed up or the file is broken.
const DAY_SECS: i64 = 24 * 60 * 60;

#[derive(Serialize)]
struct FileQuery<'a> {
    id: &'a str,
    title: &'a str,
    query: &'a str,
    tags: Vec<String>,
    #[serde(rename = "createdAt")]
    created_at: i64,
    #[serde(rename = "updatedAt")]
    updated_at: i64,
    #[serde(rename = "usageCount")]
    usage_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    database: Option<&'a str>,
}

/// The JSON text of every saved query, pretty printed as the extension writes it.
pub fn to_json(queries: &[SavedQuery]) -> String {
    let entries: Vec<FileQuery<'_>> = queries
        .iter()
        .map(|q| {
            let tags = serde_json::from_str::<Vec<String>>(&q.tags_json).unwrap_or_default();
            let ms = q.updated_at.saturating_mul(MS_PER_SEC);
            FileQuery {
                id: &q.id,
                title: &q.title,
                query: &q.sql_text,
                tags,
                created_at: ms,
                updated_at: ms,
                usage_count: 0,
                profile: q.profile_id.as_deref(),
                database: q.database_name.as_deref(),
            }
        })
        .collect();
    serde_json::to_string_pretty(&entries).unwrap_or_else(|_| "[]".into())
}

/// The saved queries and open tabs an import is matched against.
#[derive(Default, Clone, Copy)]
pub struct Existing<'a> {
    pub queries: &'a [SavedQuery],
    /// Open tabs keep their query's id (`open_saved_query` looks a tab up by
    /// it), so a new query may not take one of them.
    pub tab_ids: &'a [Uuid],
}

/// What an import will do: the queries to store and how many entries were
/// new, matched and skipped.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub queries: Vec<SavedQuery>,
    pub imported: usize,
    pub updated: usize,
    pub skipped: usize,
}

struct Entry {
    id: Option<String>,
    title: String,
    query: String,
    tags: Vec<String>,
    updated_at: i64,
    profile: Option<String>,
    database: Option<String>,
}

fn millis(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    value
        .as_i64()
        .or_else(|| value.as_f64().filter(|n| n.is_finite()).map(|n| n as i64))
}

fn parse_entry(value: &Value, now: i64) -> Option<Entry> {
    let object = value.as_object()?;
    if object.get("deleted").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let title = object.get("title")?.as_str()?.trim();
    if title.is_empty() {
        return None;
    }
    let query = object.get("query")?.as_str()?;
    if query.trim().is_empty() {
        return None;
    }
    let tags = match object.get("tags") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    let ms = millis(object.get("updatedAt")).or_else(|| millis(object.get("createdAt")));
    let text = |key: &str| -> Option<String> {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    Some(Entry {
        id: object
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_string),
        title: title.to_string(),
        query: query.to_string(),
        tags,
        updated_at: ms
            .map(|ms| ms.div_euclid(MS_PER_SEC))
            .filter(|secs| *secs >= 0 && *secs <= now + DAY_SECS)
            .unwrap_or(now),
        profile: text("profile"),
        database: text("database"),
    })
}

fn title_key(title: &str) -> String {
    title.trim().to_lowercase()
}

/// An extension id that is not a UUID still needs a stable Desktop id, so
/// importing the same file again updates its queries instead of adding copies.
fn stable_id(id: &str) -> Uuid {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"nexql-saved-query:");
    hasher.update(id.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(bytes)
}

fn entry_uuid(id: &str) -> Uuid {
    Uuid::parse_str(id).unwrap_or_else(|_| stable_id(id))
}

fn new_id(id: Option<Uuid>, work: &[SavedQuery], tab_ids: &[Uuid]) -> String {
    if let Some(uuid) = id
        && !tab_ids.contains(&uuid)
        && !work
            .iter()
            .any(|q| Uuid::parse_str(&q.id).is_ok_and(|used| used == uuid))
    {
        return uuid.to_string();
    }
    Uuid::new_v4().to_string()
}

fn apply(target: &mut SavedQuery, entry: &Entry, known_profiles: &HashSet<String>) {
    target.title = entry.title.clone();
    target.sql_text = entry.query.clone();
    if let Some(profile) = &entry.profile {
        target.profile_id = known_profiles.contains(profile).then(|| profile.clone());
    }
    if let Some(database) = &entry.database {
        target.database_name = Some(database.clone());
    }
    let imported = serde_json::to_string(&entry.tags).unwrap_or_else(|_| "[]".into());
    let existing_word = snippets::word_of(target);
    let imported_word = entry
        .tags
        .iter()
        .find_map(|tag| tag.strip_prefix(WORD_TAG))
        .filter(|word| !word.is_empty())
        .filter(|word| snippets::check_word(word).is_ok())
        .map(str::to_string);
    let word = imported_word.or(existing_word).unwrap_or_default();
    target.tags_json = snippets::with_word(&imported, &word);
    target.updated_at = entry.updated_at;
}

/// Plans an import without touching the database or any connection: entries
/// are matched by id (a non-UUID id is hashed to a stable UUID), then by
/// trimmed, case-insensitive title with the same trimmed SQL, and the returned
/// queries are the ones to store.
pub fn plan(
    existing: &Existing<'_>,
    text: &str,
    known_profiles: &HashSet<String>,
    now: i64,
) -> Result<Plan, String> {
    if text.len() as u64 > MAX_BYTES {
        return Err("The file is larger than 20 MB.".into());
    }
    let value: Value =
        serde_json::from_str(text).map_err(|err| format!("The file is not valid JSON: {err}"))?;
    let Value::Array(entries) = value else {
        return Err("The file is not an array of saved queries.".into());
    };
    let mut work = existing.queries.to_vec();
    let mut touched: Vec<usize> = Vec::new();
    let mut plan = Plan::default();
    for value in &entries {
        let Some(entry) = parse_entry(value, now) else {
            plan.skipped += 1;
            continue;
        };
        let id = entry.id.as_deref().map(entry_uuid);
        let found = id
            .and_then(|want| {
                work.iter()
                    .position(|q| Uuid::parse_str(&q.id).is_ok_and(|used| used == want))
            })
            .or_else(|| {
                let title = title_key(&entry.title);
                let sql = entry.query.trim();
                work.iter()
                    .position(|q| title_key(&q.title) == title && q.sql_text.trim() == sql)
            });
        match found {
            Some(idx) => {
                apply(&mut work[idx], &entry, known_profiles);
                plan.updated += 1;
                if !touched.contains(&idx) {
                    touched.push(idx);
                }
            }
            None => {
                let id = new_id(id, &work, existing.tab_ids);
                let mut query = SavedQuery {
                    id,
                    title: String::new(),
                    profile_id: None,
                    database_name: None,
                    sql_text: String::new(),
                    tags_json: "[]".into(),
                    updated_at: now,
                };
                apply(&mut query, &entry, known_profiles);
                plan.imported += 1;
                touched.push(work.len());
                work.push(query);
            }
        }
    }
    plan.queries = touched.into_iter().map(|idx| work[idx].clone()).collect();
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID_A: &str = "550e8400-e29b-41d4-a716-446655440000";
    const NOW: i64 = 1_750_000_000;

    fn saved(id: &str, title: &str, sql: &str, tags: &[&str]) -> SavedQuery {
        SavedQuery {
            id: id.into(),
            title: title.into(),
            profile_id: None,
            database_name: None,
            sql_text: sql.into(),
            tags_json: serde_json::to_string(tags).unwrap(),
            updated_at: 1_700_000_000,
        }
    }

    fn profiles(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    fn plan_new(text: &str, known: &[&str]) -> Result<Plan, String> {
        plan(&Existing::default(), text, &profiles(known), NOW)
    }

    #[test]
    fn round_trip_keeps_every_field() {
        let mut query = saved(
            UUID_A,
            "Top customers",
            "SELECT * FROM customers;",
            &["report", "snippet:top"],
        );
        query.profile_id = Some("prod".into());
        query.database_name = Some("shop".into());
        let text = to_json(&[query.clone()]);

        let value: Value = serde_json::from_str(&text).unwrap();
        let entry = &value.as_array().unwrap()[0];
        assert_eq!(entry["id"], UUID_A);
        assert_eq!(entry["title"], "Top customers");
        assert_eq!(entry["query"], "SELECT * FROM customers;");
        assert_eq!(entry["tags"], serde_json::json!(["report", "snippet:top"]));
        assert_eq!(entry["createdAt"], 1_700_000_000_000i64);
        assert_eq!(entry["updatedAt"], 1_700_000_000_000i64);
        assert_eq!(entry["usageCount"], 0);
        assert_eq!(entry["profile"], "prod");
        assert_eq!(entry["database"], "shop");
        assert!(text.contains('\n'), "pretty printed");

        let plan = plan_new(&text, &["prod"]).unwrap();
        assert_eq!((plan.imported, plan.updated, plan.skipped), (1, 0, 0));
        assert_eq!(plan.queries, vec![query]);

        let bare = to_json(&[saved(UUID_A, "Bare", "SELECT 1;", &[])]);
        assert!(!bare.contains("profile") && !bare.contains("database"));
    }

    #[test]
    fn extension_ids_and_millisecond_times_are_read() {
        let file = r#"[
            {"id": "ext-123", "title": "Daily report", "query": "SELECT 1;",
             "tags": ["sales"], "createdAt": 1700000000000, "usageCount": 4},
            {"id": "ext-456", "title": "No time", "query": "SELECT 2;",
             "tags": "wrong", "createdAt": "yesterday", "updatedAt": 1700000001000}
        ]"#;
        let plan = plan_new(file, &[]).unwrap();
        assert_eq!((plan.imported, plan.updated, plan.skipped), (2, 0, 0));
        let first = &plan.queries[0];
        assert_eq!(first.title, "Daily report");
        assert_eq!(first.sql_text, "SELECT 1;");
        assert_eq!(first.tags_json, r#"["sales"]"#);
        assert_eq!(first.updated_at, 1_700_000_000);
        assert_eq!(first.id, stable_id("ext-123").to_string());

        let second = &plan.queries[1];
        assert_eq!(second.tags_json, "[]");
        assert_eq!(second.updated_at, 1_700_000_001);
        assert_eq!(second.id, stable_id("ext-456").to_string());
    }

    #[test]
    fn match_by_id_keeps_the_desktop_id() {
        let existing = [saved(UUID_A, "Old title", "SELECT old;", &["old"])];
        let file = format!(
            r#"[{{"id": "{UUID_A}", "title": "New title", "query": "SELECT new;",
                "tags": ["new"], "createdAt": 1700000000000}}]"#
        );
        let existing = Existing {
            queries: &existing,
            tab_ids: &[],
        };
        let plan = super::plan(&existing, &file, &profiles(&[]), NOW).unwrap();
        assert_eq!((plan.imported, plan.updated, plan.skipped), (0, 1, 0));
        assert_eq!(plan.queries.len(), 1);
        let query = &plan.queries[0];
        assert_eq!(query.id, UUID_A);
        assert_eq!(query.title, "New title");
        assert_eq!(query.sql_text, "SELECT new;");
        assert_eq!(query.tags_json, r#"["new"]"#);
        assert_eq!(query.updated_at, 1_700_000_000);
    }

    #[test]
    fn match_by_id_wins_over_a_title_that_matches_another_query() {
        let uuid_b = "550e8400-e29b-41d4-a716-446655440001";
        let existing = [
            saved(UUID_A, "Alpha", "SELECT 'a';", &[]),
            saved(uuid_b, "Beta", "SELECT 'b';", &[]),
        ];
        let file = format!(
            r#"[{{"id": "{UUID_A}", "title": "Beta", "query": "SELECT 'updated';",
                "createdAt": 1700000000000}}]"#
        );
        let existing = Existing {
            queries: &existing,
            tab_ids: &[],
        };
        let plan = super::plan(&existing, &file, &profiles(&[]), NOW).unwrap();
        assert_eq!(plan.updated, 1);
        assert_eq!(plan.queries.len(), 1);
        assert_eq!(plan.queries[0].id, UUID_A);
        assert_eq!(plan.queries[0].sql_text, "SELECT 'updated';");
    }

    #[test]
    fn match_by_title_needs_the_same_sql_and_trims() {
        let existing = [saved(UUID_A, "query_1.sql", "SELECT 1;", &[])];
        let existing = Existing {
            queries: &existing,
            tab_ids: &[],
        };
        let file = r#"[{"id": "ext-1", "title": "  QUERY_1.SQL ",
            "query": "  SELECT 1;  ", "createdAt": 1700000000000}]"#;
        let plan = super::plan(&existing, file, &profiles(&[]), NOW).unwrap();
        assert_eq!((plan.imported, plan.updated, plan.skipped), (0, 1, 0));
        assert_eq!(plan.queries[0].id, UUID_A);
        assert_eq!(plan.queries[0].title, "QUERY_1.SQL");
        assert_eq!(plan.queries[0].sql_text, "  SELECT 1;  ");

        // A same-named query with other SQL is a match on neither id nor SQL.
        let file = r#"[{"id": "ext-1", "title": "query_1.sql",
            "query": "SELECT 2;", "createdAt": 1700000000000}]"#;
        let plan = super::plan(&existing, file, &profiles(&[]), NOW).unwrap();
        assert_eq!((plan.imported, plan.updated, plan.skipped), (1, 0, 0));
        assert_eq!(plan.queries[0].id, stable_id("ext-1").to_string());
        assert_eq!(plan.queries[0].title, "query_1.sql");
    }

    #[test]
    fn same_title_with_different_sql_makes_separate_queries() {
        let file = r#"[
            {"id": "a", "title": "query_1.sql", "query": "SELECT 1;", "createdAt": 1700000000000},
            {"id": "b", "title": "query_1.sql", "query": "SELECT 2;", "createdAt": 1700000002000}
        ]"#;
        let plan = plan_new(file, &[]).unwrap();
        assert_eq!((plan.imported, plan.updated, plan.skipped), (2, 0, 0));
        assert_eq!(plan.queries.len(), 2);
        assert_eq!(plan.queries[0].sql_text, "SELECT 1;");
        assert_eq!(plan.queries[1].sql_text, "SELECT 2;");

        // An existing query_1.sql with other SQL stays as it was.
        let old = [saved(
            "550e8400-e29b-41d4-a716-446655440009",
            "query_1.sql",
            "SELECT 'old';",
            &[],
        )];
        let existing = Existing {
            queries: &old,
            tab_ids: &[],
        };
        let file = r#"[{"id": "ext-1", "title": "query_1.sql",
            "query": "SELECT 'new';", "createdAt": 1700000000000}]"#;
        let plan = super::plan(&existing, file, &profiles(&[]), NOW).unwrap();
        assert_eq!((plan.imported, plan.updated, plan.skipped), (1, 0, 0));
        assert_ne!(plan.queries[0].id, old[0].id);
        assert_eq!(plan.queries[0].sql_text, "SELECT 'new';");
    }

    #[test]
    fn same_title_and_sql_is_one_query_and_both_plans_keep_it() {
        let existing = [saved(UUID_A, "Same", "SELECT 1;", &[])];
        let existing = Existing {
            queries: &existing,
            tab_ids: &[],
        };
        let file = r#"[
            {"id": "a", "title": " same ", "query": "SELECT 1;", "createdAt": 1700000000000},
            {"id": "b", "title": "Same", "query": " SELECT 1; ", "createdAt": 1700000002000}
        ]"#;
        let plan = super::plan(&existing, file, &profiles(&[]), NOW).unwrap();
        assert_eq!((plan.imported, plan.updated, plan.skipped), (0, 2, 0));
        assert_eq!(plan.queries.len(), 1);
        assert_eq!(plan.queries[0].id, UUID_A);

        let file = r#"[
            {"id": "a", "title": "Same", "query": "SELECT 1;", "createdAt": 1700000000000},
            {"id": "b", "title": "same", "query": "SELECT 1;", "createdAt": 1700000002000}
        ]"#;
        let plan = plan_new(file, &[]).unwrap();
        assert_eq!((plan.imported, plan.updated, plan.skipped), (1, 1, 0));
        assert_eq!(plan.queries.len(), 1);
        assert_eq!(plan.queries[0].id, stable_id("a").to_string());
    }

    #[test]
    fn importing_the_same_extension_file_twice_updates_and_adds_nothing() {
        let first_text = r#"[
            {"id": "ext-1", "title": "One", "query": "SELECT 1;", "createdAt": 1700000000000},
            {"id": "ext-2", "title": "Two", "query": "SELECT 2;", "createdAt": 1700000000000}
        ]"#;
        let first = plan_new(first_text, &[]).unwrap();
        assert_eq!((first.imported, first.updated), (2, 0));
        let ids: Vec<String> = first.queries.iter().map(|q| q.id.clone()).collect();

        let second_text = r#"[
            {"id": "ext-1", "title": "One", "query": "SELECT 10;", "createdAt": 1700000001000},
            {"id": "ext-2", "title": "Two", "query": "SELECT 20;", "createdAt": 1700000001000}
        ]"#;
        let existing = Existing {
            queries: &first.queries,
            tab_ids: &[],
        };
        let second = super::plan(&existing, second_text, &profiles(&[]), NOW).unwrap();
        assert_eq!((second.imported, second.updated, second.skipped), (0, 2, 0));
        assert_eq!(second.queries.len(), 2);
        assert_eq!(
            second
                .queries
                .iter()
                .map(|q| q.id.clone())
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(second.queries[0].sql_text, "SELECT 10;");
        assert_eq!(second.queries[1].sql_text, "SELECT 20;");
    }

    #[test]
    fn bad_entries_are_skipped() {
        let file = r#"[
            "not an object",
            null,
            {"query": "SELECT 1;"},
            {"title": "  ", "query": "SELECT 1;"},
            {"title": "No query"},
            {"title": "Blank query", "query": "   "},
            {"title": 7, "query": "SELECT 1;"},
            {"title": "Bad query", "query": 7},
            {"title": "Deleted", "query": "SELECT 1;", "deleted": true},
            {"title": "Kept", "query": "SELECT 1;", "createdAt": 1700000000000}
        ]"#;
        let plan = plan_new(file, &[]).unwrap();
        assert_eq!((plan.imported, plan.updated, plan.skipped), (1, 0, 9));
        assert_eq!(plan.queries[0].title, "Kept");
    }

    #[test]
    fn times_out_of_range_become_now() {
        let file = format!(
            r#"[
                {{"title": "Negative", "query": "SELECT 1;", "createdAt": -1000}},
                {{"title": "Future", "query": "SELECT 1;", "updatedAt": {}}},
                {{"title": "Fine", "query": "SELECT 1;", "createdAt": {}}}
            ]"#,
            (NOW + DAY_SECS + 1) * MS_PER_SEC,
            (NOW + DAY_SECS) * MS_PER_SEC
        );
        let plan = plan_new(&file, &[]).unwrap();
        assert_eq!(plan.queries[0].updated_at, NOW);
        assert_eq!(plan.queries[1].updated_at, NOW);
        assert_eq!(plan.queries[2].updated_at, NOW + DAY_SECS);
    }

    #[test]
    fn bad_files_are_refused() {
        assert!(
            plan_new("not json", &[])
                .err()
                .unwrap()
                .contains("not valid JSON")
        );
        assert!(plan_new("{}", &[]).err().unwrap().contains("array"));
        let big = " ".repeat(MAX_BYTES as usize + 1);
        assert!(plan_new(&big, &[]).err().unwrap().contains("20 MB"));
    }

    #[test]
    fn snippet_words_survive_and_invalid_ones_are_removed() {
        let existing = [saved(
            UUID_A,
            "Snippet",
            "SELECT 1;",
            &["mine", "snippet:top"],
        )];
        let existing = Existing {
            queries: &existing,
            tab_ids: &[],
        };
        let file = format!(
            r#"[{{"id": "{UUID_A}", "title": "Snippet", "query": "SELECT 2;",
                "tags": ["report"], "createdAt": 1700000000000}}]"#
        );
        let plan = super::plan(&existing, &file, &profiles(&[]), NOW).unwrap();
        let query = &plan.queries[0];
        assert_eq!(snippets::word_of(query).as_deref(), Some("top"));
        let tags: Vec<String> = serde_json::from_str(&query.tags_json).unwrap();
        assert!(tags.contains(&"report".to_string()));

        // An invalid imported word is dropped; the old word stays.
        let bad = format!(
            r#"[{{"id": "{UUID_A}", "title": "Snippet", "query": "SELECT 3;",
                "tags": ["snippet:not a word"], "createdAt": 1700000000000}}]"#
        );
        let plan = super::plan(&existing, &bad, &profiles(&[]), NOW).unwrap();
        assert_eq!(snippets::word_of(&plan.queries[0]).as_deref(), Some("top"));

        // A new query keeps a valid word and drops an invalid one.
        let file = r#"[
            {"title": "Valid", "query": "SELECT 1;", "tags": ["snippet:ok"], "createdAt": 1700000000000},
            {"title": "Invalid", "query": "SELECT 1;", "tags": ["snippet:bad word"], "createdAt": 1700000000000}
        ]"#;
        let plan = plan_new(file, &[]).unwrap();
        assert_eq!(snippets::word_of(&plan.queries[0]).as_deref(), Some("ok"));
        assert_eq!(snippets::word_of(&plan.queries[1]), None);
        assert_eq!(plan.queries[1].tags_json, "[]");
    }

    #[test]
    fn profiles_and_databases_are_checked_or_kept() {
        let file = r#"[
            {"title": "Known", "query": "SELECT 1;", "profile": "prod", "database": "shop", "createdAt": 1700000000000},
            {"title": "Unknown", "query": "SELECT 1;", "profile": "gone", "createdAt": 1700000000000}
        ]"#;
        let plan = plan_new(file, &["prod"]).unwrap();
        assert_eq!(plan.queries[0].profile_id.as_deref(), Some("prod"));
        assert_eq!(plan.queries[0].database_name.as_deref(), Some("shop"));
        assert_eq!(plan.queries[1].profile_id, None);

        let mut old = saved(UUID_A, "Kept", "SELECT 1;", &[]);
        old.profile_id = Some("prod".into());
        old.database_name = Some("old".into());
        let existing = Existing {
            queries: &[old],
            tab_ids: &[],
        };
        let file = format!(
            r#"[{{"id": "{UUID_A}", "title": "Kept", "query": "SELECT 2;",
                "createdAt": 1700000000000}}]"#
        );
        let plan = super::plan(&existing, &file, &profiles(&["prod"]), NOW).unwrap();
        let query = &plan.queries[0];
        assert_eq!(query.profile_id.as_deref(), Some("prod"));
        assert_eq!(query.database_name.as_deref(), Some("old"));

        let file = format!(
            r#"[{{"id": "{UUID_A}", "title": "Kept", "query": "SELECT 3;",
                "profile": "prod", "database": "new", "createdAt": 1700000000000}}]"#
        );
        let plan = super::plan(&existing, &file, &profiles(&["prod"]), NOW).unwrap();
        assert_eq!(plan.queries[0].profile_id.as_deref(), Some("prod"));
        assert_eq!(plan.queries[0].database_name.as_deref(), Some("new"));
    }

    #[test]
    fn ids_are_canonical_uuids_and_avoid_open_tabs() {
        let keep = Uuid::new_v4();
        let upper = keep.to_string().to_uppercase();
        let file = format!(
            r#"[{{"id": "{upper}", "title": "Keep", "query": "SELECT 1;", "createdAt": 1700000000000}}]"#
        );
        let plan = plan_new(&file, &[]).unwrap();
        assert_eq!(plan.queries[0].id, keep.to_string());

        let dashed = Uuid::new_v4();
        let unhyphenated = dashed.simple().to_string();
        let file = format!(
            r#"[{{"id": "{unhyphenated}", "title": "Simple", "query": "SELECT 1;", "createdAt": 1700000000000}}]"#
        );
        let plan = plan_new(&file, &[]).unwrap();
        assert_eq!(plan.queries[0].id, dashed.to_string());

        // An existing lower-case id is matched by the upper-case form.
        let old = saved(
            "550e8400-e29b-41d4-a716-446655440000",
            "Old",
            "SELECT old;",
            &[],
        );
        let existing = Existing {
            queries: &[old],
            tab_ids: &[],
        };
        let file = r#"[{"id": "550E8400-E29B-41D4-A716-446655440000",
            "title": "Old", "query": "SELECT new;", "createdAt": 1700000000000}]"#;
        let plan = super::plan(&existing, file, &profiles(&[]), NOW).unwrap();
        assert_eq!(plan.updated, 1);
        assert_eq!(plan.queries[0].id, "550e8400-e29b-41d4-a716-446655440000");

        let tab = Uuid::new_v4();
        let file = format!(
            r#"[{{"id": "{tab}", "title": "Taken", "query": "SELECT 1;", "createdAt": 1700000000000}}]"#
        );
        let existing = Existing {
            queries: &[],
            tab_ids: &[tab],
        };
        let plan = super::plan(&existing, &file, &profiles(&[]), NOW).unwrap();
        assert_ne!(plan.queries[0].id, tab.to_string());
        assert!(Uuid::parse_str(&plan.queries[0].id).is_ok());
    }
}
