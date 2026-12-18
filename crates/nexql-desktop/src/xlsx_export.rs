//! Writes rows into an `.xlsx` file as they arrive, one worksheet, with
//! memory for a single row.
//!
//! Excel keeps numbers as doubles and shows 15 digits of them, so a value
//! that does not fit stays text. Text is always written as text, never as a
//! formula, whatever it starts with.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write as _};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use chrono::{Datelike as _, NaiveDate, NaiveDateTime};
use nexql_desktop_engine::ColumnSchema;
use rust_xlsxwriter::{Format, Workbook, Worksheet, XlsxError};

/// Rows a worksheet holds, less the one with the column names.
pub const MAX_ROWS: u64 = 1_048_576 - 1;
/// Characters (UTF-16 units) a cell holds.
pub const MAX_CELL: usize = 32_767;
/// Significant digits a number keeps in Excel.
const MAX_DIGITS: usize = 15;

pub type Row = Vec<Option<String>>;

/// What the writer is fed, in this order.
#[derive(Debug)]
pub enum SheetItem {
    Columns(Vec<ColumnSchema>),
    Rows(Vec<Row>),
    /// Everything was sent. Without it the file is thrown away.
    End,
}

/// One value as Excel gets it.
#[derive(Debug, Clone, PartialEq)]
enum Cell<'a> {
    Number(f64),
    Bool(bool),
    Date(NaiveDate),
    /// With the UTC offset the server printed, or blank.
    DateTime(NaiveDateTime, &'a str),
    Text(&'a str),
}

/// The digits that count in a plain decimal, or `None` when `text` is not
/// one (`NaN`, `Infinity`, an exponent).
fn significant_digits(text: &str) -> Option<usize> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let plain = digits.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && digits.bytes().any(|b| b.is_ascii_digit());
    plain.then(|| {
        digits
            .bytes()
            .filter(u8::is_ascii_digit)
            .skip_while(|b| *b == b'0')
            .count()
    })
}

/// Excel counts days from 1900 and thinks that year was a leap year, so only
/// later dates read the same everywhere.
fn excel_year(year: i32) -> bool {
    (1901..=9999).contains(&year)
}

/// `2026-01-02 03:04:05.678+05:30` as a time and its offset.
fn timestamp(text: &str) -> Option<(NaiveDateTime, &str)> {
    let time = text.find([' ', 'T'])? + 1;
    let split = text
        .get(time..)?
        .find(['+', '-', 'Z'])
        .map_or(text.len(), |at| time + at);
    let (stamp, offset) = text.split_at(split);
    let parsed = NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(stamp, "%Y-%m-%dT%H:%M:%S%.f"))
        .ok()?;
    let offset_ok = offset
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b':' | b'Z'));
    (offset_ok && excel_year(parsed.year())).then_some((parsed, offset))
}

fn cell<'a>(pg_type: &str, text: &'a str) -> Cell<'a> {
    let typed = match pg_type {
        "bool" => match text {
            "t" | "true" => Some(Cell::Bool(true)),
            "f" | "false" => Some(Cell::Bool(false)),
            _ => None,
        },
        "int2" | "int4" | "int8" | "oid" | "numeric" => significant_digits(text)
            .filter(|digits| *digits <= MAX_DIGITS)
            .and_then(|_| text.parse().ok())
            .map(Cell::Number),
        // Doubles already, so nothing is lost.
        "float4" | "float8" => text
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(Cell::Number),
        "date" => NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .ok()
            .filter(|d| excel_year(d.year()))
            .map(Cell::Date),
        "timestamp" | "timestamptz" => {
            timestamp(text).map(|(stamp, offset)| Cell::DateTime(stamp, offset))
        }
        _ => None,
    };
    typed.unwrap_or(Cell::Text(text))
}

/// A worksheet name Excel accepts: 31 characters, without `[]:*?/\`.
fn sheet_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if "[]:*?/\\'".contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .take(31)
        .collect();
    if clean.trim().is_empty() || clean.eq_ignore_ascii_case("history") {
        "Sheet1".into()
    } else {
        clean
    }
}

/// The number formats of one file. A workbook holds few, and the offsets in a
/// column of times are few too.
struct Formats {
    head: Format,
    date: Format,
    stamps: Vec<(String, Format)>,
}

