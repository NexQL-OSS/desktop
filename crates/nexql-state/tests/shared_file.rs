//! One state database used by two versions of the app in turn. Driven by
//! `scripts/test-downgrade.sh`, which also runs this file inside a checkout of
//! an older version: only use what that version has. Without
//! `NEXQL_SHARED_STATE` it does nothing.

use nexql_state::{
    AiSessionRecord, NewAuditEntry, NewHistoryEntry, PrivacyMode, SavedQuery, StateStore,
    WorkspaceLayout,
};

const KEY: &str = "3131313131313131313131313131313131313131313131313131313131313131";

#[test]
fn both_versions_use_the_same_file() {
    let (Ok(path), Ok(step)) = (
        std::env::var("NEXQL_SHARED_STATE"),
        std::env::var("NEXQL_SHARED_STEP"),
    ) else {
        eprintln!("skipped: NEXQL_SHARED_STATE is not set");
        return;
    };
    let store = StateStore::open(&path, PrivacyMode::Standard, KEY).expect("open");
    let history = store.list_history(10_000).expect("history").len();
    let audit = store.list_audit(10_000).expect("audit").len();
    if step == "read" {
        assert!(history > 0, "the history is gone");
        let saved = store.list_saved_queries().expect("saved queries");
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].sql_text, "SELECT 'über'");
        let layout = store.load_workspace("default").expect("tabs");
        assert_eq!(layout.expect("tabs").layout_json, "{\"tabs\":[1]}");
        let chat = store.load_ai_session("chat").expect("chat").expect("chat");
        assert_eq!(chat.transcript_json, "[]");
    }
    // Writing works too, whichever version made the file.
    store
        .record_history(&NewHistoryEntry {
            profile_id: "p".into(),
            database_name: "db".into(),
            sql: "SELECT 1".into(),
            statement_count: 1,
            duration_ms: 1,
            row_count: Some(1),
            succeeded: true,
            error_code: None,
            created_at: 1,
        })
        .expect("record history");
    store
        .record_audit(&NewAuditEntry {
            actor: "me".into(),
            profile_id: "p".into(),
            database_name: "db".into(),
            access_mode: "READ".into(),
            action: "query".into(),
            sql: "SELECT 1".into(),
            approved_by: None,
            created_at: 1,
        })
        .expect("record audit");
    store
        .upsert_saved_query(&SavedQuery {
            id: "q".into(),
            title: "t".into(),
            profile_id: None,
            database_name: None,
            sql_text: "SELECT 'über'".into(),
            tags_json: "[]".into(),
            updated_at: 1,
        })
        .expect("save a query");
    store
        .save_workspace(&WorkspaceLayout {
            id: "default".into(),
            layout_json: "{\"tabs\":[1]}".into(),
            updated_at: 1,
        })
        .expect("save tabs");
    store
        .save_ai_session(&AiSessionRecord {
            id: "chat".into(),
            title: "t".into(),
            profile_id: None,
            model: "m".into(),
            transcript_json: "[]".into(),
            created_at: 1,
            updated_at: 1,
        })
        .expect("save a chat");
    assert_eq!(store.list_history(10_000).unwrap().len(), history + 1);
    assert_eq!(store.list_audit(10_000).unwrap().len(), audit + 1);
}
