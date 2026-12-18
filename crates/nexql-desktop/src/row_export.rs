//! Result rows as SQL `INSERT` statements, a GitHub Markdown table, or an
//! HTML table. One streaming writer serves the clipboard (a few rows held in
//! memory), the results panel export (every spilled row) and the table export
//! dialog (rows streamed from the server), so all three write the same text.
//!
//! SQL literals assume `standard_conforming_strings = on`, the default since
//! PostgreSQL 9.1 and what `pg_dump` sets: a backslash in `'...'` is a plain
//! character. A value with a control character (a newline, a tab) is written
//! as `E'...'` instead, so every row stays on one line; that form is read the
//! same way whatever the setting.

use std::io::{self, Write};
use std::path::Path;

use crate::xlsx_export::SheetItem;

/// A text format the rows can be written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowFormat {
    SqlInsert,
    Markdown,
    Html,
}

impl RowFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::SqlInsert => "sql",
            Self::Markdown => "md",
            Self::Html => "html",
        }
    }

    /// The audit log's name for an export in this format.
    pub fn audit_action(self) -> &'static str {
        match self {
            Self::SqlInsert => "export_sql_insert",
            Self::Markdown => "export_markdown",
            Self::Html => "export_html",
        }
    }
}

/// How the rows are written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowExportOptions {
    /// SQL: one `INSERT` per row, else multi-row `INSERT`s.
    pub insert_per_row: bool,
    /// SQL: rows in one multi-row `INSERT`; 0 puts every row in one.
    pub batch_size: usize,
    /// Markdown and HTML: the text a NULL shows as.
    pub null_text: String,
    /// HTML: a whole document with a `<head>`, else the `<table>` alone.
    pub html_document: bool,
}

impl Default for RowExportOptions {
    fn default() -> Self {
        Self {
            insert_per_row: false,
            batch_size: 1000,
            null_text: "NULL".into(),
            html_document: false,
        }
    }
}

/// The INSERT batch sizes the UI offers.
pub const BATCH_SIZES: [usize; 4] = [100, 500, 1000, 0];

/// The target an `INSERT` names when the rows' table is unknown.
pub const DEFAULT_TABLE: &str = "result";

/// Keywords PostgreSQL will not take as a column name without quotes: its
/// reserved words and those it allows only as a function or type name.
const RESERVED: &[&str] = &[
    "all",
    "analyse",
    "analyze",
    "and",
    "any",
    "array",
    "as",
    "asc",
    "asymmetric",
    "authorization",
    "binary",
    "both",
    "case",
    "cast",
    "check",
    "collate",
    "collation",
    "column",
    "concurrently",
    "constraint",
    "create",
    "cross",
    "current_catalog",
    "current_date",
    "current_role",
    "current_schema",
    "current_time",
    "current_timestamp",
    "current_user",
    "default",
    "deferrable",
    "desc",
    "distinct",
    "do",
    "else",
    "end",
    "except",
    "false",
    "fetch",
    "for",
    "foreign",
    "freeze",
    "from",
    "full",
    "grant",
    "group",
    "having",
    "ilike",
    "in",
    "initially",
    "inner",
    "intersect",
    "into",
    "is",
    "isnull",
    "join",
    "lateral",
    "leading",
    "left",
    "like",
    "limit",
    "localtime",
    "localtimestamp",
    "natural",
    "not",
    "notnull",
    "null",
    "offset",
    "on",
    "only",
    "or",
    "order",
    "outer",
    "overlaps",
    "placing",
    "primary",
    "references",
    "returning",
    "right",
    "select",
    "session_user",
    "similar",
    "some",
    "symmetric",
    "system_user",
    "table",
    "tablesample",
    "then",
    "to",
    "trailing",
    "true",
    "union",
    "unique",
    "user",
    "using",
    "variadic",
    "verbose",
    "when",
    "where",
    "window",
    "with",
];

