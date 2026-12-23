//! Which columns of a result are shown, in which order, and which stay at the
//! left while the rest scrolls. Everything outside the grid names a column by
//! its place in the result (its *source*); only the grid knows places on
//! screen.

use std::collections::{BTreeMap, BTreeSet};

use nexql_desktop_engine::ColumnSchema;
use serde::{Deserialize, Serialize};

/// A column by what it is called, so that the choice fits the next run of the
/// query: its name, and which one it is among columns of the same name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ColumnId {
    pub name: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub nth: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// More remembered columns than this are not kept for one tab.
const MAX_SAVED: usize = 1000;

/// The choices of a tab, saved with it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedColumns {
    pub order: Vec<ColumnId>,
    pub hidden: BTreeSet<ColumnId>,
    pub pinned: BTreeSet<ColumnId>,
}

/// The layout of one result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColumnLayout {
    ids: Vec<ColumnId>,
    /// Every source column, the pinned ones first.
    order: Vec<usize>,
    hidden: BTreeSet<usize>,
    pinned: BTreeSet<usize>,
    /// `order` without the hidden ones.
    shown: Vec<usize>,
}

impl ColumnLayout {
    /// The layout of `schema` with the choices in `saved` that fit it. New
    /// columns come last.
    pub fn new(schema: &[ColumnSchema], saved: Option<&SavedColumns>) -> Self {
        let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
        let ids: Vec<ColumnId> = schema
            .iter()
            .map(|column| {
                let nth = seen.entry(&column.name).or_default();
                let id = ColumnId {
                    name: column.name.clone(),
                    nth: *nth,
                };
                *nth += 1;
                id
            })
            .collect();
        let mut layout = Self {
            order: (0..ids.len()).collect(),
            ids,
            ..Self::default()
        };
        if let Some(saved) = saved {
            let place: BTreeMap<&ColumnId, usize> = saved
                .order
                .iter()
                .enumerate()
                .map(|(i, id)| (id, i))
                .collect();
            let ids = &layout.ids;
            layout
                .order
                .sort_by_key(|&c| place.get(&ids[c]).copied().unwrap_or(usize::MAX));
            let of = |set: &BTreeSet<ColumnId>| -> BTreeSet<usize> {
                (0..ids.len()).filter(|&c| set.contains(&ids[c])).collect()
            };
            layout.hidden = of(&saved.hidden);
            layout.pinned = of(&saved.pinned);
            if layout.hidden.len() == layout.ids.len() {
                layout.hidden.clear();
            }
        }
        layout.settle();
        layout
    }

    fn settle(&mut self) {
        let pinned = &self.pinned;
        self.order.sort_by_key(|c| !pinned.contains(c));
        self.shown = self
            .order
            .iter()
            .copied()
            .filter(|c| !self.hidden.contains(c))
            .collect();
    }

    /// These choices, with those in `before` for columns this result does not
    /// have. `None` when nothing differs from the result as it came.
    pub fn save(&self, before: Option<&SavedColumns>) -> Option<SavedColumns> {
        let ids = |set: &BTreeSet<usize>| set.iter().map(|&c| self.ids[c].clone()).collect();
        let moved = self.order.iter().enumerate().any(|(i, &c)| i != c);
        let mut saved = SavedColumns {
            order: if moved {
                self.order.iter().map(|&c| self.ids[c].clone()).collect()
            } else {
                Vec::new()
            },
            hidden: ids(&self.hidden),
            pinned: ids(&self.pinned),
        };
        if let Some(before) = before {
            let gone = |id: &&ColumnId| !self.ids.contains(id);
            saved
                .order
                .extend(before.order.iter().filter(gone).cloned());
            saved
                .hidden
                .extend(before.hidden.iter().filter(gone).cloned());
            saved
                .pinned
                .extend(before.pinned.iter().filter(gone).cloned());
        }
        saved.order.truncate(MAX_SAVED);
        (saved != SavedColumns::default()).then_some(saved)
    }

    /// The source columns on screen, left to right.
    pub fn shown(&self) -> &[usize] {
        &self.shown
    }

    pub fn source(&self, place: usize) -> Option<usize> {
        self.shown.get(place).copied()
    }

    /// Where a source column is on screen; `None` while it is hidden.
    pub fn place(&self, source: usize) -> Option<usize> {
        self.shown.iter().position(|&c| c == source)
    }

    pub fn is_pinned(&self, source: usize) -> bool {
        self.pinned.contains(&source)
    }

    pub fn is_hidden(&self, source: usize) -> bool {
        self.hidden.contains(&source)
    }

