//! Plain text for a result whose rows were cut at a row limit.

use crate::result_analysis::fmt_number;

/// What the result footer, status bar, notebook output and assistant say.
pub fn truncated_label(limit: usize) -> String {
    format!("First {} rows", fmt_number(limit as f64))
}

/// A note for an export, copy or chart that does not hold the whole result.
pub fn truncated_note(limit: usize) -> String {
    format!(
        "the result holds only the first {} rows",
        fmt_number(limit as f64)
    )
}
