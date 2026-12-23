//! Lossless parser/writer for 1C's V8 text serialization.
//!
//! `CONFIG` metadata files (and `DBSCHEMA`, `PARAMS` plain values) are stored
//! as UTF-8 text in a small JSON-like notation:
//!
//! * a list is `{...}` with comma-separated slots;
//! * a string is `"..."` where a literal quote is written as `""` and any
//!   other character (including CR/LF) is stored verbatim;
//! * everything else is a bare atom: integers and decimals, dates such as
//!   `00010101`, GUIDs, identifiers, and `#base64:` payloads.
//!
//! An empty slot is written by two adjacent commas (`{a,,b}`) or a trailing
//! comma (`{a,}`), so `{a}` and `{a,}` are different values: the first is a
//! one-element list, the second a two-element list whose last element is
//! empty. [`V8Value::Atom`] with an empty string models such a slot.
//!
//! # Losslessness
//!
//! The AST keeps tokens as text: numbers are not converted to `f64` and
//! `true`/`false` stay atoms, so `00010101`, `1.10` or a GUID survive exactly.
//! [`write`] emits the canonical form `{a,b,{c,"d"}}` - no whitespace between
//! tokens. Whitespace is therefore *not* represented in the AST, and input
//! that is already canonical is reproduced byte for byte
//! ([`round_trip_identical`]). Real `CONFIG` files use CRLF between tokens, so
//! they round-trip to an equal AST but not to identical bytes.
//!
//! One atom needs special treatment: a `#base64:` payload is wrapped every 64
//! characters with CRLF in real files. Whitespace inside such a payload is not
//! significant, so it is dropped and the atom holds `#base64:<payload>`. This
//! is the only place where non-whitespace bytes are affected, and it keeps the
//! AST canonical.

use std::fmt;

/// A value in 1C's V8 text serialization.
///
/// `Atom` is any unquoted token (number, date, GUID, identifier, `#base64:`
/// payload) or the empty string for an empty list slot; `String` is a quoted
/// string with its escapes already resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum V8Value {
    Atom(String),
    String(String),
    List(Vec<V8Value>),
}

impl V8Value {
    /// Text of a `String` or `Atom` value, `None` for a list.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            V8Value::Atom(s) | V8Value::String(s) => Some(s),
            V8Value::List(_) => None,
        }
    }

    /// Text of an `Atom` value only.
    pub fn as_atom(&self) -> Option<&str> {
        match self {
            V8Value::Atom(s) => Some(s),
            _ => None,
        }
    }

    /// Text of a quoted `String` value only.
    pub fn as_quoted_str(&self) -> Option<&str> {
        match self {
            V8Value::String(s) => Some(s),
            _ => None,
        }
    }

    /// Elements of a `List`, `None` for atoms and strings.
    pub fn as_list(&self) -> Option<&[V8Value]> {
        match self {
            V8Value::List(items) => Some(items),
            _ => None,
        }
    }

    /// Number of list elements; `0` for atoms and strings.
    pub fn len(&self) -> usize {
        match self {
            V8Value::List(items) => items.len(),
            _ => 0,
        }
    }

    /// `true` when this is an empty list or an empty atom/string.
    pub fn is_empty(&self) -> bool {
        match self {
            V8Value::List(items) => items.is_empty(),
            V8Value::Atom(s) | V8Value::String(s) => s.is_empty(),
        }
    }

    /// Element at `index` of a list, `None` otherwise.
    pub fn get(&self, index: usize) -> Option<&V8Value> {
        self.as_list()?.get(index)
    }

    /// Replace element `index` of a list, returning the old value.
    ///
    /// If `index` is past the end the list is padded with empty atoms
    /// ([`V8Value::Atom`] of `""`), matching the empty-slot representation.
    /// Returns `None` (and changes nothing) when `self` is not a list.
    pub fn set(&mut self, index: usize, value: V8Value) -> Option<V8Value> {
        let V8Value::List(items) = self else {
            return None;
        };
        while items.len() <= index {
            items.push(V8Value::Atom(String::new()));
        }
        Some(std::mem::replace(&mut items[index], value))
    }
}

