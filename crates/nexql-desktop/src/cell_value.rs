//! What the cell value panel shows for one result cell: JSON and XML laid
//! out on several lines, `bytea` as a hex dump or an image, anything else as
//! wrapped text. Large values are cut so the panel stays responsive.

/// Most text the panel shows. The full value is still copied whole.
pub const TEXT_CAP: usize = 1024 * 1024;
/// Most bytes the hex dump lists.
pub const HEX_CAP: usize = 16 * 1024;
/// Largest `bytea` decoded for the image preview and hex dump.
pub const DECODE_CAP: usize = 32 * 1024 * 1024;
/// Largest JSON value that is parsed and laid out again.
const PRETTY_CAP: usize = 8 * 1024 * 1024;

/// How the panel treats a column type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    Json,
    Xml,
    Bytea,
    Text,
}

impl ValueKind {
    pub fn of(pg_type: &str) -> Self {
        match pg_type {
            "json" | "jsonb" => Self::Json,
            "xml" => Self::Xml,
            "bytea" => Self::Bytea,
            _ => Self::Text,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Xml => "XML",
            Self::Bytea => "Binary",
            Self::Text => "Text",
        }
    }
}

/// Image formats the preview recognises by their first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl ImageKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::Webp => "WebP",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageInfo {
    pub kind: ImageKind,
    /// Width and height, when the header could be read.
    pub size: Option<(u32, u32)>,
}

