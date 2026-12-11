use crate::plan::ExplainPlan;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeChange {
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanDiff {
    pub cost_before: f64,
    pub cost_after: f64,
    pub cost_delta_pct: f64,
    pub time_before_ms: Option<f64>,
    pub time_after_ms: Option<f64>,
    pub time_delta_pct: Option<f64>,
    pub buffers_read_before: u64,
    pub buffers_read_after: u64,
    pub improved: bool,
    pub node_changes: Vec<NodeChange>,
}

impl PlanDiff {
    pub fn compare(before: &ExplainPlan, after: &ExplainPlan) -> Self {
        let cost_before = before.root.total_cost;
        let cost_after = after.root.total_cost;
        let cost_delta_pct = if cost_before > 0.0 {
            ((cost_after - cost_before) / cost_before) * 100.0
        } else {
            0.0
        };

        let time_delta_pct = match (before.execution_time_ms, after.execution_time_ms) {
            (Some(b), Some(a)) if b > 0.0 => Some(((a - b) / b) * 100.0),
            _ => None,
        };

        let buffers_read_before = before.total_shared_read_blocks();
        let buffers_read_after = after.total_shared_read_blocks();

        let b_outline = before.flatten_outline();
        let a_outline = after.flatten_outline();
        let mut node_changes = Vec::new();

        for idx in 0..b_outline.len().max(a_outline.len()) {
            match (b_outline.get(idx), a_outline.get(idx)) {
                (Some(b), Some(a)) if b.node_type != a.node_type || b.target != a.target => {
                    node_changes.push(NodeChange {
                        summary: format!(
                            "{} {} -> {} {}",
                            b.node_type, b.target, a.node_type, a.target
                        ),
                    });
                }
                (Some(b), None) => node_changes.push(NodeChange {
                    summary: format!("Removed {} {}", b.node_type, b.target),
                }),
                (None, Some(a)) => node_changes.push(NodeChange {
                    summary: format!("Added {} {}", a.node_type, a.target),
                }),
                _ => {}
            }
        }

        let improved = cost_after < cost_before
            || time_delta_pct.is_some_and(|d| d < 0.0)
            || buffers_read_after < buffers_read_before;

        Self {
            cost_before,
            cost_after,
            cost_delta_pct,
            time_before_ms: before.execution_time_ms,
            time_after_ms: after.execution_time_ms,
            time_delta_pct,
            buffers_read_before,
            buffers_read_after,
            improved,
            node_changes,
        }
    }
}
