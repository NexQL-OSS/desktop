use std::collections::{HashMap, VecDeque};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::mem::size_of;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::EngineError;

/// Default row batch size per columnar result page.
pub const PAGE_SIZE: usize = 1024;

/// Spilled pages kept decoded in memory while the grid scrolls over them.
const SPILL_CACHE_PAGES: usize = 4;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnSchema {
    pub name: String,
    /// PostgreSQL type name. Empty when it is unknown (transaction pooler).
    pub pg_type: String,
    /// OID of the table this column was read from, when it is a plain column.
    #[serde(default)]
    pub table_oid: Option<u32>,
    /// Attribute number of this column within `table_oid`.
    #[serde(default)]
    pub column_id: Option<i16>,
}

impl ColumnSchema {
    pub fn new(name: impl Into<String>, pg_type: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            pg_type: pg_type.into(),
            table_oid: None,
            column_id: None,
        }
    }
}

/// Bitset marking SQL `NULL` at a dense column position.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct NullBits {
    words: Vec<u64>,
}

impl NullBits {
    fn new(len: usize) -> Self {
        Self {
            words: vec![0; len.div_ceil(64)],
        }
    }

    fn set(&mut self, row: usize) {
        self.words[row / 64] |= 1 << (row % 64);
    }

    fn is_null(&self, row: usize) -> bool {
        self.words
            .get(row / 64)
            .is_some_and(|w| (w >> (row % 64)) & 1 != 0)
    }

    fn approx_bytes(&self) -> usize {
        self.words.capacity() * size_of::<u64>()
    }
}

/// Dense values plus a null bitset: null rows hold `T::default()`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Nullable<T> {
    values: Vec<T>,
    nulls: NullBits,
}

impl<T: Default> Nullable<T> {
    fn len(&self) -> usize {
        self.values.len()
    }

    fn text_at(&self, row: usize, format: impl FnOnce(&T) -> String) -> Option<Option<String>> {
        if row >= self.values.len() {
            return None;
        }
        if self.nulls.is_null(row) {
            return Some(None);
        }
        Some(Some(format(&self.values[row])))
    }

    fn approx_bytes(&self) -> usize {
        self.values.capacity() * size_of::<T>() + self.nulls.approx_bytes()
    }
}

/// Byte offsets into a [`TextColumn`]'s buffer, widened only when needed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum TextOffsets {
    U32(Vec<u32>),
    U64(Vec<u64>),
}

impl TextOffsets {
    fn len(&self) -> usize {
        match self {
            Self::U32(v) => v.len(),
            Self::U64(v) => v.len(),
        }
    }

    fn get(&self, index: usize) -> usize {
        match self {
            Self::U32(v) => v[index] as usize,
            Self::U64(v) => v[index] as usize,
        }
    }

    fn approx_bytes(&self) -> usize {
        match self {
            Self::U32(v) => v.capacity() * size_of::<u32>(),
            Self::U64(v) => v.capacity() * size_of::<u64>(),
        }
    }
}

/// Contiguous UTF-8 text for one column, one allocation for all values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextColumn {
    data: String,
    offsets: TextOffsets,
    nulls: NullBits,
}

impl TextColumn {
    fn from_values(values: Vec<Option<String>>) -> Self {
        let total_len: usize = values.iter().flatten().map(String::len).sum();
        let mut data = String::with_capacity(total_len);
        let mut nulls = NullBits::new(values.len());
        let use_u64 = total_len > u32::MAX as usize;
        let mut offsets32 = (!use_u64).then(|| Vec::with_capacity(values.len() + 1));
        let mut offsets64 = use_u64.then(|| Vec::with_capacity(values.len() + 1));
        if let Some(v) = offsets32.as_mut() {
            v.push(0);
        }
        if let Some(v) = offsets64.as_mut() {
            v.push(0);
        }
        for (row, value) in values.into_iter().enumerate() {
            match value {
                None => nulls.set(row),
                Some(text) => data.push_str(&text),
            }
            let end = data.len();
            if let Some(v) = offsets32.as_mut() {
                v.push(end as u32);
            }
            if let Some(v) = offsets64.as_mut() {
                v.push(end as u64);
            }
        }
        data.shrink_to_fit();
        let offsets = match (offsets32, offsets64) {
            (Some(v), None) => TextOffsets::U32(v),
            (None, Some(v)) => TextOffsets::U64(v),
            _ => unreachable!(),
        };
        Self {
            data,
            offsets,
            nulls,
        }
    }

    fn text_at(&self, row: usize) -> Option<Option<String>> {
        let rows = self.offsets.len().saturating_sub(1);
        if row >= rows {
            return None;
        }
        if self.nulls.is_null(row) {
            return Some(None);
        }
        let start = self.offsets.get(row);
        let end = self.offsets.get(row + 1);
        Some(Some(self.data[start..end].to_string()))
    }

    fn approx_bytes(&self) -> usize {
        self.data.capacity() + self.offsets.approx_bytes() + self.nulls.approx_bytes()
    }
}

/// A PostgreSQL `timestamptz`: UTC instant plus the server's display offset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimestampTz {
    micros: i64,
    offset_secs: i32,
}

const MICROS_PER_SEC: i64 = 1_000_000;

fn strip_bc(text: &str) -> (&str, bool) {
    match text.strip_suffix(" BC") {
        Some(body) => (body, true),
        None => (text, false),
    }
}

