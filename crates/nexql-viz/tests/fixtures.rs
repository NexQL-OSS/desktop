//! Every shared example parses, and says what it should.

use nexql_viz::{Block, ChartKind, NoTables, Table, examples::EXAMPLES, parse};
use serde_json::json;

fn orders_table() -> Vec<(String, Table)> {
    vec![(
        "run_select".into(),
        Table {
            columns: vec!["day".into(), "orders".into(), "refunds".into()],
            rows: vec![
                vec![json!("2026-12-10"), json!(120), json!("4")],
                vec![json!("2026-12-11"), json!(135), json!("9")],
                vec![json!("2026-12-12"), json!(98), json!("3")],
            ],
        },
    )]
}

#[test]
fn every_example_parses() {
    for (name, spec) in EXAMPLES {
        let doc = if *name == "from-tool-result" {
            parse(spec, &orders_table())
        } else {
            parse(spec, &NoTables)
        }
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!doc.blocks.is_empty(), "{name}");
        assert!(doc.warnings.is_empty(), "{name}: {:?}", doc.warnings);
    }
}

#[test]
fn the_traffic_example_has_a_band_and_two_scales() {
    let (_, spec) = EXAMPLES.iter().find(|(n, _)| *n == "traffic-dip").unwrap();
    let doc = parse(spec, &NoTables).unwrap();
    let Block::Chart(c) = &doc.blocks[0] else {
        panic!()
    };
    assert_eq!(c.kind, ChartKind::Line);
    assert!(c.uses_axis2());
    assert_eq!(c.marks.len(), 1);
    assert!(matches!(&doc.blocks[1], Block::Stats(s) if s.len() == 4));
}

#[test]
fn dates_from_a_result_become_short_labels() {
    let (_, spec) = EXAMPLES
        .iter()
        .find(|(n, _)| *n == "from-tool-result")
        .unwrap();
    let doc = parse(spec, &orders_table()).unwrap();
    let Block::Chart(c) = &doc.blocks[0] else {
        panic!()
    };
    assert_eq!(c.x.labels, vec!["12-10", "12-11", "12-12"]);
    assert_eq!(c.series[1].values[1], Some(9.0));
}

#[test]
fn the_example_in_the_assistant_prompt_parses_cleanly() {
    let body = r#"{"type":"line","title":"p95 (s)","x":["00","01","02"],"y":{"today":[0.4,4.8,7.9],"yesterday":[0.4,0.4,0.4]},"rule":[{"x":"01","label":"migration"}]}"#;
    let doc = nexql_viz::parse(body, &nexql_viz::NoTables).unwrap();
    assert!(doc.warnings.is_empty(), "{:?}", doc.warnings);
}
