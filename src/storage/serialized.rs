//! Decoder for 1C's internal JSON-like value serialization.
//!
//! A `ХранилищеЗначения` column in a `.dt` dump stores raw bytes: a short
//! binary header followed by a UTF-8 (usually with BOM) text representation of
//! the value. The grammar is close to JSON but uses unquoted GUIDs and typed
//! wrappers such as `{"S", "text"}`, `{"#", guid, {count, ...}}`.
//!
//! The decoder is deliberately tolerant: only the constructs observed in real
//! dumps are interpreted, unknown type GUIDs fall back to heuristics or
//! `Undefined`, and malformed input returns `None` instead of failing the
//! whole database load.

use std::collections::BTreeMap;

use crate::core::value::{Ref, Value};

/// Well-known built-in type GUIDs used inside serialized values.
const GUID_MAP: &str = "3d48feae-a9c6-4c5a-a099-9eb6477630c6";
const GUID_STRUCTURE: &str = "4238019d-7e49-4fc9-91db-b6b951d5cf8e";

#[derive(Debug, Clone)]
enum Raw {
    Str(String),
    Num(f64),
    Guid(String),
    Bool(bool),
    Null,
    Bare(String),
    List(Vec<Raw>),
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if b == b' ' || b == b'\t' || b == b'\r' || b == b'\n' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Option<Raw> {
        let b = self.peek()?;
        match b {
            b'{' => self.parse_list(),
            b'"' => self.parse_string().map(Raw::Str),
            _ => self.parse_bare(),
        }
    }

    fn parse_list(&mut self) -> Option<Raw> {
        self.expect(b'{')?;
        let mut items = Vec::new();
        loop {
            match self.peek()? {
                b'}' => {
                    self.pos += 1;
                    return Some(Raw::List(items));
                }
                _ => {
                    let value = self.parse_value()?;
                    items.push(value);
                    match self.peek()? {
                        b',' => {
                            self.pos += 1;
                        }
                        b'}' => {
                            self.pos += 1;
                            return Some(Raw::List(items));
                        }
                        _ => return None,
                    }
                }
            }
        }
    }

    fn expect(&mut self, b: u8) -> Option<()> {
        if self.peek()? == b {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        self.expect(b'"')?;
        let mut out = String::new();
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            match b {
                b'"' => return Some(out),
                b'\\' => {
                    let esc = *self.bytes.get(self.pos)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hi = self.read_hex4()?;
                            if (0xD800..=0xDBFF).contains(&hi) {
                                // Surrogate pair: expect `\uXXXX` low half.
                                if self.bytes.get(self.pos) == Some(&b'\\')
                                    && self.bytes.get(self.pos + 1) == Some(&b'u')
                                {
                                    self.pos += 2;
                                    let lo = self.read_hex4()?;
                                    if (0xDC00..=0xDFFF).contains(&lo) {
                                        let cp = 0x10000
                                            + ((hi as u32 - 0xD800) << 10)
                                            + (lo as u32 - 0xDC00);
                                        if let Some(ch) = char::from_u32(cp) {
                                            out.push(ch);
                                            continue;
                                        }
                                    }
                                }
                                out.push('\u{FFFD}');
                            } else {
                                out.push(char::from_u32(hi as u32).unwrap_or('\u{FFFD}'));
                            }
                        }
                        other => out.push(other as char),
                    }
                }
                _ => {
                    // Decode the UTF-8 sequence starting at `b`.
                    let start = self.pos - 1;
                    let width = utf8_width(b);
                    let end = (start + width).min(self.bytes.len());
                    match std::str::from_utf8(&self.bytes[start..end]) {
                        Ok(s) => {
                            out.push_str(s);
                            self.pos = end;
                        }
                        Err(_) => out.push('\u{FFFD}'),
                    }
                }
            }
        }
        None
    }

    fn read_hex4(&mut self) -> Option<u16> {
        let slice = self.bytes.get(self.pos..self.pos + 4)?;
        let text = std::str::from_utf8(slice).ok()?;
        let value = u16::from_str_radix(text, 16).ok()?;
        self.pos += 4;
        Some(value)
    }

    fn parse_bare(&mut self) -> Option<Raw> {
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b',' | b'}' | b'{' | b' ' | b'\t' | b'\r' | b'\n') {
                break;
            }
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        let lower = text.to_ascii_lowercase();
        if let Ok(n) = text.parse::<f64>() {
            return Some(Raw::Num(n));
        }
        Some(match lower.as_str() {
            "true" => Raw::Bool(true),
            "false" => Raw::Bool(false),
            "null" => Raw::Null,
            _ if text.contains('-') => Raw::Guid(text.to_ascii_lowercase()),
            _ => Raw::Bare(text.to_string()),
        })
    }
}