impl Formats {
    fn stamp(&mut self, offset: &str) -> &Format {
        let at = match self.stamps.iter().position(|(o, _)| o == offset) {
            Some(at) => at,
            None => {
                // The offset is shown but is not part of the value.
                let suffix = if offset.is_empty() {
                    String::new()
                } else {
                    format!("\"{offset}\"")
                };
                let format =
                    Format::new().set_num_format(format!("yyyy-mm-dd hh:mm:ss.000{suffix}"));
                self.stamps.push((offset.to_string(), format));
                self.stamps.len() - 1
            }
        };
        &self.stamps[at].1
    }
}

fn excel(err: XlsxError) -> String {
    format!("the Excel file could not be written: {err}")
}

fn too_long(row: u64, column: &str, text: &str) -> Option<String> {
    let units = text.encode_utf16().count();
    (units > MAX_CELL).then(|| {
        format!(
            "row {row}, column \"{column}\" has {units} characters and an Excel cell holds \
             {MAX_CELL}. Leave that column out, or export as CSV"
        )
    })
}

fn write_row(
    sheet: &mut Worksheet,
    formats: &mut Formats,
    columns: &[ColumnSchema],
    number: u64,
    row: &Row,
) -> Result<(), String> {
    if number > MAX_ROWS {
        return Err(format!(
            "an Excel sheet holds {MAX_ROWS} rows and a line of column names, and there are \
             more. Export as CSV, or filter the rows"
        ));
    }
    // The names are on line 0.
    let at = u32::try_from(number).map_err(|e| e.to_string())?;
    for (c, (value, column)) in row.iter().zip(columns).enumerate() {
        // NULL is a blank cell.
        let Some(text) = value else { continue };
        let c = u16::try_from(c).map_err(|_| "too many columns for Excel".to_string())?;
        match cell(&column.pg_type, text) {
            Cell::Number(n) => sheet.write_number(at, c, n),
            Cell::Bool(b) => sheet.write_boolean(at, c, b),
            Cell::Date(d) => sheet.write_datetime_with_format(at, c, d, &formats.date),
            Cell::DateTime(d, offset) => {
                sheet.write_datetime_with_format(at, c, d, formats.stamp(offset))
            }
            Cell::Text(text) => {
                if let Some(why) = too_long(number, &column.name, text) {
                    return Err(why);
                }
                sheet.write_string(at, c, text)
            }
        }
        .map_err(excel)?;
    }
    Ok(())
}

fn fill(
    file: File,
    sheet: &str,
    temp_dir: &Path,
    mut next: impl FnMut() -> Option<SheetItem>,
) -> Result<u64, String> {
    let mut workbook = Workbook::new();
    workbook.set_tempdir(temp_dir).map_err(excel)?;
    let mut rows = 0u64;
    {
        let page = workbook
            .add_worksheet_with_constant_memory()
            .map_err(excel)?;
        page.set_name(sheet_name(sheet)).map_err(excel)?;
        let mut formats = Formats {
            head: Format::new().set_bold(),
            date: Format::new().set_num_format("yyyy-mm-dd"),
            stamps: Vec::new(),
        };
        let mut columns = Vec::new();
        loop {
            match next() {
                Some(SheetItem::Columns(schema)) => {
                    for (c, column) in schema.iter().enumerate() {
                        let c = u16::try_from(c)
                            .map_err(|_| "too many columns for Excel".to_string())?;
                        let width = match column.pg_type.as_str() {
                            "timestamp" | "timestamptz" => 28.0,
                            "date" => 12.0,
                            _ => (column.name.chars().count() as f64 + 4.0).clamp(10.0, 40.0),
                        };
                        page.set_column_width(c, width).map_err(excel)?;
                        page.write_string_with_format(0, c, column.name.as_str(), &formats.head)
                            .map_err(excel)?;
                    }
                    columns = schema;
                }
                Some(SheetItem::Rows(chunk)) => {
                    for row in &chunk {
                        rows += 1;
                        write_row(page, &mut formats, &columns, rows, row)?;
                    }
                }
                Some(SheetItem::End) => break,
                None => return Err("the rows stopped before the end".into()),
            }
        }
    }
    let mut writer = BufWriter::new(file);
    workbook.save_to_writer(&mut writer).map_err(excel)?;
    writer.flush().map_err(|e| e.to_string())?;
    Ok(rows)
}

