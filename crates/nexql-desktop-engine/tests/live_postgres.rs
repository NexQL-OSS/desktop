//! Behaviour that only a real server can prove. Set `NEXQL_TEST_PG_URL` to a
//! disposable database to run these; without it each test is skipped.
//!
//! ```bash
//! docker run --rm -d -e POSTGRES_HOST_AUTH_METHOD=trust -p 127.0.0.1:55439:5432 postgres:17
//! NEXQL_TEST_PG_URL='postgres://postgres@127.0.0.1:55439/postgres?sslmode=disable' cargo test
//! ```

use std::time::Duration;

use nexql_conn::ConnectionParams;
use nexql_desktop_engine::{
    ActiveQueryRegistry, ColumnSchema, CommitMode, EngineError, LinkDirection, PinnedSession,
    PoolerMode, QueryEvent, ResultPage, ScriptOptions, ServerEvent, build_edit_target, catalog,
    column_rules, editable_source_table, editable_table_oid, infer_column_origins, key_links,
};
use nexql_policy::AccessMode;
use tokio::sync::mpsc;
use uuid::Uuid;

async fn connect_with(mode: PoolerMode, registry: ActiveQueryRegistry) -> Option<PinnedSession> {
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
        PinnedSession::connect(params, mode, registry)
            .await
            .expect("connect to test database"),
    )
}

/// `scripts/test-pooler.sh` runs these tests through PgBouncer as well.
fn mode() -> PoolerMode {
    match std::env::var("NEXQL_TEST_POOLER").as_deref() {
        Ok("transaction") => PoolerMode::Transaction,
        _ => PoolerMode::Session,
    }
}

async fn connect() -> Option<PinnedSession> {
    connect_with(mode(), ActiveQueryRegistry::default()).await
}

struct Outcome {
    result: Result<(), EngineError>,
    /// `(statement index, schema, pages)` for every row-returning statement.
    sets: Vec<(usize, Vec<ColumnSchema>, Vec<ResultPage>)>,
}

impl Outcome {
    fn cell(&self, set: usize, row: usize, col: usize) -> Option<String> {
        self.sets[set].2[0].text_at(row, col).expect("cell exists")
    }
}

async fn run(session: &PinnedSession, sql: &str, mode: AccessMode) -> Outcome {
    let (tx, mut rx) = mpsc::channel(64);
    let collect = async {
        let mut sets: Vec<(usize, Vec<ColumnSchema>, Vec<ResultPage>)> = Vec::new();
        while let Some(event) = rx.recv().await {
            match event {
                QueryEvent::Columns { index, schema } => sets.push((index, schema, Vec::new())),
                QueryEvent::Page { index, page } => {
                    let set = sets
                        .iter_mut()
                        .find(|s| s.0 == index)
                        .expect("columns first");
                    set.2.push(page);
                }
                _ => {}
            }
        }
        sets
    };
    let (result, sets) = tokio::join!(
        session.execute_script(Uuid::new_v4(), sql, mode, tx),
        collect
    );
    Outcome { result, sets }
}

async fn ok(session: &PinnedSession, sql: &str, mode: AccessMode) -> Outcome {
    let outcome = run(session, sql, mode).await;
    if let Err(ref e) = outcome.result {
        panic!("`{sql}` failed: {e}");
    }
    outcome
}

async fn fresh_schema(session: &PinnedSession) -> String {
    let name = format!("t_{}", Uuid::new_v4().simple());
    ok(session, &format!("CREATE SCHEMA {name}"), AccessMode::Write).await;
    name
}

/// The table the only result of `sql` can be edited in, and its columns. A
/// transaction pooler does not say where they come from; then the statement
/// tells, as in the app.
async fn edit_source(
    s: &PinnedSession,
    sql: &str,
    columns: &[ColumnSchema],
) -> (catalog::TableInfo, Vec<ColumnSchema>) {
    if mode() == PoolerMode::Session {
        let oid = editable_table_oid(sql, columns).expect("editable");
        let info = catalog::table_info(s, oid).await.expect("table info");
        return (info, columns.to_vec());
    }
    assert!(editable_table_oid(sql, columns).is_err());
    let source = editable_source_table(sql).expect("one table");
    let oid = catalog::resolve_relation_oid(s, source.schema.as_deref(), &source.name)
        .await
        .expect("look the table up")
        .expect("the table exists");
    let info = catalog::table_info(s, oid).await.expect("table info");
    let mapped = infer_column_origins(sql, columns, &info).expect("columns found");
    (info, mapped)
}

async fn count(session: &PinnedSession, table: &str) -> String {
    ok(
        session,
        &format!("SELECT count(*) FROM {table}"),
        AccessMode::Read,
    )
    .await
    .cell(0, 0, 0)
    .unwrap()
}

#[tokio::test]
async fn read_mode_cannot_change_data() {
    let Some(s) = connect().await else { return };
    let schema = fresh_schema(&s).await;
    ok(
        &s,
        &format!(
            "CREATE TABLE {schema}.items(id int primary key); \
             INSERT INTO {schema}.items VALUES (1), (2); \
             CREATE FUNCTION {schema}.sneaky() RETURNS int LANGUAGE sql AS \
             'DELETE FROM {schema}.items; SELECT 1'"
        ),
        AccessMode::Write,
    )
    .await;

    for sql in [
        format!("DELETE FROM {schema}.items"),
        format!("DROP TABLE {schema}.items"),
        format!("EXPLAIN (ANALYZE) INSERT INTO {schema}.items VALUES (3)"),
        // A harmless first statement must not run if a later one is a write.
        format!("SELECT 1; TRUNCATE {schema}.items"),
    ] {
        let outcome = run(&s, &sql, AccessMode::Read).await;
        assert!(
            matches!(outcome.result, Err(EngineError::ReadOnlyBlocked(_))),
            "`{sql}` was not blocked: {:?}",
            outcome.result
        );
        assert!(outcome.sets.is_empty());
    }

    // The statement looks like a SELECT, so only the server can stop it.
    let outcome = run(&s, &format!("SELECT {schema}.sneaky()"), AccessMode::Read).await;
    match outcome.result {
        Err(EngineError::Database(info)) => assert_eq!(info.code, "25006", "{info}"),
        other => panic!("write through a function was not blocked: {other:?}"),
    }
    assert_eq!(count(&s, &format!("{schema}.items")).await, "2");
    ok(
        &s,
        &format!("DROP SCHEMA {schema} CASCADE"),
        AccessMode::Write,
    )
    .await;
}

#[tokio::test]
async fn read_mode_refuses_to_run_inside_a_user_transaction() {
    let Some(s) = connect().await else { return };
    ok(&s, "BEGIN", AccessMode::Write).await;
    let outcome = run(&s, "SELECT 1", AccessMode::Read).await;
    assert!(matches!(outcome.result, Err(EngineError::TransactionOpen)));
    ok(&s, "ROLLBACK", AccessMode::Write).await;
    ok(&s, "SELECT 1", AccessMode::Read).await;
}

