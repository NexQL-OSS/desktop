//! The grid must show exactly the text PostgreSQL sends, whatever the session
//! settings, and keep showing it after a page is spilled to disk and read back.
//!
//! Every value is selected twice: once as its own type (which the columnar
//! store may keep in a compact form) and once cast to `text` (which it always
//! keeps verbatim). The two must match byte for byte. Needs
//! `NEXQL_TEST_PG_URL`; skipped without it, like `live_postgres.rs`.
use nexql_conn::ConnectionParams;
use nexql_desktop_engine::{
    ActiveQueryRegistry, ColumnSchema, PinnedSession, PoolerMode, QueryEvent, ResultPage,
    SpillStore,
};
use nexql_policy::AccessMode;
use tokio::sync::mpsc;
use uuid::Uuid;

/// `scripts/test-pooler.sh` runs these tests through PgBouncer as well.
fn mode() -> PoolerMode {
    match std::env::var("NEXQL_TEST_POOLER").as_deref() {
        Ok("transaction") => PoolerMode::Transaction,
        _ => PoolerMode::Session,
    }
}

async fn connect() -> Option<PinnedSession> {
    let Ok(url) = std::env::var("NEXQL_TEST_PG_URL") else {
        eprintln!("skipped: NEXQL_TEST_PG_URL is not set");
        return None;
    };
    let params = nexql_conn::params_from_url(&url).expect("valid test url");
    let params = ConnectionParams {
        url: Some(url),
        ..params
    };
    Some(
        PinnedSession::connect(params, mode(), ActiveQueryRegistry::default())
            .await
            .expect("connect to test database"),
    )
}

/// Runs a script and returns `(schema, pages)` of its last result set.
async fn last_set(session: &PinnedSession, sql: &str) -> (Vec<ColumnSchema>, Vec<ResultPage>) {
    let (tx, mut rx) = mpsc::channel(64);
    let collect = async {
        let mut sets: Vec<(usize, Vec<ColumnSchema>, Vec<ResultPage>)> = Vec::new();
        while let Some(event) = rx.recv().await {
            match event {
                QueryEvent::Columns { index, schema } => sets.push((index, schema, Vec::new())),
                QueryEvent::Page { index, page } => sets
                    .iter_mut()
                    .find(|s| s.0 == index)
                    .expect("columns arrive before pages")
                    .2
                    .push(page),
                _ => {}
            }
        }
        sets
    };
    let (result, sets) = tokio::join!(
        // Write mode only so `SET` is allowed; the scripts change no data.
        session.execute_script(Uuid::new_v4(), sql, AccessMode::Write, tx),
        collect
    );
    if let Err(e) = result {
        panic!("script failed: {e}\n{sql}");
    }
    let (_, schema, pages) = sets.into_iter().last().expect("a result set");
    (schema, pages)
}

const BOOL_EXPR: &str = "g % 3 = 0";

/// Value expressions, each over `g` (1..=3000). Rows past the first page mix in
/// NULL and the special values, so the first page can be stored compactly while
/// later pages must fall back to text.
const EXPRS: &[&str] = &[
    "ts",
    "ts::timestamp",
    "ts::date",
    "ts::time",
    "ts::timetz",
    "far",
    "far::date",
    "CASE WHEN special THEN NULL ELSE md5(g::text)::uuid END",
    "(g % 32000)::int2",
    "g * 700000 * CASE WHEN g % 2 = 0 THEN 1 ELSE -1 END",
    "(g::int8 * 3074457345618258) * CASE WHEN g % 2 = 0 THEN 1 ELSE -1 END",
    BOOL_EXPR,
    "CASE WHEN special THEN 'NaN'::numeric ELSE (g / 7.0)::numeric END",
    "CASE WHEN special THEN '-Infinity'::float8 ELSE g / 7.0::float8 END",
    "(g / 3.0)::float4",
    "g * interval '1 day 2 hours 3.25 seconds' - interval '40 days'",
    "jsonb_build_object('g', g, 's', repeat('é😀', g % 4))",
    "json_build_object('k', g)",
    "ARRAY[g, NULL, g + 1]",
    "int4range(g, g + 10)",
    "('10.0.' || (g % 256) || '.1/24')::inet",
    "convert_to(repeat('a\\', g % 3) || g, 'UTF8')",
    "(g * 12.34)::numeric::money",
    "repeat('x', g % 50)",
    "CASE WHEN g % 11 = 0 THEN '' ELSE 'é' || g END::varchar",
];

