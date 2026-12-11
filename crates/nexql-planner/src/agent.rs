use nexql_policy::AccessMode;
use uuid::Uuid;

use crate::PlannerError;
use crate::diff::PlanDiff;
use crate::hypopg::validate_candidate_index_ddl;
use crate::plan::{ExplainPlan, PlanDiagnostic};

#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalCard {
    pub id: Uuid,
    pub title: String,
    pub rationale: String,
    pub sql: String,
    pub plan_diff: Option<PlanDiff>,
    pub requires_mode: AccessMode,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlannerAdvice {
    pub summary: String,
    pub diagnostics: Vec<PlanDiagnostic>,
    pub approval_card: Option<ApprovalCard>,
}

/// Hard human-in-the-loop gate: forbids executing any agent-proposed mutation
/// without explicit approval AND matching `AccessMode` (`Write` or `Admin`).
pub fn validate_approval_gate(
    card: &ApprovalCard,
    human_approved: bool,
    active_mode: AccessMode,
) -> Result<(), PlannerError> {
    if !human_approved {
        return Err(PlannerError::ApprovalBlocked(
            "Explicit human approval is required before executing proposed SQL".into(),
        ));
    }
    let allowed = matches!(
        (card.requires_mode, active_mode),
        (AccessMode::Read, _)
            | (AccessMode::Write, AccessMode::Write | AccessMode::Admin)
            | (AccessMode::Admin, AccessMode::Admin)
    );
    if !allowed {
        return Err(PlannerError::ApprovalBlocked(format!(
            "Proposed SQL requires {:?} mode (current mode is {:?})",
            card.requires_mode, active_mode
        )));
    }
    Ok(())
}

