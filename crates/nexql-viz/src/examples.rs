//! Ready-made specs, shared by the tests, the prompt and the `/charts`
//! command. Clients that render the format themselves can use the same files.

/// `(name, spec)`. The data in `from-tool-result` needs a result to read from.
pub const EXAMPLES: &[(&str, &str)] = &[
    (
        "traffic-dip",
        include_str!("../fixtures/traffic-dip.viz.json"),
    ),
    (
        "payment-errors",
        include_str!("../fixtures/payment-errors.viz.json"),
    ),
    (
        "slow-statements",
        include_str!("../fixtures/slow-statements.viz.json"),
    ),
    (
        "p95-after-migration",
        include_str!("../fixtures/p95-after-migration.viz.json"),
    ),
    ("mix", include_str!("../fixtures/mix.viz.json")),
    (
        "from-tool-result",
        include_str!("../fixtures/from-tool-result.viz.json"),
    ),
];
