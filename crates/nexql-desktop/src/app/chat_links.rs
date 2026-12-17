//! Turns names in an answer into links. A code span that names a table, view,
//! function or column of the answer's database reveals it when clicked. A link
//! says which object, never which connection: that comes from the message.

use std::collections::HashMap;

use nexql_desktop_engine::catalog::ServerObjectKind;
use nexql_desktop_engine::{
    CatalogColumn, CatalogName, CatalogPart, DbObject, NamedKind, PartKind,
};

use crate::scripts::ChildKind;

/// The scheme of links the window opens itself.
pub(super) const OBJECT_LINK: &str = "nexql://object/";

/// Tells one loaded schema from the next: where its objects are, and how many
/// objects and columns it has.
pub(super) type LinkKey = (usize, usize, usize, usize, usize);

pub(super) fn link_key(
    objects: &[DbObject],
    columns: &[CatalogColumn],
    parts: &[CatalogPart],
    names: &[CatalogName],
) -> LinkKey {
    (
        objects.as_ptr() as usize,
        objects.len(),
        columns.len(),
        parts.len(),
        names.len(),
    )
}

/// A column, index, constraint or trigger of a linked relation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Part {
    pub kind: ChildKind,
    pub name: String,
}

const PART_CODES: [(&str, ChildKind); 5] = [
    ("c", ChildKind::Column),
    ("i", ChildKind::Index),
    ("k", ChildKind::Constraint),
    ("t", ChildKind::Trigger),
    ("p", ChildKind::Policy),
];

/// How a link says what else than a relation or routine it names, best
/// first: when a name means two of them, the earlier one is taken.
const NAMED_CODES: [(&str, NamedKind); 17] = [
    ("@s", NamedKind::Schema),
    ("@y", NamedKind::Type),
    ("@e", NamedKind::Extension),
    ("@v", NamedKind::SystemRelation),
    ("@d", NamedKind::Database),
    ("@r", NamedKind::Role),
    ("@ts", NamedKind::Server(ServerObjectKind::Tablespace)),
    ("@pb", NamedKind::Server(ServerObjectKind::Publication)),
    ("@sb", NamedKind::Server(ServerObjectKind::Subscription)),
    (
        "@fw",
        NamedKind::Server(ServerObjectKind::ForeignDataWrapper),
    ),
    ("@fs", NamedKind::Server(ServerObjectKind::ForeignServer)),
    ("@um", NamedKind::Server(ServerObjectKind::UserMapping)),
    ("@et", NamedKind::Server(ServerObjectKind::EventTrigger)),
    ("@co", NamedKind::Server(ServerObjectKind::Collation)),
    ("@tc", NamedKind::Server(ServerObjectKind::TextSearchConfig)),
    ("@ag", NamedKind::Server(ServerObjectKind::Aggregate)),
    ("@op", NamedKind::Server(ServerObjectKind::Operator)),
];

struct Named {
    /// In lower case, to match what was written.
    schema: String,
    /// The link to it.
    url: String,
}

/// The object a link names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ObjectRef {
    oid: u32,
    schema: String,
    name: String,
    /// The part of it the link names, when not the whole object.
    pub part: Option<Part>,
    /// Set when it is neither a relation nor a routine of the schema.
    named: Option<NamedKind>,
}

impl ObjectRef {
    fn url(oid: u32, schema: &str, name: &str) -> String {
        format!("{OBJECT_LINK}{oid}/{}/{}", encode(schema), encode(name))
    }

    pub fn named(oid: u32, schema: String, name: String) -> Self {
        Self {
            oid,
            schema,
            name,
            part: None,
            named: None,
        }
    }

    pub fn of(object: &DbObject) -> Self {
        Self {
            oid: object.oid,
            schema: object.schema.clone(),
            name: object.name.clone(),
            part: None,
            named: None,
        }
    }

    fn named_url(named: &CatalogName, code: &str) -> String {
        format!("{}/{code}", Self::url(0, &named.schema, &named.name))
    }

    /// The schema, role or other such thing the link names, if it does.
    pub fn named_target(&self) -> Option<CatalogName> {
        Some(CatalogName {
            kind: self.named?,
            schema: self.schema.clone(),
            name: self.name.clone(),
        })
    }

    pub fn parse(url: &str) -> Option<Self> {
        let mut parts = url.strip_prefix(OBJECT_LINK)?.split('/');
        let mut found = Self {
            oid: parts.next()?.parse().ok()?,
            schema: decode(parts.next()?)?,
            name: decode(parts.next()?)?,
            part: None,
            named: None,
        };
        if let Some(code) = parts.next() {
            if let Some((_, kind)) = NAMED_CODES.iter().find(|(c, _)| *c == code) {
                found.named = Some(*kind);
                return parts.next().is_none().then_some(found);
            }
            let (_, kind) = PART_CODES.iter().find(|(c, _)| *c == code)?;
            found.part = Some(Part {
                kind: *kind,
                name: decode(parts.next()?)?,
            });
        }
        parts.next().is_none().then_some(found)
    }