fn parse_date_body(body: &str, bc: bool) -> Option<NaiveDate> {
    let mut parts = body.split('-');
    let year: i32 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || year < 1 {
        return None;
    }
    let astronomical = if bc { 1 - year } else { year };
    NaiveDate::from_ymd_opt(astronomical, month, day)
}

fn parse_pg_date(text: &str) -> Option<NaiveDate> {
    let (body, bc) = strip_bc(text);
    parse_date_body(body, bc)
}

fn format_pg_year(year: i32) -> (i32, bool) {
    if year <= 0 {
        (1 - year, true)
    } else {
        (year, false)
    }
}

fn format_pg_date(date: NaiveDate) -> String {
    let (year, bc) = format_pg_year(date.year());
    let mut out = format!("{year:04}-{:02}-{:02}", date.month(), date.day());
    if bc {
        out.push_str(" BC");
    }
    out
}

fn parse_pg_time(text: &str) -> Option<NaiveTime> {
    let (hms, frac) = match text.split_once('.') {
        Some((hms, frac)) => (hms, Some(frac)),
        None => (text, None),
    };
    let mut parts = hms.split(':');
    let hour: u32 = parts.next()?.parse().ok()?;
    let minute: u32 = parts.next()?.parse().ok()?;
    let second: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let micros = match frac {
        None => 0,
        Some(frac) => {
            if frac.is_empty() || frac.len() > 6 || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let mut value: u32 = frac.parse().ok()?;
            for _ in frac.len()..6 {
                value *= 10;
            }
            value
        }
    };
    NaiveTime::from_hms_micro_opt(hour, minute, second, micros)
}

fn format_pg_datetime_body(dt: NaiveDateTime) -> (String, bool) {
    let (year, bc) = format_pg_year(dt.year());
    let mut out = format!(
        "{year:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    );
    let micros = dt.nanosecond() / 1000;
    if micros != 0 {
        let frac = format!("{micros:06}");
        out.push('.');
        out.push_str(frac.trim_end_matches('0'));
    }
    (out, bc)
}

fn parse_pg_timestamp(text: &str) -> Option<NaiveDateTime> {
    let (body, bc) = strip_bc(text);
    let (date_part, time_part) = body.split_once(' ')?;
    if time_part.contains(' ') {
        return None;
    }
    let date = parse_date_body(date_part, bc)?;
    let time = parse_pg_time(time_part)?;
    Some(date.and_time(time))
}

fn format_pg_timestamp(dt: NaiveDateTime) -> String {
    let (mut out, bc) = format_pg_datetime_body(dt);
    if bc {
        out.push_str(" BC");
    }
    out
}

fn parse_pg_offset(text: &str) -> Option<i32> {
    let mut chars = text.chars();
    let sign = match chars.next()? {
        '+' => 1,
        '-' => -1,
        _ => return None,
    };
    let mut parts = chars.as_str().split(':');
    let hours: i32 = parts.next()?.parse().ok()?;
    let minutes: i32 = match parts.next() {
        Some(v) => v.parse().ok()?,
        None => 0,
    };
    let seconds: i32 = match parts.next() {
        Some(v) => v.parse().ok()?,
        None => 0,
    };
    if parts.next().is_some()
        || !(0..=23).contains(&hours)
        || !(0..=59).contains(&minutes)
        || !(0..=59).contains(&seconds)
    {
        return None;
    }
    Some(sign * (hours * 3600 + minutes * 60 + seconds))
}

fn format_pg_offset(secs: i32) -> String {
    let sign = if secs < 0 { '-' } else { '+' };
    let abs = secs.unsigned_abs();
    let hours = abs / 3600;
    let minutes = (abs % 3600) / 60;
    let seconds = abs % 60;
    if seconds != 0 {
        format!("{sign}{hours:02}:{minutes:02}:{seconds:02}")
    } else if minutes != 0 {
        format!("{sign}{hours:02}:{minutes:02}")
    } else {
        format!("{sign}{hours:02}")
    }
}

fn parse_pg_timestamptz(text: &str) -> Option<TimestampTz> {
    let (body, bc) = strip_bc(text);
    let (date_part, rest) = body.split_once(' ')?;
    let offset_at = rest.find(['+', '-'])?;
    let (time_part, offset_part) = rest.split_at(offset_at);
    let offset_secs = parse_pg_offset(offset_part)?;
    let date = parse_date_body(date_part, bc)?;
    let time = parse_pg_time(time_part)?;
    let local_micros = date.and_time(time).and_utc().timestamp_micros();
    let micros = local_micros.checked_sub(i64::from(offset_secs).checked_mul(MICROS_PER_SEC)?)?;
    Some(TimestampTz {
        micros,
        offset_secs,
    })
}

fn format_pg_timestamptz(tz: &TimestampTz) -> String {
    let local_micros = tz
        .micros
        .saturating_add(i64::from(tz.offset_secs).saturating_mul(MICROS_PER_SEC));
    let Some(dt) = chrono::DateTime::from_timestamp_micros(local_micros).map(|d| d.naive_utc())
    else {
        return String::new();
    };
    let (mut out, bc) = format_pg_datetime_body(dt);
    out.push_str(&format_pg_offset(tz.offset_secs));
    if bc {
        out.push_str(" BC");
    }
    out
}

fn parse_date_value(text: &str) -> Option<i32> {
    parse_pg_date(text).map(|d| d.num_days_from_ce())
}

fn format_date_value(days: &i32) -> String {
    NaiveDate::from_num_days_from_ce_opt(*days)
        .map(format_pg_date)
        .unwrap_or_default()
}

fn parse_timestamp_value(text: &str) -> Option<i64> {
    parse_pg_timestamp(text).map(|dt| dt.and_utc().timestamp_micros())
}

fn format_timestamp_value(micros: &i64) -> String {
    chrono::DateTime::from_timestamp_micros(*micros)
        .map(|dt| format_pg_timestamp(dt.naive_utc()))
        .unwrap_or_default()
}

fn parse_uuid_value(text: &str) -> Option<[u8; 16]> {
    Uuid::parse_str(text).ok().map(|u| *u.as_bytes())
}

fn format_uuid_value(bytes: &[u8; 16]) -> String {
    Uuid::from_bytes(*bytes).to_string()
}

/// Parses server text, keeping the column only if every value formats back
/// byte-for-byte as the server sent it.
fn parse_nullable<T: Default>(
    values: &[Option<String>],
    parse: impl Fn(&str) -> Option<T>,
    format: impl Fn(&T) -> String,
) -> Option<Nullable<T>> {
    let mut parsed_values = Vec::with_capacity(values.len());
    let mut nulls = NullBits::new(values.len());
    for (row, value) in values.iter().enumerate() {
        match value {
            None => {
                nulls.set(row);
                parsed_values.push(T::default());
            }
            Some(text) => {
                let parsed = parse(text)?;
                if format(&parsed) != *text {
                    return None;
                }
                parsed_values.push(parsed);
            }
        }
    }
    Some(Nullable {
        values: parsed_values,
        nulls,
    })
}

/// Typed columnar vector backing one column within a [`ResultPage`].
///
/// Every PostgreSQL type that is not listed keeps the server's text form, so no
/// value is lost or rounded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ColumnBuffer {
    Bool(Vec<Option<bool>>),
    I64(Vec<Option<i64>>),
    Text(TextColumn),
    Jsonb(TextColumn),
    Date(Nullable<i32>),
    Timestamp(Nullable<i64>),
    TimestampTz(Nullable<TimestampTz>),
    Uuid(Nullable<[u8; 16]>),
}

