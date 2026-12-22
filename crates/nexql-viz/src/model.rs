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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_names_and_aliases_map_to_the_palette() {
        for (name, tone) in [
            (" Primary ", Tone::Accent),
            ("GREY", Tone::Muted),
            ("success", Tone::Good),
            ("amber", Tone::Warn),
            ("danger", Tone::Bad),
            ("info", Tone::Blue),
            ("violet", Tone::Purple),
            ("cyan", Tone::Teal),
        ] {
            assert_eq!(Tone::parse(name), Some(tone), "{name}");
        }
        assert_eq!(Tone::parse("chartreuse"), None);
        assert_eq!(Tone::CYCLE[0], Tone::Accent);
        assert_eq!(Tone::CYCLE.len(), 6);
    }

    #[test]
    fn x_axis_positions_and_span_follow_numeric_values_when_present() {
        let by_position = XAxis {
            labels: vec!["a".into(), "b".into(), "c".into()],
            values: None,
        };
        assert_eq!(by_position.len(), 3);
        assert!(!by_position.is_empty());
        assert_eq!(by_position.pos(2), 2.0);
        assert_eq!(by_position.range(), (0.0, 2.0));

        let numeric = XAxis {
            labels: vec!["10".into(), "12".into(), "20".into()],
            values: Some(vec![10.0, 12.0, 20.0]),
        };
        assert_eq!(numeric.pos(1), 12.0);
        // An index past the values falls back to the position.
        assert_eq!(numeric.pos(7), 7.0);
        assert_eq!(numeric.range(), (10.0, 20.0));

        let empty = XAxis {
            labels: Vec::new(),
            values: Some(Vec::new()),
        };
        assert!(empty.is_empty());
        assert_eq!(empty.range(), (0.0, 0.0));
    }

    fn line(values: Vec<Option<f64>>, axis2: bool) -> Series {
        Series {
            name: "s".into(),
            values,
            axis2,
            tone: Tone::Accent,
        }
    }

    fn chart(kind: ChartKind, series: Vec<Series>) -> Chart {
        let n = series.first().map_or(0, |s| s.values.len());
        Chart {
            kind,
            title: None,
            x: XAxis {
                labels: (0..n).map(|i| i.to_string()).collect(),
                values: None,
            },
            series,
            marks: Vec::new(),
            rules: Vec::new(),
            unit: None,
            stack: false,
            labels: false,
            text: None,
            legend: false,
            donut: false,
            height: 180.0,
        }
    }

    #[test]
    fn ticks_cover_the_data_and_rest_on_zero_unless_a_line_floats() {
        let c = chart(
            ChartKind::Bar,
            vec![line(vec![Some(40.0), None, Some(90.0)], false)],
        );
        assert!(!c.uses_axis2());
        let t = c.ticks(false);
        assert!(t.lo <= 0.0 && t.hi >= 90.0, "{t:?}");

        // A line far above zero may float; its scale does not start at 0.
        let floating = chart(
            ChartKind::Line,
            vec![line(vec![Some(4000.0), Some(4100.0), Some(4200.0)], false)],
        );
        let t = floating.ticks(false);
        assert!(t.lo > 0.0 && t.hi >= 4200.0, "{t:?}");

        // Same data as bars rests on zero.
        let bars = chart(
            ChartKind::Bar,
            vec![line(vec![Some(4000.0), Some(4100.0)], false)],
        );
        assert!(bars.ticks(false).lo <= 0.0);
    }

    #[test]
    fn stacked_totals_and_reference_lines_widen_the_scale() {
        let mut c = chart(
            ChartKind::Bar,
            vec![
                line(vec![Some(30.0), Some(-5.0)], false),
                line(vec![Some(50.0), Some(10.0)], false),
            ],
        );
        c.stack = true;
        // Stacked: the tallest column is 80 (negatives are ignored in totals).
        assert!(c.ticks(false).hi >= 80.0);

        c.stack = false;
        c.rules.push(Rule {
            at: 500.0,
            horizontal: true,
            label: Some("budget".into()),
            tone: Tone::Warn,
        });
        c.rules.push(Rule {
            at: 9999.0,
            horizontal: false,
            label: None,
            tone: Tone::Muted,
        });
        // Only horizontal rules count toward the left scale.
        assert!(c.ticks(false).hi >= 500.0);
        assert!(c.ticks(false).hi < 9999.0);
    }

    #[test]
    fn the_right_scale_reads_only_its_own_series() {
        let mut c = chart(
            ChartKind::Line,
            vec![
                line(vec![Some(1.0), Some(2.0)], false),
                line(vec![Some(300.0), Some(900.0)], true),
            ],
        );
        assert!(c.uses_axis2());
        let right = c.ticks(true);
        assert!(right.hi >= 900.0, "{right:?}");
        let left = c.ticks(false);
        assert!(left.hi < 900.0, "{left:?}");

        // No data on a scale: a neutral 0..1 scale.
        c.series.clear();
        let empty = c.ticks(false);
        assert_eq!((empty.lo, empty.hi), (0.0, 1.0));
    }
}