    /// The hidden source columns, in the order of the result.
    pub fn hidden(&self) -> impl Iterator<Item = usize> + '_ {
        self.hidden.iter().copied()
    }

    pub fn is_changed(&self) -> bool {
        self.save(None).is_some()
    }

    /// Hides a column. The last one on screen stays.
    pub fn hide(&mut self, source: usize) -> bool {
        if self.shown.len() < 2 || self.place(source).is_none() {
            return false;
        }
        self.hidden.insert(source);
        self.settle();
        true
    }

    pub fn show(&mut self, source: usize) {
        self.hidden.remove(&source);
        self.settle();
    }

    pub fn show_all(&mut self) {
        self.hidden.clear();
        self.settle();
    }

    /// Pins a column behind those already pinned, or lets it go again.
    pub fn set_pinned(&mut self, source: usize, pinned: bool) {
        if source >= self.ids.len() {
            return;
        }
        if pinned {
            self.pinned.insert(source);
        } else {
            self.pinned.remove(&source);
        }
        self.settle();
    }

    /// Moves the column at one place on screen to another. A pinned column
    /// stays among the pinned ones, and the others among theirs.
    pub fn move_shown(&mut self, from: usize, to: usize) {
        let (Some(source), Some(target)) = (self.source(from), self.source(to)) else {
            return;
        };
        if source == target {
            return;
        }
        self.order.retain(|&c| c != source);
        let at = self
            .order
            .iter()
            .position(|&c| c == target)
            .unwrap_or(self.order.len());
        self.order
            .insert(if to > from { at + 1 } else { at }, source);
        self.settle();
    }

    /// The result as it came from the server.
    pub fn reset(&mut self) {
        self.order.sort_unstable();
        self.hidden.clear();
        self.pinned.clear();
        self.settle();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema(names: &[&str]) -> Vec<ColumnSchema> {
        names
            .iter()
            .map(|n| ColumnSchema::new(*n, "text"))
            .collect()
    }

    #[test]
    fn hidden_pinned_and_moved_columns_keep_their_source() {
        let mut layout = ColumnLayout::new(&schema(&["a", "b", "c", "d"]), None);
        assert_eq!(layout.shown(), [0, 1, 2, 3]);
        assert!(!layout.is_changed());

        assert!(layout.hide(1));
        assert_eq!(layout.shown(), [0, 2, 3]);
        assert_eq!((layout.source(1), layout.place(1)), (Some(2), None));

        layout.set_pinned(3, true);
        assert_eq!(layout.shown(), [3, 0, 2]);
        // `c` to the front stops behind the pinned one.
        layout.move_shown(2, 0);
        assert_eq!(layout.shown(), [3, 2, 0]);
        layout.move_shown(1, 2);
        assert_eq!(layout.shown(), [3, 0, 2]);
        layout.move_shown(0, 9);
        assert_eq!(layout.shown(), [3, 0, 2], "no such place");

        // A hidden column comes back beside the one it stood next to.
        layout.show(1);
        assert_eq!(layout.shown(), [3, 0, 2, 1]);
        layout.set_pinned(3, false);
        layout.reset();
        assert_eq!(layout.shown(), [0, 1, 2, 3]);
        assert!(!layout.is_changed());
    }

    #[test]
    fn the_last_column_cannot_be_hidden() {
        let mut layout = ColumnLayout::new(&schema(&["a", "b"]), None);
        assert!(layout.hide(0));
        assert!(!layout.hide(1));
        assert!(!layout.hide(0), "already hidden");
        assert_eq!(layout.shown(), [1]);
        assert!(!ColumnLayout::new(&[], None).hide(0));
    }

    #[test]
    fn choices_fit_the_next_run_by_name() {
        let mut layout = ColumnLayout::new(&schema(&["id", "id", "name"]), None);
        layout.hide(1);
        layout.move_shown(1, 0);
        assert_eq!(layout.shown(), [2, 0]);
        let saved = layout.save(None).unwrap();
        let text = serde_json::to_string(&saved).unwrap();
        let saved: SavedColumns = serde_json::from_str(&text).unwrap();

        // The same query with a column added in front.
        let again = ColumnLayout::new(&schema(&["new", "id", "id", "name"]), Some(&saved));
        assert_eq!(again.shown(), [3, 1, 0]);

        // Another query in the same tab keeps what was chosen for the first.
        let mut other = ColumnLayout::new(&schema(&["x", "y"]), Some(&saved));
        assert_eq!(other.shown(), [0, 1]);
        other.hide(0);
        let both = other.save(Some(&saved)).unwrap();
        let first = ColumnLayout::new(&schema(&["id", "id", "name"]), Some(&both));
        assert_eq!(first.shown(), [2, 0]);
        assert_eq!(
            ColumnLayout::new(&schema(&["x", "y"]), Some(&both)).shown(),
            [1]
        );
    }

    #[test]
    fn a_result_never_opens_with_every_column_hidden() {
        let mut layout = ColumnLayout::new(&schema(&["a", "b"]), None);
        layout.hide(0);
        let saved = layout.save(None).unwrap();
        assert_eq!(
            ColumnLayout::new(&schema(&["a"]), Some(&saved)).shown(),
            [0]
        );
    }
}