impl ColumnBuffer {
    pub fn len(&self) -> usize {
        match self {
            Self::Bool(v) => v.len(),
            Self::I64(v) => v.len(),
            Self::Text(c) | Self::Jsonb(c) => c.offsets.len().saturating_sub(1),
            Self::Date(v) => v.len(),
            Self::Timestamp(v) => v.len(),
            Self::TimestampTz(v) => v.len(),
            Self::Uuid(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Server text form of the value at `row`. The outer `None` means the row
    /// is out of range, the inner `None` means SQL `NULL`.
    pub fn text_at(&self, row: usize) -> Option<Option<String>> {
        match self {
            Self::Bool(v) => v
                .get(row)
                .map(|b| b.map(|b| if b { "t" } else { "f" }.into())),
            Self::I64(v) => v.get(row).map(|n| n.map(|n| n.to_string())),
            Self::Text(c) | Self::Jsonb(c) => c.text_at(row),
            Self::Date(v) => v.text_at(row, format_date_value),
            Self::Timestamp(v) => v.text_at(row, format_timestamp_value),
            Self::TimestampTz(v) => v.text_at(row, format_pg_timestamptz),
            Self::Uuid(v) => v.text_at(row, format_uuid_value),
        }
    }

    pub fn approx_bytes(&self) -> usize {
        match self {
            Self::Bool(v) => v.capacity() * size_of::<Option<bool>>(),
            Self::I64(v) => v.capacity() * size_of::<Option<i64>>(),
            Self::Text(c) | Self::Jsonb(c) => c.approx_bytes(),
            Self::Date(v) => v.approx_bytes(),
            Self::Timestamp(v) => v.approx_bytes(),
            Self::TimestampTz(v) => v.approx_bytes(),
            Self::Uuid(v) => v.approx_bytes(),
        }
    }

    fn from_text(pg_type: &str, values: Vec<Option<String>>) -> Self {
        match pg_type {
            "bool" => {
                let parsed: Option<Vec<Option<bool>>> = values
                    .iter()
                    .map(|v| match v.as_deref() {
                        None => Some(None),
                        Some("t") => Some(Some(true)),
                        Some("f") => Some(Some(false)),
                        Some(_) => None,
                    })
                    .collect();
                parsed.map_or_else(|| Self::Text(TextColumn::from_values(values)), Self::Bool)
            }
            "int2" | "int4" | "int8" => {
                let parsed: Option<Vec<Option<i64>>> = values
                    .iter()
                    .map(|v| match v {
                        None => Some(None),
                        Some(s) => s.parse().ok().map(Some),
                    })
                    .collect();
                parsed.map_or_else(|| Self::Text(TextColumn::from_values(values)), Self::I64)
            }
            "json" | "jsonb" => Self::Jsonb(TextColumn::from_values(values)),
            "date" => parse_nullable(&values, parse_date_value, format_date_value)
                .map(Self::Date)
                .unwrap_or_else(|| Self::Text(TextColumn::from_values(values))),
            "timestamp" => parse_nullable(&values, parse_timestamp_value, format_timestamp_value)
                .map(Self::Timestamp)
                .unwrap_or_else(|| Self::Text(TextColumn::from_values(values))),
            "timestamptz" => parse_nullable(&values, parse_pg_timestamptz, format_pg_timestamptz)
                .map(Self::TimestampTz)
                .unwrap_or_else(|| Self::Text(TextColumn::from_values(values))),
            "uuid" => parse_nullable(&values, parse_uuid_value, format_uuid_value)
                .map(Self::Uuid)
                .unwrap_or_else(|| Self::Text(TextColumn::from_values(values))),
            _ => Self::Text(TextColumn::from_values(values)),
        }
    }
}

/// Columnar batch of up to [`PAGE_SIZE`] PostgreSQL result rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResultPage {
    pub page_index: usize,
    pub schema: Vec<ColumnSchema>,
    pub columns: Vec<ColumnBuffer>,
    pub row_count: usize,
}

impl ResultPage {
    /// Builds a page from rows of server text values.
    pub fn from_text_rows(
        page_index: usize,
        schema: &[ColumnSchema],
        rows: Vec<Vec<Option<String>>>,
    ) -> Self {
        let row_count = rows.len();
        let mut by_column: Vec<Vec<Option<String>>> = schema
            .iter()
            .map(|_| Vec::with_capacity(row_count))
            .collect();
        for row in rows {
            let mut values = row.into_iter();
            for column in &mut by_column {
                column.push(values.next().flatten());
            }
        }
        let columns = schema
            .iter()
            .zip(by_column)
            .map(|(col, values)| ColumnBuffer::from_text(&col.pg_type, values))
            .collect();
        Self {
            page_index,
            schema: schema.to_vec(),
            columns,
            row_count,
        }
    }

    /// See [`ColumnBuffer::text_at`].
    pub fn text_at(&self, row: usize, col: usize) -> Option<Option<String>> {
        self.columns.get(col)?.text_at(row)
    }

    pub fn approx_bytes(&self) -> usize {
        let columns: usize = self.columns.iter().map(ColumnBuffer::approx_bytes).sum();
        let schema_strings: usize = self
            .schema
            .iter()
            .map(|c| c.name.capacity() + c.pg_type.capacity())
            .sum();
        columns
            + self.columns.capacity() * size_of::<ColumnBuffer>()
            + self.schema.capacity() * size_of::<ColumnSchema>()
            + schema_strings
            + size_of::<Self>()
    }
}

/// Holds result pages in memory up to `memory_budget_bytes` and spills the rest
/// to disk (encrypted with ChaCha20-Poly1305 when `encrypt_spill` is set).
///
/// Each store writes into its own owner-only directory, removed on drop.
pub struct SpillStore {
    spill_dir: PathBuf,
    memory_budget_bytes: usize,
    encrypt_spill: bool,
    ephemeral_key: [u8; 32],
    resident_bytes: usize,
    in_memory: HashMap<usize, ResultPage>,
    spilled: HashMap<usize, SpillEntry>,
    cache: VecDeque<ResultPage>,
}

#[derive(Debug, Clone)]
struct SpillEntry {
    path: PathBuf,
    nonce: [u8; 12],
}

impl SpillStore {
    pub fn new(
        base_dir: impl Into<PathBuf>,
        memory_budget_bytes: usize,
        encrypt_spill: bool,
    ) -> Result<Self, EngineError> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|e| EngineError::Spill(e.to_string()))?;
        Ok(Self {
            spill_dir: base_dir
                .into()
                .join(format!("result-{}", uuid::Uuid::new_v4())),
            memory_budget_bytes,
            encrypt_spill,
            ephemeral_key: key,
            resident_bytes: 0,
            in_memory: HashMap::new(),
            spilled: HashMap::new(),
            cache: VecDeque::new(),
        })
    }