#[tokio::test]
async fn every_type_is_displayed() {
    let Some(s) = connect().await else { return };
    let sql = "SELECT 12.50::numeric, '2026-01-02 03:04:05+00'::timestamptz, date '2026-01-02', \
               '00000000-0000-0000-0000-000000000001'::uuid, ARRAY[1,2], interval '1 day', \
               '10.0.0.1'::inet, 42::oid, '\\xdead'::bytea, 1.5::float8, \
               '{\"a\":1}'::jsonb, true, 7::int8, NULL::text, 'NaN'::numeric";
    for mode in [PoolerMode::Session, PoolerMode::Transaction] {
        let s = connect_with(mode, ActiveQueryRegistry::default())
            .await
            .unwrap();
        let outcome = ok(&s, sql, AccessMode::Read).await;
        let cols = outcome.sets[0].1.len();
        for col in 0..cols {
            let value = outcome.cell(0, 0, col);
            assert_eq!(
                value.is_none(),
                col == 13,
                "column {col} in {mode:?}: {value:?}"
            );
        }
        assert_eq!(outcome.cell(0, 0, 0).as_deref(), Some("12.50"));
        assert_eq!(outcome.cell(0, 0, 4).as_deref(), Some("{1,2}"));
        assert_eq!(outcome.cell(0, 0, 8).as_deref(), Some("\\xdead"));
    }
    drop(s);
}

#[tokio::test]
async fn each_statement_gets_its_own_result_set_and_large_results_page() {
    let Some(s) = connect().await else { return };
    let outcome = ok(
        &s,
        "SELECT 1 AS a; SELECT 'x' AS b, 'y' AS c; SELECT 1 AS empty WHERE false; \
         SELECT g FROM generate_series(1, 3000) g",
        AccessMode::Read,
    )
    .await;
    let widths: Vec<usize> = outcome.sets.iter().map(|s| s.1.len()).collect();
    assert_eq!(widths, vec![1, 2, 1, 1]);
    assert!(
        outcome.sets[2].2.is_empty(),
        "no rows, but columns are known"
    );
    let rows: Vec<usize> = outcome.sets[3].2.iter().map(|p| p.row_count).collect();
    assert_eq!(rows, vec![1024, 1024, 952]);
}

#[tokio::test]
async fn errors_carry_the_server_message() {
    let Some(s) = connect().await else { return };
    let error = run(&s, "SELECT * FROM no_such_table", AccessMode::Read)
        .await
        .result
        .unwrap_err();
    assert_eq!(error.history_code(), "42P01");
    let message = error.to_string();
    assert!(message.contains("no_such_table"), "{message}");
}

#[tokio::test]
async fn a_failed_transaction_does_not_wedge_the_session() {
    let Some(s) = connect().await else { return };
    let outcome = run(
        &s,
        "BEGIN; UPDATE no_such_table SET a = 1; COMMIT;",
        AccessMode::Write,
    )
    .await;
    assert!(outcome.result.is_err());
    assert!(!s.in_transaction());
    ok(&s, "SELECT 1", AccessMode::Write).await;
}

#[tokio::test]
async fn grid_edits_use_the_real_primary_key_and_are_atomic() {
    let Some(s) = connect().await else { return };
    let schema = fresh_schema(&s).await;
    // `customer_id` comes first and is not unique: guessing it as the key
    // would update both rows.
    ok(
        &s,
        &format!(
            "CREATE TABLE {schema}.lines(customer_id int, order_id int, line_no int, qty int, \
             PRIMARY KEY (order_id, line_no)); \
             INSERT INTO {schema}.lines VALUES (7, 1, 1, 10), (7, 1, 2, 20)"
        ),
        AccessMode::Write,
    )
    .await;
    let sql = format!("SELECT customer_id, order_id, line_no, qty FROM {schema}.lines");
    let outcome = ok(&s, &sql, AccessMode::Read).await;
    let columns = &outcome.sets[0].1;
    let (info, columns) = edit_source(&s, &sql, columns).await;
    let target = build_edit_target(&info, &columns, &[]).expect("edit target");
    let keys: Vec<&str> = target.key_columns.iter().map(|(_, n)| n.as_str()).collect();
    assert_eq!(keys, vec!["order_id", "line_no"]);

    let update = |qty: i32, line: i32| {
        format!(
            "UPDATE {} SET \"qty\" = {qty} WHERE \"order_id\" = 1 AND \"line_no\" = {line}",
            target.table_ref
        )
    };
    // The second statement matches no row, so the first must not stick.
    let failed = s.apply_edits(&[update(99, 1), update(99, 3)]).await;
    assert!(matches!(failed, Err(EngineError::Edit(_))), "{failed:?}");
    let read = format!("SELECT qty FROM {schema}.lines ORDER BY line_no");
    let outcome = ok(&s, &read, AccessMode::Read).await;
    assert_eq!(outcome.cell(0, 0, 0).as_deref(), Some("10"));

    assert_eq!(s.apply_edits(&[update(11, 1)]).await.unwrap(), 1);
    let outcome = ok(&s, &read, AccessMode::Read).await;
    assert_eq!(outcome.cell(0, 0, 0).as_deref(), Some("11"));
    assert_eq!(outcome.cell(0, 1, 0).as_deref(), Some("20"));
    ok(
        &s,
        &format!("DROP SCHEMA {schema} CASCADE"),
        AccessMode::Write,
    )
    .await;
}

#[tokio::test]
async fn new_rows_take_defaults_and_foreign_keys_can_be_followed() {
    let Some(s) = connect().await else { return };
    let schema = fresh_schema(&s).await;
    ok(
        &s,
        &format!(
            "CREATE TABLE {schema}.lines(id int GENERATED ALWAYS AS IDENTITY, order_id int, \
             line_no int DEFAULT 1, twice int GENERATED ALWAYS AS (line_no * 2) STORED, \
             PRIMARY KEY (order_id, line_no)); \
             CREATE TABLE {schema}.ship(id int, o int, l int, \
             FOREIGN KEY (l, o) REFERENCES {schema}.lines(line_no, order_id)) \
             PARTITION BY LIST (id); \
             CREATE TABLE {schema}.ship_1 PARTITION OF {schema}.ship FOR VALUES IN (1)"
        ),
        AccessMode::Write,
    )
    .await;
    let sql = format!("SELECT * FROM {schema}.lines");
    let columns = ok(&s, &sql, AccessMode::Read).await.sets[0].1.clone();
    let (info, columns) = edit_source(&s, &sql, &columns).await;
    let rules = column_rules(&s, info.oid).await.expect("column rules");
    let target = build_edit_target(&info, &columns, &rules).expect("edit target");
    assert_eq!(target.locked, [0, 3].into());
    assert_eq!(target.key_defaults, [2].into());

    let insert = format!(
        "INSERT INTO {} (\"order_id\") VALUES ('7')",
        target.table_ref
    );
    assert_eq!(s.apply_edits(&[insert]).await.unwrap(), 1);
    let stored = ok(&s, &sql, AccessMode::Read).await;
    assert_eq!(stored.cell(0, 0, 3).as_deref(), Some("2"));

    // The partition's copy of the key is not listed again.
    let links = key_links(&s, &columns).await.expect("links");
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].direction, LinkDirection::Referencing);
    assert_eq!(links[0].other_table, "ship");
    assert_eq!(links[0].result_columns(&columns, 1), Some(vec![2, 1]));

    let ship = format!("SELECT * FROM {schema}.ship");
    let columns = ok(&s, &ship, AccessMode::Read).await.sets[0].1.clone();
    let (_, columns) = edit_source(&s, &ship, &columns).await;
    let links = key_links(&s, &columns).await.expect("links");
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].direction, LinkDirection::Referenced);
    let select = links[0]
        .select_sql(&[Some("1".into()), Some("7".into())])
        .unwrap();
    let found = ok(&s, &select, AccessMode::Read).await;
    assert_eq!(found.cell(0, 0, 1).as_deref(), Some("7"));
    ok(
        &s,
        &format!("DROP SCHEMA {schema} CASCADE"),
        AccessMode::Write,
    )
    .await;
}

