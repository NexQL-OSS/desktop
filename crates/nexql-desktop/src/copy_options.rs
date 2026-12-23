//! `COPY` statements for the import and export dialog: a format, its
//! options, a subset of columns and, for an export, a row filter. Every value
//! is quoted or checked here, and the statement is parsed before it is used.

use nexql_desktop_engine::catalog::quote_literal;

use crate::ddl::{expression, name, optional};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CopyFormat {
    #[default]
    Csv,
    Text,
    Binary,
    Xlsx,
    Json,
    /// Written here from streamed rows, not by `COPY`.
    SqlInsert,
    Markdown,
    Html,
}

impl CopyFormat {
    pub const EXPORT_ALL: [CopyFormat; 7] = [
        CopyFormat::Csv,
        CopyFormat::Text,
        CopyFormat::Binary,
        CopyFormat::Xlsx,
        CopyFormat::SqlInsert,
        CopyFormat::Markdown,
        CopyFormat::Html,
    ];
    pub const IMPORT_ALL: [CopyFormat; 5] = [
        CopyFormat::Csv,
        CopyFormat::Text,
        CopyFormat::Binary,
        CopyFormat::Xlsx,
        CopyFormat::Json,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Text => "Text",
            Self::Binary => "Binary",
            Self::Xlsx => "Excel (.xlsx)",
            Self::Json => "JSON",
            Self::SqlInsert => "SQL INSERT",
            Self::Markdown => "Markdown",
            Self::Html => "HTML",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Text => "txt",
            Self::Binary => "bin",
            Self::Xlsx => "xlsx",
            Self::Json => "json",
            Self::SqlInsert => "sql",
            Self::Markdown => "md",
            Self::Html => "html",
        }
    }

    pub fn is_structured(self) -> bool {
        matches!(self, Self::Xlsx | Self::Json)
    }

    /// The text format rows are written in on this machine, for the formats
    /// `COPY` has no form of.
    pub fn row_format(self) -> Option<crate::row_export::RowFormat> {
        use crate::row_export::RowFormat;
        match self {
            Self::SqlInsert => Some(RowFormat::SqlInsert),
            Self::Markdown => Some(RowFormat::Markdown),
            Self::Html => Some(RowFormat::Html),
            _ => None,
        }
    }

    /// Exported by reading rows with `SELECT`, not by `COPY ... TO`.
    pub fn is_client_rendered(self) -> bool {
        self == Self::Xlsx || self.row_format().is_some()
    }

    fn sql(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Text => "text",
            Self::Binary => "binary",
            Self::Xlsx | Self::Json | Self::SqlInsert | Self::Markdown | Self::Html => "text",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyOptions {
    pub format: CopyFormat,
    /// A first line of column names (CSV only).
    pub header: bool,
    /// One character; blank for the format's own (comma, or tab for text).
    pub delimiter: String,
    /// CSV only; blank for `"`.
    pub quote: String,
    /// CSV only; blank for the quote character.
    pub escape: String,
    /// The text that stands for NULL; blank for the format's own.
    pub null: String,
    /// Such as `UTF8` or `LATIN1`; blank for the client's.
    pub encoding: String,
    /// Blank for every column, in table order.
    pub columns: Vec<String>,
    /// Export only: rows to keep, e.g. `created_at > now() - interval '1 day'`.
    pub filter: String,
}

impl Default for CopyOptions {
    fn default() -> Self {
        Self {
            format: CopyFormat::Csv,
            header: true,
            delimiter: String::new(),
            quote: String::new(),
            escape: String::new(),
            null: String::new(),
            encoding: String::new(),
            columns: Vec::new(),
            filter: String::new(),
        }
    }
}

fn one_char(field: &str, raw: &str) -> Result<Option<String>, String> {
    // Not trimmed: a space or a tab is a fair delimiter.
    if raw.is_empty() {
        return Ok(None);
    }
    let raw = if raw == "\\t" { "\t" } else { raw };
    let mut chars = raw.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii() && c != '\n' && c != '\r' && c != '\\' => {
            Ok(Some(quote_literal(raw)))
        }
        _ => Err(format!("{field} is one character, e.g. , or ; or \\t.")),
    }
}