    /// `schema.name`, as messages say it.
    pub fn label(&self) -> String {
        match &self.part {
            Some(part) => format!("{}.{}.{}", self.schema, self.name, part.name),
            None if self.schema.is_empty() => self.name.clone(),
            None => format!("{}.{}", self.schema, self.name),
        }
    }

    /// The object itself, or the only one that has its name now: it may
    /// have been dropped and created again.
    pub fn find<'a>(&self, objects: &'a [DbObject]) -> Option<&'a DbObject> {
        let mut named = objects
            .iter()
            .filter(|o| o.schema == self.schema && o.name == self.name);
        let first = named.next()?;
        if first.oid == self.oid {
            return Some(first);
        }
        match named.find(|o| o.oid == self.oid) {
            Some(same) => Some(same),
            None => (objects
                .iter()
                .filter(|o| o.schema == self.schema && o.name == self.name)
                .count()
                == 1)
                .then_some(first),
        }
    }
}

/// Keeps a name from ending the URL or the markdown link around it.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-' {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.bytes();
    while let Some(byte) = rest.next() {
        if byte == b'%' {
            let hex = [rest.next()?, rest.next()?];
            let hex = std::str::from_utf8(&hex).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).ok()
}

/// Names of the schema in lower case.
pub(super) struct LinkIndex {
    objects: HashMap<String, Vec<Named>>,
    /// Column name to the tables (schema, table) that have it.
    columns: HashMap<String, Vec<Owned>>,
    /// The same for indexes, constraints and triggers.
    parts: HashMap<String, Vec<Owned>>,
    /// Everything else, by name and by `schema.name`, the best one only.
    named: HashMap<String, (usize, String)>,
}

struct Owned {
    /// In lower case, like the key.
    schema: String,
    table: String,
    /// As the database spells it.
    part: Part,
}

impl LinkIndex {
    pub fn new(
        objects: &[DbObject],
        columns: &[CatalogColumn],
        parts: &[CatalogPart],
        names: &[CatalogName],
    ) -> Self {
        let mut index = Self {
            objects: HashMap::new(),
            columns: HashMap::new(),
            parts: HashMap::new(),
            named: HashMap::new(),
        };
        for o in objects {
            index
                .objects
                .entry(o.name.to_lowercase())
                .or_default()
                .push(Named {
                    schema: o.schema.to_lowercase(),
                    url: ObjectRef::url(o.oid, &o.schema, &o.name),
                });
        }
        let owned = |schema: &str, table: &str, name: &str, kind| Owned {
            schema: schema.to_lowercase(),
            table: table.to_lowercase(),
            part: Part {
                kind,
                name: name.to_string(),
            },
        };
        for c in columns {
            index
                .columns
                .entry(c.name.to_lowercase())
                .or_default()
                .push(owned(&c.schema, &c.table, &c.name, ChildKind::Column));
        }
        for p in parts {
            let kind = match p.kind {
                PartKind::Constraint => ChildKind::Constraint,
                PartKind::Index => ChildKind::Index,
                PartKind::Trigger => ChildKind::Trigger,
                PartKind::Policy => ChildKind::Policy,
            };
            index
                .parts
                .entry(p.name.to_lowercase())
                .or_default()
                .push(owned(&p.schema, &p.table, &p.name, kind));
        }
        for n in names {
            let Some(rank) = NAMED_CODES.iter().position(|(_, k)| *k == n.kind) else {
                continue;
            };
            let url = ObjectRef::named_url(n, NAMED_CODES[rank].0);
            let name = n.name.to_lowercase();
            let mut keys = vec![name.clone()];
            if !n.schema.is_empty() {
                keys.push(format!("{}.{name}", n.schema.to_lowercase()));
            }
            for key in keys {
                let best = index
                    .named
                    .entry(key)
                    .or_insert_with(|| (rank, url.clone()));
                if rank < best.0 {
                    *best = (rank, url.clone());
                }
            }
        }
        index
    }

    /// The one object called `name`, in `schema` when given. A name that
    /// could mean two things links to neither.
    fn object(&self, schema: Option<&str>, name: &str) -> Option<&Named> {
        let found = self.objects.get(name)?;
        let mut fits = found
            .iter()
            .filter(|o| schema.is_none_or(|s| o.schema == s));
        let first = fits.next()?;
        // Overloads share their schema: the first of them will do.
        fits.all(|o| o.schema == first.schema).then_some(first)
    }