#[tokio::test]
async fn catalog_lists_objects_columns_and_definitions() {
    let Some(s) = connect().await else { return };
    let schema = fresh_schema(&s).await;
    ok(
        &s,
        &format!(
            "CREATE TABLE {schema}.t(id serial primary key, name text NOT NULL DEFAULT 'x'); \
             CREATE VIEW {schema}.v AS SELECT name FROM {schema}.t; \
             CREATE FUNCTION {schema}.f(a int) RETURNS int LANGUAGE sql AS 'SELECT a'"
        ),
        AccessMode::Write,
    )
    .await;
    let objects = catalog::list_objects(&s).await.unwrap();
    let mine: Vec<_> = objects.iter().filter(|o| o.schema == schema).collect();
    let kinds: Vec<&str> = mine.iter().map(|o| o.kind.label()).collect();
    for expected in ["table", "view", "function", "sequence"] {
        assert!(kinds.contains(&expected), "{kinds:?}");
    }
    let table = mine.iter().find(|o| o.name == "t").unwrap();
    let info = catalog::table_info(&s, table.oid).await.unwrap();
    assert_eq!(info.primary_key, vec![1]);
    assert_eq!(info.columns.len(), 2);
    assert!(info.columns[1].not_null);
    assert_eq!(info.indexes.len(), 1);
    let view = mine.iter().find(|o| o.name == "v").unwrap();
    let definition = catalog::object_definition(&s, view).await.unwrap().unwrap();
    assert!(definition.to_lowercase().contains("select"));
    let parts = catalog::list_parts(&s).await.unwrap();
    let kinds: Vec<_> = parts
        .iter()
        .filter(|p| p.schema == schema && p.name == "t_pkey")
        .map(|p| p.kind)
        .collect();
    // The constraint first, then the index behind it.
    assert_eq!(
        kinds,
        [catalog::PartKind::Constraint, catalog::PartKind::Index]
    );
    let names = catalog::list_names(&s).await;
    for (kind, found) in [
        (catalog::NamedKind::Schema, schema.as_str()),
        (catalog::NamedKind::Role, "postgres"),
        (catalog::NamedKind::Database, "postgres"),
        (catalog::NamedKind::Extension, "plpgsql"),
        (catalog::NamedKind::SystemRelation, "pg_class"),
    ] {
        assert!(
            names.iter().any(|n| n.kind == kind && n.name == found),
            "{kind:?} {found}"
        );
    }
    let columns = catalog::list_columns(&s).await.unwrap();
    assert!(
        columns
            .iter()
            .any(|c| c.schema == schema && c.name == "name")
    );
    ok(
        &s,
        &format!("DROP SCHEMA {schema} CASCADE"),
        AccessMode::Write,
    )
    .await;
}

#[tokio::test]
async fn a_running_query_can_be_cancelled() {
    let registry = ActiveQueryRegistry::default();
    let Some(s) = connect_with(mode(), registry.clone()).await else {
        return;
    };
    let id = Uuid::new_v4();
    let (tx, mut rx) = mpsc::channel(8);
    let drain = async { while rx.recv().await.is_some() {} };
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(registry.cancel(id).await.unwrap());
    };
    let started = std::time::Instant::now();
    let (result, (), ()) = tokio::join!(
        // READ mode forbids pg_sleep through the shared policy.
        s.execute_script(id, "SELECT pg_sleep(20)", AccessMode::Write, tx),
        drain,
        cancel
    );
    assert_eq!(result.unwrap_err().history_code(), "57014");
    assert!(started.elapsed() < Duration::from_secs(10));
    ok(&s, "SELECT 1", AccessMode::Read).await;
}

/// A run takes several round trips; a request to stop counts between them too.
#[tokio::test]
async fn a_query_can_be_cancelled_at_any_moment() {
    let registry = ActiveQueryRegistry::default();
    let Some(s) = connect_with(mode(), registry.clone()).await else {
        return;
    };
    let slow = "SELECT sum(a) FROM generate_series(1, 100000) a, generate_series(1, 100000) b";
    let limited = ScriptOptions {
        max_rows: Some(10),
        stop_early: true,
        ..ScriptOptions::default()
    };
    for step in 0..60u64 {
        let id = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(8);
        let drain = async { while rx.recv().await.is_some() {} };
        let cancel = async {
            tokio::time::sleep(Duration::from_micros(step * 50)).await;
            while !registry.cancel(id).await.unwrap() {
                tokio::task::yield_now().await;
            }
        };
        let run = async {
            let (result, (), ()) = tokio::join!(
                s.execute_script_with_options(id, slow, AccessMode::Read, limited, tx),
                drain,
                cancel
            );
            result
        };
        let result = tokio::time::timeout(Duration::from_secs(5), run)
            .await
            .unwrap_or_else(|_| panic!("step {step}: the query ran on"));
        let code = result.unwrap_err().history_code();
        assert!(["57014", "cancelled"].contains(&code.as_str()), "{code}");
        // The request does not reach the next query.
        ok(&s, "SELECT 1", AccessMode::Read).await;
    }
}

#[tokio::test]
async fn partitions_policies_roles_and_extensions_are_read_and_rebuilt() {
    let Some(s) = connect().await else { return };
    let schema = fresh_schema(&s).await;
    ok(
        &s,
        &format!(
            "CREATE TABLE {schema}.events(id bigint, at date NOT NULL, owner text) \
               PARTITION BY RANGE (at); \
             CREATE TABLE {schema}.events_2026 PARTITION OF {schema}.events \
               FOR VALUES FROM ('2026-01-01') TO ('2027-01-01'); \
             CREATE TABLE {schema}.events_rest PARTITION OF {schema}.events DEFAULT; \
             ALTER TABLE {schema}.events ENABLE ROW LEVEL SECURITY; \
             CREATE POLICY own ON {schema}.events FOR SELECT TO PUBLIC \
               USING (owner = current_user); \
             CREATE POLICY writes ON {schema}.events AS RESTRICTIVE FOR INSERT \
               WITH CHECK (at >= '2026-01-01')"
        ),
        AccessMode::Write,
    )
    .await;
    let objects = catalog::list_objects(&s).await.unwrap();
    let parent = objects
        .iter()
        .find(|o| o.schema == schema && o.name == "events")
        .unwrap();
    let info = catalog::table_info(&s, parent.oid).await.unwrap();
    assert!(info.rls_enabled);
    assert_eq!(info.partitions.len(), 2, "{:?}", info.partitions);
    assert!(
        info.partitions
            .iter()
            .any(|(n, b)| n == &format!("{schema}.events_2026") && b.starts_with("FOR VALUES FROM"))
    );
    assert!(info.partitions.iter().any(|(_, b)| b == "DEFAULT"));
    let names: Vec<&str> = info.policies.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["own", "writes"]);
    assert!(
        info.policies[1]
            .1
            .starts_with("AS RESTRICTIVE FOR INSERT TO PUBLIC WITH CHECK")
    );

    // The rebuilt DDL recreates the table, row security and its policies.
    let copy = fresh_schema(&s).await;
    let ddl = catalog::table_ddl(&info).replace(&schema, &copy);
    ok(&s, &ddl, AccessMode::Write).await;
    let objects = catalog::list_objects(&s).await.unwrap();
    let rebuilt = objects
        .iter()
        .find(|o| o.schema == copy && o.name == "events")
        .unwrap();
    let again = catalog::table_info(&s, rebuilt.oid).await.unwrap();
    assert!(again.rls_enabled);
    assert_eq!(again.policies, info.policies);

    let roles = catalog::list_roles(&s).await.unwrap();
    assert!(!roles.is_empty() && roles.iter().all(|r| !r.name.starts_with("pg_")));
    let extensions = catalog::list_extensions(&s).await.unwrap();
    let plpgsql = extensions.iter().find(|e| e.name == "plpgsql").unwrap();
    assert!(plpgsql.installed.is_some());
    // Installed extensions come first.
    let first_available = extensions.iter().position(|e| e.installed.is_none());
    if let Some(at) = first_available {
        assert!(extensions[at..].iter().all(|e| e.installed.is_none()));
    }

    ok(
        &s,
        &format!("DROP SCHEMA {schema} CASCADE; DROP SCHEMA {copy} CASCADE"),
        AccessMode::Write,
    )
    .await;
}

