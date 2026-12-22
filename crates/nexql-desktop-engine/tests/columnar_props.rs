//! Randomized checks of the columnar result store: whatever text the server
//! sends for a column type, the page gives back exactly that text, in memory
//! and after an encrypted spill to disk.
//!
//! Integer and bool columns only get text PostgreSQL can actually send
//! (canonical form). Date/time and uuid columns get canonical values and
//! near misses (other DateStyles, odd offsets, BC years, uppercase), because
//! their text depends on session settings.
use nexql_desktop_engine::{ColumnSchema, ResultPage, SpillStore};
use proptest::prelude::*;

const TYPES: &[&str] = &[
    "bool",
    "int2",
    "int4",
    "int8",
    "date",
    "timestamp",
    "timestamptz",
    "uuid",
    "json",
    "jsonb",
    "text",
    "numeric",
];

fn date_like() -> impl Strategy<Value = String> {
    prop_oneof![
        // ISO, the form a compact column has to reproduce.
        (1i32..=12000, 1u32..=12, 1u32..=31, any::<bool>()).prop_map(|(y, m, d, bc)| {
            format!("{y:04}-{m:02}-{d:02}{}", if bc { " BC" } else { "" })
        }),
        // Near misses: unpadded, other DateStyles, junk.
        "[0-9]{1,6}-[0-9]{1,2}-[0-9]{1,2}( BC)?",
        "[0-9]{2}/[0-9]{2}/[0-9]{4}",
        "[0-9]{2}\\.[0-9]{2}\\.[0-9]{4}",
        Just("infinity".to_string()),
        Just("-infinity".to_string()),
    ]
}

fn time_like() -> impl Strategy<Value = String> {
    prop_oneof![
        (
            0u32..24,
            0u32..60,
            0u32..60,
            prop::option::of(0u32..1_000_000)
        )
            .prop_map(|(h, m, s, us)| match us {
                None => format!("{h:02}:{m:02}:{s:02}"),
                Some(us) => {
                    let frac = format!("{us:06}");
                    format!("{h:02}:{m:02}:{s:02}.{}", frac.trim_end_matches('0'))
                }
            }),
        "[0-9]{1,2}:[0-9]{1,2}:[0-9]{1,2}(\\.[0-9]{1,8})?",
    ]
}

fn offset_like() -> impl Strategy<Value = String> {
    prop_oneof![
        (
            any::<bool>(),
            0u32..16,
            prop::option::of(0u32..60),
            prop::option::of(0u32..60)
        )
            .prop_map(|(neg, h, m, s)| {
                let mut out = format!("{}{h:02}", if neg { '-' } else { '+' });
                if let Some(m) = m {
                    out.push_str(&format!(":{m:02}"));
                    if let Some(s) = s {
                        out.push_str(&format!(":{s:02}"));
                    }
                }
                out
            }),
        "[+-][0-9]{1,3}(:[0-9]{1,2}){0,3}",
        Just(" PST".to_string()),
    ]
}

fn value_for(pg_type: &'static str) -> BoxedStrategy<String> {
    match pg_type {
        "bool" => prop_oneof![Just("t".to_string()), Just("f".to_string())].boxed(),
        "int2" => any::<i16>().prop_map(|n| n.to_string()).boxed(),
        "int4" => any::<i32>().prop_map(|n| n.to_string()).boxed(),
        "int8" => any::<i64>().prop_map(|n| n.to_string()).boxed(),
        "date" => date_like().boxed(),
        "timestamp" => (date_like(), time_like())
            .prop_map(|(d, t)| match d.strip_suffix(" BC") {
                Some(d) => format!("{d} {t} BC"),
                None => format!("{d} {t}"),
            })
            .boxed(),
        "timestamptz" => (date_like(), time_like(), offset_like())
            .prop_map(|(d, t, o)| match d.strip_suffix(" BC") {
                Some(d) => format!("{d} {t}{o} BC"),
                None => format!("{d} {t}{o}"),
            })
            .boxed(),
        "uuid" => prop_oneof![
            any::<[u8; 16]>().prop_map(|b| uuid::Uuid::from_bytes(b).to_string()),
            any::<[u8; 16]>().prop_map(|b| uuid::Uuid::from_bytes(b).to_string().to_uppercase()),
            "[0-9a-fA-F{}-]{30,40}",
        ]
        .boxed(),
        _ => any::<String>().boxed(),
    }
}