    fn whole(&self, schema: Option<&str>, name: &str) -> Option<String> {
        self.object(schema, name).map(|o| o.url.clone())
    }

    /// The link to the part `name` that `fits` picks, when every match is on
    /// the same relation.
    fn part(
        &self,
        among: &HashMap<String, Vec<Owned>>,
        name: &str,
        fits: impl Fn(&Owned) -> bool,
    ) -> Option<String> {
        let mut found = among.get(name)?.iter().filter(|o| fits(o));
        let first = found.next()?;
        if found.any(|o| o.schema != first.schema || o.table != first.table) {
            return None;
        }
        let table = self.object(Some(&first.schema), &first.table)?;
        let (code, _) = PART_CODES.iter().find(|(_, k)| *k == first.part.kind)?;
        Some(format!("{}/{code}/{}", table.url, encode(&first.part.name)))
    }

    /// What a code span names: an object, or a part of one. `nearby` are the
    /// tables the same text names.
    fn resolve(&self, span: &str, nearby: &[String]) -> Option<String> {
        if let Some(found) = self.resolve_member(span, nearby) {
            return Some(found);
        }
        let clean = span.trim().replace('"', "").to_lowercase();
        // A name several relations or columns share stays unlinked rather
        // than pointing at, say, a role that happens to share it too.
        let last = clean.rsplit('.').next().unwrap_or_default();
        if self.objects.contains_key(&clean)
            || self.columns.contains_key(last)
            || self.parts.contains_key(last)
        {
            return None;
        }
        self.named.get(&clean).map(|(_, url)| url.clone())
    }

    fn resolve_member(&self, span: &str, nearby: &[String]) -> Option<String> {
        let clean = span.trim().trim_end_matches("()").replace('"', "");
        let clean = clean.to_lowercase();
        if clean.is_empty() || clean.contains(char::is_whitespace) {
            return None;
        }
        let parts: Vec<&str> = clean.split('.').collect();
        let (columns, others) = (&self.columns, &self.parts);
        match parts.as_slice() {
            [name] => self
                .whole(None, name)
                .or_else(|| self.part(others, name, |_| true))
                .or_else(|| self.part(columns, name, |o| nearby.contains(&o.table))),
            [a, b] => self.whole(Some(a), b).or_else(|| {
                // `table.part`, else `schema.index`.
                self.part(columns, b, |o| o.table == *a)
                    .or_else(|| self.part(others, b, |o| o.table == *a))
                    .or_else(|| self.part(others, b, |o| o.schema == *a))
            }),
            [schema, table, name] => {
                let here = |o: &Owned| o.schema == *schema && o.table == *table;
                self.part(columns, name, here)
                    .or_else(|| self.part(others, name, here))
            }
            _ => None,
        }
    }

    /// The link for one name as written, `public.orders` say.
    pub fn target(&self, name: &str) -> Option<String> {
        self.resolve(name, &[])
    }

    /// Each code span of `prose` that names something, with its link.
    pub fn targets(&self, prose: &str) -> Vec<(String, String)> {
        let spans = code_spans(prose);
        if spans.is_empty() || (self.objects.is_empty() && self.named.is_empty()) {
            return Vec::new();
        }
        let nearby: Vec<String> = spans
            .iter()
            .filter_map(|&(from, to)| {
                let name = prose[from + 1..to - 1].to_lowercase();
                let name = name.rsplit('.').next().unwrap_or_default().to_string();
                self.objects.contains_key(&name).then_some(name)
            })
            .collect();
        spans
            .into_iter()
            .filter_map(|(from, to)| {
                let found = self.resolve(&prose[from + 1..to - 1], &nearby)?;
                Some((prose[from..to].to_string(), found))
            })
            .collect()
    }
}

