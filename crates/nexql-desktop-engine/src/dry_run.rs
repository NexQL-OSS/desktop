//! Runs one statement and rolls it back, to see what it would change.

use futures_util::{StreamExt as _, pin_mut};
use nexql_policy::{AccessMode, parse_statement};
use pg_query::protobuf::node::Node as NodeEnum;
use tokio_postgres::SimpleQueryMessage;
use uuid::Uuid;

use crate::error::EngineError;
use crate::session::{PinnedSession, cannot_run_in_transaction};
use crate::splitter::split_statements;

/// Changed rows a dry run shows.
pub const DRY_RUN_ROWS: usize = 100;
/// How long a dry run may take when the connection has no limit of its own.
pub const DRY_RUN_STATEMENT_TIMEOUT_MS: u32 = 30_000;
/// How long it waits for a lock another session holds.
pub const DRY_RUN_LOCK_TIMEOUT_MS: u32 = 3_000;

const SAVEPOINT: &str = "nexql_dry_run";

/// What a statement did before it was rolled back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DryRun {
    /// The count PostgreSQL reported.
    pub affected: u64,
    pub columns: Vec<String>,
    /// The first [`DRY_RUN_ROWS`] rows, as text: new values of inserted and
    /// updated rows, old values of deleted ones.
    pub rows: Vec<Vec<Option<String>>>,
    /// There were more rows than are shown.
    pub more_rows: bool,
}

/// The one statement in `sql`, if it can be tried and undone.
fn undoable_statement(sql: &str) -> Result<(String, NodeEnum), EngineError> {
    let refuse = |why: String| Err(EngineError::Unsupported(why));
    let statements = split_statements(sql)?;
    let [statement] = statements.as_slice() else {
        return refuse("A dry run takes one statement. Select only that statement.".into());
    };
    let parsed = parse_statement(&statement.sql)?;
    // The splitter falls back to a simpler scan for what does not parse, so
    // the parser has the last word on how many statements there are.
    let mut roots = parsed.protobuf.stmts.into_iter();
    let (Some(root), None) = (
        roots.next().and_then(|raw| raw.stmt).and_then(|s| s.node),
        roots.next(),
    ) else {
        return refuse("A dry run takes one statement. Select only that statement.".into());
    };
    if let Some(what) = cannot_run_in_transaction(Some(&root)) {
        return refuse(format!(
            "{what} cannot run in a transaction, so it cannot be rolled back. Nothing was run."
        ));
    }
    match &root {
        NodeEnum::TransactionStmt(_) => refuse(
            "A dry run makes its own transaction, so it cannot run BEGIN, COMMIT and the like."
                .into(),
        ),
        NodeEnum::CopyStmt(_) => {
            refuse("COPY reads or writes data outside the database, so it has no dry run.".into())
        }
        _ => Ok((statement.sql.clone(), root)),
    }
}

/// `sql` with `RETURNING *` when it changes rows and does not say which
/// columns it returns, so that the changed rows can be shown.
fn returning_rows(sql: &str, root: &NodeEnum) -> Option<String> {
    let silent = match root {
        NodeEnum::InsertStmt(s) => s.returning_clause.is_none(),
        NodeEnum::UpdateStmt(s) => s.returning_clause.is_none(),
        NodeEnum::DeleteStmt(s) => s.returning_clause.is_none(),
        NodeEnum::MergeStmt(s) => s.returning_clause.is_none(),
        _ => false,
    };
    if !silent {
        return None;
    }
    // On a line of its own: the statement may end in a comment.
    let body = sql.trim().trim_end_matches(';').trim_end();
    let sql = format!("{body}\nRETURNING *");
    parse_statement(&sql).is_ok().then_some(sql)
}

/// Errors that `RETURNING *` can cause in a statement that is fine without
/// it: no right to read the table, a rule or view that returns nothing, and
/// `MERGE` before PostgreSQL 17.
fn returning_may_be_to_blame(error: &EngineError) -> bool {
    matches!(error, EngineError::Database(info)
        if matches!(info.code.as_str(), "42501" | "0A000" | "42601"))
}

impl PinnedSession {
    /// Runs `sql` in a transaction (a savepoint when one is open) and rolls it
    /// back. What cannot be undone still happens: sequences advance, and
    /// functions may reach outside the database.
    pub async fn dry_run(
        &self,
        query_id: Uuid,
        sql: &str,
        mode: AccessMode,
    ) -> Result<DryRun, EngineError> {
        if mode == AccessMode::Read {
            return Err(EngineError::ReadOnlyBlocked(
                "A dry run really runs the statement before it is undone, so it needs WRITE mode"
                    .into(),
            ));
        }
        let (sql, root) = undoable_statement(sql)?;
        let _guard = self.run_lock.lock().await;
        if self.client.is_closed() {
            return Err(EngineError::ConnectionLost(
                "the connection to the server was closed".into(),
            ));
        }
        let nested = self.in_transaction();
        if nested && self.tx_aborted() {
            return Err(EngineError::Unsupported(
                "The open transaction failed. Roll it back before a dry run.".into(),
            ));
        }
        self.registry
            .register(query_id, self.client.cancel_token(), self.params.clone());
        let result = self.dry_run_locked(&sql, &root, nested).await;
        self.registry.unregister(query_id);
        result
    }

