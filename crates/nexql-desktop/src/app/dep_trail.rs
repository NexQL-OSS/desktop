//! The path a person walked through an object's dependencies.
//!
//! Pure state: no GPUI or engine types. The app turns objects and
//! dependency rows into [`Crumb`]s and renders [`DepTrail::entries`].

/// One object on the trail, as the explorer opens it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crumb {
    pub schema: String,
    pub name: String,
    pub kind: String,
    pub oid: Option<u32>,
}

impl Crumb {
    pub fn new(
        schema: impl Into<String>,
        name: impl Into<String>,
        kind: impl Into<String>,
        oid: Option<u32>,
    ) -> Self {
        Self {
            schema: schema.into(),
            name: name.into(),
            kind: kind.into(),
            oid,
        }
    }

    /// `schema.name` when there is a schema, else just the name.
    pub fn qualified(&self) -> String {
        if self.schema.is_empty() {
            self.name.clone()
        } else {
            format!("{}.{}", self.schema, self.name)
        }
    }

    fn is_same(&self, other: &Self) -> bool {
        match (self.oid, other.oid) {
            (Some(a), Some(b)) => a == b,
            _ => self.schema == other.schema && self.name == other.name,
        }
    }
}

/// What is drawn for one place on the narrow breadcrumb.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrailEntry {
    Crumb {
        index: usize,
        crumb: Crumb,
    },
    /// Crumbs folded under the ellipsis, in trail order.
    Hidden(Vec<Crumb>),
}

/// Crumbs shown before the trail folds: first, gap, last four.
const COLLAPSE_AFTER: usize = 6;
const TAIL_VISIBLE: usize = 4;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DepTrail {
    crumbs: Vec<Crumb>,
}

impl DepTrail {
    pub fn crumbs(&self) -> &[Crumb] {
        &self.crumbs
    }

    pub fn len(&self) -> usize {
        self.crumbs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.crumbs.is_empty()
    }

    pub fn clear(&mut self) {
        self.crumbs.clear();
    }

    /// Starts a new trail at `root`.
    pub fn reset(&mut self, root: Crumb) {
        self.crumbs.clear();
        self.crumbs.push(root);
    }

    /// Appends `crumb`; if it is already on the trail, goes back to it
    /// instead of adding a duplicate, so a cycle cannot grow.
    pub fn visit(&mut self, crumb: Crumb) {
        if let Some(at) = self.crumbs.iter().position(|c| c.is_same(&crumb)) {
            self.crumbs.truncate(at + 1);
        } else {
            self.crumbs.push(crumb);
        }
    }

    /// Keeps the crumb at `index` and drops the ones after it.
    pub fn jump_to(&mut self, index: usize) {
        if index < self.crumbs.len() {
            self.crumbs.truncate(index + 1);
        }
    }

    /// Appends the crumbs of a path that are not on the trail yet.
    pub fn extend_path(&mut self, path: &[Crumb]) {
        for crumb in path {
            if !self.crumbs.iter().any(|c| c.is_same(crumb)) {
                self.crumbs.push(crumb.clone());
            }
        }
    }

    /// The items to draw: all crumbs, or first, an ellipsis and the last
    /// four once there are more than six.
    pub fn entries(&self) -> Vec<TrailEntry> {
        let n = self.crumbs.len();
        if n <= COLLAPSE_AFTER {
            return self
                .crumbs
                .iter()
                .enumerate()
                .map(|(index, crumb)| TrailEntry::Crumb {
                    index,
                    crumb: crumb.clone(),
                })
                .collect();
        }
        let tail_start = n - TAIL_VISIBLE;
        let mut out = Vec::with_capacity(TAIL_VISIBLE + 2);
        out.push(TrailEntry::Crumb {
            index: 0,
            crumb: self.crumbs[0].clone(),
        });
        out.push(TrailEntry::Hidden(self.crumbs[1..tail_start].to_vec()));
        for (index, crumb) in self.crumbs.iter().enumerate().skip(tail_start) {
            out.push(TrailEntry::Crumb {
                index,
                crumb: crumb.clone(),
            });
        }
        out
    }
}

/// Splits a `pg_identify_object` identity into `(schema, name)`, respecting
/// double-quoted identifiers. Returns an empty schema when there is no dot.
pub fn split_identity(identity: &str) -> (String, String) {
    let mut quoted = false;
    for (i, ch) in identity.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            '.' if !quoted => {
                return (unquote(&identity[..i]), unquote(&identity[i + 1..]));
            }
            _ => {}
        }
    }
    (String::new(), unquote(identity))
}