/// The body of the panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shown {
    Null,
    Text {
        text: String,
        /// Some of the value was left out.
        truncated: bool,
    },
    Binary {
        /// Bytes in the value.
        total: usize,
        dump: String,
        /// Bytes the dump lists.
        dumped: usize,
        image: Option<ImageInfo>,
        /// The decoded bytes, for the image preview.
        bytes: Vec<u8>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellView {
    pub kind: ValueKind,
    pub shown: Shown,
    /// A remark such as "not valid JSON, shown as text".
    pub note: Option<String>,
}

/// Lays out `value`, the server's text of a cell of type `pg_type`.
pub fn view(pg_type: &str, value: Option<&str>) -> CellView {
    let kind = ValueKind::of(pg_type);
    let Some(value) = value else {
        return CellView {
            kind,
            shown: Shown::Null,
            note: None,
        };
    };
    let mut note = None;
    let full = match kind {
        ValueKind::Json if value.len() <= PRETTY_CAP => match pretty_json(value) {
            Ok(text) => text,
            Err(_) => {
                note = Some("Not valid JSON, shown as it is.".to_string());
                value.to_string()
            }
        },
        ValueKind::Xml => pretty_xml(value),
        ValueKind::Bytea => {
            let bytes = decode_bytea(value, DECODE_CAP);
            let total = bytea_len(value);
            if total > bytes.len() {
                note = Some(format!(
                    "Only the first {} of {} bytes were read.",
                    bytes.len(),
                    total
                ));
            }
            let dumped = bytes.len().min(HEX_CAP);
            return CellView {
                kind,
                shown: Shown::Binary {
                    total,
                    dump: hex_dump(&bytes[..dumped]),
                    dumped,
                    image: image_info(&bytes),
                    bytes,
                },
                note,
            };
        }
        _ => value.to_string(),
    };
    let (text, truncated) = cap_text(&full, TEXT_CAP);
    CellView {
        kind,
        shown: Shown::Text {
            text: text.to_string(),
            truncated,
        },
        note,
    }
}

/// The first `cap` bytes of `text`, cut at a character boundary, and whether
/// anything was left out.
pub fn cap_text(text: &str, cap: usize) -> (&str, bool) {
    if text.len() <= cap {
        return (text, false);
    }
    let mut end = cap;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

/// Checks that `text` is one JSON value, as the panel's editor saves it.
pub fn validate_json(text: &str) -> Result<(), String> {
    serde_json::from_str::<serde_json::Value>(text)
        .map(|_| ())
        .map_err(|e| format!("Not valid JSON: {e}"))
}

/// Indents JSON by two spaces. Keys keep their order and numbers keep every
/// digit, because the text is re-laid rather than parsed into values.
pub fn pretty_json(text: &str) -> Result<String, String> {
    validate_json(text)?;
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut chars = text.chars().peekable();
    let newline = |out: &mut String, depth: usize| {
        out.push('\n');
        for _ in 0..depth {
            out.push_str("  ");
        }
    };
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            '{' | '[' => {
                out.push(c);
                // An empty object or array stays on one line.
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
                let close = if c == '{' { '}' } else { ']' };
                if chars.peek() == Some(&close) {
                    chars.next();
                    out.push(close);
                } else {
                    depth += 1;
                    newline(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                newline(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(',');
                newline(&mut out, depth);
            }
            ':' => out.push_str(": "),
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
    }
    Ok(out)
}

/// Indents XML by two spaces, one tag per line; an element holding only text
/// stays on one line. Text that does not nest cleanly comes back unchanged.
pub fn pretty_xml(text: &str) -> String {
    #[derive(PartialEq)]
    enum Tok<'a> {
        Open(&'a str),
        Close(&'a str),
        Leaf(&'a str),
        Text(&'a str),
    }
    let mut toks = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(body) = rest.strip_prefix('<') {
            let end_marker = if body.starts_with("!--") {
                "-->"
            } else if body.starts_with("![CDATA[") {
                "]]>"
            } else if body.starts_with('?') {
                "?>"
            } else {
                ">"
            };
            let Some(end) = rest.find(end_marker) else {
                return text.to_string();
            };
            let tag = &rest[..end + end_marker.len()];
            rest = &rest[tag.len()..];
            toks.push(if tag.starts_with("</") {
                Tok::Close(tag)
            } else if tag.ends_with("/>") || tag.starts_with("<?") || tag.starts_with("<!") {
                Tok::Leaf(tag)
            } else {
                Tok::Open(tag)
            });
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let chunk = rest[..end].trim();
            if !chunk.is_empty() {
                toks.push(Tok::Text(chunk));
            }
            rest = &rest[end..];
        }
    }
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    let mut depth = 0usize;
    let mut i = 0;
    let line = |out: &mut String, depth: usize, s: &str| {
        if !out.is_empty() {
            out.push('\n');
        }
        for _ in 0..depth {
            out.push_str("  ");
        }
        out.push_str(s);
    };
    while i < toks.len() {
        match (&toks[i], toks.get(i + 1), toks.get(i + 2)) {
            (Tok::Open(open), Some(Tok::Text(t)), Some(Tok::Close(close))) => {
                line(&mut out, depth, &format!("{open}{t}{close}"));
                i += 3;
                continue;
            }
            (Tok::Open(open), Some(Tok::Close(close)), _) => {
                line(&mut out, depth, &format!("{open}{close}"));
                i += 2;
                continue;
            }
            (Tok::Open(open), _, _) => {
                line(&mut out, depth, open);
                depth += 1;
            }
            (Tok::Close(close), _, _) => {
                let Some(d) = depth.checked_sub(1) else {
                    return text.to_string();
                };
                depth = d;
                line(&mut out, depth, close);
            }
            (Tok::Leaf(s) | Tok::Text(s), _, _) => line(&mut out, depth, s),
        }
        i += 1;
    }
    if depth != 0 {
        return text.to_string();
    }
    out
}

/// Bytes in a `bytea` value as the server writes it (`\x…` hex, or the
/// older escape format).
pub fn bytea_len(text: &str) -> usize {
    match text.strip_prefix("\\x") {
        Some(hex) => hex.len() / 2,
        None => escape_bytes(text, usize::MAX).len(),
    }
}

/// Decodes a `bytea` value, up to `cap` bytes.
pub fn decode_bytea(text: &str, cap: usize) -> Vec<u8> {
    match text.strip_prefix("\\x") {
        Some(hex) => hex
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .take(cap)
            .map_while(|pair| {
                let hi = (pair[0] as char).to_digit(16)?;
                let lo = (pair[1] as char).to_digit(16)?;
                Some((hi * 16 + lo) as u8)
            })
            .collect(),
        None => escape_bytes(text, cap),
    }
}

/// `bytea_output = escape`: `\\` is a backslash and `\ooo` an octal byte.
fn escape_bytes(text: &str, cap: usize) -> Vec<u8> {
    let raw = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < raw.len() && out.len() < cap {
        if raw[i] == b'\\' {
            if raw.get(i + 1) == Some(&b'\\') {
                out.push(b'\\');
                i += 2;
                continue;
            }
            if let Some(oct) = raw.get(i + 1..i + 4)
                && oct.iter().all(|b| (b'0'..=b'7').contains(b))
            {
                let v = oct
                    .iter()
                    .fold(0u32, |acc, b| acc * 8 + u32::from(b - b'0'));
                out.push(v as u8);
                i += 4;
                continue;
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    out
}

/// `offset | hex | ascii`, sixteen bytes a line:
/// `00000000  48 65 6c 6c 6f 00 01 02  03 04 05 06 07 08 09 0a  |Hello...........|`
pub fn hex_dump(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 4 + bytes.len() / 16 * 12);
    for (line, chunk) in bytes.chunks(16).enumerate() {
        if line > 0 {
            out.push('\n');
        }
        out.push_str(&format!("{:08x} ", line * 16));
        for i in 0..16 {
            if i == 8 {
                out.push(' ');
            }
            match chunk.get(i) {
                Some(b) => out.push_str(&format!(" {b:02x}")),
                None => out.push_str("   "),
            }
        }
        out.push_str("  |");
        out.extend(chunk.iter().map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '.'
            }
        }));
        out.push('|');
    }
    out
}

/// Recognises PNG, JPEG, GIF and WebP by their magic bytes, and reads the
/// picture's size from the header when it can.
pub fn image_info(bytes: &[u8]) -> Option<ImageInfo> {
    let be16 = |at: usize| Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let le16 = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let be32 = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let le24 = |at: usize| {
        let b = bytes.get(at..at + 3)?;
        Some(u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16)
    };
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let size = (bytes.get(12..16) == Some(b"IHDR"))
            .then(|| Some((be32(16)?, be32(20)?)))
            .flatten();
        return Some(ImageInfo {
            kind: ImageKind::Png,
            size,
        });
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        let size = le16(6).zip(le16(8)).map(|(w, h)| (w.into(), h.into()));
        return Some(ImageInfo {
            kind: ImageKind::Gif,
            size,
        });
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        // Walk the segments to the first start-of-frame marker.
        let mut at = 2;
        let mut size = None;
        while at + 4 <= bytes.len() {
            if bytes[at] != 0xff {
                break;
            }
            let marker = bytes[at + 1];
            if marker == 0xff {
                at += 1;
                continue;
            }
            let Some(len) = be16(at + 2) else { break };
            let is_sof = (0xc0..=0xcf).contains(&marker) && ![0xc4, 0xc8, 0xcc].contains(&marker);
            if is_sof {
                size = be16(at + 7)
                    .zip(be16(at + 5))
                    .map(|(w, h)| (w.into(), h.into()));
                break;
            }
            at += 2 + usize::from(len);
        }
        return Some(ImageInfo {
            kind: ImageKind::Jpeg,
            size,
        });
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let size = match bytes.get(12..16) {
            Some(b"VP8 ") => le16(26)
                .zip(le16(28))
                .map(|(w, h)| (u32::from(w & 0x3fff), u32::from(h & 0x3fff))),
            Some(b"VP8L") => bytes.get(21..25).map(|b| {
                let bits = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
            }),
            Some(b"VP8X") => le24(24).zip(le24(27)).map(|(w, h)| (w + 1, h + 1)),
            _ => None,
        };
        return Some(ImageInfo {
            kind: ImageKind::Webp,
            size,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_indented_keeping_key_order_and_digits() {
        let pretty = pretty_json(
            r#"{"z":1,"a":[1, 2,{}],"n":12345678901234567890.123,"s":"a,{b}:\"c\"","e":[]}"#,
        )
        .unwrap();
        assert_eq!(
            pretty,
            "{\n  \"z\": 1,\n  \"a\": [\n    1,\n    2,\n    {}\n  ],\n  \"n\": 12345678901234567890.123,\n  \"s\": \"a,{b}:\\\"c\\\"\",\n  \"e\": []\n}"
        );
        assert_eq!(pretty_json("  42 ").unwrap(), "42");
        assert!(pretty_json("{\"a\":").is_err());
        assert!(validate_json("[1, 2]").is_ok());
        assert!(validate_json("{'a': 1}").is_err());
    }

    #[test]
    fn invalid_json_in_a_json_column_is_shown_as_it_is() {
        let v = view("jsonb", Some("{oops"));
        assert_eq!(
            v.shown,
            Shown::Text {
                text: "{oops".into(),
                truncated: false
            }
        );
        assert!(v.note.is_some());
    }

    #[test]
    fn xml_is_indented_with_text_elements_on_one_line() {
        let xml = r#"<?xml version="1.0"?><root a="1"><item>one</item><item/><!-- c --><group><x>2</x><empty></empty></group></root>"#;
        assert_eq!(
            pretty_xml(xml),
            "<?xml version=\"1.0\"?>\n<root a=\"1\">\n  <item>one</item>\n  <item/>\n  <!-- c -->\n  <group>\n    <x>2</x>\n    <empty></empty>\n  </group>\n</root>"
        );
        // Text that does not nest comes back as it was.
        assert_eq!(pretty_xml("<a><b></a>"), "<a><b></a>");
        assert_eq!(pretty_xml("plain text"), "plain text");
        assert_eq!(pretty_xml("<a"), "<a");
    }

    #[test]
    fn hex_dump_lists_offset_hex_and_ascii() {
        let bytes: Vec<u8> = b"Hello, world!\n\x00\x01ABC".to_vec();
        let dump = hex_dump(&bytes);
        let lines: Vec<&str> = dump.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0],
            "00000000  48 65 6c 6c 6f 2c 20 77  6f 72 6c 64 21 0a 00 01  |Hello, world!...|"
        );
        assert_eq!(
            lines[1],
            "00000010  41 42 43                                          |ABC|"
        );
        // Every line has the same width up to the ASCII column.
        assert_eq!(lines[0].find('|'), lines[1].find('|'));
        assert_eq!(hex_dump(&[]), "");
    }

    #[test]
    fn bytea_decodes_hex_and_escape_formats() {
        assert_eq!(decode_bytea("\\x48656c6c6f", usize::MAX), b"Hello");
        assert_eq!(bytea_len("\\x48656c6c6f"), 5);
        assert_eq!(decode_bytea("\\x48656c6c6f", 2), b"He");
        assert_eq!(decode_bytea("a\\\\b\\001", usize::MAX), b"a\\b\x01");
        assert_eq!(bytea_len("a\\\\b\\001"), 4);
    }

    #[test]
    fn bytea_view_caps_the_dump() {
        let hex: String = std::iter::repeat_n("ab", HEX_CAP + 100).collect();
        let v = view("bytea", Some(&format!("\\x{hex}")));
        let Shown::Binary {
            total,
            dumped,
            dump,
            image,
            ..
        } = v.shown
        else {
            panic!("not binary");
        };
        assert_eq!(total, HEX_CAP + 100);
        assert_eq!(dumped, HEX_CAP);
        assert_eq!(dump.lines().count(), HEX_CAP / 16);
        assert_eq!(image, None);
    }

    #[test]
    fn images_are_recognised_by_magic_bytes_with_their_size() {
        let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png.extend(640u32.to_be_bytes());
        png.extend(480u32.to_be_bytes());
        assert_eq!(
            image_info(&png),
            Some(ImageInfo {
                kind: ImageKind::Png,
                size: Some((640, 480))
            })
        );

        let gif = b"GIF89a\x20\x00\x10\x00rest";
        assert_eq!(
            image_info(gif),
            Some(ImageInfo {
                kind: ImageKind::Gif,
                size: Some((32, 16))
            })
        );

        // SOI, an APP0 segment of 4 bytes, then SOF0 with 8 bits, 100 x 200.
        let jpeg = [
            0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x00,
            0x64, 0x00, 0xc8,
        ];
        assert_eq!(
            image_info(&jpeg),
            Some(ImageInfo {
                kind: ImageKind::Jpeg,
                size: Some((200, 100))
            })
        );

        let mut webp = b"RIFF\x00\x00\x00\x00WEBPVP8X".to_vec();
        webp.extend([0u8; 8]); // chunk size + flags + reserved
        webp.extend([0x3f, 0x01, 0x00]); // width - 1 = 319
        webp.extend([0xef, 0x00, 0x00]); // height - 1 = 239
        assert_eq!(
            image_info(&webp),
            Some(ImageInfo {
                kind: ImageKind::Webp,
                size: Some((320, 240))
            })
        );

        // Magic alone is enough; the size is optional.
        assert_eq!(
            image_info(&[0xff, 0xd8, 0xff]).map(|i| i.kind),
            Some(ImageKind::Jpeg)
        );
        assert_eq!(image_info(b"GIF8"), None);
        assert_eq!(image_info(b"hello world"), None);
        assert_eq!(image_info(b"RIFF\x00\x00\x00\x00WAVE"), None);
    }

    #[test]
    fn long_text_is_cut_at_a_character_boundary() {
        assert_eq!(cap_text("abc", 3), ("abc", false));
        assert_eq!(cap_text("aé", 2), ("a", true));
        let big = "x".repeat(TEXT_CAP + 5);
        let v = view("text", Some(&big));
        let Shown::Text { text, truncated } = v.shown else {
            panic!("not text");
        };
        assert_eq!(text.len(), TEXT_CAP);
        assert!(truncated);
        assert_eq!(view("int4", None).shown, Shown::Null);
    }
}
