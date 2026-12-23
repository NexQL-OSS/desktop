//! What ADR-009 promises behind PgBouncer. `scripts/test-pooler.sh` starts one
//! in each mode and sets `NEXQL_TEST_POOLER`; without it these are skipped.

use std::time::Duration;

use nexql_conn::ConnectionParams;
use nexql_desktop_engine::{
    ActiveQueryRegistry, EngineError, PinnedSession, PoolerMode, QueryEvent, ServerEvent,
};
use nexql_policy::AccessMode;
use tokio::sync::mpsc;
use uuid::Uuid;

/// The pool's mode and a session as the app opens it: detected for the
/// transaction pool, set in the profile for the session pool.
async fn connect(registry: &ActiveQueryRegistry) -> Option<(String, PinnedSession)> {
    let Ok(pool) = std::env::var("NEXQL_TEST_POOLER") else {
        eprintln!("skipped: NEXQL_TEST_POOLER is not set");
        return None;
    };
    let url = std::env::var("NEXQL_TEST_PG_URL").expect("the pooler's address");
    let params = nexql_conn::params_from_url(&url).expect("valid test url");
    let mode = match pool.as_str() {
        "transaction" => PoolerMode::Auto,
        "session" => PoolerMode::Session,
        other => panic!("unknown pool mode {other}"),
    };
    let params = ConnectionParams {
        url: Some(url),
        ..params
    };
    let session = PinnedSession::connect(params, mode, registry.clone())
        .await
        .expect("connect through the pooler");
    Some((pool, session))
}

async fn run(s: &PinnedSession, id: Uuid, sql: &str) -> Result<Vec<String>, EngineError> {
    let (tx, mut rx) = mpsc::channel(64);
    let read = async {
        let mut first_column = Vec::new();
        while let Some(event) = rx.recv().await {
            if let QueryEvent::Page { page, .. } = event {
                for row in 0..page.row_count {
                    first_column.push(page.text_at(row, 0).flatten().unwrap_or_default());
                }
            }
        }
        first_column
    };
    let (result, rows) = tokio::join!(s.execute_script(id, sql, AccessMode::Write, tx), read);
    result.map(|()| rows)
}

#[tokio::test]
async fn the_mode_decides_what_the_app_relies_on() {
    let registry = ActiveQueryRegistry::default();
    let Some((pool, s)) = connect(&registry).await else {
        return;
    };
    let caps = s.capabilities();
    let session = pool == "session";
    assert_eq!(caps.supports_named_prepared, session);
    assert_eq!(caps.supports_session_set, session);
    assert_eq!(caps.supports_listen, session);
    // The port is what gives a transaction pooler away.
    assert_eq!(caps.detected_pooler, Some("PgBouncer (:6432)"));

    let listened = run(&s, Uuid::new_v4(), "LISTEN nexql_pooler").await;
    if session {
        listened.unwrap();
        let mut events = s.subscribe_events();
        run(&s, Uuid::new_v4(), "NOTIFY nexql_pooler, 'hello'")
            .await
            .unwrap();
        let heard = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let ServerEvent::Notification { payload, .. } = events.recv().await.unwrap() {
                    return payload;
                }
            }
        });
        assert_eq!(heard.await.expect("a notification"), "hello");
    } else {
        assert!(matches!(listened, Err(EngineError::Unsupported(_))));
    }
}

#[tokio::test]
async fn edits_are_atomic_and_transactions_stay_whole() {
    let registry = ActiveQueryRegistry::default();
    let Some((_, s)) = connect(&registry).await else {
        return;
    };
    let (_, other) = connect(&registry).await.unwrap();
    let new = Uuid::new_v4;
    let table = format!("pooled_{}", new().simple());
    run(
        &s,
        new(),
        &format!("CREATE TABLE {table} (id int PRIMARY KEY, n int); INSERT INTO {table} VALUES (1, 1), (2, 2)"),
    )
    .await
    .unwrap();
    let values = format!("SELECT n FROM {table} ORDER BY id");
    let update = |n: i32, id: i32| format!("UPDATE {table} SET n = {n} WHERE id = {id}");

    // The second edit matches nothing, so the first is undone.
    assert!(s.apply_edits(&[update(9, 1), update(9, 3)]).await.is_err());
    assert_eq!(run(&other, new(), &values).await.unwrap(), ["1", "2"]);
    assert_eq!(
        s.apply_edits(&[update(10, 1), update(20, 2)])
            .await
            .unwrap(),
        2
    );
    assert_eq!(run(&other, new(), &values).await.unwrap(), ["10", "20"]);

    // An open transaction keeps its server while others use the pool.
    run(&s, new(), &format!("BEGIN; {}", update(11, 1)))
        .await
        .unwrap();
    for _ in 0..5 {
        assert_eq!(run(&other, new(), &values).await.unwrap(), ["10", "20"]);
        assert_eq!(run(&s, new(), &values).await.unwrap(), ["11", "20"]);
    }
    run(&s, new(), "ROLLBACK").await.unwrap();
    let dry = s
        .dry_run(new(), &format!("DELETE FROM {table}"), AccessMode::Write)
        .await
        .unwrap();
    assert_eq!((dry.affected, dry.rows.len()), (2, 2));
    assert_eq!(run(&s, new(), &values).await.unwrap(), ["10", "20"]);
    run(&s, new(), &format!("DROP TABLE {table}"))
        .await
        .unwrap();
}

#[tokio::test]
async fn cancel_stops_the_query_and_the_time_limit_does_not_leak() {
    let registry = ActiveQueryRegistry::default();
    let Some((pool, s)) = connect(&registry).await else {
        return;
    };
    let id = Uuid::new_v4();
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(registry.cancel(id).await.unwrap());
    };
    let (result, ()) = tokio::join!(run(&s, id, "SELECT pg_sleep(20)"), cancel);
    let Err(EngineError::Database(info)) = result else {
        panic!("not cancelled: {result:?}");
    };
    assert_eq!(info.code, "57014");
    // The connection is ready for the next statement.
    assert_eq!(run(&s, Uuid::new_v4(), "SELECT 1").await.unwrap(), ["1"]);

    s.apply_statement_timeout(300).await.unwrap();
    let slow = run(&s, Uuid::new_v4(), "SELECT pg_sleep(5)").await;
    assert!(matches!(slow, Err(EngineError::Database(info)) if info.code == "57014"));
    if pool == "transaction" {
        // Another client that gets the same server has its own limit: none.
        let (_, other) = connect(&registry).await.unwrap();
        for _ in 0..5 {
            let limit = run(&other, Uuid::new_v4(), "SHOW statement_timeout").await;
            assert_eq!(limit.unwrap(), ["0"]);
        }
    }
}