    pub fn push_page(&mut self, page: ResultPage) -> Result<(), EngineError> {
        let page_bytes = page.approx_bytes();
        if self.resident_bytes + page_bytes <= self.memory_budget_bytes {
            self.resident_bytes += page_bytes;
            self.in_memory.insert(page.page_index, page);
            return Ok(());
        }

        self.write_spilled(&page)?;
        Ok(())
    }

    /// Moves one resident page to disk. Returns whether any page is still
    /// resident after it.
    pub fn spill_one(&mut self) -> Result<bool, EngineError> {
        let Some(page_index) = self.in_memory.keys().copied().min() else {
            return Ok(false);
        };
        let Some(page) = self.in_memory.remove(&page_index) else {
            return Ok(false);
        };
        let bytes = page.approx_bytes();
        self.resident_bytes = self.resident_bytes.saturating_sub(bytes);
        if let Err(err) = self.write_spilled(&page) {
            self.resident_bytes += bytes;
            self.in_memory.insert(page_index, page);
            return Err(err);
        }
        Ok(!self.in_memory.is_empty())
    }

    /// Bytes of result pages still held in memory.
    pub fn resident_bytes(&self) -> usize {
        self.resident_bytes
    }

    fn write_spilled(&mut self, page: &ResultPage) -> Result<(), EngineError> {
        let page_index = page.page_index;
        let encoded = serde_json::to_vec(page)?;
        let mut nonce_bytes = [0u8; 12];

        let disk_payload = if self.encrypt_spill {
            getrandom::fill(&mut nonce_bytes).map_err(|e| EngineError::Spill(e.to_string()))?;
            let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.ephemeral_key));
            cipher
                .encrypt(Nonce::from_slice(&nonce_bytes), encoded.as_ref())
                .map_err(|e| EngineError::Spill(format!("encrypt spill: {e}")))?
        } else {
            encoded
        };

        let mut dir = DirBuilder::new();
        dir.recursive(true);
        #[cfg(unix)]
        dir.mode(0o700);
        dir.create(&self.spill_dir)?;
        let path = self.spill_dir.join(format!("page_{page_index:08}.bin"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&path)?;
        file.write_all(&disk_payload)?;
        self.spilled.insert(
            page_index,
            SpillEntry {
                path,
                nonce: nonce_bytes,
            },
        );
        Ok(())
    }

    /// Borrows a page, reading it back from disk if it was spilled.
    pub fn page(&mut self, page_index: usize) -> Result<Option<&ResultPage>, EngineError> {
        if self.in_memory.contains_key(&page_index) {
            return Ok(self.in_memory.get(&page_index));
        }
        if let Some(pos) = self.cache.iter().position(|p| p.page_index == page_index) {
            return Ok(self.cache.get(pos));
        }
        let Some(page) = self.read_spilled(page_index)? else {
            return Ok(None);
        };
        if self.cache.len() == SPILL_CACHE_PAGES {
            self.cache.pop_front();
        }
        self.cache.push_back(page);
        Ok(self.cache.back())
    }

    /// Returns an owned copy of a page without touching the cache.
    pub fn load_page(&self, page_index: usize) -> Result<Option<ResultPage>, EngineError> {
        if let Some(page) = self.in_memory.get(&page_index) {
            return Ok(Some(page.clone()));
        }
        self.read_spilled(page_index)
    }

    fn read_spilled(&self, page_index: usize) -> Result<Option<ResultPage>, EngineError> {
        let Some(entry) = self.spilled.get(&page_index) else {
            return Ok(None);
        };
        let raw = fs::read(&entry.path)?;
        let plain = if self.encrypt_spill {
            let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.ephemeral_key));
            cipher
                .decrypt(Nonce::from_slice(&entry.nonce), raw.as_ref())
                .map_err(|e| EngineError::Spill(format!("decrypt spill: {e}")))?
        } else {
            raw
        };
        Ok(Some(serde_json::from_slice(&plain)?))
    }

    pub fn resident_count(&self) -> usize {
        self.in_memory.len()
    }

    pub fn spilled_count(&self) -> usize {
        self.spilled.len()
    }

    pub fn spill_dir(&self) -> &Path {
        &self.spill_dir
    }
}