impl CopyOptions {
    /// The `WITH (...)` list.
    fn with(&self) -> Result<String, String> {
        let mut list = vec![format!("FORMAT {}", self.format.sql())];
        let csv = self.format == CopyFormat::Csv;
        let binary = self.format == CopyFormat::Binary;
        if self.header {
            if !csv {
                return Err("A header line needs the CSV format.".into());
            }
            list.push("HEADER true".into());
        }
        let delimiter = one_char("Delimiter", &self.delimiter)?;
        let quote = one_char("Quote", &self.quote)?;
        let escape = one_char("Escape", &self.escape)?;
        if binary && (delimiter.is_some() || !self.null.is_empty()) {
            return Err("Binary has no delimiter or NULL text.".into());
        }
        if !csv && (quote.is_some() || escape.is_some()) {
            return Err("Quote and escape characters are for CSV only.".into());
        }
        if let Some(d) = delimiter {
            list.push(format!("DELIMITER {d}"));
        }
        if !self.null.is_empty() {
            list.push(format!("NULL {}", quote_literal(&self.null)));
        }
        if let Some(q) = quote {
            list.push(format!("QUOTE {q}"));
        }
        if let Some(e) = escape {
            list.push(format!("ESCAPE {e}"));
        }
        if let Some(enc) = optional(&self.encoding) {
            if !enc
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return Err(format!("\"{enc}\" is not an encoding name, e.g. UTF8."));
            }
            list.push(format!(
                "ENCODING {}",
                quote_literal(&enc.to_ascii_uppercase())
            ));
        }
        Ok(list.join(", "))
    }

    fn column_list(&self) -> Result<Vec<String>, String> {
        self.columns
            .iter()
            .filter(|c| !c.trim().is_empty())
            .map(|c| name("Column", c))
            .collect()
    }

    /// The single-character delimiter files are split on: comma for CSV,
    /// tab for text.
    pub fn split_char(&self) -> char {
        match self.delimiter.as_str() {
            "\\t" => '\t',
            d if d.chars().count() == 1 => d.chars().next().unwrap_or(','),
            _ if self.format == CopyFormat::Text => '\t',
            _ => ',',
        }
    }
}

fn parsed(sql: String) -> Result<String, String> {
    pg_query::parse(&sql, 0).map_err(|e| format!("The COPY statement does not parse: {e}"))?;
    Ok(sql)
}

/// `SELECT cols FROM table [WHERE filter]` for non-COPY exports (such as Excel).
pub fn select_sql(table: &str, options: &CopyOptions) -> Result<String, String> {
    let columns = options.column_list()?;
    let select = if columns.is_empty() {
        "*".to_string()
    } else {
        columns.join(", ")
    };
    let mut query = format!("SELECT {select} FROM {table}");
    if let Some(filter) = optional(&options.filter) {
        query.push_str(&format!(" WHERE {}", expression("Filter", filter)?));
    }
    parsed(query)
}

/// `COPY (SELECT ...) TO STDOUT`, for the qualified, quoted `table`.
pub fn export_sql(table: &str, options: &CopyOptions) -> Result<String, String> {
    if options.format.is_client_rendered() {
        return select_sql(table, options);
    }
    if options.format == CopyFormat::Json {
        return Err("JSON export is available from the result toolbar.".into());
    }
    let query = select_sql(table, options)?;
    parsed(format!(
        "COPY ({query}) TO STDOUT WITH ({})",
        options.with()?
    ))
}

/// `COPY table (columns) FROM STDIN`. With a header, `header` holds the
/// file's first line, and its names decide the columns, so a reordered file
/// cannot put values in the wrong place.
pub fn import_sql(
    table: &str,
    options: &CopyOptions,
    header: Option<&str>,
) -> Result<String, String> {
    if optional(&options.filter).is_some() {
        return Err("A filter applies to exports only.".into());
    }
    let mut columns = options.column_list()?;
    if options.header {
        let line = header.ok_or("The file is empty.")?;
        let names = parse_header(line, options.split_char())
            .ok_or("The first line must list the column names.")?;
        let from_file: Vec<String> = names
            .iter()
            .map(|n| name("Column in the file", n))
            .collect::<Result<_, _>>()?;
        if !columns.is_empty() && columns != from_file {
            return Err("The file's header names other columns than the ones picked.".into());
        }
        columns = from_file;
    }
    let list = if columns.is_empty() {
        String::new()
    } else {
        format!(" ({})", columns.join(", "))
    };
    parsed(format!(
        "COPY {table}{list} FROM STDIN WITH ({})",
        options.with()?
    ))
}

