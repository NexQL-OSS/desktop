//! Table-to-table data transfer between two PostgreSQL connections or
//! databases: streams `COPY ... TO STDOUT` from a `READ ONLY` transaction on
//! the source into `COPY ... FROM STDIN` inside a single transaction on the
//! target, with progress, cancellation, safety checks, and sequence reminders.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use nexql_desktop_engine::{CopyChunk, CopyReader, PinnedSession, quote_ident, quote_literal};
use nexql_policy::AccessMode;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::cancel::CancelHandle;
use crate::data_compare::CANONICAL_SETTINGS;
use crate::profiles::access_ceiling;
use crate::table_columns::TableLayout;

/// Checks that the target connection is allowed to receive transferred rows:
/// both the current workspace access mode and the target profile's configured
/// ceiling must permit writes (`WRITE` or `ADMIN`).
pub fn check_target_write_allowed(
    current_mode: AccessMode,
    profile_ceiling_str: Option<&str>,
    target_label: &str,
) -> Result<(), String> {
    if current_mode == AccessMode::Read {
        return Err(
            "Target is in READ mode. Switch to WRITE (or ADMIN) mode before transferring.".into(),
        );
    }
    let ceiling = access_ceiling(profile_ceiling_str);
    if ceiling == AccessMode::Read {
        return Err(format!(
            "Target profile \"{target_label}\" is restricted to READ mode by its access ceiling."
        ));
    }
    Ok(())
}

/// A validated transfer plan ready to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferPlan {
    pub source_copy_sql: String,
    pub target_copy_sql: String,
    /// Optional `TRUNCATE TABLE ...` run in the same target transaction before `COPY`.
    pub before_sql: Vec<String>,
    /// Columns being copied, in order.
    pub columns: Vec<String>,
    /// Summary SQL stored in the audit log.
    pub audit_sql: String,
}

/// Builds the source `COPY TO`, target `COPY FROM`, and optional `TRUNCATE`
/// statements for transferring matching columns from `source` to `target`.
pub fn build_transfer_plan(
    source: &TableLayout,
    target: &TableLayout,
    truncate_first: bool,
) -> Result<TransferPlan, String> {
    let target_set: std::collections::HashSet<&str> =
        target.columns.iter().map(|c| c.name.as_str()).collect();
    let columns: Vec<String> = source
        .columns
        .iter()
        .filter(|c| target_set.contains(c.name.as_str()))
        .map(|c| c.name.clone())
        .collect();
    if columns.is_empty() {
        return Err(format!(
            "No matching column names between {} and {}.",
            source.qualified_name(),
            target.qualified_name()
        ));
    }
    let col_list = columns
        .iter()
        .map(|c| quote_ident(c))
        .collect::<Vec<_>>()
        .join(", ");
    let source_table = source.qualified_name();
    let target_table = target.qualified_name();

    let source_copy_sql =
        format!("COPY (SELECT {col_list} FROM {source_table}) TO STDOUT WITH (FORMAT text)");
    let target_copy_sql = format!("COPY {target_table} ({col_list}) FROM STDIN WITH (FORMAT text)");
    pg_query::parse(&source_copy_sql).map_err(|e| format!("Invalid source COPY statement: {e}"))?;
    pg_query::parse(&target_copy_sql).map_err(|e| format!("Invalid target COPY statement: {e}"))?;

    let mut before_sql = Vec::new();
    if truncate_first {
        let trunc = format!("TRUNCATE TABLE {target_table}");
        pg_query::parse(&trunc).map_err(|e| format!("Invalid TRUNCATE statement: {e}"))?;
        before_sql.push(trunc);
    }

    let audit_sql = if truncate_first {
        format!("TRUNCATE TABLE {target_table}; {target_copy_sql}")
    } else {
        target_copy_sql.clone()
    };

    Ok(TransferPlan {
        source_copy_sql,
        target_copy_sql,
        before_sql,
        columns,
        audit_sql,
    })
}