impl Drop for SpillStore {
    fn drop(&mut self) {
        if !self.spilled.is_empty() {
            let _ = fs::remove_dir_all(&self.spill_dir);
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn sample_page(page_index: usize, text_marker: &str) -> ResultPage {
        ResultPage::from_text_rows(
            page_index,
            &[
                ColumnSchema::new("id", "int8"),
                ColumnSchema::new("payload", "text"),
            ],
            vec![
                vec![Some("1".into()), Some(text_marker.into())],
                vec![Some("2".into()), None],
            ],
        )
    }

    #[test]
    fn text_values_round_trip_for_every_buffer_kind() {
        let schema = [
            ColumnSchema::new("b", "bool"),
            ColumnSchema::new("n", "int4"),
            ColumnSchema::new("price", "numeric"),
            ColumnSchema::new("doc", "jsonb"),
        ];
        let row = vec![
            Some("t".to_string()),
            Some("-7".into()),
            Some("12345678901234567890.000001".into()),
            Some("{\"a\": 1}".into()),
        ];
        let page = ResultPage::from_text_rows(0, &schema, vec![row.clone(), vec![None; 4]]);
        assert!(matches!(page.columns[0], ColumnBuffer::Bool(_)));
        assert!(matches!(page.columns[1], ColumnBuffer::I64(_)));
        for (i, expected) in row.iter().enumerate() {
            assert_eq!(page.text_at(0, i), Some(expected.clone()));
            assert_eq!(page.text_at(1, i), Some(None));
        }
        assert_eq!(page.text_at(2, 0), None);
    }

    #[test]
    fn pages_move_to_disk_one_at_a_time_and_read_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pages = [sample_page(0, "SECRET_ONE"), sample_page(1, "SECRET_TWO")];
        let mut store = SpillStore::new(dir.path(), usize::MAX, true).expect("spill store");
        for page in &pages {
            store.push_page(page.clone()).unwrap();
        }
        assert_eq!((store.resident_count(), store.spilled_count()), (2, 0));

        let both = store.resident_bytes();
        assert!(store.spill_one().unwrap(), "one page is left");
        assert_eq!((store.resident_count(), store.spilled_count()), (1, 1));
        assert!((1..both).contains(&store.resident_bytes()));
        assert!(!store.spill_one().unwrap(), "that was the last one");
        assert_eq!((store.resident_count(), store.spilled_count()), (0, 2));
        assert_eq!(store.resident_bytes(), 0);
        assert!(!store.spill_one().unwrap(), "nothing to do");

        for (index, page) in pages.iter().enumerate() {
            let path = store.spill_dir().join(format!("page_{index:08}.bin"));
            let raw = fs::read(&path).expect("read spill file");
            assert!(!String::from_utf8_lossy(&raw).contains("SECRET"));
            #[cfg(unix)]
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(store.load_page(index).unwrap().as_ref(), Some(page));
        }
    }

    #[test]
    fn columnar_page_and_encrypted_spill_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Budget fits page 0, forces page 1 onto encrypted disk spill.
        let p0 = sample_page(0, "in-memory-marker");
        let p1 = sample_page(1, "SECRET_SSN_123_45_6789");
        let mut store = SpillStore::new(dir.path(), p0.approx_bytes(), true).expect("spill store");

        store.push_page(p0.clone()).unwrap();
        store.push_page(p1.clone()).unwrap();

        assert_eq!(store.resident_count(), 1);
        assert_eq!(store.spilled_count(), 1);

        let spilled_path = store.spill_dir().join("page_00000001.bin");
        let raw_bytes = fs::read(&spilled_path).expect("read spill file");
        assert!(!String::from_utf8_lossy(&raw_bytes).contains("SECRET_SSN_123_45_6789"));
        #[cfg(unix)]
        {
            let mode = fs::metadata(&spilled_path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        assert_eq!(store.load_page(0).unwrap().expect("page 0"), p0);
        assert_eq!(store.page(1).unwrap().expect("page 1"), &p1);
    }

    #[test]
    fn two_stores_sharing_a_base_dir_do_not_overwrite_each_other() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut a = SpillStore::new(dir.path(), 0, true).unwrap();
        let mut b = SpillStore::new(dir.path(), 0, true).unwrap();
        a.push_page(sample_page(0, "first")).unwrap();
        b.push_page(sample_page(0, "second")).unwrap();
        assert_eq!(a.load_page(0).unwrap(), Some(sample_page(0, "first")));
        assert_eq!(b.load_page(0).unwrap(), Some(sample_page(0, "second")));
        let a_dir = a.spill_dir().to_path_buf();
        drop(a);
        assert!(!a_dir.exists());
    }

    fn column_page(pg_type: &str, values: &[Option<&str>]) -> ResultPage {
        let rows = values
            .iter()
            .map(|value| vec![value.map(str::to_string)])
            .collect();
        ResultPage::from_text_rows(0, &[ColumnSchema::new("c", pg_type)], rows)
    }

    fn assert_column_text(page: &ResultPage, expected: &[Option<&str>]) {
        for (row, value) in expected.iter().enumerate() {
            assert_eq!(
                page.text_at(row, 0),
                Some(value.map(str::to_string)),
                "row {row}"
            );
        }
        assert_eq!(page.text_at(expected.len(), 0), None);
    }

    #[test]
    fn contiguous_text_round_trip_keeps_nulls_empty_and_multibyte() {
        let values = [
            Some("hello"),
            None,
            Some(""),
            Some("héllo 🌍 日本語"),
            Some("z"),
            None,
            Some("a somewhat longer value to cross offset boundaries"),
        ];
        let page = column_page("text", &values);
        assert!(matches!(page.columns[0], ColumnBuffer::Text(_)));
        assert_column_text(&page, &values);

        let json = [
            Some("{}"),
            Some("{\"a\": 1}"),
            None,
            Some("{\"text\": \"日本語\"}"),
        ];
        let page = column_page("jsonb", &json);
        assert!(matches!(page.columns[0], ColumnBuffer::Jsonb(_)));
        assert_column_text(&page, &json);
    }

    #[test]
    fn native_date_round_trips_exact_postgres_text_and_falls_back() {
        let values = [
            Some("2024-02-29"),
            Some("10000-01-01"),
            Some("0001-01-01 BC"),
            None,
        ];
        let page = column_page("date", &values);
        assert!(matches!(page.columns[0], ColumnBuffer::Date(_)));
        assert_column_text(&page, &values);

        let mut with_bad = values.to_vec();
        with_bad.push(Some("2024-02-30"));
        let fallback = column_page("date", &with_bad);
        assert!(matches!(fallback.columns[0], ColumnBuffer::Text(_)));
        assert_column_text(&fallback, &with_bad);
    }

    #[test]
    fn native_timestamp_round_trips_exact_postgres_text_and_falls_back() {
        let values = [
            Some("2024-01-02 03:04:05"),
            Some("2024-01-02 03:04:05.12"),
            Some("2024-01-02 03:04:05.123456"),
            Some("0044-03-15 00:00:00 BC"),
            None,
        ];
        let page = column_page("timestamp", &values);
        assert!(matches!(page.columns[0], ColumnBuffer::Timestamp(_)));
        assert_column_text(&page, &values);

        let mut with_infinity = values.to_vec();
        with_infinity.push(Some("infinity"));
        let fallback = column_page("timestamp", &with_infinity);
        assert!(matches!(fallback.columns[0], ColumnBuffer::Text(_)));
        assert_column_text(&fallback, &with_infinity);
    }

    #[test]
    fn native_timestamptz_round_trips_exact_postgres_text_and_falls_back() {
        let values = [
            Some("2024-01-02 03:04:05+00"),
            Some("2024-01-02 03:04:05.12+05:30"),
            Some("2024-01-02 03:04:05.123456-08"),
            Some("0044-03-15 00:00:00+00 BC"),
            None,
        ];
        let page = column_page("timestamptz", &values);
        assert!(matches!(page.columns[0], ColumnBuffer::TimestampTz(_)));
        assert_column_text(&page, &values);

        let mut with_infinity = values.to_vec();
        with_infinity.push(Some("infinity"));
        let fallback = column_page("timestamptz", &with_infinity);
        assert!(matches!(fallback.columns[0], ColumnBuffer::Text(_)));
        assert_column_text(&fallback, &with_infinity);
    }

    #[test]
    fn native_uuid_round_trips_lowercase_and_falls_back_for_uppercase() {
        let lower = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
        let values = [Some(lower), None];
        let page = column_page("uuid", &values);
        assert!(matches!(page.columns[0], ColumnBuffer::Uuid(_)));
        assert_column_text(&page, &values);

        let upper = lower.to_uppercase();
        let mixed = [Some(lower), Some(upper.as_str())];
        let fallback = column_page("uuid", &mixed);
        assert!(matches!(fallback.columns[0], ColumnBuffer::Text(_)));
        assert_column_text(&fallback, &mixed);
    }

    #[test]
    fn native_columns_and_encrypted_spill_round_trip() {
        let schema = [
            ColumnSchema::new("d", "date"),
            ColumnSchema::new("ts", "timestamp"),
            ColumnSchema::new("tz", "timestamptz"),
            ColumnSchema::new("u", "uuid"),
            ColumnSchema::new("t", "text"),
        ];
        let rows = vec![
            vec![
                Some("2024-02-29".into()),
                Some("2024-01-02 03:04:05.12".into()),
                Some("2024-01-02 03:04:05.123456-08".into()),
                Some("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11".into()),
                Some("SECRET_NATIVE_SPILL".into()),
            ],
            vec![
                Some("0001-01-01 BC".into()),
                None,
                Some("0044-03-15 00:00:00+00 BC".into()),
                None,
                Some("héllo".into()),
            ],
        ];
        let page = ResultPage::from_text_rows(0, &schema, rows);
        assert!(matches!(page.columns[0], ColumnBuffer::Date(_)));
        assert!(matches!(page.columns[1], ColumnBuffer::Timestamp(_)));
        assert!(matches!(page.columns[2], ColumnBuffer::TimestampTz(_)));
        assert!(matches!(page.columns[3], ColumnBuffer::Uuid(_)));

        let dir = tempfile::tempdir().expect("tempdir");
        let mut store = SpillStore::new(dir.path(), 0, true).expect("spill store");
        store.push_page(page.clone()).unwrap();
        assert_eq!(store.spilled_count(), 1);
        let raw = fs::read(store.spill_dir().join("page_00000000.bin")).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("SECRET_NATIVE_SPILL"));
        assert_eq!(store.load_page(0).unwrap(), Some(page.clone()));
        assert_eq!(store.page(0).unwrap(), Some(&page));
    }

