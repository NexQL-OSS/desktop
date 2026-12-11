use serde_json::Value;

use crate::PlannerError;

#[derive(Debug, Clone, PartialEq)]
pub struct PlanNode {
    pub node_type: String,
    pub relation_name: Option<String>,
    pub alias: Option<String>,
    pub index_name: Option<String>,
    pub startup_cost: f64,
    pub total_cost: f64,
    pub plan_rows: u64,
    pub actual_rows: Option<u64>,
    pub actual_total_time_ms: Option<f64>,
    pub actual_loops: Option<u64>,
    pub shared_hit_blocks: u64,
    pub shared_read_blocks: u64,
    pub temp_read_blocks: u64,
    pub temp_written_blocks: u64,
    pub filter: Option<String>,
    pub index_cond: Option<String>,
    pub sort_method: Option<String>,
    pub sort_space_used_kb: Option<u64>,
    pub children: Vec<PlanNode>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExplainPlan {
    pub root: PlanNode,
    pub planning_time_ms: Option<f64>,
    pub execution_time_ms: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanOutlineRow {
    pub depth: usize,
    pub node_type: String,
    pub target: String,
    pub total_cost: f64,
    pub cost_share_pct: f64,
    pub plan_rows: u64,
    pub actual_rows: Option<u64>,
    pub actual_time_ms: Option<f64>,
    pub shared_hit: u64,
    pub shared_read: u64,
    pub detail: String,
    pub warning_badge: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticSeverity {
    Warn,
    Critical,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanDiagnostic {
    pub severity: DiagnosticSeverity,
    pub title: String,
    pub detail: String,
    pub proposed_sql: Option<String>,
}

impl ExplainPlan {
    pub fn from_json_str(raw: &str) -> Result<Self, PlannerError> {
        let parsed: Value = serde_json::from_str(raw.trim())
            .map_err(|e| PlannerError::InvalidPlan(e.to_string()))?;
        let top = match &parsed {
            Value::Array(arr) => arr
                .first()
                .ok_or_else(|| PlannerError::InvalidPlan("empty EXPLAIN array".into()))?,
            Value::Object(_) => &parsed,
            _ => {
                return Err(PlannerError::InvalidPlan(
                    "expected JSON object or array".into(),
                ));
            }
        };
        let plan_obj = top
            .get("Plan")
            .ok_or_else(|| PlannerError::InvalidPlan("missing `Plan` key".into()))?;
        let root = parse_node(plan_obj)?;
        let planning_time_ms = top.get("Planning Time").and_then(Value::as_f64);
        let execution_time_ms = top.get("Execution Time").and_then(Value::as_f64);
        Ok(Self {
            root,
            planning_time_ms,
            execution_time_ms,
        })
    }

    pub fn total_shared_read_blocks(&self) -> u64 {
        sum_blocks(&self.root, |n| n.shared_read_blocks)
    }

    pub fn total_shared_hit_blocks(&self) -> u64 {
        sum_blocks(&self.root, |n| n.shared_hit_blocks)
    }

    pub fn flatten_outline(&self) -> Vec<PlanOutlineRow> {
        let root_cost = self.root.total_cost.max(0.01);
        let mut out = Vec::new();
        collect_outline(&self.root, 0, root_cost, &mut out);
        out
    }

    pub fn diagnose(&self) -> Vec<PlanDiagnostic> {
        let mut out = Vec::new();
        diagnose_node(&self.root, &mut out);
        out
    }
}

fn parse_node(val: &Value) -> Result<PlanNode, PlannerError> {
    let node_type = val
        .get("Node Type")
        .and_then(Value::as_str)
        .ok_or_else(|| PlannerError::InvalidPlan("missing `Node Type`".into()))?
        .to_string();

    let children = val
        .get("Plans")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(parse_node).collect::<Result<Vec<_>, _>>())
        .transpose()?
        .unwrap_or_default();

    Ok(PlanNode {
        node_type,
        relation_name: val
            .get("Relation Name")
            .and_then(Value::as_str)
            .map(str::to_string),
        alias: val.get("Alias").and_then(Value::as_str).map(str::to_string),
        index_name: val
            .get("Index Name")
            .and_then(Value::as_str)
            .map(str::to_string),
        startup_cost: val
            .get("Startup Cost")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        total_cost: val.get("Total Cost").and_then(Value::as_f64).unwrap_or(0.0),
        plan_rows: val.get("Plan Rows").and_then(Value::as_u64).unwrap_or(0),
        actual_rows: val.get("Actual Rows").and_then(Value::as_u64),
        actual_total_time_ms: val.get("Actual Total Time").and_then(Value::as_f64),
        actual_loops: val.get("Actual Loops").and_then(Value::as_u64),
        shared_hit_blocks: val
            .get("Shared Hit Blocks")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        shared_read_blocks: val
            .get("Shared Read Blocks")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        temp_read_blocks: val
            .get("Temp Read Blocks")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        temp_written_blocks: val
            .get("Temp Written Blocks")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        filter: val
            .get("Filter")
            .and_then(Value::as_str)
            .map(str::to_string),
        index_cond: val
            .get("Index Cond")
            .and_then(Value::as_str)
            .map(str::to_string),
        sort_method: val
            .get("Sort Method")
            .and_then(Value::as_str)
            .map(str::to_string),
        sort_space_used_kb: val.get("Sort Space Used").and_then(Value::as_u64),
        children,
    })
}

fn sum_blocks(node: &PlanNode, f: fn(&PlanNode) -> u64) -> u64 {
    f(node) + node.children.iter().map(|c| sum_blocks(c, f)).sum::<u64>()
}

fn collect_outline(node: &PlanNode, depth: usize, root_cost: f64, out: &mut Vec<PlanOutlineRow>) {
    let target = node
        .index_name
        .as_deref()
        .map(|ix| match &node.relation_name {
            Some(rel) => format!("{rel} ({ix})"),
            None => ix.to_string(),
        })
        .or_else(|| node.relation_name.clone())
        .or_else(|| node.alias.clone())
        .unwrap_or_default();

    let mut detail_parts = Vec::new();
    if let Some(ref f) = node.filter {
        detail_parts.push(format!("Filter: {f}"));
    }
    if let Some(ref ic) = node.index_cond {
        detail_parts.push(format!("Cond: {ic}"));
    }
    if let Some(ref sm) = node.sort_method {
        let kb = node.sort_space_used_kb.unwrap_or(0);
        detail_parts.push(format!("Sort: {sm} ({kb} kB)"));
    }

    let warning_badge = node_warning_badge(node);
    out.push(PlanOutlineRow {
        depth,
        node_type: node.node_type.clone(),
        target,
        total_cost: node.total_cost,
        cost_share_pct: ((node.total_cost / root_cost) * 100.0).clamp(0.0, 100.0),
        plan_rows: node.plan_rows,
        actual_rows: node.actual_rows,
        actual_time_ms: node.actual_total_time_ms,
        shared_hit: node.shared_hit_blocks,
        shared_read: node.shared_read_blocks,
        detail: detail_parts.join(" · "),
        warning_badge,
    });
    for child in &node.children {
        collect_outline(child, depth + 1, root_cost, out);
    }
}

fn node_warning_badge(node: &PlanNode) -> Option<String> {
    if node.temp_written_blocks > 0
        || node
            .sort_method
            .as_deref()
            .is_some_and(|m| m.to_ascii_lowercase().contains("external"))
    {
        return Some("TEMP SPILL".into());
    }
    if node.node_type == "Seq Scan" && node.filter.is_some() && node.total_cost >= 50.0 {
        return Some("SEQ FILTER".into());
    }
    if let Some(act) = node.actual_rows {
        let est = node.plan_rows.max(1);
        let max_v = est.max(act);
        let min_v = est.min(act).max(1);
        if max_v / min_v >= 10 && max_v >= 100 {
            return Some("ROW DRIFT".into());
        }
    }
    if node.node_type == "Nested Loop" && node.actual_loops.unwrap_or(1) >= 1000 {
        return Some("N+1 LOOP".into());
    }
    None
}

fn diagnose_node(node: &PlanNode, out: &mut Vec<PlanDiagnostic>) {
    if node.node_type == "Seq Scan"
        && let Some(ref filter) = node.filter
        && (node.total_cost >= 50.0 || node.plan_rows >= 500)
    {
        let rel = node.relation_name.as_deref().unwrap_or("target_table");
        let col = extract_column_from_filter(filter).unwrap_or_else(|| "filter_column".into());
        let ix_name = format!(
            "idx_{}_{}",
            rel.replace('.', "_"),
            col.replace(|c: char| !c.is_ascii_alphanumeric(), "_")
        );
        out.push(PlanDiagnostic {
            severity: DiagnosticSeverity::Critical,
            title: format!("Sequential scan with filter on `{rel}`"),
            detail: format!(
                "Seq Scan cost {:.1} filtering `{filter}`. Test a B-tree index on `{rel}({col})`.",
                node.total_cost
            ),
            proposed_sql: Some(format!(
                "CREATE INDEX CONCURRENTLY IF NOT EXISTS {ix_name} ON {rel} ({col});"
            )),
        });
    }

    if let Some(act) = node.actual_rows {
        let est = node.plan_rows.max(1);
        let ratio = est.max(act) / est.min(act).max(1);
        if ratio >= 10 && est.max(act) >= 100 {
            let rel = node.relation_name.as_deref().unwrap_or("table_name");
            out.push(PlanDiagnostic {
                severity: DiagnosticSeverity::Warn,
                title: format!("Stale statistics on `{rel}` ({ratio}x row estimate drift)"),
                detail: format!(
                    "Planner estimated {est} rows, actual was {act}. Refresh table statistics."
                ),
                proposed_sql: Some(format!("ANALYZE {rel};")),
            });
        }
    }

    if node.temp_written_blocks > 0
        || node
            .sort_method
            .as_deref()
            .is_some_and(|m| m.to_ascii_lowercase().contains("external"))
    {
        let spill_kb = node
            .sort_space_used_kb
            .unwrap_or(node.temp_written_blocks * 8);
        out.push(PlanDiagnostic {
            severity: DiagnosticSeverity::Critical,
            title: "External disk sort / temp spill detected".into(),
            detail: format!(
                "Node `{}` spilled ~{spill_kb} kB to disk (temp written {} blocks). Increase session work_mem or add an ordered index.",
                node.node_type, node.temp_written_blocks
            ),
            proposed_sql: Some("SET work_mem = '64MB';".into()),
        });
    }

    if node.node_type == "Nested Loop" && node.actual_loops.unwrap_or(1) >= 1000 {
        out.push(PlanDiagnostic {
            severity: DiagnosticSeverity::Warn,
            title: "High-iteration Nested Loop join".into(),
            detail: format!(
                "Nested Loop ran {} loops; consider a composite index on the inner relation or Hash Join.",
                node.actual_loops.unwrap_or(0)
            ),
            proposed_sql: None,
        });
    }

    for child in &node.children {
        diagnose_node(child, out);
    }
}

fn extract_column_from_filter(filter: &str) -> Option<String> {
    let cleaned = filter.trim().trim_start_matches('(');
    let token = cleaned
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
        .find(|s| !s.is_empty())?;
    let col = token.rsplit('.').next()?;
    if col.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Some(col.to_string())
    } else {
        None
    }
}