#[tokio::test]
async fn user_types_are_listed_and_their_definitions_rebuild_them() {
    let Some(s) = connect().await else { return };
    let schema = fresh_schema(&s).await;
    ok(
        &s,
        &format!(
            "CREATE TYPE {schema}.mood AS ENUM ('sad', 'it''s ok', 'happy'); \
             CREATE DOMAIN {schema}.price AS numeric(10,2) DEFAULT 0 NOT NULL \
               CONSTRAINT positive CHECK (VALUE >= 0); \
             CREATE TYPE {schema}.address AS (street text, zip varchar(10)); \
             CREATE TYPE {schema}.span AS RANGE (SUBTYPE = int4); \
             CREATE TABLE {schema}.not_a_type(id int)"
        ),
        AccessMode::Write,
    )
    .await;

    let mine = |types: Vec<catalog::TypeInfo>, schema: &str| -> Vec<catalog::TypeInfo> {
        types.into_iter().filter(|t| t.schema == schema).collect()
    };
    let types = mine(catalog::list_types(&s).await.unwrap(), &schema);
    let names: Vec<(&str, catalog::TypeKind)> =
        types.iter().map(|t| (t.name.as_str(), t.kind)).collect();
    assert_eq!(
        names,
        [
            ("address", catalog::TypeKind::Composite),
            ("mood", catalog::TypeKind::Enum),
            ("price", catalog::TypeKind::Domain),
            ("span", catalog::TypeKind::Range),
        ]
    );
    assert_eq!(types[1].labels, ["sad", "it's ok", "happy"]);
    assert!(types[2].definition.contains("NOT NULL"));
    assert!(types[2].definition.contains("CONSTRAINT positive CHECK"));

    // Each definition creates the same type in another schema.
    let copy = fresh_schema(&s).await;
    let ddl: Vec<String> = types
        .iter()
        .map(|t| t.definition.replace(&schema, &copy))
        .collect();
    ok(&s, &ddl.join("\n"), AccessMode::Write).await;
    let again = mine(catalog::list_types(&s).await.unwrap(), &copy);
    let strip = |list: &[catalog::TypeInfo], from: &str| -> Vec<String> {
        list.iter()
            .map(|t| t.definition.replace(from, "S"))
            .collect()
    };
    assert_eq!(strip(&again, &copy), strip(&types, &schema));

    ok(
        &s,
        &format!("DROP SCHEMA {schema} CASCADE; DROP SCHEMA {copy} CASCADE"),
        AccessMode::Write,
    )
    .await;
}

#[tokio::test]
async fn server_objects_are_listed_without_secrets() {
    let Some(s) = connect().await else { return };
    let schema = fresh_schema(&s).await;
    let n = |what: &str| format!("{schema}_{what}");
    ok(
        &s,
        &format!(
            "CREATE TABLE {schema}.t(id int primary key); \
             CREATE PUBLICATION {pub} FOR TABLE {schema}.t WITH (publish = 'insert, update'); \
             CREATE FOREIGN DATA WRAPPER {fdw}; \
             CREATE SERVER {srv} TYPE 'pg' VERSION '16' FOREIGN DATA WRAPPER {fdw} OPTIONS (host 'db.local'); \
             CREATE USER MAPPING FOR CURRENT_USER SERVER {srv} OPTIONS (user 'u', password 'hunter2'); \
             CREATE FUNCTION {schema}.on_ddl() RETURNS event_trigger LANGUAGE plpgsql AS $$BEGIN END$$; \
             CREATE EVENT TRIGGER {evt} ON ddl_command_end WHEN TAG IN ('CREATE TABLE') \
               EXECUTE FUNCTION {schema}.on_ddl(); \
             ALTER EVENT TRIGGER {evt} DISABLE; \
             CREATE SUBSCRIPTION {sub} CONNECTION 'dbname=nowhere password=hunter2' PUBLICATION {pub} \
               WITH (connect = false)",
            pub = n("pub"),
            fdw = n("fdw"),
            srv = n("srv"),
            evt = n("evt"),
            sub = n("sub"),
        ),
        AccessMode::Admin,
    )
    .await;

    let find = |list: Vec<catalog::ServerObject>, name: &str| {
        list.into_iter()
            .find(|o| o.name == name)
            .unwrap_or_else(|| panic!("{name} is not listed"))
    };
    let list = |kind| catalog::list_server_objects(&s, kind);
    use catalog::ServerObjectKind as K;

    let tablespaces = list(K::Tablespace).await.unwrap();
    assert!(
        tablespaces
            .iter()
            .any(|t| t.name == "pg_default" && t.built_in)
    );

    let p = find(list(K::Publication).await.unwrap(), &n("pub"));
    assert_eq!(p.detail, "insert, update");
    assert_eq!(p.items, [format!("{schema}.t")]);
    assert!(p.parent.is_empty());

    let f = find(list(K::ForeignDataWrapper).await.unwrap(), &n("fdw"));
    assert!(f.detail.is_empty());
    let srv = find(list(K::ForeignServer).await.unwrap(), &n("srv"));
    assert_eq!(srv.parent, n("fdw"));
    assert_eq!(srv.detail, "TYPE 'pg' VERSION '16'");
    assert_eq!(srv.items, ["host=db.local"]);

    let mappings = list(K::UserMapping).await.unwrap();
    let m = mappings.iter().find(|m| m.parent == n("srv")).unwrap();
    // The mapping is FOR CURRENT_USER: whichever role the test connected as.
    let who = ok(&s, "SELECT current_user", AccessMode::Read).await;
    assert_eq!(Some(m.name.as_str()), who.cell(0, 0, 0).as_deref());
    assert!(m.items.is_empty());

    let e = find(list(K::EventTrigger).await.unwrap(), &n("evt"));
    assert!(!e.enabled);
    assert_eq!(e.parent, "ddl_command_end");
    assert_eq!(e.detail, format!("{schema}.on_ddl"));
    assert_eq!(e.items, ["CREATE TABLE"]);

    let sub = find(list(K::Subscription).await.unwrap(), &n("sub"));
    assert!(!sub.enabled);
    assert_eq!(sub.items, [n("pub")]);
    // No listed field carries the connection string's or mapping's password.
    for kind in K::ALL {
        for o in list(kind).await.unwrap() {
            assert!(!format!("{o:?}").contains("hunter2"), "{kind:?} leaks it");
        }
    }

    ok(
        &s,
        &format!(
            "ALTER SUBSCRIPTION {sub} SET (slot_name = NONE); \
             DROP SUBSCRIPTION {sub}; DROP EVENT TRIGGER {evt}; \
             DROP FOREIGN DATA WRAPPER {fdw} CASCADE; DROP PUBLICATION {pub}; \
             DROP SCHEMA {schema} CASCADE",
            pub = n("pub"),
            fdw = n("fdw"),
            evt = n("evt"),
            sub = n("sub"),
        ),
        AccessMode::Admin,
    )
    .await;
}

