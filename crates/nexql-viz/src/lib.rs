//! A small declarative spec for charts, stat tiles and tables in assistant
//! answers.
//!
//! The assistant writes JSON in a fenced `viz` block. This crate turns it
//! into a checked model ([`Doc`]) and does the maths a renderer needs
//! (data binding to tool results, nice axis ticks, number formatting). It
//! draws nothing: the desktop app renders the model with GPUI, and another
//! client (for example the VS Code extension) can render the same JSON from
//! the shared fixtures in `fixtures/`.
//!
//! The format is written down in `docs/viz-spec.md`.

pub mod examples;
mod model;
mod parse;
mod scale;
mod table;

pub use model::{
    Block, Cell, Chart, ChartKind, DataTable, Doc, Mark, Rule, Series, Stat, Tone, XAxis,
};
pub use parse::{VizError, parse};
pub use scale::{Ticks, fmt_axis, fmt_num, nice_ticks};
pub use table::{NoTables, Table, Tables};