/// The column names on the first line of a delimited file, with CSV quoting.
pub fn parse_header(line: &str, delimiter: char) -> Option<Vec<String>> {
    let line = line
        .trim_start_matches('\u{feff}')
        .trim_end_matches(['\r', '\n']);
    let mut names = vec![String::new()];
    let mut chars = line.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                names.last_mut()?.push('"');
            }
            '"' => quoted = !quoted,
            c if c == delimiter && !quoted => names.push(String::new()),
            c => names.last_mut()?.push(c),
        }
    }
    (!quoted && names.iter().all(|n| !n.is_empty())).then_some(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_name_columns_filter_rows_and_quote_options() {
        let sql = export_sql(
            "public.orders",
            &CopyOptions {
                delimiter: ";".into(),
                null: "\\N".into(),
                encoding: "latin1".into(),
                columns: vec!["id".into(), "Status".into()],
                filter: "total > 10".into(),
                quote: "'".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            sql,
            "COPY (SELECT id, \"Status\" FROM public.orders WHERE total > 10) TO STDOUT \
             WITH (FORMAT csv, HEADER true, DELIMITER ';', NULL E'\\\\N', QUOTE '''', ENCODING 'LATIN1')"
        );
        let tab = export_sql(
            "t",
            &CopyOptions {
                format: CopyFormat::Text,
                header: false,
                delimiter: "\\t".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(tab.contains("DELIMITER '\t'"), "{tab}");
    }

    #[test]
    fn options_that_do_not_fit_the_format_are_refused() {
        let bad = [
            CopyOptions {
                format: CopyFormat::Binary,
                ..Default::default()
            },
            CopyOptions {
                format: CopyFormat::Text,
                header: false,
                quote: "'".into(),
                ..Default::default()
            },
            CopyOptions {
                delimiter: ";;".into(),
                ..Default::default()
            },
            CopyOptions {
                encoding: "UTF8'); DROP".into(),
                ..Default::default()
            },
            CopyOptions {
                filter: "1; DROP TABLE t".into(),
                ..Default::default()
            },
        ];
        for options in bad {
            assert!(export_sql("t", &options).is_err(), "{options:?}");
        }
        let binary = CopyOptions {
            format: CopyFormat::Binary,
            header: false,
            ..Default::default()
        };
        assert_eq!(
            export_sql("t", &binary).unwrap(),
            "COPY (SELECT * FROM t) TO STDOUT WITH (FORMAT binary)"
        );
    }

    #[test]
    fn imports_take_their_columns_from_the_header() {
        let options = CopyOptions {
            delimiter: ";".into(),
            ..Default::default()
        };
        assert_eq!(
            import_sql("public.t", &options, Some("\u{feff}id;\"last; first\"\r\n")).unwrap(),
            "COPY public.t (id, \"last; first\") FROM STDIN WITH (FORMAT csv, HEADER true, DELIMITER ';')"
        );
        assert!(import_sql("t", &options, Some("id;;name")).is_err());
        assert!(import_sql("t", &options, None).is_err());
        let picked = CopyOptions {
            columns: vec!["name".into()],
            ..Default::default()
        };
        assert!(import_sql("t", &picked, Some("id,name")).is_err());
        let no_header = CopyOptions {
            header: false,
            columns: vec!["id".into()],
            ..Default::default()
        };
        assert_eq!(
            import_sql("t", &no_header, None).unwrap(),
            "COPY t (id) FROM STDIN WITH (FORMAT csv)"
        );
        assert!(
            import_sql(
                "t",
                &CopyOptions {
                    filter: "x".into(),
                    ..Default::default()
                },
                Some("id")
            )
            .is_err()
        );
    }

    #[test]
    fn row_formats_export_by_select() {
        for format in [
            CopyFormat::SqlInsert,
            CopyFormat::Markdown,
            CopyFormat::Html,
        ] {
            assert!(CopyFormat::EXPORT_ALL.contains(&format));
            assert!(!CopyFormat::IMPORT_ALL.contains(&format));
            assert!(format.is_client_rendered() && !format.is_structured());
            let options = CopyOptions {
                format,
                header: false,
                columns: vec!["id".into()],
                filter: "id > 1".into(),
                ..Default::default()
            };
            assert_eq!(
                export_sql("public.t", &options).unwrap(),
                "SELECT id FROM public.t WHERE id > 1"
            );
        }
        assert_eq!(CopyFormat::Html.extension(), "html");
        assert_eq!(CopyFormat::Csv.row_format(), None);
    }

    #[test]
    fn headers_keep_quoted_delimiters_and_quotes() {
        assert_eq!(
            parse_header("\u{feff}id,\"last, first\",\"say \"\"hi\"\"\"\r\n", ',').unwrap(),
            ["id", "last, first", "say \"hi\""]
        );
        assert_eq!(parse_header("id,,name", ','), None);
        assert_eq!(parse_header("\"open", ','), None);
        assert_eq!(parse_header("", ','), None);
        assert_eq!(parse_header("a\tb", '\t').unwrap(), ["a", "b"]);
    }
}