#[tokio::test]
async fn schema_objects_definitions_rebuild_them() {
    let Some(s) = connect().await else { return };
    let schema = fresh_schema(&s).await;
    ok(
        &s,
        &format!(
            "CREATE COLLATION {schema}.nocase (provider = icu, locale = 'und-u-ks-level2', deterministic = false); \
             CREATE COLLATION {schema}.c_like (provider = libc, locale = 'C'); \
             CREATE TEXT SEARCH CONFIGURATION {schema}.simple_en (COPY = pg_catalog.english); \
             CREATE AGGREGATE {schema}.product(numeric) (SFUNC = numeric_mul, STYPE = numeric, INITCOND = '1'); \
             CREATE FUNCTION {schema}.near(a float8, b float8) RETURNS boolean LANGUAGE sql IMMUTABLE \
               AS $$ SELECT abs(a - b) < 1e-9 $$; \
             CREATE OPERATOR {schema}.~= (FUNCTION = {schema}.near, LEFTARG = float8, RIGHTARG = float8, \
               COMMUTATOR = OPERATOR({schema}.~=)); \
             COMMENT ON AGGREGATE {schema}.product(numeric) IS 'multiplies'"
        ),
        AccessMode::Write,
    )
    .await;
    use catalog::ServerObjectKind as K;
    let mine = |list: Vec<catalog::ServerObject>, schema: &str| -> Vec<catalog::ServerObject> {
        list.into_iter().filter(|o| o.schema == schema).collect()
    };
    let mut originals = Vec::new();
    for kind in [K::Collation, K::TextSearchConfig, K::Aggregate, K::Operator] {
        let list = mine(
            catalog::list_server_objects(&s, kind).await.unwrap(),
            &schema,
        );
        assert!(!list.is_empty(), "{kind:?} not listed");
        originals.extend(list);
    }
    let names: Vec<&str> = originals.iter().map(|o| o.name.as_str()).collect();
    assert_eq!(names, ["c_like", "nocase", "simple_en", "product", "~="]);
    let product = &originals[3];
    assert_eq!(product.identity, format!("{schema}.product(numeric)"));
    assert_eq!(product.comment, "multiplies");
    assert!(originals[1].definition.contains("deterministic = false"));
    assert!(originals[2].definition.contains("ADD MAPPING FOR"));
    assert!(originals[4].definition.contains("COMMUTATOR"));
    assert_eq!(
        originals[4].identity,
        format!("{schema}.~=(double precision, double precision)")
    );

    // Each definition creates the same object in another schema.
    let copy = fresh_schema(&s).await;
    ok(
        &s,
        &format!(
            "CREATE FUNCTION {copy}.near(a float8, b float8) RETURNS boolean LANGUAGE sql IMMUTABLE \
               AS $$ SELECT abs(a - b) < 1e-9 $$"
        ),
        AccessMode::Write,
    )
    .await;
    for o in &originals {
        ok(&s, &o.definition.replace(&schema, &copy), AccessMode::Write).await;
    }
    let mut copies = Vec::new();
    for kind in [K::Collation, K::TextSearchConfig, K::Aggregate, K::Operator] {
        copies.extend(mine(
            catalog::list_server_objects(&s, kind).await.unwrap(),
            &copy,
        ));
    }
    for (a, b) in originals.iter().zip(&copies) {
        assert_eq!(a.definition.replace(&schema, &copy), b.definition);
    }
    ok(
        &s,
        &format!("DROP SCHEMA {schema} CASCADE; DROP SCHEMA {copy} CASCADE"),
        AccessMode::Write,
    )
    .await;
}