/// Error from [`parse`], located by 1-based line and column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V8TextError {
    /// 1-based line (counted by `\n`).
    pub line: usize,
    /// 1-based column in Unicode scalar values.
    pub column: usize,
    pub message: String,
}

impl fmt::Display for V8TextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}, column {}: {}", self.line, self.column, self.message)
    }
}

impl std::error::Error for V8TextError {}

/// Maximum nesting of `{...}` lists accepted by [`parse`].
const MAX_DEPTH: usize = 256;

/// 1-based line/column of a byte offset in `text`.
fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let mut line = 1;
    let mut column = 1;
    for (i, ch) in text.char_indices() {
        if i >= offset {
            break;
        }
        if ch == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    (line, column)
}

/// Parse one V8 text value (an optional leading UTF-8 BOM is ignored).
pub fn parse(text: &str) -> Result<V8Value, V8TextError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut parser = Parser {
        text,
        pos: 0,
        depth: 0,
    };
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != text.len() {
        return Err(parser.error(parser.pos, "trailing data after value"));
    }
    Ok(value)
}

struct Parser<'a> {
    text: &'a str,
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn bytes(&self) -> &'a [u8] {
        self.text.as_bytes()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes().get(self.pos).copied()
    }

    fn error(&self, offset: usize, message: impl Into<String>) -> V8TextError {
        let (line, column) = line_col(self.text, offset);
        V8TextError {
            line,
            column,
            message: message.into(),
        }
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            match b {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn parse_value(&mut self) -> Result<V8Value, V8TextError> {
        self.skip_ws();
        match self.peek() {
            None => Err(self.error(self.pos, "unexpected end of input")),
            Some(b'{') => self.parse_list(),
            Some(b'"') => self.parse_string(),
            Some(_) => self.parse_atom(),
        }
    }

    fn parse_list(&mut self) -> Result<V8Value, V8TextError> {
        self.pos += 1; // '{'
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.error(self.pos, "list nesting too deep"));
        }
        let mut items = Vec::with_capacity(4);
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(V8Value::List(items));
        }
        loop {
            self.skip_ws();
            match self.peek() {
                None => return Err(self.error(self.pos, "unterminated list")),
                // An empty slot: `{a,,b}` or `{a,}`.
                Some(b',') | Some(b'}') => items.push(V8Value::Atom(String::new())),
                Some(_) => items.push(self.parse_value()?),
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(V8Value::List(items));
                }
                None => return Err(self.error(self.pos, "unterminated list")),
                Some(b) => {
                    return Err(self.error(
                        self.pos,
                        format!("expected ',' or '}}', found {:?}", b as char),
                    ))
                }
            }
        }
    }

    fn parse_string(&mut self) -> Result<V8Value, V8TextError> {
        self.pos += 1; // opening '"'
        let mut out = String::new();
        let mut chunk = self.pos;
        loop {
            if self.pos >= self.text.len() {
                return Err(self.error(self.pos, "unterminated string"));
            }
            if self.bytes()[self.pos] == b'"' {
                if self.pos + 1 < self.text.len() && self.bytes()[self.pos + 1] == b'"' {
                    out.push_str(&self.text[chunk..self.pos]);
                    out.push('"');
                    self.pos += 2;
                    chunk = self.pos;
                    continue;
                }
                out.push_str(&self.text[chunk..self.pos]);
                self.pos += 1;
                return Ok(V8Value::String(out));
            }
            self.pos += 1;
        }
    }

    fn parse_atom(&mut self) -> Result<V8Value, V8TextError> {
        if self.text[self.pos..].starts_with("#base64:") {
            return self.parse_base64_atom();
        }
        let start = self.pos;
        while let Some(b) = self.peek() {
            match b {
                b' ' | b'\t' | b'\r' | b'\n' | b'{' | b'}' | b',' => break,
                _ => self.pos += 1,
            }
        }
        if self.pos == start {
            return Err(self.error(start, "unexpected character"));
        }
        Ok(V8Value::Atom(self.text[start..self.pos].to_string()))
    }

    /// `#base64:` payloads may contain line breaks; they are dropped so the
    /// atom is canonical.
    fn parse_base64_atom(&mut self) -> Result<V8Value, V8TextError> {
        self.pos += "#base64:".len();
        let mut payload = String::new();
        while let Some(b) = self.peek() {
            match b {
                b',' | b'}' => break,
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => {
                    let ch = self.text[self.pos..]
                        .chars()
                        .next()
                        .expect("peek() returned a byte, so a char exists");
                    payload.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        Ok(V8Value::Atom(format!("#base64:{}", payload)))
    }
}

/// Write `value` in canonical form (no whitespace between tokens).
pub fn write(value: &V8Value) -> String {
    let mut out = String::with_capacity(value_size_hint(value).min(1 << 20));
    write_into(value, &mut out);
    out
}

fn value_size_hint(value: &V8Value) -> usize {
    match value {
        V8Value::Atom(s) => s.len(),
        V8Value::String(s) => s.len() + 2,
        V8Value::List(items) => {
            2 + items.len().saturating_sub(1)
                + items.iter().map(value_size_hint).sum::<usize>()
        }
    }
}

fn write_into(value: &V8Value, out: &mut String) {
    match value {
        V8Value::Atom(s) => out.push_str(s),
        V8Value::String(s) => {
            out.push('"');
            if s.contains('"') {
                for ch in s.chars() {
                    if ch == '"' {
                        out.push('"');
                    }
                    out.push(ch);
                }
            } else {
                out.push_str(s);
            }
            out.push('"');
        }
        V8Value::List(items) => {
            out.push('{');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_into(item, out);
            }
            out.push('}');
        }
    }
}

/// `true` when `text` parses and [`write`] reproduces it byte for byte, i.e.
/// the text is already canonical.
pub fn round_trip_identical(text: &str) -> bool {
    match parse(text) {
        Ok(value) => write(&value) == text,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(s: &str) -> V8Value {
        V8Value::Atom(s.to_string())
    }

    fn string(s: &str) -> V8Value {
        V8Value::String(s.to_string())
    }

    fn list(items: Vec<V8Value>) -> V8Value {
        V8Value::List(items)
    }

    #[test]
    fn parses_and_writes_small_list() {
        let text = "{a,b,{c,\"d\"}}";
        let value = parse(text).unwrap();
        assert_eq!(
            value,
            list(vec![
                atom("a"),
                atom("b"),
                list(vec![atom("c"), string("d")]),
            ])
        );
        assert_eq!(write(&value), text);
    }

    #[test]
    fn parses_nested_and_empty_lists() {
        assert_eq!(parse("{}").unwrap(), list(vec![]));
        assert_eq!(
            parse("{{},{{a}}}").unwrap(),
            list(vec![
                list(vec![]),
                list(vec![list(vec![atom("a")])]),
            ])
        );
        assert_eq!(write(&parse("{}").unwrap()), "{}");
        assert_eq!(write(&parse("{{},{{a}}}").unwrap()), "{{},{{a}}}");
    }

    #[test]
    fn preserves_empty_slots() {
        // `{a}` is one element, `{a,}` is two (the second empty), `{a,,b}` three.
        assert_eq!(parse("{a}").unwrap(), list(vec![atom("a")]));
        assert_eq!(parse("{a,}").unwrap(), list(vec![atom("a"), atom("")]));
        assert_eq!(
            parse("{a,,b}").unwrap(),
            list(vec![atom("a"), atom(""), atom("b")])
        );
        assert_eq!(write(&parse("{a,}").unwrap()), "{a,}");
        assert_eq!(write(&parse("{a,,b}").unwrap()), "{a,,b}");
        assert_eq!(parse("{,}").unwrap(), list(vec![atom(""), atom("")]));
    }

    #[test]
    fn strings_with_doubled_quotes() {
        assert_eq!(parse("\"a\"\"b\"").unwrap(), string("a\"b"));
        assert_eq!(parse("\"\"\"\"").unwrap(), string("\""));
        assert_eq!(parse("\"\"").unwrap(), string(""));
        assert_eq!(write(&string("a\"b")), "\"a\"\"b\"");
        assert_eq!(write(&parse("\"\"\"\"").unwrap()), "\"\"\"\"");
    }

    #[test]
    fn strings_with_newlines_and_unicode() {
        let text = "\"line1\r\nline2\nПривет\"";
        let value = parse(text).unwrap();
        assert_eq!(value, string("line1\r\nline2\nПривет"));
        assert_eq!(write(&value), text);
    }

    #[test]
    fn atom_only_and_token_text_is_kept() {
        assert_eq!(parse("123").unwrap(), atom("123"));
        assert_eq!(parse("00010101").unwrap(), atom("00010101"));
        assert_eq!(parse("-12.50").unwrap(), atom("-12.50"));
        assert_eq!(write(&atom("00010101")), "00010101");
        // Numbers are not normalized through f64.
        assert_eq!(write(&parse("1.10").unwrap()), "1.10");
        let guid = "5f302bc2-6ac6-4948-b17c-d66a39b94667";
        assert_eq!(parse(guid).unwrap(), atom(guid));
    }

    #[test]
    fn base64_atom_drops_insignificant_whitespace() {
        let value = parse("{#base64:QUJD\r\nREVG\n}").unwrap();
        assert_eq!(value, list(vec![atom("#base64:QUJDREVG")]));
        assert_eq!(write(&value), "{#base64:QUJDREVG}");
        // A single-line payload is already canonical.
        assert!(round_trip_identical("{#base64:QUJDREVG}"));
    }

    #[test]
    fn ignores_bom_and_surrounding_whitespace() {
        let value = parse("\u{feff}\r\n { a , b } \r\n").unwrap();
        assert_eq!(value, list(vec![atom("a"), atom("b")]));
        assert_eq!(write(&value), "{a,b}");
        // The BOM and the whitespace are not part of the canonical form.
        assert!(!round_trip_identical("\u{feff}{a,b}"));
        assert!(!round_trip_identical("{ a,b}"));
    }

    #[test]
    fn reports_missing_separator_with_position() {
        let err = parse("{a b}").unwrap_err();
        assert_eq!((err.line, err.column), (1, 4));
        assert!(err.message.contains("expected ',' or '}'"), "{}", err);
    }

    #[test]
    fn reports_unterminated_list_at_end() {
        let err = parse("{a,b").unwrap_err();
        assert_eq!((err.line, err.column), (1, 5));
        assert_eq!(err.message, "unterminated list");
    }

    #[test]
    fn reports_unterminated_string_at_end() {
        let err = parse("\"abc").unwrap_err();
        assert_eq!((err.line, err.column), (1, 5));
        assert_eq!(err.message, "unterminated string");
    }

    #[test]
    fn reports_trailing_data() {
        let err = parse("{a}x").unwrap_err();
        assert_eq!((err.line, err.column), (1, 4));
        assert_eq!(err.message, "trailing data after value");
    }

    #[test]
    fn reports_position_across_lines() {
        let err = parse("{\n a b\n}").unwrap_err();
        assert_eq!((err.line, err.column), (2, 4));
        let err = parse("\n\n").unwrap_err();
        assert_eq!((err.line, err.column), (3, 1));
        assert_eq!(err.message, "unexpected end of input");
    }

    #[test]
    fn reports_unexpected_top_level_character() {
        let err = parse(",").unwrap_err();
        assert_eq!((err.line, err.column), (1, 1));
        assert_eq!(err.message, "unexpected character");
    }

    #[test]
    fn accessors_read_and_edit_lists() {
        let mut value = parse("{a,\"b\",{c}}").unwrap();
        assert_eq!(value.len(), 3);
        assert!(!value.is_empty());
        assert_eq!(value.get(0).unwrap().as_str(), Some("a"));
        assert_eq!(value.get(1).unwrap().as_str(), Some("b"));
        assert!(value.get(1).unwrap().as_quoted_str().is_some());
        assert!(value.get(0).unwrap().as_atom().is_some());
        assert_eq!(value.get(2).unwrap().as_list().unwrap().len(), 1);
        assert!(value.get(3).is_none());

        assert_eq!(value.set(0, atom("z")), Some(atom("a")));
        assert_eq!(value.get(0), Some(&atom("z")));
        // Setting past the end pads with empty atoms.
        assert_eq!(value.set(5, atom("q")), Some(atom("")));
        assert_eq!(value.len(), 6);
        assert_eq!(value.get(3), Some(&atom("")));
        assert_eq!(value.get(5), Some(&atom("q")));
        assert_eq!(write(&value), "{z,\"b\",{c},,,q}");

        // Non-lists are left untouched.
        let mut single = atom("x");
        assert_eq!(single.set(0, atom("y")), None);
        assert_eq!(single, atom("x"));
    }

    #[test]
    fn round_trip_identical_helper() {
        assert!(round_trip_identical("{a,b,{c,\"d\"}}"));
        assert!(round_trip_identical("{}"));
        assert!(round_trip_identical("{2,5f302bc2-6ac6-4948-b17c-d66a39b94667,}"));
        assert!(!round_trip_identical("{ a,b}"));
        assert!(!round_trip_identical("{a,b,\n}"));
        assert!(!round_trip_identical("{a"));
        assert!(!round_trip_identical(""));
    }

    #[test]
    fn deep_nesting_is_rejected() {
        let text = format!("{}x{}", "{".repeat(MAX_DEPTH + 1), "}".repeat(MAX_DEPTH + 1));
        let err = parse(&text).unwrap_err();
        assert!(err.message.contains("nesting too deep"), "{}", err);
    }

    // -----------------------------------------------------------------------
    // Real CONFIG files
    // -----------------------------------------------------------------------

    fn unescape_bundle_data(data: &str) -> String {
        let mut out = String::with_capacity(data.len());
        let mut chars = data.chars();
        while let Some(ch) = chars.next() {
            if ch != '\\' {
                out.push(ch);
                continue;
            }
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        }
        out
    }

    /// Split the `#CONFIG-BUNDLE 1` text from
    /// [`crate::core::persist::configuration_text_from_cd1`] into
    /// `(file name, unescaped V8 text)` pairs.
    fn config_bundle_files(bundle: &str) -> Vec<(String, String)> {
        let mut files = Vec::new();
        let mut pending: Option<String> = None;
        for line in bundle.lines() {
            if let Some(name) = line.strip_prefix("#FILE ") {
                pending = Some(name.to_string());
            } else if let Some(data) = line.strip_prefix("#DATA ") {
                if let Some(name) = pending.take() {
                    files.push((name, unescape_bundle_data(data)));
                }
            }
        }
        files
    }

    #[test]
    fn round_trips_real_config_files() {
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let bundle = crate::core::persist::configuration_text_from_cd1(path).unwrap();
        let files = config_bundle_files(&bundle);
        assert!(!files.is_empty(), "bundle contains no CONFIG files");

        let mut identical = Vec::new();
        let mut different = Vec::new();
        for (name, text) in &files {
            let value = parse(text).unwrap_or_else(|e| panic!("{}: {}", name, e));
            let written = write(&value);
            let reparsed = parse(&written).unwrap_or_else(|e| panic!("{} rewritten: {}", name, e));
            assert_eq!(value, reparsed, "{}: AST changed after rewrite", name);
            // Canonicalization is idempotent.
            assert_eq!(write(&reparsed), written, "{}: write is not idempotent", name);
            if &written == text {
                identical.push(name.clone());
            } else {
                // Only whitespace (between tokens or inside #base64 payloads)
                // can differ: the AST keeps every token exactly.
                assert!(
                    text.chars().any(char::is_whitespace),
                    "{}: differs from canonical form without whitespace",
                    name
                );
                different.push(name.clone());
            }
        }

        // `root` is `{2,<guid>,}` with no whitespace, so it must be byte-identical.
        assert!(
            identical.iter().any(|n| n == "root"),
            "root should round-trip byte-identically, identical: {:?}",
            identical
        );
        // Everything else in this infobase is CRLF-formatted or has wrapped
        // #base64 payloads, so canonicalization changes the bytes.
        assert!(!different.is_empty(), "expected some non-identical files");
    }
}