fn utf8_width(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >> 5 == 0b110 {
        2
    } else if first >> 4 == 0b1110 {
        3
    } else if first >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

/// Decodes the textual payload of a `ХранилищеЗначения` cell.
fn decode_raw(raw: &Raw) -> Value {
    match raw {
        Raw::Str(s) => Value::String(s.clone()),
        Raw::Num(n) => Value::Number(*n),
        Raw::Bool(b) => Value::Bool(*b),
        Raw::Null => Value::Null,
        Raw::Guid(g) => Value::String(g.clone()),
        Raw::Bare(b) => match b.to_ascii_lowercase().as_str() {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            "null" => Value::Null,
            "undefined" | "неопределено" => Value::Undefined,
            _ => Value::String(b.clone()),
        },
        Raw::List(items) => decode_list(items),
    }
}

fn decode_list(items: &[Raw]) -> Value {
    if items.is_empty() {
        return Value::Array(Vec::new());
    }
    // Typed wrapper: `{"S", ...}`, `{"#", guid, ...}`, ...
    if let Raw::Str(tag) = &items[0] {
        match tag.as_str() {
            "S" | "s" => {
                return items
                    .get(1)
                    .map(decode_raw)
                    .unwrap_or(Value::Undefined);
            }
            "#" => {
                let guid = match items.get(1) {
                    Some(Raw::Guid(g)) | Some(Raw::Bare(g)) | Some(Raw::Str(g)) => {
                        g.to_ascii_lowercase()
                    }
                    _ => String::new(),
                };
                let payload = items.get(2);
                return decode_typed_object(&guid, payload).unwrap_or(Value::Undefined);
            }
            "N" | "n" => {
                if let Some(v) = items.get(1) {
                    let n = match v {
                        Raw::Num(n) => Some(*n),
                        Raw::Str(s) => s.trim().replace(',', ".").parse::<f64>().ok(),
                        Raw::Bare(s) => s.trim().replace(',', ".").parse::<f64>().ok(),
                        _ => None,
                    };
                    if let Some(n) = n {
                        return Value::Number(n);
                    }
                }
            }
            "B" | "b" => {
                if let Some(v) = items.get(1) {
                    return match v {
                        Raw::Bool(b) => Value::Bool(*b),
                        Raw::Num(n) => Value::Bool(*n != 0.0),
                        Raw::Str(s) | Raw::Bare(s) => {
                            let l = s.to_lowercase();
                            Value::Bool(l == "true" || l == "1" || l == "истина")
                        }
                        other => decode_raw(other),
                    };
                }
            }
            "D" | "d" | "T" | "t" => {
                if let Some(v) = items.get(1) {
                    return match v {
                        Raw::Str(s) | Raw::Bare(s) => Value::Date(s.clone()),
                        Raw::Num(n) => Value::Date(format!("{}", n)),
                        other => decode_raw(other),
                    };
                }
            }
            "U" | "u" | "Z" | "z" => return Value::Undefined,
            "R" | "r" => {
                // Reference: `{"R", guid}` or `{"R", guid, ...}`.
                if let Some(Raw::Guid(g) | Raw::Bare(g) | Raw::Str(g)) = items.get(1) {
                    return Value::Ref(Ref::new("", g));
                }
            }
            "A" | "a" => {
                return Value::Array(items.iter().skip(1).map(decode_raw).collect());
            }
            _ => {
                // Unknown single-letter tag: unwrap its payload.
                if items.len() == 2 {
                    return decode_raw(&items[1]);
                }
            }
        }
    }
    Value::Array(items.iter().map(decode_raw).collect())
}

/// Decodes the payload list of `{"#", guid, {count, ...}}`.
fn decode_typed_object(guid: &str, payload: Option<&Raw>) -> Option<Value> {
    let Raw::List(payload_items) = payload? else {
        return Some(Value::Undefined);
    };
    // First element is usually the entry count.
    let entries = if matches!(payload_items.first(), Some(Raw::Num(_))) {
        &payload_items[1..]
    } else {
        payload_items.as_slice()
    };
    // Each entry is `{key, value}`.
    let pairs: Option<Vec<(Value, Value)>> = entries
        .iter()
        .map(|entry| match entry {
            Raw::List(pair) if pair.len() == 2 => {
                Some((decode_raw(&pair[0]), decode_raw(&pair[1])))
            }
            _ => None,
        })
        .collect();

    match guid {
        GUID_MAP => {
            if let Some(pairs) = pairs {
                return Some(Value::Map(pairs));
            }
        }
        GUID_STRUCTURE => {
            if let Some(pairs) = pairs {
                let mut map = BTreeMap::new();
                for (k, v) in pairs {
                    map.insert(k.to_1c_string(), v);
                }
                return Some(Value::Structure(map));
            }
        }
        _ => {}
    }
    if let Some(pairs) = pairs {
        let mut map = BTreeMap::new();
        for (k, v) in pairs {
            map.insert(k.to_1c_string(), v);
        }
        return Some(Value::Structure(map));
    }
    Some(Value::Array(entries.iter().map(decode_raw).collect()))
}

/// Attempts to decode the raw bytes of a `ХранилищеЗначения`/binary cell.
/// Returns `None` when the bytes do not look like a serialized 1C value.
pub fn decode_value_storage(bytes: &[u8]) -> Option<Value> {
    // Locate the payload: skip the binary header (and optional UTF-8 BOM) up
    // to the first `{`.
    let start = bytes.iter().position(|&b| b == b'{')?;
    let text = std::str::from_utf8(&bytes[start..]).ok()?;
    let trimmed = text.trim_end_matches(|c: char| c == '\0' || c.is_whitespace());
    if !trimmed.starts_with("{\"#\"") {
        return None;
    }
    let mut parser = Parser::new(trimmed.as_bytes());
    let raw = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != trimmed.len() {
        return None;
    }
    Some(decode_raw(&raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(payload: &str) -> Vec<u8> {
        let mut out = vec![0x01, 0x01, 0x9b, 0x01, 0, 0, 0, 0, 0, 0];
        out.extend_from_slice(&[0xef, 0xbb, 0xbf]);
        out.extend_from_slice(payload.as_bytes());
        out
    }

    #[test]
    fn decodes_map_of_structures() {
        let payload = "{\"#\",3d48feae-a9c6-4c5a-a099-9eb6477630c6,\n{1,\n{\n{\"S\",\"A9EF\"},\n{\"#\",4238019d-7e49-4fc9-91db-b6b951d5cf8e,\n{2,\n{\n{\"S\",\"Host\"},\n{\"S\",\"10.0.0.1\"}\n},\n{\n{\"S\",\"Port\"},\n{\"S\",\"1541\"}\n}\n}\n}\n}\n}\n}";
        let value = decode_value_storage(&wrap(payload)).expect("decoded");
        let Value::Map(map) = value else {
            panic!("expected map, got {:?}", value);
        };
        assert_eq!(map.len(), 1);
        let (key, val) = &map[0];
        assert_eq!(key, &Value::String("A9EF".to_string()));
        let Value::Structure(s) = val else {
            panic!("expected structure, got {:?}", val);
        };
        assert_eq!(s.get("Host"), Some(&Value::String("10.0.0.1".to_string())));
        assert_eq!(s.get("Port"), Some(&Value::String("1541".to_string())));
    }

    #[test]
    fn decodes_unicode_escapes_and_rejects_garbage() {
        let payload = "{\"#\",4238019d-7e49-4fc9-91db-b6b951d5cf8e,{1,{{\"S\",\"\\u0424\\u0430\\u0439\\u043b\"},{\"S\",\"A9EF.datafile\"}}}}";
        let value = decode_value_storage(&wrap(payload)).expect("decoded");
        assert_eq!(
            value,
            Value::Structure(BTreeMap::from([
                ("Файл".to_string(), Value::String("A9EF.datafile".to_string()))
            ]))
        );
        assert!(decode_value_storage(b"not a value").is_none());
    }
}