    async fn dry_run_locked(
        &self,
        sql: &str,
        root: &NodeEnum,
        nested: bool,
    ) -> Result<DryRun, EngineError> {
        if nested {
            self.client
                .batch_execute(&format!("SAVEPOINT {SAVEPOINT}"))
                .await?;
        } else {
            self.client.batch_execute("BEGIN").await?;
        }
        let tried = self.try_statement(sql, root, nested).await;
        // Undone whatever happened, a cancelled or failed statement included.
        // Rolling back also restores the timeouts.
        let undo = if nested {
            format!("ROLLBACK TO SAVEPOINT {SAVEPOINT}; RELEASE SAVEPOINT {SAVEPOINT}")
        } else {
            "ROLLBACK".to_string()
        };
        let mut undone = self.client.batch_execute(&undo).await;
        // A cancel request that was already on its way can hit the rollback.
        if undone.is_err() && !self.client.is_closed() {
            undone = self.client.batch_execute(&undo).await;
        }
        let result = tried?;
        undone?;
        Ok(result)
    }

    async fn try_statement(
        &self,
        sql: &str,
        root: &NodeEnum,
        nested: bool,
    ) -> Result<DryRun, EngineError> {
        let own = self.statement_timeout_ms();
        let limit = match own {
            0 => DRY_RUN_STATEMENT_TIMEOUT_MS,
            own => own.min(DRY_RUN_STATEMENT_TIMEOUT_MS),
        };
        self.client
            .batch_execute(&format!(
                "SET LOCAL statement_timeout = {limit}; \
                 SET LOCAL lock_timeout = {DRY_RUN_LOCK_TIMEOUT_MS}"
            ))
            .await?;
        let done = match returning_rows(sql, root) {
            Some(with_rows) => {
                self.client
                    .batch_execute("SAVEPOINT nexql_dry_run_rows")
                    .await?;
                match self.collect(&with_rows).await {
                    Err(why) if returning_may_be_to_blame(&why) => {
                        self.client
                            .batch_execute("ROLLBACK TO SAVEPOINT nexql_dry_run_rows")
                            .await?;
                        self.collect(sql).await?
                    }
                    other => other?,
                }
            }
            None => self.collect(sql).await?,
        };
        // Deferred constraints are only checked at COMMIT, which never comes.
        // In the person's own transaction their earlier work may still be
        // incomplete, so it is left alone there.
        if !nested {
            self.client
                .batch_execute("SET CONSTRAINTS ALL IMMEDIATE")
                .await?;
        }
        Ok(done)
    }

    async fn collect(&self, sql: &str) -> Result<DryRun, EngineError> {
        let mut out = DryRun::default();
        let stream = self.client.simple_query_raw(sql).await?;
        pin_mut!(stream);
        while let Some(message) = stream.next().await {
            match message? {
                SimpleQueryMessage::RowDescription(columns) => {
                    out.columns = columns.iter().map(|c| c.name().to_string()).collect();
                }
                SimpleQueryMessage::Row(_) if out.rows.len() >= DRY_RUN_ROWS => {
                    out.more_rows = true;
                }
                SimpleQueryMessage::Row(row) => {
                    let values = (0..row.len())
                        .map(|i| Ok(row.try_get(i)?.map(str::to_string)))
                        .collect::<Result<_, tokio_postgres::Error>>()?;
                    out.rows.push(values);
                }
                SimpleQueryMessage::CommandComplete(count) => out.affected = count,
                _ => {}
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(sql: &str) -> String {
        match undoable_statement(sql) {
            Err(err) => err.to_string(),
            Ok(_) => panic!("{sql} was accepted"),
        }
    }

    #[test]
    fn only_one_statement_that_can_be_undone_is_accepted() {
        for sql in [
            "UPDATE t SET a = 1",
            "DELETE FROM t; -- all of it",
            "INSERT INTO t VALUES (';COMMIT;')",
            "CREATE TABLE x (id int)",
            "SELECT f()",
        ] {
            undoable_statement(sql).unwrap();
        }
        for sql in [
            "",
            "DELETE FROM a; DELETE FROM b",
            "DELETE FROM a; COMMIT",
            "SELECT 1; SELECT 2;",
        ] {
            assert!(refusal(sql).contains("one statement"), "{sql}");
        }
        for sql in [
            "VACUUM t",
            "CREATE DATABASE x",
            "CREATE INDEX CONCURRENTLY i ON t (a)",
            "REINDEX TABLE CONCURRENTLY t",
            "ALTER SYSTEM SET work_mem = '1MB'",
        ] {
            assert!(
                refusal(sql).contains("cannot run in a transaction"),
                "{sql}"
            );
        }
        for sql in ["BEGIN", "COMMIT", "ROLLBACK", "PREPARE TRANSACTION 'x'"] {
            assert!(refusal(sql).contains("its own transaction"), "{sql}");
        }
        assert!(refusal("COPY t TO '/tmp/x'").contains("COPY"));
        assert!(undoable_statement("DELETE FORM t").is_err());
    }

    #[test]
    fn changed_rows_are_asked_for_when_the_statement_does_not() {
        let rows = |sql: &str| returning_rows(sql, &undoable_statement(sql).unwrap().1);
        assert_eq!(
            rows("DELETE FROM t WHERE a = 1; ").as_deref(),
            Some("DELETE FROM t WHERE a = 1\nRETURNING *")
        );
        let commented = rows("UPDATE t SET a = 1 -- why").unwrap();
        assert!(commented.ends_with("-- why\nRETURNING *"), "{commented}");
        assert_eq!(rows("DELETE FROM t RETURNING id"), None);
        assert_eq!(rows("CREATE TABLE x (id int)"), None);
        assert_eq!(rows("SELECT 1"), None);
    }
}