/// Builds a reminder message (and `setval` SQL) when the target table has
/// serial/identity/sequence-backed columns whose sequences may lag behind
/// transferred IDs.
pub fn sequence_reminder(target: &TableLayout) -> Option<String> {
    let seqs = target.sequence_columns();
    if seqs.is_empty() {
        return None;
    }
    let table = target.qualified_name();
    let stmts: Vec<String> = seqs
        .iter()
        .map(|(col, seq)| {
            format!(
                "SELECT setval({}, COALESCE(MAX({}), 1), MAX({}) IS NOT NULL) FROM {table};",
                quote_literal(seq),
                quote_ident(col),
                quote_ident(col),
            )
        })
        .collect();
    Some(format!(
        "Reminder: {table} has sequence-backed column(s). Advance them if needed:\n{}",
        stmts.join("\n")
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferOutcome {
    pub rows_copied: u64,
    pub truncated: bool,
    pub sequence_reminder: Option<String>,
    pub audit_sql: String,
}

/// Streams rows from `source_session` (`READ ONLY`) into `target_session`
/// (single transaction: optional `TRUNCATE` + `COPY FROM STDIN`), updating
/// `rows_progress` as lines pass through.
pub async fn run_streaming_transfer(
    source_session: Arc<PinnedSession>,
    target_session: Arc<PinnedSession>,
    plan: TransferPlan,
    target_layout: &TableLayout,
    rows_progress: Arc<AtomicU64>,
    cancel: CancelHandle,
) -> Result<TransferOutcome, String> {
    let (tx, rx) = mpsc::channel::<CopyChunk>(16);
    let mut reader = CopyReader::new(rx);
    let line_counter = reader.lines();

    let source_id = Uuid::new_v4();
    let target_id = Uuid::new_v4();
    cancel.track(source_id);
    cancel.track(target_id);

    let source_sql = plan.source_copy_sql.clone();
    let source_task = tokio::spawn(async move {
        let res = source_session
            .copy_out_read_only(source_id, CANONICAL_SETTINGS, &source_sql, &tx)
            .await;
        if res.is_ok() {
            let _ = tx.send(CopyChunk::End).await;
        }
        res.map_err(|e| format!("Source: {e}"))
    });

    // Forward line count to UI progress periodically.
    let progress_stop = Arc::new(AtomicBool::new(false));
    let progress_stop_bg = Arc::clone(&progress_stop);
    let progress_bg = Arc::clone(&rows_progress);
    let progress_task = tokio::spawn(async move {
        while !progress_stop_bg.load(Ordering::Relaxed) {
            progress_bg.store(line_counter.load(Ordering::Relaxed), Ordering::Relaxed);
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        progress_bg.store(line_counter.load(Ordering::Relaxed), Ordering::Relaxed);
    });

    let committing = AtomicBool::new(false);
    let target_res = target_session
        .copy_in_transaction(
            target_id,
            &plan.before_sql,
            &plan.target_copy_sql,
            &mut reader,
            &committing,
        )
        .await
        .map_err(|e| format!("Target: {e}"));

    progress_stop.store(true, Ordering::Relaxed);
    let _ = progress_task.await;

    let source_res = source_task
        .await
        .map_err(|e| format!("Source task failed: {e}"))?;

    if cancel.is_cancelled() && !committing.load(Ordering::SeqCst) {
        return Err("Transfer cancelled; target transaction was rolled back.".into());
    }

    source_res?;
    let rows_copied = target_res?;
    rows_progress.store(rows_copied, Ordering::Relaxed);

    Ok(TransferOutcome {
        rows_copied,
        truncated: !plan.before_sql.is_empty(),
        sequence_reminder: sequence_reminder(target_layout),
        audit_sql: plan.audit_sql,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table_columns::TableColumn;

    fn layout(schema: &str, table: &str, cols: &[(&str, Option<&str>)]) -> TableLayout {
        TableLayout {
            schema: schema.into(),
            table: table.into(),
            columns: cols
                .iter()
                .map(|(n, seq)| TableColumn {
                    name: (*n).into(),
                    pg_type: "int8".into(),
                    not_null: false,
                    default: None,
                    pk_position: None,
                    sequence: seq.map(str::to_string),
                })
                .collect(),
            primary_key: Vec::new(),
        }
    }

    #[test]
    fn enforces_write_mode_and_profile_ceiling() {
        assert!(check_target_write_allowed(AccessMode::Read, Some("write"), "staging").is_err());
        assert!(check_target_write_allowed(AccessMode::Write, Some("read"), "prod").is_err());
        assert!(check_target_write_allowed(AccessMode::Write, Some("write"), "staging").is_ok());
        assert!(check_target_write_allowed(AccessMode::Admin, None, "local").is_ok());
    }

    #[test]
    fn builds_copy_and_optional_truncate_plan() {
        let src = layout(
            "public",
            "orders",
            &[("id", None), ("total", None), ("extra", None)],
        );
        let tgt = layout(
            "archive",
            "orders",
            &[("id", Some("archive.orders_id_seq")), ("total", None)],
        );
        let plan = build_transfer_plan(&src, &tgt, true).unwrap();
        assert_eq!(plan.columns, vec!["id", "total"]);
        assert_eq!(
            plan.source_copy_sql,
            "COPY (SELECT \"id\", \"total\" FROM \"public\".\"orders\") TO STDOUT WITH (FORMAT text)"
        );
        assert_eq!(
            plan.target_copy_sql,
            "COPY \"archive\".\"orders\" (\"id\", \"total\") FROM STDIN WITH (FORMAT text)"
        );
        assert_eq!(
            plan.before_sql,
            vec!["TRUNCATE TABLE \"archive\".\"orders\""]
        );
        let rem = sequence_reminder(&tgt).unwrap();
        assert!(rem.contains("setval('archive.orders_id_seq'"));
        assert!(rem.contains("\"archive\".\"orders\""));
    }
}