/// Deterministic local planner advisor (works completely offline or as pre-analysis).
pub fn analyze_offline(
    prompt: &str,
    sql: Option<&str>,
    plan: Option<&ExplainPlan>,
) -> PlannerAdvice {
    let mut diagnostics = plan.map(ExplainPlan::diagnose).unwrap_or_default();
    if let Some(raw_sql) = sql
        && raw_sql.to_ascii_uppercase().contains("SELECT *")
    {
        diagnostics.push(PlanDiagnostic {
            severity: crate::plan::DiagnosticSeverity::Warn,
            title: "Broad `SELECT *` projection".into(),
            detail: "Explicit column lists enable index-only scans and reduce network payload."
                .into(),
            proposed_sql: None,
        });
    }

    let approval_card = diagnostics.iter().find_map(|d| {
        d.proposed_sql.as_ref().map(|sql_prop| ApprovalCard {
            id: Uuid::new_v4(),
            title: d.title.clone(),
            rationale: d.detail.clone(),
            sql: sql_prop.clone(),
            plan_diff: None,
            requires_mode: AccessMode::Write,
        })
    });

    let summary = if diagnostics.is_empty() {
        if prompt.trim().is_empty() {
            "No bottlenecks flagged. Run Explain (Ctrl+Shift+Enter) on a query to inspect costs."
                .into()
        } else {
            "Plan looks balanced based on current local metrics. Run EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) for runtime timings.".into()
        }
    } else {
        format!(
            "Found {} optimization finding(s): {}",
            diagnostics.len(),
            diagnostics
                .iter()
                .map(|d| d.title.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        )
    };

    PlannerAdvice {
        summary,
        diagnostics,
        approval_card,
    }
}

/// Extracts the first valid `CREATE INDEX` statement from markdown/text replies.
pub fn extract_candidate_index_ddl(text: &str) -> Option<String> {
    let mut in_fence = false;
    let mut block = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            if in_fence {
                if let Ok(ddl) = validate_candidate_index_ddl(&block) {
                    return Some(ddl);
                }
                block.clear();
            }
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            block.push_str(line);
            block.push('\n');
        }
    }
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.to_ascii_lowercase().starts_with("create ")
            && let Ok(ddl) = validate_candidate_index_ddl(trimmed)
        {
            return Some(ddl);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hypopg::{to_concurrent_migration, validate_candidate_index_ddl};
    use crate::plan::ExplainPlan;

    const GOLDEN_SEQ_SCAN: &str = r#"[{
      "Plan": {
        "Node Type": "Seq Scan",
        "Relation Name": "orders",
        "Alias": "orders",
        "Startup Cost": 0.0,
        "Total Cost": 2450.0,
        "Plan Rows": 100,
        "Actual Rows": 45000,
        "Actual Total Time": 84.2,
        "Actual Loops": 1,
        "Shared Hit Blocks": 120,
        "Shared Read Blocks": 900,
        "Filter": "(customer_id = 42)"
      },
      "Planning Time": 0.4,
      "Execution Time": 84.5
    }]"#;

    const GOLDEN_INDEX_SCAN: &str = r#"[{
      "Plan": {
        "Node Type": "Index Scan",
        "Index Name": "idx_orders_customer_id",
        "Relation Name": "orders",
        "Alias": "orders",
        "Startup Cost": 0.43,
        "Total Cost": 16.5,
        "Plan Rows": 100,
        "Actual Rows": 100,
        "Actual Total Time": 0.9,
        "Actual Loops": 1,
        "Shared Hit Blocks": 8,
        "Shared Read Blocks": 0,
        "Index Cond": "(customer_id = 42)"
      },
      "Planning Time": 0.3,
      "Execution Time": 1.1
    }]"#;

    const GOLDEN_DISK_SORT: &str = r#"[{
      "Plan": {
        "Node Type": "Sort",
        "Startup Cost": 1200.0,
        "Total Cost": 1850.0,
        "Plan Rows": 25000,
        "Sort Method": "external merge",
        "Sort Space Used": 40960,
        "Temp Written Blocks": 5120
      }
    }]"#;

    #[test]
    fn golden_diagnoses_missing_index_stale_stats_and_disk_spill() {
        let seq = ExplainPlan::from_json_str(GOLDEN_SEQ_SCAN).unwrap();
        let diags = seq.diagnose();
        assert!(diags.iter().any(|d| d.title.contains("Sequential scan")));
        assert!(diags.iter().any(|d| {
            d.proposed_sql
                .as_deref()
                .is_some_and(|s| s.contains("CREATE INDEX CONCURRENTLY"))
        }));
        assert!(diags.iter().any(|d| d.title.contains("Stale statistics")));
        assert!(
            diags
                .iter()
                .any(|d| d.proposed_sql.as_deref() == Some("ANALYZE orders;"))
        );

        let sort = ExplainPlan::from_json_str(GOLDEN_DISK_SORT).unwrap();
        let sort_diags = sort.diagnose();
        assert!(sort_diags.iter().any(|d| d.title.contains("disk sort")));
    }

    #[test]
    fn golden_plan_diff_detects_improvement_and_node_switch() {
        let before = ExplainPlan::from_json_str(GOLDEN_SEQ_SCAN).unwrap();
        let after = ExplainPlan::from_json_str(GOLDEN_INDEX_SCAN).unwrap();
        let diff = PlanDiff::compare(&before, &after);

        assert!(diff.improved);
        assert!(diff.cost_delta_pct < -90.0);
        assert!(diff.time_delta_pct.unwrap() < -90.0);
        assert_eq!(diff.buffers_read_before, 900);
        assert_eq!(diff.buffers_read_after, 0);
        assert!(!diff.node_changes.is_empty());
    }

    #[test]
    fn candidate_ddl_rejects_sql_injection_and_non_index_statements() {
        assert!(
            validate_candidate_index_ddl("CREATE INDEX idx_ok ON public.orders (customer_id);")
                .is_ok()
        );
        assert_eq!(
            to_concurrent_migration("CREATE INDEX idx_ok ON public.orders (customer_id)"),
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_ok ON public.orders (customer_id);"
        );
        assert!(validate_candidate_index_ddl("DROP TABLE public.orders;").is_err());
        assert!(
            validate_candidate_index_ddl("CREATE INDEX x ON orders(id); DELETE FROM orders;")
                .is_err()
        );
    }

    #[test]
    fn zero_unapproved_mutations_enforced_by_gate() {
        let seq = ExplainPlan::from_json_str(GOLDEN_SEQ_SCAN).unwrap();
        let advice = analyze_offline("why slow?", None, Some(&seq));
        let card = advice.approval_card.unwrap();

        assert!(validate_approval_gate(&card, false, AccessMode::Admin).is_err());
        assert!(validate_approval_gate(&card, true, AccessMode::Read).is_err());
        assert!(validate_approval_gate(&card, true, AccessMode::Write).is_ok());
    }

    #[test]
    fn extracts_candidate_index_from_markdown_fence() {
        let reply =
            "Try this:\n```sql\nCREATE INDEX idx_orders_cust ON public.orders (customer_id);\n```";
        let ddl = extract_candidate_index_ddl(reply).unwrap();
        assert_eq!(
            ddl,
            "CREATE INDEX idx_orders_cust ON public.orders (customer_id)"
        );
    }
}