    fn capacity_bytes(page: &ResultPage) -> usize {
        let mut total = size_of::<ResultPage>();
        total += page.columns.capacity() * size_of::<ColumnBuffer>();
        total += page.schema.capacity() * size_of::<ColumnSchema>();
        total += page
            .schema
            .iter()
            .map(|c| c.name.capacity() + c.pg_type.capacity())
            .sum::<usize>();
        for column in &page.columns {
            total += match column {
                ColumnBuffer::Bool(v) => v.capacity() * size_of::<Option<bool>>(),
                ColumnBuffer::I64(v) => v.capacity() * size_of::<Option<i64>>(),
                ColumnBuffer::Text(c) | ColumnBuffer::Jsonb(c) => {
                    c.data.capacity()
                        + c.offsets.approx_bytes()
                        + c.nulls.words.capacity() * size_of::<u64>()
                }
                ColumnBuffer::Date(v) => {
                    v.values.capacity() * size_of::<i32>()
                        + v.nulls.words.capacity() * size_of::<u64>()
                }
                ColumnBuffer::Timestamp(v) => {
                    v.values.capacity() * size_of::<i64>()
                        + v.nulls.words.capacity() * size_of::<u64>()
                }
                ColumnBuffer::TimestampTz(v) => {
                    v.values.capacity() * size_of::<TimestampTz>()
                        + v.nulls.words.capacity() * size_of::<u64>()
                }
                ColumnBuffer::Uuid(v) => {
                    v.values.capacity() * size_of::<[u8; 16]>()
                        + v.nulls.words.capacity() * size_of::<u64>()
                }
            };
        }
        total
    }