/// Markdown with the code spans that have a target made into links.
pub(super) fn link(prose: &str, targets: &[(String, String)]) -> String {
    if targets.is_empty() {
        return prose.to_string();
    }
    let mut out = String::with_capacity(prose.len() + targets.len() * 48);
    let mut at = 0;
    for (from, to) in code_spans(prose) {
        // Already the text of a link.
        let linked = prose[..from].ends_with('[') && prose[to..].starts_with("](");
        let target = (!linked)
            .then(|| targets.iter().find(|(span, _)| *span == prose[from..to]))
            .flatten();
        out.push_str(&prose[at..from]);
        match target {
            Some((span, url)) => out.push_str(&format!("[{span}]({url})")),
            None => out.push_str(&prose[from..to]),
        }
        at = to;
    }
    out.push_str(&prose[at..]);
    out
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

    fn part(table: &str, name: &str, kind: PartKind) -> CatalogPart {
        CatalogPart {
            schema: "public".into(),
            table: table.into(),
            name: name.into(),
            kind,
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
            &[
                part("orders", "orders_pkey", PartKind::Constraint),
                part("orders", "orders_pkey", PartKind::Index),
                part("orders", "orders_customer_idx", PartKind::Index),
            ],
            &[],
        )
    }

    fn annotate(index: &LinkIndex, prose: &str) -> String {
        link(prose, &index.targets(prose))
    }

    #[test]
    fn a_link_keeps_any_name_and_finds_it_again() {
        let odd = object(9, "Sales (EU)", "a/b%é");
        let url = ObjectRef::url(odd.oid, &odd.schema, &odd.name);
        assert!(!url["nexql://object/".len()..].contains(['(', ')', ' ']));
        let target = ObjectRef::parse(&url).unwrap();
        assert_eq!(target.label(), "Sales (EU).a/b%é");
        assert_eq!(target.find(std::slice::from_ref(&odd)), Some(&odd));
        // Created again under another oid; then gone.
        let again = object(10, "Sales (EU)", "a/b%é");
        assert_eq!(target.find(std::slice::from_ref(&again)), Some(&again));
        assert_eq!(target.find(&[object(9, "public", "a/b%é")]), None);
        for bad in [
            "nexql://object/7",
            "nexql://object/x/a/b",
            "nexql://object/1/a/%zz",
        ] {
            assert_eq!(ObjectRef::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn everything_else_a_text_names_links_too() {
        let named = |kind, schema: &str, name: &str| CatalogName {
            kind,
            schema: schema.into(),
            name: name.into(),
        };
        let names = [
            named(NamedKind::Role, "", "postgres"),
            named(NamedKind::Database, "", "postgres"),
            named(NamedKind::Schema, "", "sales"),
            named(NamedKind::Type, "public", "mood"),
            named(
                NamedKind::Server(ServerObjectKind::Collation),
                "public",
                "nocase",
            ),
            named(NamedKind::Role, "", "orders"),
        ];
        let i = LinkIndex::new(&[object(1, "public", "orders")], &[], &[], &names);
        let target = |span: &str| {
            let url = i.target(span)?;
            ObjectRef::parse(&url)?.named_target()
        };
        assert_eq!(target("sales"), Some(names[2].clone()));
        assert_eq!(target("mood"), Some(names[3].clone()));
        assert_eq!(target("public.mood"), Some(names[3].clone()));
        assert_eq!(target("nocase"), Some(names[4].clone()));
        // Two things share the name: the database, not the role.
        assert_eq!(target("postgres"), Some(names[1].clone()));
        // A relation wins over a role of the same name.
        assert_eq!(target("orders"), None);
        assert!(i.target("orders").is_some());
    }

    #[test]
    fn names_become_links() {
        let i = index();
        for (text, want) in [
            ("see `orders`", "see [`orders`](1/public/orders)"),
            ("`public.orders` é", "[`public.orders`](1/public/orders) é"),
            ("`\"Customers\"`", "[`\"Customers\"`](2/public/Customers)"),
            (
                "`orders.customer_id`",
                "[`orders.customer_id`](1/public/orders/c/customer_id)",
            ),
            (
                "`public.orders.id`",
                "[`public.orders.id`](1/public/orders/c/id)",
            ),
            (
                "`orders_customer_idx`",
                "[`orders_customer_idx`](1/public/orders/i/orders_customer_idx)",
            ),
            (
                "`public.orders_customer_idx`",
                "[`public.orders_customer_idx`](1/public/orders/i/orders_customer_idx)",
            ),
            (
                "`orders.orders_pkey`",
                "[`orders.orders_pkey`](1/public/orders/k/orders_pkey)",
            ),
            (
                "`billing.invoices`",
                "[`billing.invoices`](4/billing/invoices)",
            ),
        ] {
            assert_eq!(annotate(&i, text), want.replace("](", "](nexql://object/"));
        }
    }

    #[test]
    fn a_bare_column_needs_its_table_in_the_text() {
        let i = index();
        assert_eq!(annotate(&i, "`customer_id`"), "`customer_id`");
        assert!(
            annotate(&i, "`orders` by `customer_id`")
                .ends_with("[`customer_id`](nexql://object/1/public/orders/c/customer_id)")
        );
        // Both tables have an id.
        assert!(annotate(&i, "`orders`, `Customers`, `id`").ends_with(", `id`"));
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
            assert_eq!(annotate(&i, text), text);
        }
    }
}