fn unquote(part: &str) -> String {
    if part.len() >= 2 && part.starts_with('"') && part.ends_with('"') {
        part[1..part.len() - 1].replace("\"\"", "\"")
    } else {
        part.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crumb(name: &str, oid: u32) -> Crumb {
        Crumb::new("public", name, "table", Some(oid))
    }

    #[test]
    fn breadcrumb_visit_truncates_cycles_and_duplicates() {
        let mut trail = DepTrail::default();
        trail.reset(crumb("a", 1));
        trail.visit(crumb("b", 2));
        trail.visit(crumb("c", 3));
        assert_eq!(
            trail
                .crumbs()
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        // Going back to an existing crumb drops what came after it.
        trail.visit(crumb("b", 2));
        assert_eq!(
            trail
                .crumbs()
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        // Revisiting the root keeps just the root; no cycle grows.
        trail.visit(crumb("a", 1));
        assert_eq!(trail.crumbs().len(), 1);
        assert_eq!(trail.crumbs()[0].name, "a");
    }

    #[test]
    fn breadcrumb_jump_reset_and_extend_skip_existing() {
        let mut trail = DepTrail::default();
        trail.reset(crumb("a", 1));
        trail.visit(crumb("b", 2));
        trail.visit(crumb("c", 3));
        trail.jump_to(0);
        assert_eq!(trail.crumbs().len(), 1);
        assert_eq!(trail.crumbs()[0].name, "a");

        // Extending with a path drops crumbs already on the trail.
        trail.extend_path(&[crumb("a", 1), crumb("b", 2), crumb("d", 4)]);
        assert_eq!(
            trail
                .crumbs()
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "d"]
        );
        trail.extend_path(&[crumb("b", 2), crumb("c", 3)]);
        assert_eq!(
            trail
                .crumbs()
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "d", "c"]
        );

        trail.reset(crumb("root", 9));
        assert_eq!(trail.crumbs().len(), 1);
        assert_eq!(trail.crumbs()[0].name, "root");
    }

    #[test]
    fn breadcrumb_collapses_first_ellipsis_and_last_four() {
        let mut trail = DepTrail::default();
        trail.reset(crumb("n0", 0));
        for i in 1..6 {
            trail.visit(crumb(&format!("n{i}"), i));
        }
        // Six crumbs fit without folding.
        let entries = trail.entries();
        assert_eq!(entries.len(), 6);
        assert!(
            entries
                .iter()
                .all(|e| matches!(e, TrailEntry::Crumb { .. }))
        );

        trail.visit(crumb("n6", 6));
        let entries = trail.entries();
        assert_eq!(entries.len(), 6);
        assert!(matches!(
            &entries[0],
            TrailEntry::Crumb { index: 0, crumb } if crumb.name == "n0"
        ));
        let TrailEntry::Hidden(hidden) = &entries[1] else {
            panic!("expected the ellipsis entry");
        };
        assert_eq!(
            hidden.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["n1", "n2"]
        );
        let shown: Vec<_> = entries[2..]
            .iter()
            .filter_map(|e| match e {
                TrailEntry::Crumb { index, crumb } => Some((*index, crumb.name.as_str())),
                TrailEntry::Hidden(_) => None,
            })
            .collect();
        assert_eq!(shown, [(3, "n3"), (4, "n4"), (5, "n5"), (6, "n6")]);
    }

    #[test]
    fn breadcrumb_extend_path_then_visit_ends_at_the_opened_object() {
        let mut trail = DepTrail::default();
        trail.reset(crumb("a", 1));
        trail.visit(crumb("b", 2));
        trail.visit(crumb("c", 3));
        // A transitive row whose path runs back through `b` and opens `b`:
        // `extend_path` adds nothing, `visit` goes back to `b`.
        trail.extend_path(&[crumb("a", 1), crumb("c", 3), crumb("b", 2)]);
        trail.visit(crumb("b", 2));
        let names: Vec<_> = trail.crumbs().iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
        // A new target at the end of a path ends the trail there.
        trail.extend_path(&[crumb("a", 1), crumb("b", 2), crumb("x", 7), crumb("y", 8)]);
        trail.visit(crumb("y", 8));
        let names: Vec<_> = trail.crumbs().iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["a", "b", "x", "y"]);
    }

    #[test]
    fn breadcrumb_splits_quoted_identities() {
        assert_eq!(
            split_identity("public.orders"),
            ("public".into(), "orders".into())
        );
        assert_eq!(
            split_identity("\"my.schema\".\"my.table\""),
            ("my.schema".into(), "my.table".into())
        );
        assert_eq!(
            split_identity("sales.money_t"),
            ("sales".into(), "money_t".into())
        );
        assert_eq!(split_identity("orders"), (String::new(), "orders".into()));
    }
}