    #[test]
    fn approx_bytes_is_honest_and_tracks_capacity() {
        let mut rows = Vec::new();
        for i in 0..128 {
            rows.push(vec![
                Some(i.to_string()),
                Some(format!("s{i}")),
                Some(format!("{}{i}", "long-text-".repeat(4))),
                None,
            ]);
        }
        let schema = [
            ColumnSchema::new("id", "int8"),
            ColumnSchema::new("short", "text"),
            ColumnSchema::new("long", "text"),
            ColumnSchema::new("maybe", "varchar"),
        ];
        let page = ResultPage::from_text_rows(0, &schema, rows);
        let measured = capacity_bytes(&page);
        let estimate = page.approx_bytes();
        assert!(
            estimate * 100 >= measured * 85 && estimate * 100 <= measured * 115,
            "estimate {estimate} vs capacity-measured {measured}"
        );

        // Text buffers are sized exactly, without doubling slack.
        for column in &page.columns {
            if let ColumnBuffer::Text(text) = column {
                assert_eq!(text.data.capacity(), text.data.len());
                assert_eq!(text.offsets.len(), 129);
            }
        }

        // Reserving extra capacity is reflected in the estimate.
        let mut page = page;
        let before = page.approx_bytes();
        let added = match &mut page.columns[2] {
            ColumnBuffer::Text(text) => match &mut text.offsets {
                TextOffsets::U32(v) => {
                    let cap = v.capacity();
                    v.reserve(100);
                    v.capacity() - cap
                }
                TextOffsets::U64(v) => {
                    let cap = v.capacity();
                    v.reserve(100);
                    v.capacity() - cap
                }
            },
            _ => panic!("expected text column"),
        };
        assert!(added > 0);
        let after = page.approx_bytes();
        let elem = match &page.columns[2] {
            ColumnBuffer::Text(text) => match text.offsets {
                TextOffsets::U32(_) => size_of::<u32>(),
                TextOffsets::U64(_) => size_of::<u64>(),
            },
            _ => unreachable!(),
        };
        assert_eq!(after - before, added * elem);
    }