/// `name` as an SQL identifier: bare when PostgreSQL reads it back unchanged
/// (lower case, not reserved), else in double quotes.
pub fn quote_ident(name: &str) -> String {
    let plain = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '$')
        && !RESERVED.contains(&name);
    if plain {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

/// A string literal: `'...'`, or `E'...'` when `value` holds a control
/// character, which is then written as an escape.
pub fn quote_literal(value: &str) -> String {
    if !value.chars().any(char::is_control) {
        return format!("'{}'", value.replace('\'', "''"));
    }
    let mut out = String::with_capacity(value.len() + 4);
    out.push_str("E'");
    for ch in value.chars() {
        match ch {
            '\'' => out.push_str("''"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// A plain decimal or exponent number, safe to write without quotes.
fn is_number(v: &str) -> bool {
    let body = v.strip_prefix('-').unwrap_or(v);
    let (mantissa, exponent) = match body.find(['e', 'E']) {
        Some(i) => (&body[..i], Some(&body[i + 1..])),
        None => (body, None),
    };
    let mut parts = mantissa.splitn(2, '.');
    let whole = parts.next().unwrap_or("");
    let frac = parts.next();
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let mantissa_ok = digits(whole)
        && frac.is_none_or(digits)
        && (!whole.is_empty() || frac.is_some_and(|f| !f.is_empty()));
    let exponent_ok = exponent.is_none_or(|e| {
        let e = e.strip_prefix(['-', '+']).unwrap_or(e);
        !e.is_empty() && digits(e)
    });
    mantissa_ok && exponent_ok
}

/// `value` of PostgreSQL type `pg_type` (blank when unknown) as an SQL
/// literal for an `INSERT`.
pub fn sql_literal(pg_type: &str, value: Option<&str>) -> String {
    let Some(v) = value else {
        return "NULL".into();
    };
    let ty = pg_type.trim().to_ascii_lowercase();
    if let Some(element) = ty.strip_prefix('_') {
        return format!("{}::{element}[]", quote_literal(v));
    }
    if ty.ends_with("[]") {
        return format!("{}::{ty}", quote_literal(v));
    }
    match ty.as_str() {
        "int2" | "int4" | "int8" | "smallint" | "integer" | "bigint" | "oid" | "float4"
        | "float8" | "real" | "double precision" | "numeric" | "decimal"
            if is_number(v) =>
        {
            v.to_string()
        }
        "bool" | "boolean" => match v {
            "t" | "true" | "TRUE" => "TRUE".into(),
            "f" | "false" | "FALSE" => "FALSE".into(),
            other => quote_literal(other),
        },
        "bytea" => format!("{}::bytea", quote_literal(v)),
        "json" | "jsonb" => format!("{}::{ty}", quote_literal(v)),
        _ => quote_literal(v),
    }
}

/// `value` for a Markdown table cell: pipes and backslashes escaped, line
/// breaks as `<br>`.
pub fn markdown_cell(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\|"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("<br>");
            }
            '\n' => out.push_str("<br>"),
            c => out.push(c),
        }
    }
    out
}

/// `value` with every HTML special character escaped.
pub fn html_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn is_numeric_type(pg_type: &str) -> bool {
    matches!(
        pg_type.trim().to_ascii_lowercase().as_str(),
        "int2"
            | "int4"
            | "int8"
            | "smallint"
            | "integer"
            | "bigint"
            | "oid"
            | "float4"
            | "float8"
            | "real"
            | "double precision"
            | "numeric"
            | "decimal"
    )
}

const HTML_STYLE: &str = "table{border-collapse:collapse;font-family:system-ui,sans-serif;font-size:14px}\
th,td{border:1px solid #ccc;padding:4px 8px;text-align:left;vertical-align:top;white-space:pre-wrap}\
th{background:#f3f3f3}td.num{text-align:right}td.null{color:#999;font-style:italic}";

/// Writes rows to `out` as they come: [`RowWriter::columns`] once, then
/// [`RowWriter::row`] per row, then [`RowWriter::finish`].
pub struct RowWriter<W: Write> {
    out: W,
    format: RowFormat,
    options: RowExportOptions,
    /// The `INSERT` target, already quoted.
    table: String,
    types: Vec<String>,
    insert_head: String,
    in_batch: usize,
    rows: u64,
    started: bool,
}

impl<W: Write> RowWriter<W> {
    /// `table` is the quoted (and maybe schema-qualified) `INSERT` target,
    /// and the HTML document's title.
    pub fn new(out: W, format: RowFormat, options: RowExportOptions, table: &str) -> Self {
        Self {
            out,
            format,
            options,
            table: table.to_string(),
            types: Vec::new(),
            insert_head: String::new(),
            in_batch: 0,
            rows: 0,
            started: false,
        }
    }

    /// The column names and their PostgreSQL types (blank where unknown).
    pub fn columns(&mut self, names: &[String], types: &[String]) -> io::Result<()> {
        self.types = (0..names.len())
            .map(|i| types.get(i).cloned().unwrap_or_default())
            .collect();
        self.started = true;
        match self.format {
            RowFormat::SqlInsert => {
                let cols: Vec<String> = names.iter().map(|c| quote_ident(c)).collect();
                self.insert_head =
                    format!("INSERT INTO {} ({}) VALUES", self.table, cols.join(", "));
                Ok(())
            }
            RowFormat::Markdown => {
                let head: Vec<String> = names.iter().map(|c| markdown_cell(c)).collect();
                let rule: Vec<&str> = names.iter().map(|_| "---").collect();
                writeln!(self.out, "| {} |", head.join(" | "))?;
                writeln!(self.out, "| {} |", rule.join(" | "))
            }
            RowFormat::Html => {
                if self.options.html_document {
                    write!(
                        self.out,
                        "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<title>{}</title>\n<style>{HTML_STYLE}</style>\n</head>\n<body>\n",
                        html_escape(&self.table)
                    )?;
                }
                writeln!(self.out, "<table>\n<thead>\n<tr>")?;
                for name in names {
                    writeln!(self.out, "<th>{}</th>", html_escape(name))?;
                }
                writeln!(self.out, "</tr>\n</thead>\n<tbody>")
            }
        }
    }

    /// One row, a value per column (`None` is NULL).
    pub fn row(&mut self, values: &[Option<String>]) -> io::Result<()> {
        self.rows += 1;
        let ty = |c: usize| self.types.get(c).map(String::as_str).unwrap_or("");
        match self.format {
            RowFormat::SqlInsert => {
                let list: Vec<String> = values
                    .iter()
                    .enumerate()
                    .map(|(c, v)| sql_literal(ty(c), v.as_deref()))
                    .collect();
                let tuple = format!("({})", list.join(", "));
                if self.options.insert_per_row {
                    return writeln!(self.out, "{} {tuple};", self.insert_head);
                }
                if self.in_batch == 0 {
                    write!(self.out, "{}\n  {tuple}", self.insert_head)?;
                } else {
                    write!(self.out, ",\n  {tuple}")?;
                }
                self.in_batch += 1;
                if self.options.batch_size > 0 && self.in_batch >= self.options.batch_size {
                    self.in_batch = 0;
                    self.out.write_all(b";\n")?;
                }
                Ok(())
            }
            RowFormat::Markdown => {
                let cells: Vec<String> = values
                    .iter()
                    .map(|v| match v {
                        Some(v) => markdown_cell(v),
                        None => markdown_cell(&self.options.null_text),
                    })
                    .collect();
                writeln!(self.out, "| {} |", cells.join(" | "))
            }
            RowFormat::Html => {
                self.out.write_all(b"<tr>")?;
                for (c, v) in values.iter().enumerate() {
                    match v {
                        Some(v) if is_numeric_type(ty(c)) => {
                            write!(self.out, "<td class=\"num\">{}</td>", html_escape(v))?
                        }
                        Some(v) => write!(self.out, "<td>{}</td>", html_escape(v))?,
                        None => write!(
                            self.out,
                            "<td class=\"null\">{}</td>",
                            html_escape(&self.options.null_text)
                        )?,
                    }
                }
                self.out.write_all(b"</tr>\n")
            }
        }
    }

    /// Closes what is open and hands back the output and the rows written.
    pub fn finish(mut self) -> io::Result<(W, u64)> {
        match self.format {
            RowFormat::SqlInsert => {
                if self.in_batch > 0 {
                    self.out.write_all(b";\n")?;
                }
            }
            RowFormat::Markdown => {}
            RowFormat::Html => {
                if self.started {
                    self.out.write_all(b"</tbody>\n</table>\n")?;
                    if self.options.html_document {
                        self.out.write_all(b"</body>\n</html>\n")?;
                    }
                }
            }
        }
        self.out.flush()?;
        Ok((self.out, self.rows))
    }
}

/// `rows` as text in `format`. SQL with no rows is empty.
pub fn render(
    format: RowFormat,
    options: &RowExportOptions,
    table: &str,
    columns: &[String],
    types: &[String],
    rows: &[&Vec<Option<String>>],
) -> String {
    if format == RowFormat::SqlInsert && rows.is_empty() {
        return String::new();
    }
    let run = || -> io::Result<Vec<u8>> {
        let mut writer = RowWriter::new(Vec::new(), format, options.clone(), table);
        writer.columns(columns, types)?;
        for row in rows {
            writer.row(row)?;
        }
        Ok(writer.finish()?.0)
    };
    // Writing to memory cannot fail.
    String::from_utf8(run().unwrap_or_default()).unwrap_or_default()
}

/// A new file only its owner can read, for exported rows.
pub fn create_private(path: &Path) -> io::Result<io::BufWriter<std::fs::File>> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    Ok(io::BufWriter::new(options.open(path)?))
}

/// Writes the rows `next` yields to `path` (through a `.nexql-part` file, so
/// a failed export leaves nothing behind). Returns the rows written.
pub fn write_file(
    path: &Path,
    format: RowFormat,
    options: &RowExportOptions,
    table: &str,
    mut next: impl FnMut() -> Option<SheetItem>,
) -> Result<u64, String> {
    let part = path.with_extension("nexql-part");
    let mut run = || -> Result<u64, String> {
        let file = create_private(&part)
            .map_err(|e| format!("could not create {}: {e}", part.display()))?;
        let mut writer = RowWriter::new(file, format, options.clone(), table);
        let mut ended = false;
        while let Some(item) = next() {
            match item {
                SheetItem::Columns(schema) => {
                    let names: Vec<String> = schema.iter().map(|c| c.name.clone()).collect();
                    let types: Vec<String> = schema.iter().map(|c| c.pg_type.clone()).collect();
                    writer.columns(&names, &types).map_err(|e| e.to_string())?;
                }
                SheetItem::Rows(rows) => {
                    for row in &rows {
                        writer.row(row).map_err(|e| e.to_string())?;
                    }
                }
                SheetItem::End => {
                    ended = true;
                    break;
                }
            }
        }
        if !ended {
            return Err("the export stopped before its last row".into());
        }
        let (_, rows) = writer.finish().map_err(|e| e.to_string())?;
        std::fs::rename(&part, path).map_err(|e| e.to_string())?;
        Ok(rows)
    };
    let res = run();
    if res.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(values: &[&[Option<&str>]]) -> Vec<Vec<Option<String>>> {
        values
            .iter()
            .map(|r| r.iter().map(|v| v.map(str::to_string)).collect())
            .collect()
    }

    fn text(
        format: RowFormat,
        options: &RowExportOptions,
        columns: &[&str],
        types: &[&str],
        data: &[&[Option<&str>]],
    ) -> String {
        let columns: Vec<String> = columns.iter().map(|c| c.to_string()).collect();
        let types: Vec<String> = types.iter().map(|c| c.to_string()).collect();
        let data = rows(data);
        let refs: Vec<&Vec<Option<String>>> = data.iter().collect();
        render(format, options, "public.t", &columns, &types, &refs)
    }

    #[test]
    fn identifiers_are_quoted_only_when_they_must_be() {
        assert_eq!(quote_ident("id"), "id");
        assert_eq!(quote_ident("_x1$"), "_x1$");
        assert_eq!(quote_ident("Mixed"), "\"Mixed\"");
        assert_eq!(quote_ident("user"), "\"user\"");
        assert_eq!(quote_ident("select"), "\"select\"");
        assert_eq!(quote_ident("left"), "\"left\"");
        // Not reserved for column names.
        assert_eq!(quote_ident("name"), "name");
        assert_eq!(quote_ident("a b"), "\"a b\"");
        assert_eq!(quote_ident("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(quote_ident("1st"), "\"1st\"");
        assert_eq!(quote_ident(""), "\"\"");
        assert_eq!(quote_ident("café"), "\"café\"");
    }

    #[test]
    fn literals_escape_quotes_and_use_e_strings_only_for_control_characters() {
        assert_eq!(quote_literal("it's"), "'it''s'");
        // standard_conforming_strings: a backslash is a plain character.
        assert_eq!(quote_literal(r"C:\dir"), r"'C:\dir'");
        assert_eq!(quote_literal("a\nb"), r"E'a\nb'");
        assert_eq!(quote_literal("a\\b\r\n\t'"), r"E'a\\b\r\n\t'''");
        assert_eq!(quote_literal("x\u{1}"), r"E'x\u0001'");
        assert_eq!(quote_literal("Grüße 👋"), "'Grüße 👋'");
        assert_eq!(quote_literal(""), "''");
    }

    #[test]
    fn values_are_written_by_type() {
        assert_eq!(sql_literal("int4", None), "NULL");
        assert_eq!(sql_literal("text", None), "NULL");
        assert_eq!(sql_literal("int8", Some("-42")), "-42");
        assert_eq!(sql_literal("numeric", Some("3.14")), "3.14");
        assert_eq!(sql_literal("float8", Some("1e-05")), "1e-05");
        assert_eq!(sql_literal("float8", Some("NaN")), "'NaN'");
        assert_eq!(sql_literal("float8", Some("-Infinity")), "'-Infinity'");
        assert_eq!(sql_literal("numeric", Some("1.")), "1.");
        assert_eq!(sql_literal("int4", Some("1-2")), "'1-2'");
        assert_eq!(sql_literal("bool", Some("t")), "TRUE");
        assert_eq!(sql_literal("boolean", Some("false")), "FALSE");
        assert_eq!(sql_literal("text", Some("t")), "'t'");
        assert_eq!(sql_literal("text", Some("42")), "'42'");
        assert_eq!(sql_literal("bytea", Some(r"\x00ff")), r"'\x00ff'::bytea");
        assert_eq!(
            sql_literal("jsonb", Some(r#"{"a": "it's", "b": [1, null]}"#)),
            r#"'{"a": "it''s", "b": [1, null]}'::jsonb"#
        );
        assert_eq!(sql_literal("json", Some("[1]")), "'[1]'::json");
        assert_eq!(
            sql_literal("_int4", Some("{1,2,NULL}")),
            "'{1,2,NULL}'::int4[]"
        );
        assert_eq!(
            sql_literal("_text", Some(r#"{"a b","c\"d"}"#)),
            r#"'{"a b","c\"d"}'::text[]"#
        );
        assert_eq!(
            sql_literal("uuid", Some("00000000-0000-0000-0000-000000000000")),
            "'00000000-0000-0000-0000-000000000000'"
        );
        // Unknown types are quoted.
        assert_eq!(sql_literal("", Some("7")), "'7'");
    }

    #[test]
    fn inserts_name_quoted_columns_and_split_into_batches() {
        let options = RowExportOptions {
            batch_size: 2,
            ..Default::default()
        };
        let data: &[&[Option<&str>]] = &[
            &[Some("1"), Some("a'b")],
            &[Some("2"), None],
            &[Some("3"), Some("x\ny")],
        ];
        assert_eq!(
            text(
                RowFormat::SqlInsert,
                &options,
                &["id", "User Name"],
                &["int4", "text"],
                data
            ),
            "INSERT INTO public.t (id, \"User Name\") VALUES\n  (1, 'a''b'),\n  (2, NULL);\n\
             INSERT INTO public.t (id, \"User Name\") VALUES\n  (3, E'x\\ny');\n"
        );
        let per_row = RowExportOptions {
            insert_per_row: true,
            ..Default::default()
        };
        assert_eq!(
            text(
                RowFormat::SqlInsert,
                &per_row,
                &["id", "order"],
                &["int4", "bool"],
                &[&[Some("1"), Some("t")], &[Some("2"), None],]
            ),
            "INSERT INTO public.t (id, \"order\") VALUES (1, TRUE);\n\
             INSERT INTO public.t (id, \"order\") VALUES (2, NULL);\n"
        );
        // A batch that ends on the last row is closed once.
        let exact = text(
            RowFormat::SqlInsert,
            &options,
            &["id"],
            &["int4"],
            &[&[Some("1")], &[Some("2")]],
        );
        assert_eq!(exact, "INSERT INTO public.t (id) VALUES\n  (1),\n  (2);\n");
        // Unlimited batch: one statement.
        let all = RowExportOptions {
            batch_size: 0,
            ..Default::default()
        };
        let one = text(
            RowFormat::SqlInsert,
            &all,
            &["id"],
            &["int4"],
            &[&[Some("1")], &[Some("2")], &[Some("3")]],
        );
        assert_eq!(one.matches("INSERT").count(), 1);
        assert_eq!(
            text(RowFormat::SqlInsert, &all, &["id"], &["int4"], &[]),
            ""
        );
    }

    #[test]
    fn markdown_escapes_pipes_backslashes_and_line_breaks() {
        let options = RowExportOptions::default();
        let md = text(
            RowFormat::Markdown,
            &options,
            &["a|b", "note"],
            &["text", "text"],
            &[
                &[Some(r"x|y\z"), Some("one\r\ntwo\nthree")],
                &[None, Some("<b>&ü")],
            ],
        );
        assert_eq!(
            md,
            "| a\\|b | note |\n| --- | --- |\n| x\\|y\\\\z | one<br>two<br>three |\n| NULL | <b>&ü |\n"
        );
        let blank = RowExportOptions {
            null_text: String::new(),
            ..Default::default()
        };
        assert_eq!(
            text(RowFormat::Markdown, &blank, &["a"], &[""], &[&[None]]),
            "| a |\n| --- |\n|  |\n"
        );
    }

    #[test]
    fn html_escapes_everything_and_can_be_a_document() {
        let options = RowExportOptions::default();
        let html = text(
            RowFormat::Html,
            &options,
            &["<id>", "note"],
            &["int4", "text"],
            &[&[Some("1"), Some("a<b & \"c\" 'd' >")], &[Some("2"), None]],
        );
        assert_eq!(
            html,
            "<table>\n<thead>\n<tr>\n<th>&lt;id&gt;</th>\n<th>note</th>\n</tr>\n</thead>\n<tbody>\n\
             <tr><td class=\"num\">1</td><td>a&lt;b &amp; &quot;c&quot; &#39;d&#39; &gt;</td></tr>\n\
             <tr><td class=\"num\">2</td><td class=\"null\">NULL</td></tr>\n\
             </tbody>\n</table>\n"
        );
        let doc = text(
            RowFormat::Html,
            &RowExportOptions {
                html_document: true,
                ..Default::default()
            },
            &["a"],
            &["text"],
            &[&[Some("ü")]],
        );
        assert!(doc.starts_with("<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">"));
        assert!(doc.contains("<title>public.t</title>"));
        assert!(doc.contains("<td>ü</td>"));
        assert!(doc.ends_with("</table>\n</body>\n</html>\n"));
    }

    #[test]
    fn files_are_private_and_need_an_end() {
        use nexql_desktop_engine::ColumnSchema;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rows.sql");
        let mut items = vec![
            SheetItem::Columns(vec![
                ColumnSchema::new("id", "int4"),
                ColumnSchema::new("data", "bytea"),
            ]),
            SheetItem::Rows(rows(&[&[Some("1"), Some(r"\xdead")]])),
            SheetItem::Rows(rows(&[&[Some("2"), None]])),
            SheetItem::End,
        ]
        .into_iter();
        let n = write_file(
            &path,
            RowFormat::SqlInsert,
            &RowExportOptions::default(),
            "t",
            || items.next(),
        )
        .unwrap();
        assert_eq!(n, 2);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "INSERT INTO t (id, data) VALUES\n  (1, '\\xdead'::bytea),\n  (2, NULL);\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = path.metadata().unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        // A stream cut short leaves no file.
        let cut = dir.path().join("cut.md");
        let mut short = vec![SheetItem::Columns(vec![])].into_iter();
        assert!(
            write_file(
                &cut,
                RowFormat::Markdown,
                &RowExportOptions::default(),
                "t",
                || short.next()
            )
            .is_err()
        );
        assert!(!cut.exists());
        assert!(!cut.with_extension("nexql-part").exists());
    }
}