#[tokio::test]
async fn dependency_view_reads_types_columns_and_transitive_links() {
    use catalog::{DependencyOptions, DependencyTarget, DependencyType};
    let Some(s) = connect().await else { return };
    let schema = fresh_schema(&s).await;
    ok(
        &s,
        &format!(
            "CREATE TABLE {schema}.orders(id serial PRIMARY KEY, total numeric CHECK (total >= 0)); \
             CREATE VIEW {schema}.big AS SELECT id, total FROM {schema}.orders WHERE total > 100; \
             CREATE VIEW {schema}.top AS SELECT id FROM {schema}.big ORDER BY id LIMIT 3; \
             CREATE FUNCTION {schema}.score(o {schema}.orders) RETURNS numeric \
               LANGUAGE sql AS 'SELECT 1::numeric'; \
             CREATE FUNCTION {schema}.touch() RETURNS trigger LANGUAGE plpgsql \
               AS 'BEGIN RETURN NEW; END'; \
             CREATE TRIGGER audit BEFORE INSERT ON {schema}.orders \
               FOR EACH ROW EXECUTE FUNCTION {schema}.touch(); \
             CREATE DOMAIN {schema}.pos AS int CHECK (VALUE > 0); \
             CREATE TABLE {schema}.lines(qty {schema}.pos, qtys {schema}.pos[])"
        ),
        AccessMode::Write,
    )
    .await;
    let objects = catalog::list_objects(&s).await.unwrap();
    let find = |name: &str| {
        objects
            .iter()
            .find(|o| o.schema == schema && o.name == name)
            .unwrap()
            .clone()
    };
    let q = |name: &str| format!("{schema}.{name}");
    let direct = DependencyOptions::default();
    let read = |target: DependencyTarget, options| {
        let s = &s;
        async move { catalog::dependencies(s, &target, options).await.unwrap() }
    };
    let pick = |deps: &[catalog::Dependency], on: bool, identity: &str| {
        deps.iter()
            .find(|d| d.depends_on == on && d.identity == identity)
            .cloned()
            .unwrap_or_else(|| panic!("{identity} ({on}) missing from {deps:?}"))
    };

    // The middle view: reads the table's columns, is read by the top view.
    let big = read(DependencyTarget::from(&find("big")), direct).await;
    let table = pick(&big, true, &q("orders"));
    assert_eq!(table.kind, "table");
    assert_eq!(table.deptype, DependencyType::Normal);
    assert_eq!(table.columns, vec!["id", "total"]);
    assert_eq!(table.relation, Some(find("orders").oid));
    assert_eq!(table.depth, 1);
    let top = pick(&big, false, &q("top"));
    assert_eq!(
        (top.kind.as_str(), top.relation),
        ("view", Some(find("top").oid))
    );
    assert_eq!(top.columns, vec!["id"]);
    // Shown as views, never as their rewrite rules, and never itself.
    assert!(
        big.iter()
            .all(|d| d.kind != "rule" && d.identity != q("big"))
    );

    // The table: used by the view, the function taking its row type, its
    // trigger and constraints; depends on its sequence through a default.
    let orders = read(DependencyTarget::from(&find("orders")), direct).await;
    assert_eq!(pick(&orders, false, &q("big")).columns, vec!["id", "total"]);
    let score = pick(&orders, false, &format!("{schema}.score({schema}.orders)"));
    assert_eq!(score.kind, "function");
    assert_eq!(score.routine, Some(find("score").oid));
    let trigger = pick(&orders, false, &format!("audit on {schema}.orders"));
    assert_eq!(trigger.kind, "trigger");
    assert_eq!(trigger.deptype, DependencyType::Auto);
    let seq = pick(&orders, true, &q("orders_id_seq"));
    assert_eq!(seq.columns, vec!["id"]);
    assert_eq!(
        pick(&orders, false, &q("orders_id_seq")).deptype,
        DependencyType::Auto
    );
    assert!(
        orders.iter().all(|d| !d.identity.starts_with("pg_toast")),
        "{orders:?}"
    );
    // The top view does not use the table directly.
    assert!(orders.iter().all(|d| d.identity != q("top")));

    // Transitive: the top view reaches the table through the middle one,
    // and the table sees the top view two steps away.
    let deep = DependencyOptions::transitive();
    let top_deps = read(DependencyTarget::from(&find("top")), deep).await;
    let far = pick(&top_deps, true, &q("orders"));
    assert_eq!(
        (far.depth, far.via.as_deref()),
        (2, Some(q("big").as_str()))
    );
    let labels = |d: &catalog::Dependency| -> Vec<String> {
        d.path.iter().map(|step| step.label()).collect()
    };
    // The full path, including the column each view step goes through.
    assert_eq!(
        labels(&far),
        vec![
            q("top"),
            format!("{schema}.big.id"),
            format!("{schema}.orders.id, total"),
        ]
    );
    let orders_deep = read(DependencyTarget::from(&find("orders")), deep).await;
    let far = pick(&orders_deep, false, &q("top"));
    assert_eq!(
        (far.depth, far.via.as_deref()),
        (2, Some(q("big").as_str()))
    );
    assert_eq!(
        labels(&far),
        vec![
            format!("{schema}.orders.id, total"),
            format!("{schema}.big.id"),
            q("top"),
        ]
    );
    assert_eq!(pick(&orders_deep, false, &q("big")).depth, 1);

    // The trigger function: used by the trigger, depends on its language.
    let touch = read(DependencyTarget::from(&find("touch")), direct).await;
    assert_eq!(
        pick(&touch, false, &format!("audit on {schema}.orders")).kind,
        "trigger"
    );
    assert!(touch.iter().any(|d| d.depends_on && d.kind == "language"));

    // By name: the trigger, a constraint, the domain and an extension.
    let oid = find("orders").oid;
    let trig = read(
        DependencyTarget::Trigger {
            table: oid,
            name: "audit".into(),
        },
        direct,
    )
    .await;
    assert_eq!(
        pick(&trig, true, &format!("{schema}.touch()")).kind,
        "function"
    );
    assert_eq!(
        pick(&trig, true, &q("orders")).deptype,
        DependencyType::Auto
    );
    let check = read(
        DependencyTarget::Constraint {
            table: oid,
            name: "orders_total_check".into(),
        },
        direct,
    )
    .await;
    assert_eq!(pick(&check, true, &q("orders")).columns, vec!["total"]);
    let domain = read(
        DependencyTarget::Type {
            schema: schema.clone(),
            name: "pos".into(),
        },
        direct,
    )
    .await;
    // Its array type is folded into it, so the table shows both columns.
    assert_eq!(
        pick(&domain, false, &q("lines")).columns,
        vec!["qty", "qtys"]
    );
    assert!(
        domain
            .iter()
            .any(|d| !d.depends_on && d.kind == "domain constraint")
    );
    let plpgsql = read(DependencyTarget::Extension("plpgsql".into()), direct).await;
    let member = pick(&plpgsql, false, "plpgsql");
    assert_eq!(
        (member.kind.as_str(), member.deptype),
        ("language", DependencyType::Extension)
    );

    ok(
        &s,
        &format!("DROP SCHEMA {schema} CASCADE"),
        AccessMode::Write,
    )
    .await;
}

#[tokio::test]
async fn dependencies_go_both_ways_and_through_views() {
    let Some(s) = connect().await else { return };
    let schema = fresh_schema(&s).await;
    ok(
        &s,
        &format!(
            "CREATE TABLE {schema}.orders(id serial PRIMARY KEY, total numeric); \
             CREATE VIEW {schema}.big AS SELECT id FROM {schema}.orders WHERE total > 100; \
             CREATE VIEW {schema}.top AS SELECT id FROM {schema}.big ORDER BY id LIMIT 3"
        ),
        AccessMode::Write,
    )
    .await;
    let objects = catalog::list_objects(&s).await.unwrap();
    let find = |name: &str| {
        objects
            .iter()
            .find(|o| o.schema == schema && o.name == name)
            .unwrap()
            .clone()
    };
    let orders = catalog::object_dependencies(&s, &find("orders"))
        .await
        .unwrap();
    let used_by: Vec<(&str, &str, bool)> = orders
        .iter()
        .filter(|d| !d.depends_on)
        .map(|d| (d.kind.as_str(), d.identity.as_str(), d.automatic))
        .collect();
    assert!(
        used_by.contains(&("view", &format!("{schema}.big"), false)),
        "{used_by:?}"
    );
    // The key's index belongs to its constraint, which is listed.
    let key = format!("orders_pkey on {schema}.orders");
    assert!(
        used_by.contains(&("table constraint", &key, true)),
        "{used_by:?}"
    );
    let seq = format!("{schema}.orders_id_seq");
    assert!(used_by.contains(&("sequence", &seq, true)), "{used_by:?}");
    assert!(
        orders
            .iter()
            .any(|d| d.depends_on && d.kind == "schema" && d.identity == schema)
    );

    let big = find("big");
    let view = catalog::object_dependencies(&s, &big).await.unwrap();
    let on = view
        .iter()
        .find(|d| d.depends_on && d.kind == "table")
        .expect("the view depends on its table");
    assert_eq!(on.identity, format!("{schema}.orders"));
    assert_eq!(on.relation, Some(find("orders").oid));
    // Another view reads this one.
    let top = view
        .iter()
        .find(|d| !d.depends_on && d.kind == "view")
        .unwrap();
    assert_eq!(top.identity, format!("{schema}.top"));
    assert_eq!(top.relation, Some(find("top").oid));
    // A view is not listed as depending on itself.
    assert!(view.iter().all(|d| d.identity != format!("{schema}.big")));
    ok(
        &s,
        &format!("DROP SCHEMA {schema} CASCADE"),
        AccessMode::Write,
    )
    .await;
}

#[tokio::test]
async fn catalog_separates_extension_and_system_objects() {
    let Some(s) = connect().await else { return };
    let schema = fresh_schema(&s).await;
    // pg_trgm may not be installable everywhere; the user side is checked anyway.
    let _ = run(
        &s,
        &format!("CREATE EXTENSION IF NOT EXISTS pg_trgm SCHEMA {schema}"),
        AccessMode::Write,
    )
    .await;
    ok(
        &s,
        &format!("CREATE TABLE {schema}.mine(id int)"),
        AccessMode::Write,
    )
    .await;
    let objects = catalog::list_objects(&s).await.unwrap();
    let mine = objects
        .iter()
        .find(|o| o.schema == schema && o.name == "mine")
        .unwrap();
    assert!(!mine.from_extension);
    if let Some(f) = objects
        .iter()
        .find(|o| o.schema == schema && o.name == "similarity")
    {
        assert!(f.from_extension);
    }
    let system = catalog::list_system_objects(&s).await.unwrap();
    assert!(
        system
            .iter()
            .all(|o| o.schema == "pg_catalog" || o.schema == "information_schema")
    );
    assert!(system.iter().any(|o| o.name == "pg_class"));
    assert!(!objects.iter().any(|o| o.schema == "pg_catalog"));
    ok(
        &s,
        &format!("DROP SCHEMA {schema} CASCADE"),
        AccessMode::Write,
    )
    .await;
}

