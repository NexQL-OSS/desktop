//! Turns names in an answer into links. A code span that names a table, view,
//! function or column of the connected database opens it when clicked.

use std::collections::HashMap;

use nexql_desktop_engine::{CatalogColumn, DbObject};

/// The scheme of links the window opens itself.
pub(super) const OBJECT_LINK: &str = "nexql://object/";

/// Tells one loaded schema from the next: where its objects are, and how many
/// objects and columns it has.
pub(super) type LinkKey = (usize, usize, usize);

pub(super) fn link_key(objects: &[DbObject], columns: &[CatalogColumn]) -> LinkKey {
    (objects.as_ptr() as usize, objects.len(), columns.len())
}

struct Named {
    oid: u32,
    schema: String,
}

/// Names of the schema in lower case.
pub(super) struct LinkIndex {
    objects: HashMap<String, Vec<Named>>,
    /// Column name to the tables (schema, table) that have it.
    columns: HashMap<String, Vec<(String, String)>>,
}

impl LinkIndex {
    pub fn new(objects: &[DbObject], columns: &[CatalogColumn]) -> Self {
        let mut index = Self {
            objects: HashMap::new(),
            columns: HashMap::new(),
        };
        for o in objects {
            index
                .objects
                .entry(o.name.to_lowercase())
                .or_default()
                .push(Named {
                    oid: o.oid,
                    schema: o.schema.to_lowercase(),
                });
        }
        for c in columns {
            index
                .columns
                .entry(c.name.to_lowercase())
                .or_default()
                .push((c.schema.to_lowercase(), c.table.to_lowercase()));
        }
        index
    }

    /// The one object called `name`, in `schema` when given. A name that
    /// could mean two things links to neither.
    fn object(&self, schema: Option<&str>, name: &str) -> Option<u32> {
        let found = self.objects.get(name)?;
        let mut fits = found
            .iter()
            .filter(|o| schema.is_none_or(|s| o.schema == s));
        let first = fits.next()?;
        fits.next().is_none().then_some(first.oid)
    }

    fn has_column(&self, schema: Option<&str>, table: &str, column: &str) -> bool {
        self.columns.get(column).is_some_and(|tables| {
            tables
                .iter()
                .any(|(s, t)| t == table && schema.is_none_or(|want| want == s))
        })
    }

    /// The object a code span names: itself, or the table of a column.
    /// `nearby` are the tables the same text names.
    fn resolve(&self, span: &str, nearby: &[String]) -> Option<u32> {
        let clean = span.trim().trim_end_matches("()").replace('"', "");
        let clean = clean.to_lowercase();
        if clean.is_empty() || clean.contains(char::is_whitespace) {
            return None;
        }
        let parts: Vec<&str> = clean.split('.').collect();
        match parts.as_slice() {
            [name] => self.object(None, name).or_else(|| {
                let mut owners = self
                    .columns
                    .get(*name)?
                    .iter()
                    .filter(|(_, t)| nearby.contains(t));
                let (schema, table) = owners.next()?;
                if owners.next().is_some() {
                    return None;
                }
                self.object(Some(schema), table)
            }),
            [a, b] => self.object(Some(a), b).or_else(|| {
                self.has_column(None, a, b)
                    .then(|| self.object(None, a))
                    .flatten()
            }),
            [schema, table, column] => self
                .has_column(Some(schema), table, column)
                .then(|| self.object(Some(schema), table))
                .flatten(),
            _ => None,
        }
    }