/// A column type and up to 300 values (some NULL) of that type.
fn column() -> impl Strategy<Value = (&'static str, Vec<Option<String>>)> {
    prop::sample::select(TYPES).prop_flat_map(|pg_type| {
        (
            Just(pg_type),
            prop::collection::vec(prop::option::weighted(0.9, value_for(pg_type)), 0..300),
        )
    })
}

fn page_from_columns(
    columns: &[(&'static str, Vec<Option<String>>)],
) -> (Vec<ColumnSchema>, ResultPage) {
    let rows = columns.iter().map(|(_, v)| v.len()).min().unwrap_or(0);
    let schema: Vec<ColumnSchema> = columns
        .iter()
        .enumerate()
        .map(|(i, (t, _))| ColumnSchema::new(format!("c{i}"), *t))
        .collect();
    let rows: Vec<Vec<Option<String>>> = (0..rows)
        .map(|r| columns.iter().map(|(_, v)| v[r].clone()).collect())
        .collect();
    let page = ResultPage::from_text_rows(0, &schema, rows);
    (schema, page)
}

fn assert_same(page: &ResultPage, columns: &[(&'static str, Vec<Option<String>>)], label: &str) {
    for row in 0..page.row_count {
        for (col, (pg_type, values)) in columns.iter().enumerate() {
            assert_eq!(
                page.text_at(row, col).as_ref(),
                Some(&values[row]),
                "{label}: row {row} column {col} ({pg_type})"
            );
        }
    }
    let cols = columns.len();
    assert_eq!(
        page.text_at(page.row_count, 0),
        None,
        "{label}: row past the end"
    );
    if page.row_count > 0 {
        assert_eq!(page.text_at(0, cols), None, "{label}: column past the end");
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 128,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn every_value_reads_back_exactly(columns in prop::collection::vec(column(), 1..8)) {
        let (_, page) = page_from_columns(&columns);
        assert_same(&page, &columns, "in memory");
    }

    #[test]
    fn every_value_survives_an_encrypted_spill(columns in prop::collection::vec(column(), 1..5)) {
        let (_, page) = page_from_columns(&columns);
        // An empty page costs nothing, so it never spills.
        prop_assume!(page.row_count > 0);
        let dir = tempfile::tempdir().unwrap();
        let mut store = SpillStore::new(dir.path(), 0, true).unwrap();
        store.push_page(page).unwrap();
        prop_assert_eq!(store.spilled_count(), 1);
        let back = store.page(0).unwrap().unwrap().clone();
        assert_same(&back, &columns, "after spill");
    }

    #[test]
    fn memory_estimate_is_positive_and_bounded(columns in prop::collection::vec(column(), 1..5)) {
        let (_, page) = page_from_columns(&columns);
        let text_bytes: usize = columns
            .iter()
            .flat_map(|(_, v)| v.iter().take(page.row_count))
            .flatten()
            .map(String::len)
            .sum();
        let estimate = page.approx_bytes();
        if page.row_count > 0 {
            prop_assert!(estimate > 0);
        }
        // A page never costs less than the text it can reproduce, minus what
        // a compact type saves (at most the text itself), and never more than
        // a generous 64 bytes per cell over the text.
        let cells = page.row_count * columns.len();
        prop_assert!(estimate <= text_bytes * 2 + cells * 64 + 4096,
            "estimate {} for {} text bytes in {} cells", estimate, text_bytes, cells);
    }
}