    #[test]
    fn wide_page_is_far_below_vec_optional_strings() {
        const ROWS: usize = 1024;
        let schema = vec![
            ColumnSchema::new("i1", "int4"),
            ColumnSchema::new("i2", "int4"),
            ColumnSchema::new("i3", "int4"),
            ColumnSchema::new("i4", "int8"),
            ColumnSchema::new("i5", "int8"),
            ColumnSchema::new("i6", "int8"),
            ColumnSchema::new("b1", "bool"),
            ColumnSchema::new("b2", "bool"),
            ColumnSchema::new("d1", "date"),
            ColumnSchema::new("d2", "date"),
            ColumnSchema::new("tz1", "timestamptz"),
            ColumnSchema::new("tz2", "timestamptz"),
            ColumnSchema::new("u", "uuid"),
            ColumnSchema::new("n1", "numeric"),
            ColumnSchema::new("n2", "numeric"),
            ColumnSchema::new("t1", "varchar"),
            ColumnSchema::new("t2", "varchar"),
            ColumnSchema::new("t3", "text"),
            ColumnSchema::new("t4", "text"),
            ColumnSchema::new("j", "jsonb"),
            ColumnSchema::new("a", "int4[]"),
        ];
        let mut rows: Vec<Vec<Option<String>>> = Vec::with_capacity(ROWS);
        for r in 0..ROWS {
            rows.push(vec![
                Some(format!("{r}")),
                Some(format!("{}", r * 2)),
                Some(format!("{}", r * 3)),
                Some(format!("{}", r * 4)),
                Some(format!("{}", r * 5)),
                Some(format!("{}", r * 6)),
                Some(if r % 2 == 0 { "t" } else { "f" }.to_string()),
                Some(if r % 3 == 0 { "t" } else { "f" }.to_string()),
                Some("2024-02-29".into()),
                Some("1999-12-31".into()),
                Some("2024-01-02 03:04:05.123456+00".into()),
                Some("2024-01-02 03:04:05.12+05:30".into()),
                Some("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11".into()),
                Some("12345678901234567890.000001".into()),
                Some("3.14159265358979323846".into()),
                Some(format!("user-{r:010}-{}", "x".repeat(9))),
                Some(format!("desc-{r:010}-{}", "y".repeat(21))),
                Some(format!("note-{r:010}-{}", "z".repeat(33))),
                Some(format!("body-{r:010}-{}", "w".repeat(45))),
                Some(format!(
                    "{{\"key\":\"{r:010}\",\"value\":\"{}\"}}",
                    "j".repeat(50)
                )),
                Some("{1,2,3,4,5,6,7,8}".into()),
            ]);
        }

        // What the old Vec<Option<String>> layout really allocated.
        let mut old_bytes = 0usize;
        for (col, col_schema) in schema.iter().enumerate() {
            match col_schema.pg_type.as_str() {
                "bool" => {
                    let v: Vec<Option<bool>> = rows
                        .iter()
                        .map(|row| row[col].as_deref().map(|s| s == "t"))
                        .collect();
                    old_bytes += v.capacity() * size_of::<Option<bool>>();
                }
                "int2" | "int4" | "int8" => {
                    let v: Vec<Option<i64>> = rows
                        .iter()
                        .map(|row| row[col].as_deref().and_then(|s| s.parse().ok()))
                        .collect();
                    old_bytes += v.capacity() * size_of::<Option<i64>>();
                }
                _ => {
                    let v: Vec<Option<String>> = rows.iter().map(|row| row[col].clone()).collect();
                    let strings: usize = v.iter().flatten().map(String::capacity).sum();
                    old_bytes += v.capacity() * size_of::<Option<String>>() + strings;
                }
            }
        }

        let page = ResultPage::from_text_rows(0, &schema, rows);
        assert!(matches!(page.columns[8], ColumnBuffer::Date(_)));
        assert!(matches!(page.columns[9], ColumnBuffer::Date(_)));
        assert!(matches!(page.columns[10], ColumnBuffer::TimestampTz(_)));
        assert!(matches!(page.columns[11], ColumnBuffer::TimestampTz(_)));
        assert!(matches!(page.columns[12], ColumnBuffer::Uuid(_)));
        assert!(matches!(page.columns[19], ColumnBuffer::Jsonb(_)));
        let new_bytes = page.approx_bytes();
        println!(
            "wide page: old {} bytes/row, new {} bytes/row",
            old_bytes / ROWS,
            new_bytes / ROWS
        );
        assert!(
            new_bytes * 100 <= old_bytes * 65,
            "new {new_bytes} should be at least 35% below old {old_bytes}"
        );
    }
}