#[tokio::test]
async fn search_extras_reads_indexes_and_routine_fields() {
    let Some(s) = connect().await else { return };
    let schema = fresh_schema(&s).await;
    ok(
        &s,
        &format!(
            "CREATE TABLE {schema}.a (id int PRIMARY KEY); \
             CREATE FUNCTION {schema}.f(order_id int, OUT grand_sum int) \
             LANGUAGE sql AS 'SELECT 1'"
        ),
        AccessMode::Write,
    )
    .await;
    let (indexes, routines) = catalog::search_extras(&s).await.unwrap();
    assert!(indexes.iter().any(|(n, t, _)| *n == schema && t == "a"));
    let found = routines
        .iter()
        .find(|r| r.0 == schema)
        .expect("the function is listed");
    assert!(found.2.contains("order_id") && found.2.contains("OUT grand_sum"));
}

#[tokio::test]
async fn statement_timeout_cancels_slow_queries_in_session_and_pooler_modes() {
    // Session settings do not hold behind a transaction pooler.
    let direct = (mode() == PoolerMode::Session).then_some(PoolerMode::Session);
    for mode in direct.into_iter().chain([PoolerMode::Transaction]) {
        let Some(s) = connect_with(mode, ActiveQueryRegistry::default()).await else {
            return;
        };
        s.apply_statement_timeout(150)
            .await
            .expect("apply statement_timeout");
        let outcome = run(&s, "SELECT pg_sleep(5)", AccessMode::Write).await;
        let err = outcome.result.expect_err("slow query should time out");
        assert_eq!(err.history_code(), "57014", "mode={mode:?}, err={err}");
        // Session stays usable after a timeout.
        let quick = ok(&s, "SELECT 1", AccessMode::Read).await;
        assert_eq!(quick.cell(0, 0, 0).as_deref(), Some("1"));
    }
}

#[tokio::test]
async fn max_rows_stops_select_and_does_not_cut_update_returning_short() {
    let Some(s) = connect().await else { return };
    let schema = fresh_schema(&s).await;
    ok(
        &s,
        &format!(
            "CREATE TABLE {schema}.nums (id int PRIMARY KEY, v int NOT NULL); \
             INSERT INTO {schema}.nums SELECT g, 0 FROM generate_series(1, 20) g"
        ),
        AccessMode::Write,
    )
    .await;

    let run_capped = |sql: &str, mode: AccessMode| {
        let s = &s;
        let sql = sql.to_string();
        async move {
            let (tx, mut rx) = mpsc::channel(64);
            let collect = async {
                let mut rows = 0usize;
                let mut truncated = None;
                while let Some(ev) = rx.recv().await {
                    match ev {
                        QueryEvent::Page { page, .. } => rows += page.row_count,
                        QueryEvent::Truncated { limit, .. } => truncated = Some(limit),
                        _ => {}
                    }
                }
                (rows, truncated)
            };
            let opts = ScriptOptions {
                max_rows: Some(5),
                stop_early: true,
                commit_mode: CommitMode::Auto,
                bypass_timeout: false,
            };
            let (res, (rows, truncated)) = tokio::join!(
                s.execute_script_with_options(Uuid::new_v4(), &sql, mode, opts, tx),
                collect
            );
            res.expect("capped query succeeds");
            (rows, truncated)
        }
    };

    let (rows, truncated) = run_capped("SELECT generate_series(1, 50)", AccessMode::Read).await;
    assert_eq!(rows, 5);
    assert_eq!(truncated, Some(5));

    // Cutting displayed rows must never cut an UPDATE ... RETURNING short.
    let (rows, truncated) = run_capped(
        &format!("UPDATE {schema}.nums SET v = 1 RETURNING id"),
        AccessMode::Write,
    )
    .await;
    assert_eq!(rows, 5);
    assert_eq!(truncated, Some(5));
    let updated = ok(
        &s,
        &format!("SELECT count(*) FROM {schema}.nums WHERE v = 1"),
        AccessMode::Read,
    )
    .await;
    assert_eq!(updated.cell(0, 0, 0).as_deref(), Some("20"));

    ok(
        &s,
        &format!("DROP SCHEMA {schema} CASCADE"),
        AccessMode::Write,
    )
    .await;
}

/// What a foreign table does whose server cannot be reached.
#[tokio::test]
async fn an_unreachable_foreign_server_does_not_end_the_session() {
    let Some(s) = connect().await else { return };
    let unreachable = "DO $$ BEGIN RAISE EXCEPTION 'could not connect to server' \
                       USING ERRCODE = 'sqlclient_unable_to_establish_sqlconnection'; END $$";
    let failed = run(&s, unreachable, AccessMode::Write).await;
    let Err(EngineError::Database(info)) = &failed.result else {
        panic!("{:?}", failed.result);
    };
    assert_eq!(info.code, "08001");
    assert!(!failed.result.unwrap_err().is_connection_lost());

    // An open transaction is still there, to be rolled back.
    let failed = run(&s, &format!("BEGIN; {unreachable}"), AccessMode::Write).await;
    assert!(failed.result.is_err());
    assert!(!s.in_transaction(), "a failed script leaves nothing open");
    ok(&s, "BEGIN", AccessMode::Write).await;
    run(&s, unreachable, AccessMode::Write).await;
    assert!(s.in_transaction() && s.tx_aborted());
    ok(&s, "ROLLBACK", AccessMode::Write).await;
    ok(&s, "SELECT 1", AccessMode::Read).await;
}

#[tokio::test]
async fn terminated_backend_is_detected_as_connection_lost() {
    if mode() == PoolerMode::Transaction {
        // The pooler hides which server a client has, and that one is lost:
        // the session that ends it may be on the same one.
        eprintln!("skipped behind a transaction pooler");
        return;
    }
    let Some(s) = connect().await else { return };
    let Some(killer) = connect().await else {
        return;
    };
    let mut events = s.subscribe_events();

    let pid = ok(&s, "SELECT pg_backend_pid()", AccessMode::Read)
        .await
        .cell(0, 0, 0)
        .expect("backend pid");
    ok(&s, "BEGIN", AccessMode::Write).await;
    assert!(s.in_transaction());

    ok(
        &killer,
        &format!("SELECT pg_terminate_backend({pid})"),
        AccessMode::Write,
    )
    .await;

    // Driver task emits Disconnected and the next run reports connection lost.
    let disconnected = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Ok(ServerEvent::Disconnected(_)) => break true,
                Ok(_) => continue,
                Err(_) => break false,
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(disconnected, "expected ServerEvent::Disconnected");

    let err = run(&s, "SELECT 1", AccessMode::Write)
        .await
        .result
        .expect_err("terminated session must fail");
    assert!(
        err.is_connection_lost(),
        "expected connection lost, got {err}"
    );
    assert!(s.is_closed());
    assert!(!s.in_transaction());
}