    /// Markdown with the code spans that name something made into links.
    pub fn annotate(&self, prose: &str) -> String {
        let spans = code_spans(prose);
        if spans.is_empty() || self.objects.is_empty() {
            return prose.to_string();
        }
        let nearby: Vec<String> = spans
            .iter()
            .filter_map(|&(from, to)| {
                let name = prose[from + 1..to - 1].to_lowercase();
                let name = name.rsplit('.').next().unwrap_or_default().to_string();
                self.objects.contains_key(&name).then_some(name)
            })
            .collect();
        let mut out = String::with_capacity(prose.len() + spans.len() * 32);
        let mut at = 0;
        for (from, to) in spans {
            // Already the text of a link.
            let linked = prose[..from].ends_with('[') && prose[to..].starts_with("](");
            let target = (!linked)
                .then(|| self.resolve(&prose[from + 1..to - 1], &nearby))
                .flatten();
            out.push_str(&prose[at..from]);
            match target {
                Some(oid) => {
                    out.push('[');
                    out.push_str(&prose[from..to]);
                    out.push_str(&format!("]({OBJECT_LINK}{oid})"));
                }
                None => out.push_str(&prose[from..to]),
            }
            at = to;
        }
        out.push_str(&prose[at..]);
        out
    }
}

/// Byte ranges of `` `single` `` code spans, backticks included. Spans with
/// more backticks are skipped whole.
fn code_spans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let run = |at: usize| bytes[at..].iter().take_while(|b| **b == b'`').count();
    let mut spans = Vec::new();
    let mut at = 0;
    while let Some(next) = text[at..].find('`') {
        let from = at + next;
        let ticks = run(from);
        // The closing run has the same length.
        let mut look = from + ticks;
        let mut close = None;
        while let Some(next) = text[look..].find('`') {
            let here = look + next;
            let n = run(here);
            if n == ticks {
                close = Some(here);
                break;
            }
            look = here + n;
        }
        let Some(close) = close else {
            at = from + ticks;
            continue;
        };
        if ticks == 1 && !text[from..close].contains('\n') {
            spans.push((from, close + 1));
        }
        at = close + ticks;
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexql_desktop_engine::catalog::ObjectKind;

    fn object(oid: u32, schema: &str, name: &str) -> DbObject {
        DbObject {
            oid,
            schema: schema.into(),
            name: name.into(),
            kind: ObjectKind::Table,
            row_estimate: None,
            arguments: None,
            from_extension: false,
        }
    }

    fn column(schema: &str, table: &str, name: &str) -> CatalogColumn {
        CatalogColumn {
            schema: schema.into(),
            table: table.into(),
            name: name.into(),
            type_name: "int".into(),
        }
    }

    fn index() -> LinkIndex {
        LinkIndex::new(
            &[
                object(1, "public", "orders"),
                object(2, "public", "Customers"),
                object(3, "public", "invoices"),
                object(4, "billing", "invoices"),
            ],
            &[
                column("public", "orders", "customer_id"),
                column("public", "orders", "id"),
                column("public", "Customers", "id"),
            ],
        )
    }

    #[test]
    fn names_become_links() {
        let i = index();
        for (text, want) in [
            ("see `orders`", "see [`orders`](nexql://object/1)"),
            ("`public.orders` é", "[`public.orders`](nexql://object/1) é"),
            ("`\"Customers\"`", "[`\"Customers\"`](nexql://object/2)"),
            (
                "`orders.customer_id`",
                "[`orders.customer_id`](nexql://object/1)",
            ),
            (
                "`public.orders.id`",
                "[`public.orders.id`](nexql://object/1)",
            ),
            (
                "`billing.invoices`",
                "[`billing.invoices`](nexql://object/4)",
            ),
        ] {
            assert_eq!(i.annotate(text), want);
        }
    }

    #[test]
    fn a_bare_column_needs_its_table_in_the_text() {
        let i = index();
        assert_eq!(i.annotate("`customer_id`"), "`customer_id`");
        assert!(
            i.annotate("`orders` by `customer_id`")
                .ends_with("[`customer_id`](nexql://object/1)")
        );
        // Both tables have an id.
        assert!(
            i.annotate("`orders`, `Customers`, `id`")
                .ends_with(", `id`")
        );
    }

    #[test]
    fn anything_unsure_is_left_alone() {
        let i = index();
        for text in [
            "`invoices`",
            "`nothing`",
            "`select 1`",
            "``orders``",
            "`orders",
            "[`orders`](https://example.com)",
            "orders",
            "",
        ] {
            assert_eq!(i.annotate(text), text);
        }
    }
}
