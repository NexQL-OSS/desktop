//! The checked model a renderer draws.

use crate::scale::{Ticks, nice_ticks};

/// A named colour. The renderer maps these onto the theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Accent,
    Muted,
    Good,
    Warn,
    Bad,
    Blue,
    Purple,
    Teal,
}

impl Tone {
    pub fn parse(name: &str) -> Option<Tone> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "accent" | "primary" | "brand" => Tone::Accent,
            "muted" | "gray" | "grey" | "neutral" => Tone::Muted,
            "good" | "ok" | "green" | "success" => Tone::Good,
            "warn" | "warning" | "amber" | "yellow" | "orange" => Tone::Warn,
            "bad" | "err" | "error" | "red" | "danger" => Tone::Bad,
            "blue" | "info" => Tone::Blue,
            "purple" | "violet" => Tone::Purple,
            "teal" | "cyan" => Tone::Teal,
            _ => return None,
        })
    }

    /// Colours given to series that do not name one, in order.
    pub const CYCLE: [Tone; 6] = [
        Tone::Accent,
        Tone::Blue,
        Tone::Teal,
        Tone::Purple,
        Tone::Warn,
        Tone::Muted,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChartKind {
    Line,
    Area,
    /// Vertical bars.
    Bar,
    /// Horizontal bars, one per label.
    HBar,
    /// Pie, or donut when `Chart::donut` is set.
    Pie,
}

/// The x axis: a label for each point, and numbers when they are numeric
/// (line and area charts then place points by value, not by position).
#[derive(Debug, Clone, PartialEq)]
pub struct XAxis {
    pub labels: Vec<String>,
    pub values: Option<Vec<f64>>,
}

impl XAxis {
    pub fn len(&self) -> usize {
        self.labels.len()
    }

    pub fn is_empty(&self) -> bool {
        self.labels.is_empty()
    }

    /// Where point `i` sits on the axis.
    pub fn pos(&self, i: usize) -> f64 {
        match &self.values {
            Some(v) => v.get(i).copied().unwrap_or(i as f64),
            None => i as f64,
        }
    }

    /// The axis span `(first, last)` in axis units.
    pub fn range(&self) -> (f64, f64) {
        match &self.values {
            Some(v) if !v.is_empty() => {
                let lo = v.iter().copied().fold(f64::INFINITY, f64::min);
                let hi = v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                (lo, hi)
            }
            _ => (0.0, (self.labels.len().max(1) - 1) as f64),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Series {
    pub name: String,
    /// One value per x; `None` is a gap.
    pub values: Vec<Option<f64>>,
    /// Drawn against the right-hand scale.
    pub axis2: bool,
    pub tone: Tone,
}

/// A highlighted stretch of the x axis. `from` and `to` are axis units.
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    pub from: f64,
    pub to: f64,
    pub label: Option<String>,
    pub tone: Tone,
}

/// A reference line: vertical at an x, or horizontal at a y value.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub at: f64,
    pub horizontal: bool,
    pub label: Option<String>,
    pub tone: Tone,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chart {
    pub kind: ChartKind,
    pub title: Option<String>,
    pub x: XAxis,
    pub series: Vec<Series>,
    pub marks: Vec<Mark>,
    pub rules: Vec<Rule>,
    /// Appended to value labels (`s`, `ms`, `%`).
    pub unit: Option<String>,
    pub stack: bool,
    /// Value labels on bars.
    pub labels: bool,
    /// Text to show instead of the numbers on value labels.
    pub text: Option<Vec<String>>,
    pub legend: bool,
    pub donut: bool,
    /// Plot height in pixels.
    pub height: f32,
}

impl Chart {
    pub fn uses_axis2(&self) -> bool {
        self.series.iter().any(|s| s.axis2)
    }

    /// Ticks for the left (`axis2 = false`) or right scale.
    pub fn ticks(&self, axis2: bool) -> Ticks {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        let on_axis: Vec<&Series> = self.series.iter().filter(|s| s.axis2 == axis2).collect();
        if self.stack && !axis2 {
            for i in 0..self.x.len() {
                let total: f64 = on_axis
                    .iter()
                    .filter_map(|s| s.values.get(i).copied().flatten())
                    .filter(|v| *v > 0.0)
                    .sum();
                hi = hi.max(total);
                lo = lo.min(0.0);
            }
        }
        for s in &on_axis {
            for v in s.values.iter().flatten() {
                lo = lo.min(*v);
                hi = hi.max(*v);
            }
        }
        for rule in self.rules.iter().filter(|r| r.horizontal && !axis2) {
            lo = lo.min(rule.at);
            hi = hi.max(rule.at);
        }
        if !lo.is_finite() || !hi.is_finite() {
            return nice_ticks(0.0, 1.0, 4);
        }
        // Bars and areas rest on zero. Lines may float when the data sits
        // far above it.
        let floating = self.kind == ChartKind::Line && lo > 0.0 && lo > hi * 0.9;
        if !floating {
            lo = lo.min(0.0);
            hi = hi.max(0.0);
        }
        nice_ticks(lo, hi, 4)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stat {
    pub value: String,
    pub label: String,
    pub tone: Option<Tone>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    pub text: String,
    pub tone: Option<Tone>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DataTable {
    pub title: Option<String>,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    /// Right-aligned columns.
    pub numeric: Vec<bool>,
    /// Rows left out, for a "+N more" note.
    pub more: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Chart(Chart),
    /// A row of tiles.
    Stats(Vec<Stat>),
    Table(DataTable),
}

/// What one `viz` fence holds.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Doc {
    pub blocks: Vec<Block>,
    /// Things that were fixed or dropped on the way, for logs and tests.
    pub warnings: Vec<String>,
}