fn fidelity_query() -> String {
    let typed = EXPRS.join(",\n  ");
    let texts = EXPRS
        .iter()
        .map(|e| format!("({e})::text"))
        .collect::<Vec<_>>()
        .join(",\n  ");
    format!(
        "WITH v AS (
           SELECT g, special,
             CASE
               WHEN special AND g % 3 = 0 THEN 'infinity'::timestamptz
               WHEN special AND g % 3 = 1 THEN '-infinity'::timestamptz
               WHEN special THEN NULL
               ELSE timestamptz '2001-02-03 04:05:06.789+00'
                    + (CASE WHEN g % 2 = 0 THEN 1 ELSE -1 END)
                    * g * interval '137 days 3 hours 7 minutes 11.123457 seconds'
             END AS ts,
             timestamptz '2000-01-01 00:00:00+00' + g * interval '3 years 1 day 0.5 seconds' AS far
           FROM (SELECT g, g > 1024 AND g % 7 = 0 AS special
                 FROM generate_series(1, 3000) g) s
         )
         SELECT
  {typed},
  {texts}
         FROM v ORDER BY g"
    )
}

fn compare(schema: &[ColumnSchema], page: &ResultPage, label: &str) {
    let n = schema.len() / 2;
    for row in 0..page.row_count {
        for col in 0..n {
            let shown = page.text_at(row, col).expect("cell in range");
            let mut sent = page.text_at(row, col + n).expect("cell in range");
            // `bool::text` spells out true/false; the wire form is t/f.
            if EXPRS[col] == BOOL_EXPR {
                sent = sent.map(|s| if s == "true" { "t" } else { "f" }.to_string());
            }
            assert_eq!(
                shown, sent,
                "{label}: page {} row {row} column {col} ({}: {}) differs from the server text",
                page.page_index, schema[col].pg_type, EXPRS[col]
            );
        }
    }
}

#[tokio::test]
async fn displayed_text_equals_server_text_under_every_session_setting() {
    let Some(session) = connect().await else {
        return;
    };
    let settings: &[(&str, &str, &str, i32)] = &[
        ("UTC", "ISO, MDY", "postgres", 1),
        ("Asia/Kolkata", "ISO, DMY", "iso_8601", 0),
        ("America/St_Johns", "SQL, DMY", "sql_standard", 3),
        ("Asia/Kathmandu", "Postgres, MDY", "postgres_verbose", -15),
        ("Europe/Amsterdam", "ISO, YMD", "postgres", 1),
        ("Pacific/Chatham", "German", "postgres", 1),
        ("America/Los_Angeles", "SQL, MDY", "iso_8601", 2),
    ];
    // A server before 16 cannot tell them behind a transaction pooler.
    let types_known = std::env::var("NEXQL_TEST_POOLER").as_deref() != Ok("transaction")
        || session.server_major().expect("the server says its version") >= 16;
    let query = fidelity_query();
    let spill_dir = tempfile::tempdir().expect("temp dir");
    for (tz, datestyle, intervalstyle, float_digits) in settings {
        let label = format!("TimeZone={tz} DateStyle={datestyle} IntervalStyle={intervalstyle}");
        let script = format!(
            "SET TimeZone = '{tz}'; SET DateStyle = '{datestyle}'; \
             SET IntervalStyle = '{intervalstyle}'; SET extra_float_digits = {float_digits}; \
             SET lc_monetary = 'C'; SET bytea_output = 'hex';\n{query}"
        );
        let (schema, pages) = last_set(&session, &script).await;
        assert_eq!(schema.len(), EXPRS.len() * 2, "{label}");
        let bool_at = EXPRS.iter().position(|e| *e == BOOL_EXPR).unwrap();
        let wanted = if types_known { "bool" } else { "" };
        assert_eq!(schema[bool_at].pg_type, wanted, "{label}");
        assert_eq!(
            pages.iter().map(|p| p.row_count).sum::<usize>(),
            3000,
            "{label}"
        );

        // In memory, as the producer built them.
        for page in &pages {
            compare(&schema, page, &format!("{label} (in memory)"));
        }

        // Through the encrypted spill: budget 0 forces every page to disk.
        let mut store = SpillStore::new(spill_dir.path(), 0, true).expect("spill store");
        for (i, page) in pages.iter().enumerate() {
            let mut page = page.clone();
            page.page_index = i;
            store.push_page(page).expect("spill page");
        }
        assert_eq!(store.spilled_count(), pages.len(), "{label}");
        for i in 0..pages.len() {
            let back = store
                .page(i)
                .expect("read spilled page")
                .expect("page exists")
                .clone();
            compare(&schema, &back, &format!("{label} (after spill)"));
        }
    }
}

#[tokio::test]
async fn bytea_escape_output_is_kept_verbatim() {
    let Some(session) = connect().await else {
        return;
    };
    let (schema, pages) = last_set(
        &session,
        "SET bytea_output = 'escape'; \
         SELECT convert_to('a\\b' || chr(200), 'UTF8'), (convert_to('a\\b' || chr(200), 'UTF8'))::text",
    )
    .await;
    compare(&schema, &pages[0], "bytea escape");
}