/// What a dry run must leave as it was: every row of `table`.
async fn contents(s: &PinnedSession, table: &str) -> Vec<Vec<Option<String>>> {
    s.query_rows(&format!("SELECT * FROM {table} ORDER BY 1"))
        .await
        .unwrap()
}

#[tokio::test]
async fn a_dry_run_changes_nothing() {
    let registry = ActiveQueryRegistry::default();
    let Some(s) = connect_with(mode(), registry.clone()).await else {
        return;
    };
    let schema = fresh_schema(&s).await;
    let table = format!("{schema}.t");
    ok(
        &s,
        &format!(
            "CREATE TABLE {table} (id serial PRIMARY KEY, n int, parent int \
               REFERENCES {table} DEFERRABLE INITIALLY DEFERRED); \
             INSERT INTO {table} (n) SELECT g FROM generate_series(1, 250) g; \
             CREATE VIEW {schema}.v AS SELECT id, n FROM {table}; \
             CREATE RULE r AS ON DELETE TO {schema}.v DO INSTEAD \
               DELETE FROM {table} WHERE id = old.id"
        ),
        AccessMode::Write,
    )
    .await;
    let before = contents(&s, &table).await;
    let dry = |sql: String| {
        let s = &s;
        async move { s.dry_run(Uuid::new_v4(), &sql, AccessMode::Write).await }
    };

    let done = dry(format!("UPDATE {table} SET n = -n -- all"))
        .await
        .unwrap();
    assert_eq!(
        (done.affected, done.rows.len(), done.more_rows),
        (250, 100, true)
    );
    assert_eq!(done.columns, ["id", "n", "parent"]);
    assert!(
        done.rows[0][1].as_deref().unwrap().starts_with('-'),
        "new values"
    );
    let done = dry(format!("DELETE FROM {table} WHERE id = 7;"))
        .await
        .unwrap();
    assert_eq!((done.affected, done.more_rows), (1, false));
    assert_eq!(done.rows[0][0].as_deref(), Some("7"));
    let done = dry(format!(
        "DELETE FROM {table} WHERE id = 7 RETURNING n AS gone"
    ))
    .await
    .unwrap();
    assert_eq!(done.columns, ["gone"]);
    dry(format!("DROP TABLE {table} CASCADE")).await.unwrap();
    // The rule returns no rows, so the statement runs as it was written.
    let done = dry(format!("DELETE FROM {schema}.v WHERE id < 3"))
        .await
        .unwrap();
    assert!(done.rows.is_empty());
    assert_eq!(contents(&s, &table).await, before);

    // Errors, also the ones PostgreSQL would only find at COMMIT.
    let code = |r: Result<_, EngineError>| match r {
        Err(EngineError::Database(info)) => info.code,
        other => panic!("{other:?}"),
    };
    let insert = |values: &str| format!("INSERT INTO {table} VALUES ({values})");
    assert_eq!(code(dry(insert("1, 1")).await), "23505");
    assert_eq!(code(dry(insert("900, 1, 901")).await), "23503");
    assert!(!s.in_transaction());
    assert_eq!(
        contents(&s, &table).await,
        before,
        "and the session still works"
    );

    // READ mode, and what a rollback cannot undo.
    for (sql, mode) in [
        (insert("901, 1"), AccessMode::Read),
        ("VACUUM".to_string(), AccessMode::Write),
        (format!("{}; COMMIT", insert("902, 1")), AccessMode::Write),
    ] {
        assert!(
            s.dry_run(Uuid::new_v4(), &sql, mode).await.is_err(),
            "{sql}"
        );
    }

    // Inside a transaction only the dry run is undone, timeouts included.
    s.apply_statement_timeout(12_345).await.unwrap();
    ok(
        &s,
        &format!("BEGIN; UPDATE {table} SET n = 0 WHERE id = 1"),
        AccessMode::Write,
    )
    .await;
    let done = dry(format!("DELETE FROM {table}")).await.unwrap();
    assert_eq!(done.affected, 250);
    assert_eq!(code(dry(insert("1, 1")).await), "23505");
    assert!(s.in_transaction() && !s.tx_aborted());
    let settings = ok(
        &s,
        "SHOW statement_timeout; SHOW lock_timeout",
        AccessMode::Write,
    )
    .await;
    assert_eq!(settings.cell(0, 0, 0).as_deref(), Some("12345ms"));
    assert_eq!(settings.cell(1, 0, 0).as_deref(), Some("0"));
    let own = ok(
        &s,
        &format!("SELECT n FROM {table} WHERE id = 1"),
        AccessMode::Write,
    )
    .await;
    assert_eq!(own.cell(0, 0, 0).as_deref(), Some("0"));
    ok(&s, "ROLLBACK", AccessMode::Write).await;
    s.apply_statement_timeout(0).await.unwrap();

    // Cancelled halfway: rolled back, and the connection is free again.
    let id = Uuid::new_v4();
    let slow = format!("UPDATE {table} SET n = 5 WHERE pg_sleep(0.2) IS NOT NULL");
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(registry.cancel(id).await.unwrap());
    };
    let (result, ()) = tokio::join!(s.dry_run(id, &slow, AccessMode::Write), cancel);
    assert_eq!(code(result), "57014");
    assert_eq!(contents(&s, &table).await, before);

    // A row that another session holds is not waited for long.
    let other = connect().await.unwrap();
    ok(
        &other,
        &format!("BEGIN; DELETE FROM {table} WHERE id = 1"),
        AccessMode::Write,
    )
    .await;
    assert_eq!(code(dry(format!("DELETE FROM {table}")).await), "55P03");
    ok(&other, "ROLLBACK", AccessMode::Write).await;
    ok(
        &s,
        &format!("DROP SCHEMA {schema} CASCADE"),
        AccessMode::Write,
    )
    .await;
}

#[tokio::test]
async fn show_and_new_syntax_run_where_the_server_knows_them() {
    let Some(s) = connect().await else { return };
    let major = s.server_major().expect("the server says its version");
    let shown = ok(&s, "SHOW server_version_num", AccessMode::Read).await;
    let number: u32 = shown.cell(0, 0, 0).unwrap().parse().unwrap();
    assert_eq!(number / 10_000, major);
    let refused = run(&s, "SET work_mem = '1MB'", AccessMode::Read).await;
    assert!(matches!(
        refused.result,
        Err(EngineError::ReadOnlyBlocked(_))
    ));

    if major >= 18 {
        // PostgreSQL 18 added no syntax for reading, so READ mode gets a
        // new function and a column that only new syntax can make.
        let schema = fresh_schema(&s).await;
        ok(
            &s,
            &format!("CREATE TABLE {schema}.t (a int, b int GENERATED ALWAYS AS (a * 2) VIRTUAL)"),
            AccessMode::Write,
        )
        .await;
        let sql = format!("INSERT INTO {schema}.t VALUES (4) RETURNING old.a, new.b");
        let out = ok(&s, &sql, AccessMode::Write).await;
        assert_eq!(
            (out.cell(0, 0, 0), out.cell(0, 0, 1)),
            (None, Some("8".into()))
        );
        let read = format!("SELECT b, casefold('ẞ') FROM {schema}.t");
        assert_eq!(
            ok(&s, &read, AccessMode::Read).await.cell(0, 0, 0),
            Some("8".into())
        );
        ok(
            &s,
            &format!("DROP SCHEMA {schema} CASCADE"),
            AccessMode::Write,
        )
        .await;
    }
}