/// Writes what `next` hands over to `path` and returns the number of rows.
/// Blocks, so it belongs on a blocking thread. The file is private from the
/// first byte, and one that fails leaves nothing behind.
pub fn write_file(
    path: &Path,
    sheet: &str,
    next: impl FnMut() -> Option<SheetItem>,
) -> Result<u64, String> {
    let part = path.with_extension("nexql-part");
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let file = options
        .open(&part)
        .map_err(|e| format!("could not create {}: {e}", part.display()))?;
    // Rows wait in an unnamed file beside the result, not in a shared folder.
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    let written = fill(file, sheet, folder.unwrap_or(Path::new(".")), next).and_then(|rows| {
        std::fs::rename(&part, path)
            .map(|()| rows)
            .map_err(|e| e.to_string())
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_stay_numbers_only_while_no_digit_is_lost() {
        assert_eq!(cell("int4", "-42"), Cell::Number(-42.0));
        assert_eq!(
            cell("int8", "123456789012345"),
            Cell::Number(123456789012345.0)
        );
        assert_eq!(
            cell("int8", "1234567890123456"),
            Cell::Text("1234567890123456")
        );
        assert_eq!(cell("numeric", "0.000123"), Cell::Number(0.000123));
        assert_eq!(
            cell("numeric", "12345678901234.56"),
            Cell::Text("12345678901234.56")
        );
        assert_eq!(cell("numeric", "NaN"), Cell::Text("NaN"));
        assert_eq!(cell("float8", "1e+30"), Cell::Number(1e30));
        assert_eq!(cell("float8", "Infinity"), Cell::Text("Infinity"));
        assert_eq!(cell("text", "007"), Cell::Text("007"));
        assert_eq!(cell("bool", "t"), Cell::Bool(true));
    }

    #[test]
    fn dates_excel_cannot_hold_stay_text() {
        let day = NaiveDate::from_ymd_opt(2026, 1, 2).unwrap();
        assert_eq!(cell("date", "2026-01-02"), Cell::Date(day));
        for odd in ["infinity", "0044-03-15 BC", "1850-01-01", "02/01/2026"] {
            assert_eq!(cell("date", odd), Cell::Text(odd));
        }
        let stamp = day.and_hms_milli_opt(3, 4, 5, 678).unwrap();
        assert_eq!(
            cell("timestamptz", "2026-01-02 03:04:05.678+05:30"),
            Cell::DateTime(stamp, "+05:30")
        );
        assert_eq!(
            cell("timestamp", "2026-01-02 03:04:05.678"),
            Cell::DateTime(stamp, "")
        );
        assert_eq!(cell("timestamp", "infinity"), Cell::Text("infinity"));
    }

    #[test]
    fn sheet_names_are_ones_excel_takes() {
        assert_eq!(sheet_name("a/b[c]"), "a_b_c_");
        assert_eq!(sheet_name(&"x".repeat(40)).len(), 31);
        assert_eq!(sheet_name(""), "Sheet1");
    }

    fn items(rows: Vec<Row>, end: bool) -> impl FnMut() -> Option<SheetItem> {
        let mut items = vec![
            SheetItem::Columns(vec![
                ColumnSchema::new("id", "int8"),
                ColumnSchema::new("note", "text"),
            ]),
            SheetItem::Rows(rows),
        ];
        if end {
            items.push(SheetItem::End);
        }
        let mut items = items.into_iter();
        move || items.next()
    }

    #[test]
    fn a_file_reads_back_and_formulas_stay_text() {
        use calamine::{Data, Reader as _};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.xlsx");
        let rows = vec![
            vec![Some("1".into()), Some("=1+1".into())],
            vec![Some("9007199254740993".into()), None],
        ];
        assert_eq!(write_file(&path, "t", items(rows, true)), Ok(2));
        let mut book: calamine::Xlsx<_> = calamine::open_workbook(&path).unwrap();
        let range = book.worksheet_range("t").unwrap();
        assert_eq!(range.get((1, 0)), Some(&Data::Float(1.0)));
        assert_eq!(range.get((1, 1)), Some(&Data::String("=1+1".into())));
        assert_eq!(
            range.get((2, 0)),
            Some(&Data::String("9007199254740993".into()))
        );
        assert!(matches!(range.get((2, 1)), None | Some(Data::Empty)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_failed_file_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.xlsx");
        let long = vec![vec![None, Some("x".repeat(MAX_CELL + 1))]];
        let why = write_file(&path, "t", items(long, true)).unwrap_err();
        assert!(why.contains("32767") && why.contains("\"note\""), "{why}");
        assert!(write_file(&path, "t", items(Vec::new(), false)).is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
