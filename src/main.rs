// Headless HTTP server of remove-1c (Rust implementation).
//
// Legacy contract (backward compatible):
//   GET /state
//   GET /action?op=...&text=...&path=...
//   POST /designer/apply/preview, /designer/apply, /designer/config/export,
//        /designer/config/save, /designer/launch
//   GET /shot (501, screenshots live in the egui GUI binary)
//
// Multi-user enterprise API (token authenticated; `Authorization: Bearer
// <token>`, `X-Session-Token` or `?token=`):
//   POST /api/login, /api/logout
//   GET  /api/session, /api/sessions, /api/session/parameters
//   POST /api/session/parameters
//   GET  /api/objects, /api/forms
//   POST /api/forms/open, /api/list/open, /api/item/open
//   GET  /api/list, /api/item
//   POST /api/item/field, /api/item/row/add, /api/item/row/set,
//        /api/item/write, /api/item/post, /api/item/close
//   GET  /api/catalog/items, /api/catalog/item
//   POST /api/catalog/create, /api/catalog/update, /api/catalog/delete
//   GET  /api/documents, /api/document, /api/register
//   POST /api/document/save, /api/document/post, /api/document/unpost
//   POST /api/query, /api/report/dcs, /api/action
//   GET  /api/eventlog, /api/locks, /api/base/info, /api/config/export, /api/health
//   POST /api/locks/acquire, /api/locks/release, /api/base/save,
//        /api/snapshot/save, /api/snapshot/load
//
// Sessions are tracked by `core::sessions::SessionManager`, writes take
// managed locks (`core::locks::LockManager`), actions are logged into
// `core::eventlog::EventLog`, and every request runs under a mutex-protected
// state. All token sessions fork the server base copy-on-write (data
// collections are `core::db::Shared<T>` Arcs; the single real `Configuration`
// is leased into the active session only for the duration of a request, and
// per-session memory is accounted/limited via `SessionManager`); writes are
// persisted with /api/base/save to a copy, the source infobase is never
// overwritten.
use remove_1c::api::{self, ApplyMode, Session};
use remove_1c::apply_config::ApplyReport;
use remove_1c::core::eventlog::{EventLevel, EventLog, EventLogEntry, EventLogFilter};
use remove_1c::core::locks::{LockError, LockKey, LockManager, LockMode};
use remove_1c::core::sessions::{SessionError, SessionKind, SessionManager};
use remove_1c::core::{Db, TabularRow, Value};
use remove_1c::designer::{ConfigDiff, DiffEntry, Project};
use remove_1c::jesc;
#[cfg(test)]
use remove_1c::meta::rights::RightsManager;
use remove_1c::report::ReportTable;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

#[cfg(test)]
use std::net::SocketAddr;
#[cfg(test)]
use std::thread::JoinHandle;

// ---------------------------------------------------------------------------
// Minimal JSON parser (no external dependencies)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(s) => Some(s),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    #[cfg(test)]
    fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Number(n) => Some(*n),
            Json::String(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    fn as_usize(&self) -> Option<usize> {
        match self {
            Json::Number(n) if n.is_finite() && *n >= 0.0 => Some(*n as usize),
            Json::String(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(items) => Some(items),
            _ => None,
        }
    }

    fn as_object(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Object(entries) => Some(entries),
            _ => None,
        }
    }

    /// Converts a request JSON value into a runtime [`Value`].
    fn to_value(&self) -> Value {
        match self {
            Json::Null => Value::Null,
            Json::Bool(b) => Value::Bool(*b),
            Json::Number(n) => Value::Number(*n),
            Json::String(s) => Value::String(s.clone()),
            Json::Array(items) => Value::Array(items.iter().map(Json::to_value).collect()),
            Json::Object(entries) => {
                let kind = entries
                    .iter()
                    .find(|(k, _)| k == "type")
                    .and_then(|(_, v)| v.as_str());
                if kind == Some("ref") {
                    let object = entries
                        .iter()
                        .find(|(k, _)| k == "object")
                        .and_then(|(_, v)| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let key = entries
                        .iter()
                        .find(|(k, _)| k == "key")
                        .and_then(|(_, v)| match v {
                            Json::String(s) => Some(s.clone()),
                            Json::Number(n) => Some(api::json_number(*n)),
                            _ => None,
                        })
                        .unwrap_or_default();
                    if !object.is_empty() {
                        return Value::Ref(remove_1c::core::Ref::new(&object, &key));
                    }
                }
                if kind == Some("date") {
                    if let Some((_, v)) = entries.iter().find(|(k, _)| k == "value") {
                        if let Json::String(s) = v {
                            return Value::Date(s.clone());
                        }
                    }
                }
                if entries.len() == 1 && entries[0].0 == "$ref" {
                    if let Json::Object(inner) = &entries[0].1 {
                        let object = inner
                            .iter()
                            .find(|(k, _)| k == "object")
                            .and_then(|(_, v)| v.as_str())
                            .unwrap_or("");
                        let key = inner
                            .iter()
                            .find(|(k, _)| k == "key")
                            .and_then(|(_, v)| match v {
                                Json::String(s) => Some(s.as_str()),
                                _ => None,
                            })
                            .unwrap_or("");
                        if !object.is_empty() {
                            return Value::Ref(remove_1c::core::Ref::new(object, key));
                        }
                    }
                }
                let mut map = BTreeMap::new();
                for (k, v) in entries {
                    map.insert(k.clone(), v.to_value());
                }
                Value::Structure(map)
            }
        }
    }
}

struct JsonParser {
    chars: Vec<char>,
    pos: usize,
    depth: usize,
}

impl JsonParser {
    fn parse(text: &str) -> Result<Json, String> {
        let mut parser = JsonParser {
            chars: text.chars().collect(),
            pos: 0,
            depth: 0,
        };
        parser.skip_ws();
        if parser.pos >= parser.chars.len() {
            return Err("empty JSON body".to_string());
        }
        let value = parser.value()?;
        parser.skip_ws();
        if parser.pos < parser.chars.len() {
            return Err(format!("unexpected trailing data at position {}", parser.pos));
        }
        Ok(value)
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.chars.get(self.pos) {
            if matches!(c, ' ' | '\t' | '\r' | '\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.chars.get(self.pos).copied();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }

    fn expects(&mut self, literal: &str) -> Result<(), String> {
        for expected in literal.chars() {
            match self.bump() {
                Some(c) if c == expected => {}
                _ => return Err(format!("expected '{}'", literal)),
            }
        }
        Ok(())
    }

    fn value(&mut self) -> Result<Json, String> {
        if self.depth > 64 {
            return Err("JSON nesting is too deep".to_string());
        }
        self.skip_ws();
        match self.peek() {
            Some('{') => self.object(),
            Some('[') => self.array(),
            Some('"') => self.string().map(Json::String),
            Some('t') => {
                self.expects("true")?;
                Ok(Json::Bool(true))
            }
            Some('f') => {
                self.expects("false")?;
                Ok(Json::Bool(false))
            }
            Some('n') => {
                self.expects("null")?;
                Ok(Json::Null)
            }
            Some(c) if c == '-' || c.is_ascii_digit() => self.number(),
            Some(c) => Err(format!("unexpected character '{}'", c)),
            None => Err("unexpected end of JSON".to_string()),
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.bump(); // {
        self.depth += 1;
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.bump();
            self.depth -= 1;
            return Ok(Json::Object(entries));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some('"') {
                return Err("expected a string key in JSON object".to_string());
            }
            let key = self.string()?;
            self.skip_ws();
            if self.bump() != Some(':') {
                return Err("expected ':' after JSON object key".to_string());
            }
            let value = self.value()?;
            entries.push((key, value));
            self.skip_ws();
            match self.bump() {
                Some(',') => continue,
                Some('}') => break,
                _ => return Err("expected ',' or '}' in JSON object".to_string()),
            }
        }
        self.depth -= 1;
        Ok(Json::Object(entries))
    }

    fn array(&mut self) -> Result<Json, String> {
        self.bump(); // [
        self.depth += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.bump();
            self.depth -= 1;
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.value()?);
            self.skip_ws();
            match self.bump() {
                Some(',') => continue,
                Some(']') => break,
                _ => return Err("expected ',' or ']' in JSON array".to_string()),
            }
        }
        self.depth -= 1;
        Ok(Json::Array(items))
    }

    fn string(&mut self) -> Result<String, String> {
        self.bump(); // opening quote
        let mut out = String::new();
        loop {
            let Some(c) = self.bump() else {
                return Err("unterminated JSON string".to_string());
            };
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let Some(esc) = self.bump() else {
                        return Err("unterminated JSON escape".to_string());
                    };
                    match esc {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let mut code = 0u32;
                            for _ in 0..4 {
                                let Some(h) = self.bump() else {
                                    return Err("unterminated \\u escape".to_string());
                                };
                                let Some(d) = h.to_digit(16) else {
                                    return Err("invalid \\u escape".to_string());
                                };
                                code = code * 16 + d;
                            }
                            if (0xD800..=0xDBFF).contains(&code) {
                                // UTF-16 surrogate pair.
                                if self.bump() != Some('\\') || self.bump() != Some('u') {
                                    return Err("unpaired high surrogate in JSON string".to_string());
                                }
                                let mut low = 0u32;
                                for _ in 0..4 {
                                    let Some(h) = self.bump() else {
                                        return Err("unterminated \\u escape".to_string());
                                    };
                                    let Some(d) = h.to_digit(16) else {
                                        return Err("invalid \\u escape".to_string());
                                    };
                                    low = low * 16 + d;
                                }
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err("invalid low surrogate in JSON string".to_string());
                                }
                                let combined =
                                    0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                out.push(
                                    char::from_u32(combined)
                                        .ok_or_else(|| "invalid unicode escape".to_string())?,
                                );
                            } else {
                                out.push(
                                    char::from_u32(code)
                                        .ok_or_else(|| "invalid unicode escape".to_string())?,
                                );
                            }
                        }
                        _ => return Err("unknown JSON string escape".to_string()),
                    }
                }
                c if (c as u32) < 0x20 => {
                    return Err("unescaped control character in JSON string".to_string());
                }
                c => out.push(c),
            }
        }
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        let digits = self.pos - digits_start;
        if digits == 0 {
            return Err("expected digits in JSON number".to_string());
        }
        if self.chars[digits_start] == '0' && digits > 1 {
            return Err("leading zeros are not allowed in JSON numbers".to_string());
        }
        if self.peek() == Some('.') {
            self.pos += 1;
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        if matches!(self.peek(), Some('e') | Some('E')) {
            self.pos += 1;
            if matches!(self.peek(), Some('+') | Some('-')) {
                self.pos += 1;
            }
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        let text: String = self.chars[start..self.pos].iter().collect();
        let number: f64 = text
            .parse()
            .map_err(|_| format!("invalid JSON number '{}'", text))?;
        if !number.is_finite() {
            return Err(format!("JSON number out of range '{}'", text));
        }
        Ok(Json::Number(number))
    }
}

fn parse_json(text: &str) -> Result<Json, String> {
    JsonParser::parse(text)
}

// Field helpers for request objects ------------------------------------------

fn string_field(obj: &Json, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = obj.get(key) {
            match value {
                Json::String(s) => return Some(s.clone()),
                Json::Number(n) => return Some(api::json_number(*n)),
                Json::Bool(b) => return Some(b.to_string()),
                _ => {}
            }
        }
    }
    None
}

fn non_empty_field(obj: &Json, keys: &[&str]) -> Option<String> {
    string_field(obj, keys)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn required_field(obj: &Json, keys: &[&str], what: &str) -> Result<String, ApiErr> {
    non_empty_field(obj, keys)
        .ok_or_else(|| ApiErr::bad_request(format!("missing '{}'", what)))
}

fn attrs_from_json(value: Option<&Json>, what: &str) -> Result<BTreeMap<String, Value>, ApiErr> {
    let Some(value) = value else {
        return Ok(BTreeMap::new());
    };
    let Some(entries) = value.as_object() else {
        return Err(ApiErr::bad_request(format!(
            "'{}' must be a JSON object",
            what
        )));
    };
    let mut attrs = BTreeMap::new();
    for (k, v) in entries {
        attrs.insert(k.clone(), v.to_value());
    }
    Ok(attrs)
}

fn tabular_from_json(
    value: Option<&Json>,
) -> Result<BTreeMap<String, Vec<TabularRow>>, ApiErr> {
    let Some(value) = value else {
        return Ok(BTreeMap::new());
    };
    let Some(entries) = value.as_object() else {
        return Err(ApiErr::bad_request("'tabular' must be a JSON object"));
    };
    let mut tables = BTreeMap::new();
    for (section, rows_json) in entries {
        let Some(rows) = rows_json.as_array() else {
            return Err(ApiErr::bad_request(format!(
                "tabular section '{}' must be an array of rows",
                section
            )));
        };
        let mut rows_out = Vec::with_capacity(rows.len());
        for (idx, row) in rows.iter().enumerate() {
            let Some(cols) = row.as_object() else {
                return Err(ApiErr::bad_request(format!(
                    "tabular row {} of '{}' must be a JSON object",
                    idx, section
                )));
            };
            let mut out = TabularRow::new();
            for (col, v) in cols {
                out.insert(col.clone(), v.to_value());
            }
            rows_out.push(out);
        }
        tables.insert(section.clone(), rows_out);
    }
    Ok(tables)
}

fn params_from_json(value: Option<&Json>) -> Result<BTreeMap<String, Value>, ApiErr> {
    let Some(value) = value else {
        return Ok(BTreeMap::new());
    };
    let Some(entries) = value.as_object() else {
        return Err(ApiErr::bad_request("'params' must be a JSON object"));
    };
    let mut params = BTreeMap::new();
    for (k, v) in entries {
        params.insert(k.clone(), v.to_value());
    }
    Ok(params)
}

// ---------------------------------------------------------------------------
// HTTP primitives
// ---------------------------------------------------------------------------

const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let h = (b[i + 1] as char).to_digit(16);
                let l = (b[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (h, l) {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                } else {
                    out.push(b[i]);
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_params(q: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.push((pct_decode(k), pct_decode(v)));
    }
    out
}

fn query_get(q: &str, key: &str) -> String {
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return pct_decode(v);
            }
        }
    }
    String::new()
}

fn query_get_ci(q: &str, key: &str) -> String {
    let wanted = key.to_lowercase();
    for (k, v) in query_params(q) {
        if k.to_lowercase() == wanted {
            return v;
        }
    }
    String::new()
}

/// `(head_end, body_start)` of an HTTP request.
fn split_head_body(data: &[u8]) -> Option<(usize, usize)> {
    if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
        return Some((pos, pos + 4));
    }
    data.windows(2)
        .position(|w| w == b"\n\n")
        .map(|pos| (pos, pos + 2))
}

/// Value of the `Content-Length` header, if present.
fn content_length(head: &str) -> Option<usize> {
    for line in head.lines() {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                return value.trim().parse().ok();
            }
        }
    }
    None
}

/// Read one HTTP request (headers plus the announced body).
fn read_request(stream: &mut TcpStream) -> Result<Vec<u8>, ApiErr> {
    let mut data: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                data.extend_from_slice(&buf[..n]);
                if data.len() > MAX_REQUEST_BYTES {
                    return Err(ApiErr::new(413, "request is too large"));
                }
            }
            Err(_) => break,
        }
        if let Some((head_end, body_start)) = split_head_body(&data) {
            let head = String::from_utf8_lossy(&data[..head_end]);
            if let Some(len) = content_length(&head) {
                if len > MAX_REQUEST_BYTES {
                    return Err(ApiErr::new(413, "request body is too large"));
                }
                if data.len() >= body_start + len {
                    break;
                }
            } else {
                break;
            }
        }
    }
    Ok(data)
}

struct Request {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn parse_request(raw: &[u8]) -> Result<Request, ApiErr> {
    let Some((head_end, body_start)) = split_head_body(raw) else {
        return Err(ApiErr::bad_request("malformed HTTP request"));
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let mut lines = head.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| ApiErr::bad_request("missing HTTP method"))?
        .to_ascii_uppercase();
    let target = parts.next().unwrap_or("/");
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    let len = content_length(&head);
    let mut end = raw.len();
    if let Some(len) = len {
        end = (body_start + len).min(raw.len());
    }
    let body = String::from_utf8_lossy(&raw[body_start.min(end)..end]).into_owned();
    Ok(Request {
        method,
        path,
        query,
        headers,
        body,
    })
}

struct Resp {
    status: u16,
    content_type: &'static str,
    body: String,
}

impl Resp {
    fn new(status: u16, content_type: &'static str, body: impl Into<String>) -> Resp {
        Resp {
            status,
            content_type,
            body: body.into(),
        }
    }

    fn json(status: u16, body: impl Into<String>) -> Resp {
        Resp::new(status, "application/json; charset=utf-8", body)
    }

    fn ok(body: impl Into<String>) -> Resp {
        Resp::json(200, body)
    }
}

#[derive(Debug)]
struct ApiErr {
    status: u16,
    message: String,
    code: Option<String>,
}

impl ApiErr {
    fn new(status: u16, message: impl Into<String>) -> ApiErr {
        ApiErr {
            status,
            message: message.into(),
            code: None,
        }
    }

    fn bad_request(message: impl Into<String>) -> ApiErr {
        ApiErr::new(400, message)
    }

    fn unauthorized(message: impl Into<String>) -> ApiErr {
        ApiErr::new(401, message).with_code("unauthenticated")
    }

    fn forbidden(message: impl Into<String>) -> ApiErr {
        ApiErr::new(403, message).with_code("permission_denied")
    }

    fn not_found(message: impl Into<String>) -> ApiErr {
        ApiErr::new(404, message).with_code("not_found")
    }

    fn with_code(mut self, code: &str) -> ApiErr {
        self.code = Some(code.to_string());
        self
    }

    fn into_resp(self) -> Resp {
        let code = match &self.code {
            Some(code) => format!(",\"code\":{}", jesc(code)),
            None => String::new(),
        };
        Resp::json(
            self.status,
            format!(
                "{{\"ok\":false,\"error\":{}{}}}",
                jesc(&self.message),
                code
            ),
        )
    }
}

/// Maps a domain error message (Session/Db/Form/Query/Apply error `Display`)
/// to an HTTP status code.
fn status_for_message(message: &str) -> u16 {
    let lower = message.to_lowercase();
    if lower.contains("authentication failed") || lower.contains("requires a password") {
        return 401;
    }
    if lower.contains("has no right")
        || lower.contains("permission denied")
        || lower.contains("is disabled")
        || lower.contains("no right")
    {
        return 403;
    }
    if lower.contains("not found")
        || lower.contains("no such")
        || lower.contains("no record")
        || lower.contains("no open")
        || lower.contains("does not exist")
    {
        return 404;
    }
    if lower.contains("duplicate")
        || lower.contains("already exists")
        || lower.contains("refusing to overwrite")
    {
        return 409;
    }
    if lower.contains("lock conflict") {
        return 409;
    }
    if lower.contains("unknown op") || lower.contains("unknown register view") {
        return 400;
    }
    if lower.contains("storage error") || lower.contains("module error") || lower.contains("transaction") {
        return 500;
    }
    400
}

fn domain_error(message: impl Into<String>) -> ApiErr {
    let message = message.into();
    let status = status_for_message(&message);
    let mut err = ApiErr::new(status, message);
    err.code = Some(match status {
        401 => "authentication_failed",
        403 => "permission_denied",
        404 => "not_found",
        409 => "conflict",
        500 => "internal_error",
        _ => "bad_request",
    }
    .to_string());
    err
}

fn reason_phrase(code: u16) -> &'static str {
    match code {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

fn respond(stream: &mut TcpStream, resp: &Resp) {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp.status,
        reason_phrase(resp.status),
        resp.content_type,
        resp.body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(resp.body.as_bytes());
    let _ = stream.flush();
}

fn require_method(req: &Request, allowed: &[&str]) -> Result<(), Resp> {
    if allowed.iter().any(|m| m.eq_ignore_ascii_case(&req.method)) {
        Ok(())
    } else {
        Err(Resp::json(
            405,
            format!(
                "{{\"ok\":false,\"error\":{}}}",
                jesc(&format!("use {} {}", allowed.join("/"), req.path))
            ),
        ))
    }
}

fn json_error(message: &str) -> String {
    format!("{{\"ok\":false,\"error\":{}}}", jesc(message))
}

fn request_input(req: &Request) -> Result<Json, ApiErr> {
    if !req.body.trim().is_empty() {
        parse_json(&req.body)
            .map_err(|e| ApiErr::bad_request(format!("invalid JSON body: {}", e)))
    } else {
        let entries = query_params(&req.query)
            .into_iter()
            .map(|(k, v)| (k, Json::String(v)))
            .collect();
        Ok(Json::Object(entries))
    }
}

fn request_token(req: &Request) -> Option<String> {
    if let Some(value) = req.header("authorization") {
        let value = value.trim();
        if let Some(prefix) = value.get(..7) {
            if prefix.eq_ignore_ascii_case("bearer ") {
                let token = value[7..].trim();
                if !token.is_empty() {
                    return Some(token.to_string());
                }
            }
        }
    }
    if let Some(token) = req.header("x-session-token") {
        let token = token.trim();
        if !token.is_empty() {
            return Some(token.to_string());
        }
    }
    let query_token = query_get_ci(&req.query, "token");
    if !query_token.is_empty() {
        return Some(query_token);
    }
    if let Ok(body) = parse_json(&req.body) {
        if let Some(Json::String(token)) = body.get("token") {
            if !token.trim().is_empty() {
                return Some(token.trim().to_string());
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Server state: sessions, locks, event log, legacy session and base snapshot
// ---------------------------------------------------------------------------

struct ClientSession {
    number: u64,
    user: String,
    session: Session,
    item_lock: Option<LockKey>,
}

struct Inner {
    legacy: Option<Session>,
    sessions: BTreeMap<String, ClientSession>,
    manager: SessionManager,
    events: EventLog,
    locks: LockManager,
    /// The one real configuration of the server base. Token sessions hold
    /// only a placeholder `db.config` while idle; `with_session` leases this
    /// configuration into the active session's `db.config` and moves it back
    /// after the request. A session that applies its own configuration keeps
    /// a private copy (copy-on-write detach) and parks the original here.
    shared_config: Option<remove_1c::meta::Configuration>,
}

impl Inner {
    #[allow(clippy::too_many_arguments)]
    fn log(
        &mut self,
        level: EventLevel,
        event: &str,
        user: &str,
        metadata: &str,
        data: &str,
        comment: &str,
        session: u64,
    ) {
        self.events
            .write(now_timestamp(), level, event, user, metadata, data, comment, session);
    }
}

fn session_memory_limit_bytes() -> u64 {
    if let Ok(raw) = std::env::var("REMOVE1C_SESSION_MEMORY_LIMIT_MB") {
        if let Ok(mb) = raw.trim().parse::<u64>() {
            return mb.saturating_mul(remove_1c::core::mem::MIB);
        }
    }
    remove_1c::core::storage::storage_settings().memory_limit_bytes()
}

fn now_timestamp() -> String {
    // `now_date` is DD.MM.YYYY H:MM:SS; keep a sortable YYYYMMDDHHMMSS form for
    // the event log date filters.
    let display = remove_1c::now_date();
    let mut parts = display.split(|c| c == ' ' || c == ':' || c == '.');
    let (d, m, y, hh, mm, ss) = (
        parts.next().unwrap_or("01"),
        parts.next().unwrap_or("01"),
        parts.next().unwrap_or("1970"),
        parts.next().unwrap_or("00"),
        parts.next().unwrap_or("00"),
        parts.next().unwrap_or("00"),
    );
    format!(
        "{:0>4}{:0>2}{:0>2}{:0>2}{:0>2}{:0>2}",
        y, m, d, hh, mm, ss
    )
}

fn session_owner(number: u64) -> String {
    format!("session-{}", number)
}

fn fresh_session(base: &Option<Db>, base_source: &Option<PathBuf>) -> Session {
    // Data collections are copy-on-write shared through `Shared<T>` and
    // `db.config` is a placeholder leased from `Inner::shared_config` only
    // during a request, so this clone is O(number of maps), not O(data).
    let mut session = match base {
        Some(db) => Session::with_shared_db(db.clone()),
        None => Session::with_shared_db(Db::new(remove_1c::meta::demo::demo_configuration())),
    };
    if let Some(source) = base_source {
        session.set_source_base(source.clone());
    }
    session
}

/// Builds a legacy (single-window) session with its own copy of the shared
/// configuration: legacy handlers use `inner.legacy` directly across requests
/// without the lease bracket used for token sessions.
fn fresh_legacy_session(inner: &mut Inner, base: &Option<Db>, base_source: &Option<PathBuf>) -> Session {
    let mut session = fresh_session(base, base_source);
    if let Some(config) = inner.shared_config.as_ref() {
        session.install_shared_config(config.clone());
    }
    session.mark_config_owned();
    session
}

pub struct ServerState {
    base: Option<Db>,
    base_source: Option<PathBuf>,
    inner: Mutex<Inner>,
    next_token: AtomicU64,
}

impl ServerState {
    pub fn new(base: Option<Db>, base_source: Option<PathBuf>) -> ServerState {
        Self::with_limit(base, base_source, 0)
    }

    pub fn with_limit(
        base: Option<Db>,
        base_source: Option<PathBuf>,
        max_sessions: usize,
    ) -> ServerState {
        Self::with_limits(base, base_source, max_sessions, session_memory_limit_bytes())
    }

    /// Like [`ServerState::with_limit`] with an explicit session/base memory
    /// limit in bytes (`0` = unlimited). Default comes from
    /// `REMOVE1C_SESSION_MEMORY_LIMIT_MB` or the storage settings'
    /// `memory_limit_mb`.
    pub fn with_limits(
        base: Option<Db>,
        base_source: Option<PathBuf>,
        max_sessions: usize,
        memory_limit_bytes: u64,
    ) -> ServerState {
        // Normalize to a real base (demo when none was loaded) and wire the
        // demo posting rule once, so every token session can share it.
        let base = base.unwrap_or_else(|| {
            Db::new(remove_1c::meta::demo::demo_configuration())
        });
        let mut base = api::prepare_shared_base(base);
        let rights = base.rights().clone();
        let total_base_bytes = base.estimated_memory_bytes();
        // Move the single real configuration out of the base; sessions only
        // ever hold a placeholder unless they detach with their own copy.
        let shared_config = std::mem::replace(
            &mut base.config,
            api::placeholder_configuration(),
        );
        let mut manager = SessionManager::new(rights, max_sessions);
        manager.set_shared_memory(total_base_bytes);
        manager.set_memory_limit(memory_limit_bytes);
        let inner = Inner {
            legacy: None,
            sessions: BTreeMap::new(),
            manager,
            events: EventLog::new(1000),
            locks: LockManager::new("infobase"),
            shared_config: Some(shared_config),
        };
        ServerState {
            base: Some(base),
            base_source,
            inner: Mutex::new(inner),
            next_token: AtomicU64::new(1),
        }
    }

    fn lock_inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn new_token(&self) -> String {
        let seq = self.next_token.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("s{}-{:x}", seq, nanos)
    }

    fn login(
        &self,
        user: &str,
        password: &str,
        kind_name: Option<&str>,
    ) -> Result<String, ApiErr> {
        let user = user.trim();
        if user.is_empty() {
            return Err(ApiErr::bad_request("missing 'user'"));
        }
        let kind = match kind_name {
            Some(name) => SessionKind::parse(name)
                .ok_or_else(|| ApiErr::bad_request(format!("unknown session kind '{}'", name)))?,
            None => SessionKind::Enterprise,
        };
        // Authenticate against a fresh forked snapshot of the base. The single
        // shared configuration is leased for the check and moved back before
        // the candidate is stored (stored sessions keep a placeholder).
        let mut inner = self.lock_inner();
        let mut candidate = fresh_session(&self.base, &self.base_source);
        let leased = candidate.uses_shared_config() && inner.shared_config.is_some();
        if leased {
            if let Some(config) = inner.shared_config.take() {
                candidate.install_shared_config(config);
            }
        }
        let auth = candidate.login_with_password(user, password);
        if leased {
            inner.shared_config = Some(candidate.take_shared_config());
        }
        if let Err(message) = auth {
            inner.log(
                EventLevel::Warning,
                "Аутентификация.Ошибка",
                user,
                "",
                "",
                &message,
                0,
            );
            let status = if message.to_lowercase().contains("disabled") {
                403
            } else {
                401
            };
            return Err(ApiErr::new(status, message).with_code("authentication_failed"));
        }
        let canonical = candidate.current_user().unwrap_or(user).to_string();
        let now = now_timestamp();
        *inner.manager.rights_mut() = candidate.db.rights().clone();
        let estimated = candidate.estimated_memory_bytes();
        let number = match inner.manager.open(&canonical, kind, now.clone()) {
            Ok(number) => number,
            Err(SessionError::SessionLimit { limit }) => {
                inner.log(
                    EventLevel::Warning,
                    "Сеанс.ПревышениеЛимита",
                    &canonical,
                    "",
                    "",
                    &format!("limit {}", limit),
                    0,
                );
                return Err(ApiErr::new(
                    429,
                    format!("session limit reached ({})", limit),
                )
                .with_code("session_limit"));
            }
            Err(err) => {
                let status = match err {
                    SessionError::DisabledUser(_) => 403,
                    SessionError::UnknownUser(_) => 401,
                    _ => 400,
                };
                return Err(ApiErr::new(status, err.to_string()));
            }
        };
        if let Err(err) = inner.manager.set_session_memory(number, estimated) {
            let _ = inner.manager.close(number);
            let detail = err.to_string();
            inner.log(
                EventLevel::Warning,
                "Сеанс.ПревышениеПамяти",
                &canonical,
                "",
                "",
                &detail,
                0,
            );
            return Err(
                ApiErr::new(429, detail).with_code("session_memory_limit")
            );
        }
        let token = self.new_token();
        let user_json = canonical.clone();
        let kind_text = kind.as_str().to_string();
        inner.sessions.insert(
            token.clone(),
            ClientSession {
                number,
                user: canonical.clone(),
                session: candidate,
                item_lock: None,
            },
        );
        inner.log(
            EventLevel::Information,
            "Сеанс.Начало",
            &canonical,
            "",
            &kind_text,
            "",
            number,
        );
        let started = inner
            .manager
            .session(number)
            .map(|s| s.started.clone())
            .unwrap_or(now);
        Ok(format!(
            "{{\"ok\":true,\"token\":{},\"session\":{},\"user\":{},\"kind\":{},\"started\":{}}}",
            jesc(&token),
            number,
            jesc(&user_json),
            jesc(&kind_text),
            jesc(&started)
        ))
    }

    fn logout(&self, token: &str) -> Result<String, ApiErr> {
        let mut inner = self.lock_inner();
        let Some(mut cs) = inner.sessions.remove(token) else {
            return Err(ApiErr::unauthorized("invalid or closed session token"));
        };
        let owner = session_owner(cs.number);
        if let Some(key) = cs.item_lock.take() {
            inner.locks.release(&owner, &key);
        }
        inner.locks.release_all(&owner);
        let _ = inner.manager.close(cs.number);
        cs.session.logout();
        let user = cs.user.clone();
        let number = cs.number;
        inner.log(
            EventLevel::Information,
            "Сеанс.Завершение",
            &user,
            "",
            "",
            "",
            number,
        );
        Ok("{\"ok\":true,\"closed\":true}".to_string())
    }

    fn with_session<F>(&self, token: &str, action: F) -> Result<Resp, ApiErr>
    where
        F: FnOnce(&mut Inner, &mut ClientSession) -> Result<Resp, ApiErr>,
    {
        let mut inner = self.lock_inner();
        let mut cs = inner
            .sessions
            .remove(token)
            .ok_or_else(|| ApiErr::unauthorized("invalid or closed session token"))?;
        let now = now_timestamp();
        if let Err(err) = inner.manager.touch(cs.number, now) {
            inner.sessions.insert(token.to_string(), cs);
            return Err(ApiErr::unauthorized(err.to_string()));
        }
        // Lease the shared configuration to this session for the request.
        let leased = cs.session.uses_shared_config() && inner.shared_config.is_some();
        if leased {
            if let Some(config) = inner.shared_config.take() {
                cs.session.install_shared_config(config);
            }
        }
        let action_result = catch_unwind(AssertUnwindSafe(|| action(&mut inner, &mut cs)));
        // Return the leased configuration, or keep the session's own copy if
        // the action detached it (configuration apply / reset) and restore
        // the original configuration to the shared slot.
        if let Some(original) = cs.session.take_stashed_config() {
            inner.shared_config = Some(original);
        } else if leased && cs.session.uses_shared_config() {
            inner.shared_config = Some(cs.session.take_shared_config());
        }
        let result = match action_result {
            Ok(result) => result,
            Err(_) => {
                inner.sessions.insert(token.to_string(), cs);
                return Err(ApiErr::new(500, "internal server error"));
            }
        };
        // Update per-session memory accounting. If the configured limit is
        // exceeded the session is closed (releasing its locks and data).
        let estimated = cs.session.estimated_memory_bytes();
        if let Err(err) = inner.manager.set_session_memory(cs.number, estimated) {
            let owner = session_owner(cs.number);
            if let Some(key) = cs.item_lock.take() {
                inner.locks.release(&owner, &key);
            }
            inner.locks.release_all(&owner);
            let _ = inner.manager.close(cs.number);
            cs.session.logout();
            let user = cs.user.clone();
            let detail = err.to_string();
            inner.log(
                EventLevel::Warning,
                "Сеанс.ПревышениеПамяти",
                &user,
                "",
                "",
                &detail,
                cs.number,
            );
            return Err(ApiErr::new(429, detail).with_code("session_memory_limit"));
        }
        // A logout inside the action removes the session; otherwise restore it.
        if !inner.sessions.contains_key(token) {
            inner.sessions.insert(token.to_string(), cs);
        }
        result
    }

    fn auth<F>(&self, req: &Request, action: F) -> Resp
    where
        F: FnOnce(&mut Inner, &mut ClientSession) -> Result<Resp, ApiErr>,
    {
        let Some(token) = request_token(req) else {
            return ApiErr::unauthorized("missing session token")
                .with_code("unauthenticated")
                .into_resp();
        };
        match self.with_session(&token, action) {
            Ok(resp) => resp,
            Err(err) => err.into_resp(),
        }
    }
}

// --- Lock helpers -----------------------------------------------------------

fn owner_holds_lock(inner: &Inner, owner: &str, key: &LockKey) -> bool {
    inner
        .locks
        .held_by(owner)
        .iter()
        .any(|(held, _)| held == key)
}

fn lock_error(err: LockError) -> ApiErr {
    ApiErr::new(409, err.to_string()).with_code("lock_conflict")
}

/// Takes an exclusive/shared lock for `owner`; returns `true` when the lock was
/// newly acquired (and must be released by the caller if temporary).
fn take_lock(
    inner: &mut Inner,
    owner: &str,
    key: &LockKey,
    mode: LockMode,
) -> Result<bool, ApiErr> {
    if let Some(held_mode) = inner
        .locks
        .held_by(owner)
        .into_iter()
        .find(|(held, _)| held == key)
        .map(|(_, held_mode)| held_mode)
    {
        if mode == LockMode::Shared || held_mode == LockMode::Exclusive {
            return Ok(false);
        }
        // Upgrade a shared lock to exclusive when no other owner conflicts.
        inner
            .locks
            .acquire(owner, key.clone(), mode)
            .map_err(lock_error)?;
        return Ok(false);
    }
    inner
        .locks
        .acquire(owner, key.clone(), mode)
        .map_err(lock_error)?;
    Ok(true)
}

fn release_item_lock(inner: &mut Inner, cs: &mut ClientSession) {
    if let Some(key) = cs.item_lock.take() {
        let owner = session_owner(cs.number);
        inner.locks.release(&owner, &key);
    }
}

fn lock_item_key(
    inner: &mut Inner,
    cs: &mut ClientSession,
    object: &str,
    key: &str,
) -> Result<(), ApiErr> {
    let owner = session_owner(cs.number);
    let lock_key = LockKey::record(object, key);
    if owner_holds_lock(inner, &owner, &lock_key) {
        cs.item_lock = Some(lock_key);
        return Ok(());
    }
    inner
        .locks
        .acquire(&owner, lock_key.clone(), LockMode::Exclusive)
        .map_err(lock_error)?;
    cs.item_lock = Some(lock_key);
    Ok(())
}

// --- JSON serializers for API views -----------------------------------------

fn lock_mode_name(mode: LockMode) -> &'static str {
    match mode {
        LockMode::Shared => "shared",
        LockMode::Exclusive => "exclusive",
    }
}

fn parameters_json(session: &Session) -> String {
    let parts: Vec<String> = session
        .session_parameters()
        .iter()
        .map(|(k, v)| format!("{}:{}", jesc(k), api::value_json(v)))
        .collect();
    format!("{{{}}}", parts.join(","))
}

fn session_info_json(inner: &Inner, cs: &ClientSession) -> String {
    let info = inner.manager.session(cs.number);
    let (started, last_activity) = info
        .map(|s| (s.started.clone(), s.last_activity.clone()))
        .unwrap_or_default();
    let kind = info.map(|s| s.kind.as_str()).unwrap_or("");
    format!(
        "{{\"ok\":true,\"session\":{{\"number\":{},\"user\":{},\"kind\":{},\"started\":{},\"lastActivity\":{},\"admin\":{},\"hasUsers\":{}}},\"parameters\":{}}}",
        cs.number,
        jesc(&cs.user),
        jesc(kind),
        jesc(&started),
        jesc(&last_activity),
        cs.session.db.is_admin_session(),
        cs.session.rights().has_users(),
        parameters_json(&cs.session)
    )
}

fn event_entry_json(entry: &EventLogEntry) -> String {
    format!(
        "{{\"date\":{},\"level\":{},\"event\":{},\"user\":{},\"metadata\":{},\"data\":{},\"comment\":{},\"session\":{}}}",
        jesc(&entry.date),
        jesc(entry.level.as_str()),
        jesc(&entry.event),
        jesc(&entry.user),
        jesc(&entry.metadata),
        jesc(&entry.data),
        jesc(&entry.comment),
        entry.session
    )
}

fn locks_json(inner: &Inner) -> String {
    let entries: Vec<String> = inner
        .locks
        .all_locks()
        .iter()
        .map(|(key, holders)| {
            let holder_parts: Vec<String> = holders
                .iter()
                .map(|(owner, mode)| {
                    format!(
                        "{{\"owner\":{},\"mode\":{}}}",
                        jesc(owner),
                        jesc(lock_mode_name(*mode))
                    )
                })
                .collect();
            let key_json = key
                .key
                .as_deref()
                .map(jesc)
                .unwrap_or_else(|| "null".to_string());
            format!(
                "{{\"object\":{},\"key\":{},\"holders\":[{}]}}",
                jesc(&key.object),
                key_json,
                holder_parts.join(",")
            )
        })
        .collect();
    format!(
        "{{\"ok\":true,\"space\":{},\"locks\":[{}],\"count\":{}}}",
        jesc(inner.locks.space()),
        entries.join(","),
        entries.len()
    )
}

fn table_json(columns: &[String], rows: &[Vec<Value>]) -> String {
    let cols: Vec<String> = columns.iter().map(|c| jesc(c)).collect();
    let rows_json: Vec<String> = rows
        .iter()
        .map(|row| {
            let cells: Vec<String> = row.iter().map(api::value_json).collect();
            format!("[{}]", cells.join(","))
        })
        .collect();
    format!(
        "{{\"ok\":true,\"columns\":[{}],\"rows\":[{}],\"count\":{}}}",
        cols.join(","),
        rows_json.join(","),
        rows.len()
    )
}

fn table_export(
    resp_format: &str,
    table: &ReportTable,
    json_body: &str,
    title: &str,
) -> Result<Resp, ApiErr> {
    match resp_format {
        "json" | "" => Ok(Resp::ok(json_body.to_string())),
        "csv" => Ok(Resp::new(
            200,
            "text/csv; charset=utf-8",
            table.to_csv(),
        )),
        "html" => Ok(Resp::new(
            200,
            "text/html; charset=utf-8",
            table.to_html_with_title(title),
        )),
        other => Err(ApiErr::bad_request(format!(
            "unknown export format '{}': expected json, csv or html",
            other
        ))),
    }
}

// --- Legacy designer JSON ---------------------------------------------------

/// JSON report of an applied configuration (names plus `[name, rows]` pairs of
/// the migration plan). A merged apply also reports `keptObjects`; a full
/// synchronization keeps the original shape.
fn report_json(report: &ApplyReport, mode: ApplyMode) -> String {
    fn names(items: &[String]) -> String {
        items
            .iter()
            .map(|s| jesc(s))
            .collect::<Vec<_>>()
            .join(",")
    }
    fn pairs(items: &[(String, usize)]) -> String {
        items
            .iter()
            .map(|(name, rows)| format!("[{},{}]", jesc(name), rows))
            .collect::<Vec<_>>()
            .join(",")
    }
    fn attrs(items: &[(String, String)]) -> String {
        items
            .iter()
            .map(|(object, attr)| format!("[{},{}]", jesc(object), jesc(attr)))
            .collect::<Vec<_>>()
            .join(",")
    }
    let kept = if mode.is_merge() {
        format!(",\"keptObjects\":{}", report.kept_objects)
    } else {
        String::new()
    };
    format!(
        "{{\"ok\":true,\"applied\":true,\"addedObjects\":[{}],\"removedObjects\":[{}],\"changedObjects\":[{}],\"changedAttributes\":[{}],\"droppedPostingRules\":{}{}}}",
        names(&report.migration.added_objects),
        pairs(&report.migration.removed_objects),
        names(&report.changed_objects),
        attrs(&report.changed_attributes),
        report.migration.dropped_posting_rules,
        kept
    )
}

/// JSON preview of a configuration apply: the diff summary, one array per
/// change class and whether applying it would lose stored data.
fn preview_json(diff: &ConfigDiff, db: &Db) -> String {
    fn names(entries: &[DiffEntry]) -> String {
        entries
            .iter()
            .map(|e| jesc(&e.object))
            .collect::<Vec<_>>()
            .join(",")
    }
    fn attrs(entries: &[DiffEntry]) -> String {
        entries
            .iter()
            .map(|e| {
                format!(
                    "[{},{}]",
                    jesc(&e.object),
                    jesc(e.attribute.as_deref().unwrap_or(""))
                )
            })
            .collect::<Vec<_>>()
            .join(",")
    }
    format!(
        "{{\"ok\":true,\"summary\":{},\"addedObjects\":[{}],\"removedObjects\":[{}],\"changedObjects\":[{}],\"addedAttributes\":[{}],\"removedAttributes\":[{}],\"changedAttributes\":[{}],\"droppedPostingRules\":{},\"destructive\":{}}}",
        jesc(&diff.summary()),
        names(&diff.added_objects),
        names(&diff.removed_objects),
        names(&diff.changed_objects),
        attrs(&diff.added_attributes),
        attrs(&diff.removed_attributes),
        attrs(&diff.changed_attributes),
        diff.dropped_posting_rules,
        diff.has_destructive_changes(db)
    )
}

// ---------------------------------------------------------------------------
// Request routing
// ---------------------------------------------------------------------------

fn handle_request(state: &Arc<ServerState>, req: &Request) -> Resp {
    match req.path.as_str() {
        // ---- Legacy endpoints -------------------------------------------
        "/state" => {
            if request_token(req).is_some() {
                return state.auth(req, |_inner, cs| Ok(Resp::ok(cs.session.state_json())));
            }
            let inner = state.lock_inner();
            Resp::ok(api::state_json(inner.legacy.as_ref()))
        }
        "/action" => {
            let op = query_get(&req.query, "op");
            let text = query_get(&req.query, "text");
            let path = query_get(&req.query, "path");
            if request_token(req).is_some() {
                return state.auth(req, |inner, cs| {
                    let (ok, detail) = if op == "enterprise.open" {
                        cs.session.go_home();
                        (true, "enterprise-opened".to_string())
                    } else {
                        cs.session.apply_op(&op, &text, &path)
                    };
                    inner.log(
                        if ok { EventLevel::Information } else { EventLevel::Warning },
                        "Действие",
                        &cs.user,
                        &op,
                        &text,
                        &detail,
                        cs.number,
                    );
                    Ok(Resp::ok(format!(
                        "{{\"ok\":{},\"op\":{},\"detail\":{}}}",
                        ok,
                        jesc(&op),
                        jesc(&detail)
                    )))
                });
            }
            let mut inner = state.lock_inner();
            let (ok, detail) = if op == "enterprise.open" {
                inner.legacy = Some(fresh_legacy_session(&mut inner, &state.base, &state.base_source));
                (true, "enterprise-opened".to_string())
            } else {
                match inner.legacy.as_mut() {
                    Some(session) => session.apply_op(&op, &text, &path),
                    None => (false, "no enterprise window".to_string()),
                }
            };
            let user = inner
                .legacy
                .as_ref()
                .and_then(|s| s.current_user().map(str::to_string))
                .unwrap_or_default();
            inner.log(
                if ok { EventLevel::Information } else { EventLevel::Warning },
                "Действие",
                &user,
                &op,
                &text,
                &detail,
                0,
            );
            Resp::ok(format!(
                "{{\"ok\":{},\"op\":{},\"detail\":{}}}",
                ok,
                jesc(&op),
                jesc(&detail)
            ))
        }
        "/designer/apply/preview" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            let Some(project_path) = json_string(&req.body, "project") else {
                return Resp::json(
                    400,
                    json_error("expected a JSON body {\"project\": \"<path>\"}"),
                );
            };
            let mode = match ApplyMode::parse(json_string(&req.body, "mode").as_deref()) {
                Ok(mode) => mode,
                Err(e) => return Resp::json(400, json_error(&e)),
            };
            let project = match Project::open(&project_path) {
                Ok(project) => project,
                Err(e) => return Resp::json(400, json_error(&e.to_string())),
            };
            let mut inner = state.lock_inner();
            if inner.legacy.is_none() {
                inner.legacy = Some(fresh_legacy_session(&mut inner, &state.base, &state.base_source));
            }
            let session = inner.legacy.as_mut().unwrap();
            match session.preview_configuration_apply(&project.model, mode) {
                Ok(diff) => Resp::ok(preview_json(&diff, &session.db)),
                Err(e) => Resp::ok(json_error(&e)),
            }
        }
        "/designer/apply" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            let Some(project_path) = json_string(&req.body, "project") else {
                return Resp::json(
                    400,
                    json_error("expected a JSON body {\"project\": \"<path>\"}"),
                );
            };
            let mode = match ApplyMode::parse(json_string(&req.body, "mode").as_deref()) {
                Ok(mode) => mode,
                Err(e) => return Resp::json(400, json_error(&e)),
            };
            let project = match Project::open(&project_path) {
                Ok(project) => project,
                Err(e) => return Resp::json(400, json_error(&e.to_string())),
            };
            let mut inner = state.lock_inner();
            if inner.legacy.is_none() {
                inner.legacy = Some(fresh_legacy_session(&mut inner, &state.base, &state.base_source));
            }
            let result = {
                let session = inner.legacy.as_mut().unwrap();
                match mode {
                    ApplyMode::Full => session
                        .apply_configuration(&project.model)
                        .map_err(|e| e.to_string()),
                    ApplyMode::Merge => session.apply_configuration_merged(&project.model),
                }
            };
            match result {
                Ok(report) => {
                    inner.log(
                        EventLevel::Information,
                        "Конфигурация.Применение",
                        "",
                        "",
                        if mode.is_merge() { "merge" } else { "full" },
                        "",
                        0,
                    );
                    Resp::ok(report_json(&report, mode))
                }
                Err(e) => Resp::ok(json_error(&e)),
            }
        }
        "/designer/config/export" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            let mut inner = state.lock_inner();
            if inner.legacy.is_none() {
                inner.legacy = Some(fresh_legacy_session(&mut inner, &state.base, &state.base_source));
            }
            let session = inner.legacy.as_mut().unwrap();
            if session.source_base().is_none() {
                if let Some(source) = &state.base_source {
                    session.set_source_base(source.clone());
                }
            }
            match session.configuration_bundle() {
                Ok(bundle) => Resp::ok(format!("{{\"ok\":true,\"bundle\":{}}}", jesc(&bundle))),
                Err(e) => Resp::json(400, json_error(&e)),
            }
        }
        "/designer/config/save" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            let expected =
                "expected a JSON body {\"path\": \"<target>\", \"bundle\": \"<text>\"}";
            let (Some(target), Some(bundle)) =
                (json_string(&req.body, "path"), json_string(&req.body, "bundle"))
            else {
                return Resp::json(400, json_error(expected));
            };
            let mut inner = state.lock_inner();
            if inner.legacy.is_none() {
                inner.legacy = Some(fresh_legacy_session(&mut inner, &state.base, &state.base_source));
            }
            let session = inner.legacy.as_mut().unwrap();
            if session.source_base().is_none() {
                if let Some(source) = &state.base_source {
                    session.set_source_base(source.clone());
                }
            }
            match session.save_configuration_bundle(Path::new(&target), &bundle) {
                Ok(()) => Resp::ok("{\"ok\":true}"),
                Err(e) => Resp::json(400, json_error(&e)),
            }
        }
        "/designer/launch" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            let Some(project_path) = json_string(&req.body, "project") else {
                return Resp::json(
                    400,
                    json_error("expected a JSON body {\"project\": \"<path>\"}"),
                );
            };
            let project = match Project::open(&project_path) {
                Ok(project) => project,
                Err(e) => return Resp::json(400, json_error(&e.to_string())),
            };
            match Session::from_model(&project.model) {
                Ok(session) => {
                    let body = session.state_json();
                    let mut inner = state.lock_inner();
                    inner.legacy = Some(session);
                    inner.log(
                        EventLevel::Information,
                        "Конфигуратор.Запуск",
                        "",
                        "",
                        &project_path,
                        "",
                        0,
                    );
                    Resp::ok(body)
                }
                Err(e) => Resp::ok(json_error(&e.to_string())),
            }
        }
        "/shot" => Resp::json(
            501,
            "{\"ok\":false,\"error\":\"headless server: use the egui GUI binary for screenshots\"}",
        ),

        // ---- Health ------------------------------------------------------
        "/api/health" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            let inner = state.lock_inner();
            Resp::ok(format!(
                "{{\"ok\":true,\"service\":\"remove-1c\",\"sessions\":{},\"eventLog\":{},\"locks\":{}}}",
                inner.manager.active_count(),
                inner.events.len(),
                inner.locks.lock_count()
            ))
        }

        // ---- Authentication / sessions ----------------------------------
        "/api/login" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            let input = match request_input(req) {
                Ok(input) => input,
                Err(err) => return err.into_resp(),
            };
            let user = match required_field(&input, &["user", "name"], "user") {
                Ok(user) => user,
                Err(err) => return err.into_resp(),
            };
            let password = string_field(&input, &["password", "pass"]).unwrap_or_default();
            let kind = non_empty_field(&input, &["kind", "app"]);
            match state.login(&user, &password, kind.as_deref()) {
                Ok(body) => Resp::ok(body),
                Err(err) => err.into_resp(),
            }
        }
        "/api/logout" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            let Some(token) = request_token(req) else {
                return ApiErr::unauthorized("missing session token").into_resp();
            };
            match state.logout(&token) {
                Ok(body) => Resp::ok(body),
                Err(err) => err.into_resp(),
            }
        }
        "/api/session" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            state.auth(req, |inner, cs| Ok(Resp::ok(session_info_json(inner, cs))))
        }
        "/api/sessions" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                if cs.session.rights().has_users() && !cs.session.db.is_admin_session() {
                    return Err(ApiErr::forbidden(
                        "only an administrator may list all sessions",
                    ));
                }
                let sessions: Vec<String> = inner
                    .manager
                    .active_sessions()
                    .iter()
                    .map(|s| {
                        format!(
                            "{{\"number\":{},\"user\":{},\"kind\":{},\"started\":{},\"lastActivity\":{}}}",
                            s.number,
                            jesc(&s.user),
                            jesc(s.kind.as_str()),
                            jesc(&s.started),
                            jesc(&s.last_activity)
                        )
                    })
                    .collect();
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"sessions\":[{}],\"count\":{}}}",
                    sessions.join(","),
                    sessions.len()
                )))
            })
        }
        "/api/session/parameters" => match req.method.as_str() {
            "GET" => state.auth(req, |_inner, cs| {
                Ok(Resp::ok(cs.session.session_parameters_json()))
            }),
            "POST" => state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let name = required_field(&input, &["name", "parameter"], "name")?;
                let remove = input
                    .get("remove")
                    .and_then(Json::as_bool)
                    .unwrap_or(false)
                    || input
                        .get("action")
                        .and_then(Json::as_str)
                        .map(|a| a.eq_ignore_ascii_case("remove"))
                        .unwrap_or(false);
                if remove {
                    cs.session.remove_session_parameter(&name);
                    inner.log(
                        EventLevel::Information,
                        "Сеанс.Параметр",
                        &cs.user,
                        "",
                        &name,
                        "removed",
                        cs.number,
                    );
                } else {
                    let Some(value) = input.get("value") else {
                        return Err(ApiErr::bad_request(
                            "missing 'value' (or set \"remove\": true)",
                        ));
                    };
                    cs.session
                        .set_session_parameter(&name, value.to_value());
                    inner.log(
                        EventLevel::Information,
                        "Сеанс.Параметр",
                        &cs.user,
                        "",
                        &name,
                        "",
                        cs.number,
                    );
                }
                Ok(Resp::ok(cs.session.session_parameters_json()))
            }),
            _ => require_method(req, &["GET", "POST"]).err().unwrap(),
        },

        // ---- Metadata / forms -------------------------------------------
        "/api/objects" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            state.auth(req, |_inner, cs| Ok(Resp::ok(cs.session.metadata_json())))
        }
        "/api/forms" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            let object = query_get_ci(&req.query, "object");
            state.auth(req, |_inner, cs| {
                let object = if object.trim().is_empty() {
                    None
                } else {
                    Some(object.as_str())
                };
                cs.session
                    .forms_json(object)
                    .map(Resp::ok)
                    .map_err(domain_error)
            })
        }
        "/api/forms/open" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let object = required_field(&input, &["object", "form"], "object")?;
                let key = non_empty_field(&input, &["key", "code", "number"]);
                let kind = non_empty_field(&input, &["kind", "type"]).map(|k| k.to_lowercase());
                let open_item = match kind.as_deref() {
                    Some("item") | Some("документ") | Some("элемент") => true,
                    Some("list") | Some("список") => false,
                    Some("auto") | None => key.is_some(),
                    Some(other) => {
                        return Err(ApiErr::bad_request(format!(
                            "unknown form kind '{}': expected list or item",
                            other
                        )))
                    }
                };
                release_item_lock(inner, cs);
                if open_item {
                    if let Some(key) = key.as_deref() {
                        lock_item_key(inner, cs, &object, key)?;
                    }
                    if let Err(err) = cs.session.open_item_form(&object, key.as_deref()) {
                        release_item_lock(inner, cs);
                        return Err(domain_error(err));
                    }
                    inner.log(
                        EventLevel::Information,
                        "Форма.Открытие",
                        &cs.user,
                        &object,
                        key.as_deref().unwrap_or("new"),
                        "item",
                        cs.number,
                    );
                    let item = cs.session.item_json().map_err(domain_error)?;
                    Ok(Resp::ok(format!(
                        "{{\"ok\":true,\"kind\":\"item\",\"form\":{}}}",
                        item
                    )))
                } else {
                    cs.session.open_list_form(&object).map_err(domain_error)?;
                    inner.log(
                        EventLevel::Information,
                        "Форма.Открытие",
                        &cs.user,
                        &object,
                        "",
                        "list",
                        cs.number,
                    );
                    let list = cs.session.list_json().map_err(domain_error)?;
                    Ok(Resp::ok(format!(
                        "{{\"ok\":true,\"kind\":\"list\",\"form\":{}}}",
                        list
                    )))
                }
            })
        }
        "/api/list/open" => {
            if let Err(resp) = require_method(req, &["GET", "POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let object = required_field(&input, &["object", "catalog", "document"], "object")?;
                release_item_lock(inner, cs);
                cs.session.open_list_form(&object).map_err(domain_error)?;
                inner.log(
                    EventLevel::Information,
                    "Форма.Открытие",
                    &cs.user,
                    &object,
                    "",
                    "list",
                    cs.number,
                );
                Ok(Resp::ok(cs.session.list_json().map_err(domain_error)?))
            })
        }
        "/api/list" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            state.auth(req, |_inner, cs| {
                Ok(Resp::ok(cs.session.list_json().map_err(domain_error)?))
            })
        }
        "/api/item/open" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let object = required_field(&input, &["object", "catalog", "document"], "object")?;
                let key = non_empty_field(&input, &["key", "code", "number"]);
                release_item_lock(inner, cs);
                if let Some(key) = key.as_deref() {
                    lock_item_key(inner, cs, &object, key)?;
                }
                if let Err(err) = cs.session.open_item_form(&object, key.as_deref()) {
                    release_item_lock(inner, cs);
                    return Err(domain_error(err));
                }
                inner.log(
                    EventLevel::Information,
                    "Форма.Открытие",
                    &cs.user,
                    &object,
                    key.as_deref().unwrap_or("new"),
                    "item",
                    cs.number,
                );
                Ok(Resp::ok(cs.session.item_json().map_err(domain_error)?))
            })
        }
        "/api/item" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            state.auth(req, |_inner, cs| {
                Ok(Resp::ok(cs.session.item_json().map_err(domain_error)?))
            })
        }
        "/api/item/field" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let mut changed = Vec::new();
                if let Some(fields) = input.get("fields") {
                    let attrs = attrs_from_json(Some(fields), "fields")?;
                    for (name, value) in attrs {
                        cs.session
                            .item_set_field(&name, value)
                            .map_err(domain_error)?;
                        changed.push(name);
                    }
                } else {
                    let name = required_field(&input, &["name", "field"], "name")?;
                    let Some(value) = input.get("value") else {
                        return Err(ApiErr::bad_request("missing 'value'"));
                    };
                    cs.session
                        .item_set_field(&name, value.to_value())
                        .map_err(domain_error)?;
                    changed.push(name);
                }
                let object = cs
                    .session
                    .item
                    .as_ref()
                    .map(|i| i.object.clone())
                    .unwrap_or_default();
                let key = cs.session.item_number();
                let user = cs.user.clone();
                let number = cs.number;
                inner.log(
                    EventLevel::Information,
                    "Форма.Изменение",
                    &user,
                    &object,
                    &key,
                    &changed.join(","),
                    number,
                );
                Ok(Resp::ok(cs.session.item_json().map_err(domain_error)?))
            })
        }
        "/api/item/row/add" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |_inner, cs| {
                let input = request_input(req)?;
                let section = required_field(&input, &["section", "table"], "section")?;
                let row = cs
                    .session
                    .item_add_row(&section)
                    .map_err(domain_error)?;
                let item = cs.session.item_json().map_err(domain_error)?;
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"row\":{},\"item\":{}}}",
                    row, item
                )))
            })
        }
        "/api/item/row/set" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |_inner, cs| {
                let input = request_input(req)?;
                let section = required_field(&input, &["section", "table"], "section")?;
                let row = input
                    .get("row")
                    .and_then(Json::as_usize)
                    .ok_or_else(|| ApiErr::bad_request("missing or invalid 'row'"))?;
                let column = required_field(&input, &["column", "col", "field"], "column")?;
                let Some(value) = input.get("value") else {
                    return Err(ApiErr::bad_request("missing 'value'"));
                };
                cs.session
                    .item_set_cell(&section, row, &column, value.to_value())
                    .map_err(domain_error)?;
                Ok(Resp::ok(cs.session.item_json().map_err(domain_error)?))
            })
        }
        "/api/item/write" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                cs.session.write_item().map_err(domain_error)?;
                let (object, key) = cs
                    .session
                    .item
                    .as_ref()
                    .map(|i| (i.object.clone(), i.number.clone()))
                    .unwrap_or_default();
                if !key.is_empty() && cs.item_lock.is_none() {
                    lock_item_key(inner, cs, &object, &key)?;
                }
                inner.log(
                    EventLevel::Information,
                    "Данные.Запись",
                    &cs.user,
                    &object,
                    &key,
                    "item",
                    cs.number,
                );
                let item = cs.session.item_json().map_err(domain_error)?;
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"key\":{},\"item\":{}}}",
                    jesc(&key),
                    item
                )))
            })
        }
        "/api/item/post" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                cs.session.post_item().map_err(domain_error)?;
                let (object, key) = cs
                    .session
                    .item
                    .as_ref()
                    .map(|i| (i.object.clone(), i.number.clone()))
                    .unwrap_or_default();
                if !key.is_empty() && cs.item_lock.is_none() {
                    lock_item_key(inner, cs, &object, &key)?;
                }
                inner.log(
                    EventLevel::Information,
                    "Данные.Проведение",
                    &cs.user,
                    &object,
                    &key,
                    "item",
                    cs.number,
                );
                let item = cs.session.item_json().map_err(domain_error)?;
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"key\":{},\"item\":{}}}",
                    jesc(&key),
                    item
                )))
            })
        }
        "/api/item/close" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let save = input.get("save").and_then(Json::as_bool).unwrap_or(false);
                let post = input.get("post").and_then(Json::as_bool).unwrap_or(false);
                let key = cs.session.item_number();
                let result = if post {
                    cs.session.post_item_and_close().map(|_| ())
                } else if save {
                    cs.session.write_item_and_close().map(|_| ())
                } else {
                    cs.session.close_item_without_save();
                    Ok(())
                };
                if let Err(err) = result {
                    return Err(domain_error(err));
                }
                release_item_lock(inner, cs);
                let object = cs
                    .session
                    .list
                    .as_ref()
                    .map(|l| l.object.clone())
                    .unwrap_or_default();
                inner.log(
                    EventLevel::Information,
                    "Форма.Закрытие",
                    &cs.user,
                    &object,
                    &key,
                    if post { "post" } else if save { "save" } else { "discard" },
                    cs.number,
                );
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"closed\":true,\"key\":{}}}",
                    jesc(&key)
                )))
            })
        }

        // ---- Catalog direct CRUD ----------------------------------------
        "/api/catalog/items" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            let catalog = query_get_ci(&req.query, "catalog");
            state.auth(req, |_inner, cs| {
                cs.session
                    .catalog_items_json(catalog.trim())
                    .map(Resp::ok)
                    .map_err(domain_error)
            })
        }
        "/api/catalog/item" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            let catalog = query_get_ci(&req.query, "catalog");
            let key = {
                let k = query_get_ci(&req.query, "key");
                if k.trim().is_empty() {
                    query_get_ci(&req.query, "code")
                } else {
                    k
                }
            };
            state.auth(req, |_inner, cs| {
                cs.session
                    .catalog_item_json(catalog.trim(), key.trim())
                    .map(Resp::ok)
                    .map_err(domain_error)
            })
        }
        "/api/catalog/create" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let catalog = required_field(&input, &["catalog", "object"], "catalog")?;
                let code = string_field(&input, &["code", "key"]).unwrap_or_default();
                let description = string_field(&input, &["description", "name", "Наименование"])
                    .unwrap_or_default();
                let attrs = attrs_from_json(input.get("attrs"), "attrs")?;
                let owner = session_owner(cs.number);
                let lock_key = if code.trim().is_empty() {
                    None
                } else {
                    Some(LockKey::record(&catalog, code.trim()))
                };
                let newly = match &lock_key {
                    Some(key) => Some(take_lock(inner, &owner, key, LockMode::Exclusive)?),
                    None => None,
                };
                let result = cs.session.create_catalog_item(&catalog, &code, &description, &attrs);
                if let (Some(key), Some(newly)) = (&lock_key, newly) {
                    if newly {
                        inner.locks.release(&owner, key);
                    }
                }
                let key = result.map_err(domain_error)?;
                inner.log(
                    EventLevel::Information,
                    "Данные.Добавление",
                    &cs.user,
                    &catalog,
                    &key,
                    "",
                    cs.number,
                );
                let item = cs
                    .session
                    .catalog_item_json(&catalog, &key)
                    .unwrap_or_else(|_| "null".to_string());
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"catalog\":{},\"key\":{},\"item\":{}}}",
                    jesc(&catalog),
                    jesc(&key),
                    item
                )))
            })
        }
        "/api/catalog/update" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let catalog = required_field(&input, &["catalog", "object"], "catalog")?;
                let key = required_field(&input, &["key", "code"], "key")?;
                let description = string_field(&input, &["description", "name", "Наименование"]);
                let attrs = if input.get("attrs").is_some() {
                    Some(attrs_from_json(input.get("attrs"), "attrs")?)
                } else {
                    None
                };
                let owner = session_owner(cs.number);
                let lock_key = LockKey::record(&catalog, &key);
                let newly = take_lock(inner, &owner, &lock_key, LockMode::Exclusive)?;
                let result = cs.session.update_catalog_item(
                    &catalog,
                    &key,
                    description.as_deref(),
                    attrs.as_ref(),
                );
                if newly {
                    inner.locks.release(&owner, &lock_key);
                }
                result.map_err(domain_error)?;
                inner.log(
                    EventLevel::Information,
                    "Данные.Изменение",
                    &cs.user,
                    &catalog,
                    &key,
                    "",
                    cs.number,
                );
                let item = cs
                    .session
                    .catalog_item_json(&catalog, &key)
                    .unwrap_or_else(|_| "null".to_string());
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"catalog\":{},\"key\":{},\"item\":{}}}",
                    jesc(&catalog),
                    jesc(&key),
                    item
                )))
            })
        }
        "/api/catalog/delete" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let catalog = required_field(&input, &["catalog", "object"], "catalog")?;
                let key = required_field(&input, &["key", "code"], "key")?;
                let owner = session_owner(cs.number);
                let lock_key = LockKey::record(&catalog, &key);
                let newly = take_lock(inner, &owner, &lock_key, LockMode::Exclusive)?;
                let result = cs.session.delete_catalog_item(&catalog, &key);
                if newly {
                    inner.locks.release(&owner, &lock_key);
                }
                result.map_err(domain_error)?;
                inner.log(
                    EventLevel::Information,
                    "Данные.Удаление",
                    &cs.user,
                    &catalog,
                    &key,
                    "",
                    cs.number,
                );
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"catalog\":{},\"key\":{}}}",
                    jesc(&catalog),
                    jesc(&key)
                )))
            })
        }

        // ---- Documents ---------------------------------------------------
        "/api/documents" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            let doc_type = {
                let t = query_get_ci(&req.query, "type");
                if t.trim().is_empty() {
                    query_get_ci(&req.query, "document")
                } else {
                    t
                }
            };
            state.auth(req, |_inner, cs| {
                cs.session
                    .documents_json(doc_type.trim())
                    .map(Resp::ok)
                    .map_err(domain_error)
            })
        }
        "/api/document" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            let doc_type = {
                let t = query_get_ci(&req.query, "type");
                if t.trim().is_empty() {
                    query_get_ci(&req.query, "document")
                } else {
                    t
                }
            };
            let number = {
                let n = query_get_ci(&req.query, "number");
                if n.trim().is_empty() {
                    query_get_ci(&req.query, "key")
                } else {
                    n
                }
            };
            state.auth(req, |_inner, cs| {
                cs.session
                    .document_json(doc_type.trim(), number.trim())
                    .map(Resp::ok)
                    .map_err(domain_error)
            })
        }
        "/api/document/save" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let doc_type = required_field(&input, &["type", "document", "object"], "type")?;
                let number = non_empty_field(&input, &["number", "key"]);
                let date = non_empty_field(&input, &["date", "Дата"]);
                let attrs = if input.get("attrs").is_some() {
                    Some(attrs_from_json(input.get("attrs"), "attrs")?)
                } else {
                    None
                };
                let tabular = if input.get("tabular").is_some() {
                    Some(tabular_from_json(input.get("tabular"))?)
                } else {
                    None
                };
                let owner = session_owner(cs.number);
                let lock_key = number
                    .as_deref()
                    .map(|n| LockKey::record(&doc_type, n));
                let newly = match &lock_key {
                    Some(key) => Some(take_lock(inner, &owner, key, LockMode::Exclusive)?),
                    None => None,
                };
                let result = cs.session.save_document_data(
                    &doc_type,
                    number.as_deref(),
                    date.as_deref(),
                    attrs.as_ref(),
                    tabular.as_ref(),
                );
                if let (Some(key), Some(newly)) = (&lock_key, newly) {
                    // Keep the lock only if this session is editing that item.
                    let keep = cs.item_lock.as_ref() == Some(key);
                    if newly && !keep {
                        inner.locks.release(&owner, key);
                    }
                }
                let saved = result.map_err(domain_error)?;
                inner.log(
                    EventLevel::Information,
                    "Данные.Запись",
                    &cs.user,
                    &doc_type,
                    &saved,
                    "",
                    cs.number,
                );
                let item = cs
                    .session
                    .document_json(&doc_type, &saved)
                    .unwrap_or_else(|_| "null".to_string());
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"document\":{},\"number\":{},\"key\":{},\"item\":{}}}",
                    jesc(&doc_type),
                    jesc(&saved),
                    jesc(&saved),
                    item
                )))
            })
        }
        "/api/document/post" | "/api/document/unpost" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            let posting = req.path == "/api/document/post";
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let doc_type = required_field(&input, &["type", "document", "object"], "type")?;
                let number = required_field(&input, &["number", "key"], "number")?;
                let owner = session_owner(cs.number);
                let lock_key = LockKey::record(&doc_type, &number);
                let newly = take_lock(inner, &owner, &lock_key, LockMode::Exclusive)?;
                let result = if posting {
                    cs.session.post_document_by_number(&doc_type, &number)
                } else {
                    cs.session.unpost_document_by_number(&doc_type, &number)
                };
                if newly {
                    inner.locks.release(&owner, &lock_key);
                }
                result.map_err(domain_error)?;
                inner.log(
                    EventLevel::Information,
                    if posting {
                        "Данные.Проведение"
                    } else {
                        "Данные.ОтменаПроведения"
                    },
                    &cs.user,
                    &doc_type,
                    &number,
                    "",
                    cs.number,
                );
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"document\":{},\"number\":{},\"posted\":{}}}",
                    jesc(&doc_type),
                    jesc(&number),
                    posting
                )))
            })
        }

        // ---- Registers / query / DCS ------------------------------------
        "/api/register" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            let name = {
                let n = query_get_ci(&req.query, "name");
                if n.trim().is_empty() {
                    query_get_ci(&req.query, "register")
                } else {
                    n
                }
            };
            let view = query_get_ci(&req.query, "view");
            let view = if view.trim().is_empty() {
                None
            } else {
                Some(view)
            };
            state.auth(req, |_inner, cs| {
                cs.session
                    .register_json(name.trim(), view.as_deref())
                    .map(Resp::ok)
                    .map_err(domain_error)
            })
        }
        "/api/query" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let query = required_field(&input, &["query", "text"], "query")?;
                let params = params_from_json(input.get("params"))?;
                let format = string_field(&input, &["format"])
                    .unwrap_or_else(|| "json".to_string())
                    .to_lowercase();
                let result = cs.session.execute_query(&query, &params);
                inner.log(
                    EventLevel::Information,
                    "Запрос.Выполнение",
                    &cs.user,
                    "",
                    &query.chars().take(120).collect::<String>(),
                    if result.is_ok() { "" } else { "error" },
                    cs.number,
                );
                let result = result.map_err(domain_error)?;
                let json_body = table_json(&result.columns, &result.rows);
                let table = ReportTable::from_value_rows(&result.columns, &result.rows);
                table_export(&format, &table, &json_body, "Результат запроса")
            })
        }
        "/api/report/dcs" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let object = required_field(&input, &["object", "report"], "object")?;
                let template = non_empty_field(&input, &["template"]);
                let variant = match input.get("variant") {
                    None | Some(Json::Null) => None,
                    Some(v) => Some(v.as_usize().ok_or_else(|| {
                        ApiErr::bad_request("'variant' must be a non-negative integer")
                    })?),
                };
                let params = params_from_json(input.get("params"))?;
                let format = string_field(&input, &["format"])
                    .unwrap_or_else(|| "json".to_string())
                    .to_lowercase();
                let result = cs.session.execute_data_composition(
                    &object,
                    template.as_deref(),
                    &params,
                    variant,
                );
                inner.log(
                    EventLevel::Information,
                    "Отчет.СКД",
                    &cs.user,
                    &object,
                    template.as_deref().unwrap_or(""),
                    if result.is_ok() { "" } else { "error" },
                    cs.number,
                );
                let result = result.map_err(domain_error)?;
                let json_body = table_json(&result.columns, &result.rows);
                let table = ReportTable::from_composition(&result);
                table_export(&format, &table, &json_body, &format!("СКД {}", object))
            })
        }

        // ---- Audit log / locks / persistence ----------------------------
        "/api/eventlog" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            state.auth(req, |inner, _cs| {
                let level = {
                    let raw = query_get_ci(&req.query, "level");
                    if raw.trim().is_empty() {
                        None
                    } else {
                        Some(EventLevel::parse(&raw).ok_or_else(|| {
                            ApiErr::bad_request(format!("unknown event level '{}'", raw))
                        })?)
                    }
                };
                let opt = |key: &str| {
                    let value = query_get_ci(&req.query, key);
                    if value.trim().is_empty() {
                        None
                    } else {
                        Some(value)
                    }
                };
                let filter = EventLogFilter {
                    level,
                    user: opt("user"),
                    event: opt("event"),
                    metadata: opt("metadata"),
                    from: opt("from"),
                    to: opt("to"),
                };
                let limit = match opt("limit") {
                    Some(raw) => raw.trim().parse::<usize>().map_err(|_| {
                        ApiErr::bad_request("'limit' must be a non-negative integer")
                    })?,
                    None => 100,
                };
                let mut matched = inner.events.entries_filtered(&filter);
                let limit = limit.min(1000);
                if matched.len() > limit {
                    matched = matched.split_off(matched.len() - limit);
                }
                let counts = inner.events.level_counts();
                let entries: Vec<String> =
                    matched.iter().map(|e| event_entry_json(e)).collect();
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"entries\":[{}],\"count\":{},\"levelCounts\":{{\"information\":{},\"warning\":{},\"error\":{}}}}}",
                    entries.join(","),
                    entries.len(),
                    counts[0],
                    counts[1],
                    counts[2]
                )))
            })
        }
        "/api/locks" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            state.auth(req, |inner, _cs| Ok(Resp::ok(locks_json(inner))))
        }
        "/api/locks/acquire" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let object = required_field(&input, &["object"], "object")?;
                let key = non_empty_field(&input, &["key", "code", "number"]);
                let mode_name = string_field(&input, &["mode"])
                    .unwrap_or_else(|| "exclusive".to_string())
                    .to_lowercase();
                let mode = match mode_name.as_str() {
                    "shared" | "s" => LockMode::Shared,
                    "exclusive" | "x" => LockMode::Exclusive,
                    other => {
                        return Err(ApiErr::bad_request(format!(
                            "unknown lock mode '{}': expected shared or exclusive",
                            other
                        )))
                    }
                };
                let lock_key = match key {
                    Some(key) => LockKey::record(&object, key),
                    None => LockKey::object(&object),
                };
                let owner = session_owner(cs.number);
                take_lock(inner, &owner, &lock_key, mode)?;
                inner.log(
                    EventLevel::Information,
                    "Блокировка.Установка",
                    &cs.user,
                    &object,
                    &lock_key.to_string(),
                    lock_mode_name(mode),
                    cs.number,
                );
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"lock\":{},\"mode\":{}}}",
                    jesc(&lock_key.to_string()),
                    jesc(lock_mode_name(mode))
                )))
            })
        }
        "/api/locks/release" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let object = required_field(&input, &["object"], "object")?;
                let key = non_empty_field(&input, &["key", "code", "number"]);
                let lock_key = match key {
                    Some(key) => LockKey::record(&object, key),
                    None => LockKey::object(&object),
                };
                let owner = session_owner(cs.number);
                let released = inner.locks.release(&owner, &lock_key);
                if cs.item_lock.as_ref() == Some(&lock_key) {
                    cs.item_lock = None;
                }
                inner.log(
                    EventLevel::Information,
                    "Блокировка.Снятие",
                    &cs.user,
                    &object,
                    &lock_key.to_string(),
                    "",
                    cs.number,
                );
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"released\":{}}}",
                    released
                )))
            })
        }
        "/api/base/info" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let source = cs
                    .session
                    .source_base()
                    .map(|p| jesc(&p.to_string_lossy()))
                    .unwrap_or_else(|| "null".to_string());
                let base_source = state
                    .base_source
                    .as_ref()
                    .map(|p| jesc(&p.to_string_lossy()))
                    .unwrap_or_else(|| "null".to_string());
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"sourceBase\":{},\"serverBase\":{},\"objects\":{},\"catalogs\":{},\"documents\":{},\"sessions\":{}}}",
                    source,
                    base_source,
                    cs.session.db.config.objects.len(),
                    cs.session.db.catalogs.len(),
                    cs.session.db.documents.len(),
                    inner.manager.active_count()
                )))
            })
        }
        "/api/base/save" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let target = non_empty_field(&input, &["path", "target"]);
                let dir = non_empty_field(&input, &["dir", "directory"]);
                let result = if let Some(path) = target {
                    cs.session
                        .save_to(Path::new(&path))
                        .map(|_| PathBuf::from(&path))
                } else if let Some(dir) = dir {
                    cs.session.save_copy_to_dir(Path::new(&dir))
                } else {
                    return Err(ApiErr::bad_request(
                        "missing 'path' (or 'dir') for the database copy",
                    ));
                };
                match result {
                    Ok(path) => {
                        inner.log(
                            EventLevel::Information,
                            "Данные.Сохранение",
                            &cs.user,
                            "",
                            &path.to_string_lossy(),
                            "",
                            cs.number,
                        );
                        Ok(Resp::ok(format!(
                            "{{\"ok\":true,\"path\":{}}}",
                            jesc(&path.to_string_lossy())
                        )))
                    }
                    Err(err) => Err(domain_error(err)),
                }
            })
        }
        "/api/config/export" => {
            if let Err(resp) = require_method(req, &["GET"]) {
                return resp;
            }
            state.auth(req, |_inner, cs| match cs.session.configuration_bundle() {
                Ok(bundle) => Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"bundle\":{}}}",
                    jesc(&bundle)
                ))),
                Err(err) => Err(domain_error(err)),
            })
        }
        "/api/snapshot/save" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let path = required_field(&input, &["path", "target"], "path")?;
                cs.session
                    .save_data_snapshot(Path::new(&path))
                    .map_err(domain_error)?;
                inner.log(
                    EventLevel::Information,
                    "Данные.Снимок",
                    &cs.user,
                    "",
                    &path,
                    "save",
                    cs.number,
                );
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"path\":{}}}",
                    jesc(&path)
                )))
            })
        }
        "/api/snapshot/load" => {
            if let Err(resp) = require_method(req, &["POST"]) {
                return resp;
            }
            state.auth(req, |inner, cs| {
                let input = request_input(req)?;
                let loaded = if let Some(text) = input.get("text").and_then(Json::as_str) {
                    cs.session
                        .load_data_snapshot(text)
                        .map_err(domain_error)?;
                    true
                } else {
                    let path = required_field(&input, &["path"], "path")?;
                    cs.session
                        .load_data_snapshot_file(Path::new(&path))
                        .map_err(domain_error)?
                };
                inner.log(
                    EventLevel::Information,
                    "Данные.Снимок",
                    &cs.user,
                    "",
                    "",
                    if loaded { "load" } else { "missing" },
                    cs.number,
                );
                Ok(Resp::ok(format!(
                    "{{\"ok\":true,\"loaded\":{}}}",
                    loaded
                )))
            })
        }

        _ => ApiErr::not_found(format!("not found: {}", req.path)).into_resp(),
    }
}

/// Minimal reader for a JSON string member (`{"key": "value"}`), kept for the
/// legacy designer endpoints which only need the `project`/`mode`/`path`/
/// `bundle` fields.
fn json_string(body: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\"", key);
    let start = body.find(&needle)? + needle.len();
    let rest = &body[start..];
    let colon = rest.find(':')?;
    let rest = rest[colon + 1..].trim_start();
    let mut chars = rest.strip_prefix('"')?.chars();
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if let Some(ch) = u32::from_str_radix(&hex, 16)
                        .ok()
                        .and_then(char::from_u32)
                    {
                        out.push(ch);
                    }
                }
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}

fn handle_connection(mut stream: TcpStream, state: Arc<ServerState>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let response = match read_request(&mut stream) {
        Ok(raw) => match parse_request(&raw) {
            Ok(req) => match catch_unwind(AssertUnwindSafe(|| handle_request(&state, &req))) {
                Ok(resp) => resp,
                Err(_) => ApiErr::new(500, "internal server error").into_resp(),
            },
            Err(err) => err.into_resp(),
        },
        Err(err) => err.into_resp(),
    };
    respond(&mut stream, &response);
}

fn serve(listener: TcpListener, state: Arc<ServerState>, stop: Option<Arc<AtomicBool>>) {
    if stop.is_some() {
        let _ = listener.set_nonblocking(true);
    }
    loop {
        if let Some(stop) = &stop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let state = Arc::clone(&state);
                thread::spawn(move || handle_connection(stream, state));
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(2));
            }
            Err(_) => {
                if stop.is_some() {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                }
                break;
            }
        }
    }
}

/// Testable HTTP server handle bound to an ephemeral or fixed address.
#[cfg(test)]
struct HttpServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

#[cfg(test)]
impl HttpServer {
    fn start(addr: &str, state: Arc<ServerState>) -> std::io::Result<HttpServer> {
        let listener = TcpListener::bind(addr)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let handle = thread::spawn(move || serve(listener, state, Some(stop_thread)));
        Ok(HttpServer {
            addr,
            stop,
            handle: Some(handle),
        })
    }
}

#[cfg(test)]
impl Drop for HttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut port: u16 = 8792;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--port" && i + 1 < args.len() {
            port = args[i + 1].parse().unwrap_or(port);
            i += 2;
        } else {
            i += 1;
        }
    }

    // Optional real base snapshot for REMOVE1C_BASE; fall back to demo on error.
    // The source file is kept next to the snapshot so sessions can export and
    // write back the configuration.
    let (base, base_source): (Option<Db>, Option<PathBuf>) =
        match std::env::var("REMOVE1C_BASE") {
            Ok(p) if !p.trim().is_empty() => match Session::open_base(Path::new(p.trim())) {
                Ok(session) => {
                    eprintln!(
                        "loaded base {} ({} catalogs, {} documents)",
                        p.trim(),
                        session.db.catalogs.len(),
                        session.db.documents.len()
                    );
                    let source = session.source_base().map(|s| s.to_path_buf());
                    (Some(session.db), source)
                }
                Err(e) => {
                    eprintln!(
                        "warning: failed to load REMOVE1C_BASE={}: {}; using demo",
                        p, e
                    );
                    (None, None)
                }
            },
            _ => (None, None),
        };

    let max_sessions = std::env::var("REMOVE1C_MAX_SESSIONS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let state = Arc::new(ServerState::with_limit(base, base_source, max_sessions));
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind failed");
    let addr = listener.local_addr().map(|a| a.to_string()).unwrap_or_default();
    eprintln!("1c-clone-rust (headless) listening on {}", addr);
    serve(listener, state, None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use remove_1c::meta::rights::{Right, Role, User};

    fn http(
        addr: SocketAddr,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<&str>,
    ) -> (u16, String, String) {
        let mut stream = TcpStream::connect(addr).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let body = body.unwrap_or("");
        let mut request = format!("{} {} HTTP/1.1\r\nHost: localhost\r\n", method, path);
        if let Some(token) = token {
            request.push_str(&format!("Authorization: Bearer {}\r\n", token));
        }
        if !body.is_empty() {
            request.push_str("Content-Type: application/json\r\n");
            request.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        request.push_str("\r\n");
        request.push_str(body);
        stream.write_all(request.as_bytes()).unwrap();
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw);
        let text = String::from_utf8_lossy(&raw).into_owned();
        let (head, body) = match text.split_once("\r\n\r\n") {
            Some((h, b)) => (h, b.to_string()),
            None => (text.as_str(), String::new()),
        };
        let status = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .unwrap_or(0);
        let content_type = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("content-type") {
                    Some(value.trim().to_string())
                } else {
                    None
                }
            })
            .unwrap_or_default();
        (status, body, content_type)
    }

    fn http_json(
        addr: SocketAddr,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<&str>,
    ) -> (u16, Json) {
        let (status, body, _) = http(addr, method, path, token, body);
        let json = parse_json(&body)
            .unwrap_or_else(|e| panic!("invalid JSON response (status {}): {}: {}", status, e, body));
        (status, json)
    }

    fn login(addr: SocketAddr, user: &str, password: &str) -> String {
        let body = format!(
            "{{\"user\":{},\"password\":{}}}",
            jesc(user),
            jesc(password)
        );
        let (status, json) = http_json(addr, "POST", "/api/login", None, Some(&body));
        assert_eq!(status, 200, "{:?}", json);
        json.get("token")
            .and_then(Json::as_str)
            .expect("token")
            .to_string()
    }

    fn demo_server() -> (HttpServer, SocketAddr) {
        let state = Arc::new(ServerState::new(None, None));
        let server = HttpServer::start("127.0.0.1:0", state).unwrap();
        let addr = server.addr;
        (server, addr)
    }

    fn user_db() -> Db {
        let mut db = Db::new(remove_1c::meta::demo::demo_configuration());
        let mut rights = RightsManager::new();
        let mut reader = Role::new("Чтение");
        reader.grant_object("Номенклатура", Right::Read);
        reader.grant_object("Заказы", Right::Read);
        reader.grant_object("ОстаткиТоваров", Right::Read);
        rights.add_role(reader).unwrap();
        let mut clerk = Role::new("Кладовщик");
        clerk.grant_object("Номенклатура", Right::Read);
        clerk.grant_object("Номенклатура", Right::Insert);
        clerk.grant_object("Номенклатура", Right::Update);
        clerk.grant_object("Заказы", Right::Read);
        clerk.grant_object("Заказы", Right::Insert);
        clerk.grant_object("Заказы", Right::Update);
        clerk.grant_object("Заказы", Right::Post);
        clerk.grant_object("ОстаткиТоваров", Right::Read);
        rights.add_role(clerk).unwrap();
        rights
            .add_user(User::new("Иванов").with_role("Чтение").with_password("пароль"))
            .unwrap();
        rights
            .add_user(User::new("Петров").with_role("Кладовщик").with_password("секрет"))
            .unwrap();
        rights
            .add_user(User::new("Уволенный").disabled().with_role("Чтение"))
            .unwrap();
        *db.rights_mut() = rights;
        db
    }

    #[test]
    fn parses_json_values_and_rejects_bad_input() {
        let json = parse_json(
            "{\"user\":\"Иван\",\"n\":-12.5e1,\"ok\":true,\"a\":[1,null,\"x\\u0410\"]}",
        )
        .unwrap();
        assert_eq!(json.get("user").and_then(Json::as_str), Some("Иван"));
        assert_eq!(json.get("n").and_then(Json::as_f64), Some(-125.0));
        assert_eq!(json.get("ok").and_then(Json::as_bool), Some(true));
        assert_eq!(
            json.get("a").and_then(Json::as_array).map(|a| a.len()),
            Some(3)
        );
        assert!(parse_json("{").is_err());
        assert!(parse_json("{\"a\":1} trailing").is_err());
        assert!(parse_json("{\"a\":01}").is_err());
        let deep = format!("{}1{}", "[".repeat(100), "]".repeat(100));
        assert!(parse_json(&deep).is_err());
        let value = parse_json(
            "{\"r\":{\"type\":\"ref\",\"object\":\"Номенклатура\",\"key\":\"001\"}}",
        )
        .unwrap();
        assert_eq!(
            value.get("r").unwrap().to_value(),
            Value::Ref(remove_1c::core::Ref::new("Номенклатура", "001"))
        );
    }

    #[test]
    fn legacy_http_contract_stays_compatible() {
        let (_server, addr) = demo_server();
        let (status, json) = http_json(addr, "GET", "/state", None, None);
        assert_eq!(status, 200);
        assert_eq!(json.get("enterprise"), Some(&Json::Null));

        let (status, json) = http_json(addr, "GET", "/action?op=enterprise.open", None, None);
        assert_eq!(status, 200);
        assert_eq!(json.get("ok").and_then(Json::as_bool), Some(true));
        assert_eq!(
            json.get("detail").and_then(Json::as_str),
            Some("enterprise-opened")
        );
        let (status, json) = http_json(
            addr,
            "GET",
            "/action?op=enterprise.openSection&path=%D0%97%D0%B0%D0%BA%D0%B0%D0%B7%D1%8B",
            None,
            None,
        );
        assert_eq!(status, 200);
        assert_eq!(json.get("ok").and_then(Json::as_bool), Some(true));
        let (status, json) = http_json(addr, "GET", "/state", None, None);
        assert_eq!(status, 200);
        let kind = json
            .get("enterprise")
            .and_then(|e| e.get("form"))
            .and_then(|f| f.get("kind"))
            .and_then(Json::as_str);
        assert_eq!(kind, Some("docList"));

        let (status, body, _) = http(addr, "GET", "/shot", None, None);
        assert_eq!(status, 501);
        assert!(body.contains("egui"));
        let (status, _) = http_json(addr, "GET", "/nope", None, None);
        assert_eq!(status, 404);
        let (status, _) = http_json(
            addr,
            "GET",
            "/designer/apply",
            None,
            Some("{}"),
        );
        assert_eq!(status, 405);
        let (status, _) = http_json(
            addr,
            "POST",
            "/designer/apply",
            None,
            Some("{bad json"),
        );
        assert_eq!(status, 400);
        let (status, _) = http_json(addr, "GET", "/designer/config/export", None, None);
        assert_eq!(status, 405);
    }

    #[test]
    fn login_form_flow_save_post_query_and_events() {
        let (_server, addr) = demo_server();
        // Demo configuration has no users: any non-empty name authenticates.
        let token = login(addr, "Иван", "");

        let (status, json) = http_json(addr, "GET", "/api/session", Some(&token), None);
        assert_eq!(status, 200);
        assert_eq!(
            json.get("session")
                .and_then(|s| s.get("user"))
                .and_then(Json::as_str),
            Some("Иван")
        );

        let (status, json) = http_json(addr, "GET", "/api/objects", Some(&token), None);
        assert_eq!(status, 200);
        let objects = json.get("objects").and_then(Json::as_array).unwrap();
        assert!(objects
            .iter()
            .any(|o| o.get("name").and_then(Json::as_str) == Some("Номенклатура")));
        assert!(objects
            .iter()
            .any(|o| o.get("name").and_then(Json::as_str) == Some("Заказы")));

        let (status, json) = http_json(
            addr,
            "GET",
            "/api/forms?object=%D0%97%D0%B0%D0%BA%D0%B0%D0%B7%D1%8B",
            Some(&token),
            None,
        );
        assert_eq!(status, 200);
        assert!(json.get("forms").and_then(Json::as_array).unwrap().len() >= 2);

        // Create a catalog item directly.
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/catalog/create",
            Some(&token),
            Some("{\"catalog\":\"Номенклатура\",\"description\":\"Товар\",\"attrs\":{\"Цена\":100}}"),
        );
        assert_eq!(status, 200, "{:?}", json);
        let code = json.get("key").and_then(Json::as_str).unwrap().to_string();

        // List form via /api/list/open.
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/list/open",
            Some(&token),
            Some("{\"object\":\"Номенклатура\"}"),
        );
        assert_eq!(status, 200, "{:?}", json);
        let rows = json.get("rows").and_then(Json::as_array).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].get("description").and_then(Json::as_str),
            Some("Товар")
        );

        // Item form: create a new document, set fields and a tabular line.
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/item/open",
            Some(&token),
            Some("{\"object\":\"Заказы\",\"key\":null}"),
        );
        assert_eq!(status, 200, "{:?}", json);
        assert_eq!(json.get("isNew").and_then(Json::as_bool), Some(true));
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/item/field",
            Some(&token),
            Some("{\"name\":\"Комментарий\",\"value\":\"Тест\"}"),
        );
        assert_eq!(status, 200);
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/item/row/add",
            Some(&token),
            Some("{\"section\":\"Товары\"}"),
        );
        assert_eq!(status, 200, "{:?}", json);
        assert_eq!(json.get("row").and_then(Json::as_usize), Some(0));
        let cell_body = format!(
            "{{\"section\":\"Товары\",\"row\":0,\"column\":\"Номенклатура\",\"value\":{{\"type\":\"ref\",\"object\":\"Номенклатура\",\"key\":{}}}}}",
            jesc(&code)
        );
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/item/row/set",
            Some(&token),
            Some(&cell_body),
        );
        assert_eq!(status, 200);
        for (col, value) in [
            ("Количество", "2"),
            ("Цена", "100"),
            ("Сумма", "200"),
        ] {
            let body = format!(
                "{{\"section\":\"Товары\",\"row\":0,\"column\":{},\"value\":{}}}",
                jesc(col),
                value
            );
            let (status, _) = http_json(
                addr,
                "POST",
                "/api/item/row/set",
                Some(&token),
                Some(&body),
            );
            assert_eq!(status, 200);
        }
        let (status, json) = http_json(addr, "POST", "/api/item/post", Some(&token), None);
        assert_eq!(status, 200, "{:?}", json);
        let number = json.get("key").and_then(Json::as_str).unwrap().to_string();
        assert!(json
            .get("item")
            .and_then(|i| i.get("posted"))
            .and_then(Json::as_bool)
            .unwrap_or(false));
        let (status, json) = http_json(
            addr,
            "GET",
            &format!(
                "/api/document?type=%D0%97%D0%B0%D0%BA%D0%B0%D0%B7%D1%8B&number={}",
                number
            ),
            Some(&token),
            None,
        );
        assert_eq!(status, 200, "{:?}", json);
        assert_eq!(
            json.get("item")
                .and_then(|i| i.get("attrs"))
                .and_then(|a| a.get("Комментарий"))
                .and_then(Json::as_str),
            Some("Тест")
        );

        // Register views after posting (demo posting rule writes ОстаткиТоваров).
        let (status, json) = http_json(
            addr,
            "GET",
            "/api/register?name=%D0%9E%D1%81%D1%82%D0%B0%D1%82%D0%BA%D0%B8%D0%A2%D0%BE%D0%B2%D0%B0%D1%80%D0%BE%D0%B2",
            Some(&token),
            None,
        );
        assert_eq!(status, 200, "{:?}", json);
        assert_eq!(json.get("count").and_then(Json::as_usize), Some(1));
        let (status, json) = http_json(
            addr,
            "GET",
            "/api/register?name=%D0%9E%D1%81%D1%82%D0%B0%D1%82%D0%BA%D0%B8%D0%A2%D0%BE%D0%B2%D0%B0%D1%80%D0%BE%D0%B2&view=balances",
            Some(&token),
            None,
        );
        assert_eq!(status, 200, "{:?}", json);
        assert_eq!(json.get("count").and_then(Json::as_usize), Some(1));

        // Query execution in JSON and CSV export.
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/query",
            Some(&token),
            Some("{\"query\":\"ВЫБРАТЬ Наименование ИЗ Справочник.Номенклатура\"}"),
        );
        assert_eq!(status, 200, "{:?}", json);
        assert_eq!(json.get("count").and_then(Json::as_usize), Some(1));
        let (status, csv, content_type) = http(
            addr,
            "POST",
            "/api/query",
            Some(&token),
            Some("{\"query\":\"ВЫБРАТЬ Наименование ИЗ Справочник.Номенклатура\",\"format\":\"csv\"}"),
        );
        assert_eq!(status, 200);
        assert!(content_type.starts_with("text/csv"));
        assert!(csv.contains("Товар"));

        // Event log and locks endpoints.
        let (status, json) = http_json(addr, "GET", "/api/eventlog", Some(&token), None);
        assert_eq!(status, 200);
        let entries = json.get("entries").and_then(Json::as_array).unwrap();
        assert!(entries
            .iter()
            .any(|e| e.get("event").and_then(Json::as_str) == Some("Сеанс.Начало")));
        assert!(entries
            .iter()
            .any(|e| e.get("event").and_then(Json::as_str) == Some("Данные.Проведение")));

        // Unpost still works.
        let unpost_body = format!(
            "{{\"document\":\"Заказы\",\"number\":{}}}",
            jesc(&number)
        );
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/document/unpost",
            Some(&token),
            Some(&unpost_body),
        );
        assert_eq!(status, 200, "{:?}", json);
        assert_eq!(json.get("posted").and_then(Json::as_bool), Some(false));

        // Logout closes the token; logging out twice fails with 401.
        let (status, _) = http_json(addr, "POST", "/api/logout", Some(&token), None);
        assert_eq!(status, 200);
        let (status, _) = http_json(addr, "GET", "/api/session", Some(&token), None);
        assert_eq!(status, 401);
        let (status, _) = http_json(addr, "POST", "/api/logout", Some(&token), None);
        assert_eq!(status, 401);
    }

    #[test]
    fn auth_errors_password_sessions_and_limit() {
        let state = Arc::new(ServerState::new(Some(user_db()), None));
        let server = HttpServer::start("127.0.0.1:0", state).unwrap();
        let addr = server.addr;

        let (status, _) = http_json(addr, "POST", "/api/login", None, Some("{}"));
        assert_eq!(status, 400);
        let (status, _) = http_json(addr, "POST", "/api/login", None, Some("{oops"));
        assert_eq!(status, 400);
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/login",
            None,
            Some("{\"user\":\"Иванов\",\"password\":\"неверный\"}"),
        );
        assert_eq!(status, 401);
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/login",
            None,
            Some("{\"user\":\"Уволенный\",\"password\":\"\"}"),
        );
        assert_eq!(status, 401);
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/login",
            None,
            Some("{\"user\":\"Никто\",\"password\":\"x\"}"),
        );
        assert_eq!(status, 401);

        let reader = login(addr, "Иванов", "пароль");
        let clerk = login(addr, "Петров", "секрет");
        let (status, json) = http_json(addr, "GET", "/api/session", Some(&reader), None);
        assert_eq!(status, 200);
        assert_eq!(
            json.get("session")
                .and_then(|s| s.get("kind"))
                .and_then(Json::as_str),
            Some("1C:Enterprise")
        );

        // Non-admin cannot list all sessions.
        let (status, _) = http_json(addr, "GET", "/api/sessions", Some(&reader), None);
        assert_eq!(status, 403);
        assert_ne!(reader, clerk);

        // Permission checks: reader may read Номенклатура but not insert.
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/catalog/create",
            Some(&reader),
            Some("{\"catalog\":\"Номенклатура\",\"description\":\"X\"}"),
        );
        assert_eq!(status, 403);
        // Reader may not open Заказы as item? List read is allowed, item new is
        // insert and must be denied.
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/item/open",
            Some(&reader),
            Some("{\"object\":\"Заказы\"}"),
        );
        assert_eq!(status, 403);
        // Clerk can create.
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/catalog/create",
            Some(&clerk),
            Some("{\"catalog\":\"Номенклатура\",\"description\":\"Товар\"}"),
        );
        assert_eq!(status, 200, "{:?}", json);

        // Session limit: a second state with limit 1.
        let state2 = Arc::new(ServerState::with_limit(Some(user_db()), None, 1));
        let server2 = HttpServer::start("127.0.0.1:0", state2).unwrap();
        let addr2 = server2.addr;
        let first = login(addr2, "Иванов", "пароль");
        let (status, json) = http_json(
            addr2,
            "POST",
            "/api/login",
            None,
            Some("{\"user\":\"Петров\",\"password\":\"секрет\"}"),
        );
        assert_eq!(status, 429, "{:?}", json);
        assert_eq!(json.get("code").and_then(Json::as_str), Some("session_limit"));
        let (status, _) = http_json(addr2, "POST", "/api/logout", Some(&first), None);
        assert_eq!(status, 200);
        let _second = login(addr2, "Петров", "секрет");
    }

    #[test]
    fn rls_session_parameters_and_metadata_rights() {
        let mut db = Db::new(remove_1c::meta::demo::demo_configuration());
        db.create_catalog_item("Номенклатура", "", "A").unwrap();
        db.create_catalog_item("Номенклатура", "", "B").unwrap();
        let mut rights = RightsManager::new();
        let mut role = Role::new("ТолькоНоменклатура");
        role.grant_object("Номенклатура", Right::Read);
        role.grant_object("Номенклатура", Right::Insert);
        role.add_restriction("Номенклатура", "Наименование = &Фильтр")
            .unwrap();
        rights.add_role(role).unwrap();
        rights
            .add_user(User::new("Сидоров").with_role("ТолькоНоменклатура").with_password("pw"))
            .unwrap();
        *db.rights_mut() = rights;
        let state = Arc::new(ServerState::new(Some(db), None));
        let server = HttpServer::start("127.0.0.1:0", state).unwrap();
        let addr = server.addr;
        let token = login(addr, "Сидоров", "pw");

        // Objects without Read right are not listed.
        let (status, json) = http_json(addr, "GET", "/api/objects", Some(&token), None);
        assert_eq!(status, 200);
        let names: Vec<&str> = json
            .get("objects")
            .and_then(Json::as_array)
            .unwrap()
            .iter()
            .filter_map(|o| o.get("name").and_then(Json::as_str))
            .collect();
        assert!(names.contains(&"Номенклатура"));
        assert!(!names.contains(&"Заказы"));

        let (status, _) = http_json(
            addr,
            "GET",
            "/api/documents?type=%D0%97%D0%B0%D0%BA%D0%B0%D0%B7%D1%8B",
            Some(&token),
            None,
        );
        assert_eq!(status, 403);

        // Missing restriction parameter is fail-closed: no rows.
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/list/open",
            Some(&token),
            Some("{\"object\":\"Номенклатура\"}"),
        );
        // ListForm uses the same Db current user; without a filter parameter
        // the restriction fails closed but the form still opens with no rows.
        assert_eq!(status, 200, "{:?}", json);
        assert_eq!(json.get("count").and_then(Json::as_usize), Some(0));

        let (status, json) = http_json(
            addr,
            "POST",
            "/api/session/parameters",
            Some(&token),
            Some("{\"name\":\"Фильтр\",\"value\":\"A\"}"),
        );
        assert_eq!(status, 200, "{:?}", json);
        assert_eq!(
            json.get("parameters")
                .and_then(|p| p.get("фильтр"))
                .and_then(Json::as_str),
            Some("A")
        );
        let (status, json) = http_json(
            addr,
            "GET",
            "/api/catalog/items?catalog=%D0%9D%D0%BE%D0%BC%D0%B5%D0%BD%D0%BA%D0%BB%D0%B0%D1%82%D1%83%D1%80%D0%B0",
            Some(&token),
            None,
        );
        assert_eq!(status, 200, "{:?}", json);
        let items = json.get("items").and_then(Json::as_array).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].get("description").and_then(Json::as_str), Some("A"));

        // /api/session exposes parameters too, and remove clears them.
        let (status, json) = http_json(addr, "GET", "/api/session/parameters", Some(&token), None);
        assert_eq!(status, 200);
        assert_eq!(
            json.get("parameters")
                .and_then(|p| p.get("фильтр"))
                .and_then(Json::as_str),
            Some("A")
        );
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/session/parameters",
            Some(&token),
            Some("{\"name\":\"Фильтр\",\"remove\":true}"),
        );
        assert_eq!(status, 200);
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/session/parameters",
            Some(&token),
            Some("{\"name\":\"Фильтр\"}"),
        );
        assert_eq!(status, 400);
    }

    #[test]
    fn concurrent_sessions_item_locks_and_isolation() {
        let (_server, addr) = demo_server();
        // Seed a document and catalog item through one session.
        let seed = login(addr, "Сессия1", "");
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/document/save",
            Some(&seed),
            Some("{\"document\":\"Заказы\",\"attrs\":{\"Комментарий\":\"Первый\"}}"),
        );
        assert_eq!(status, 200, "{:?}", json);
        let number = json.get("number").and_then(Json::as_str).unwrap().to_string();

        // Second session cannot see the first session's write (independent base
        // snapshot) but both can address lock names; create the same doc in the
        // second session directly.
        let other = login(addr, "Сессия2", "");
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/document/save",
            Some(&other),
            Some(&format!("{{\"document\":\"Заказы\",\"number\":{},\"attrs\":{{\"Комментарий\":\"Второй\"}}}}", jesc(&number))),
        );
        assert_eq!(status, 200, "{:?}", json);

        // First session opens the document for editing (takes an exclusive
        // record lock); the second gets 409 and a lock conflict code.
        let open_body = format!(
            "{{\"object\":\"Заказы\",\"key\":{}}}",
            jesc(&number)
        );
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/item/open",
            Some(&seed),
            Some(&open_body),
        );
        assert_eq!(status, 200, "{:?}", json);
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/item/open",
            Some(&other),
            Some(&open_body),
        );
        assert_eq!(status, 409, "{:?}", json);
        assert_eq!(json.get("code").and_then(Json::as_str), Some("lock_conflict"));

        let (status, json) = http_json(addr, "GET", "/api/locks", Some(&other), None);
        assert_eq!(status, 200);
        let locks = json.get("locks").and_then(Json::as_array).unwrap();
        assert_eq!(locks.len(), 1);
        assert_eq!(locks[0].get("object").and_then(Json::as_str), Some("Заказы"));
        assert_eq!(locks[0].get("key").and_then(Json::as_str), Some(number.as_str()));

        // Explicit shared locks coexist and exclusive exclude another owner.
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/locks/acquire",
            Some(&seed),
            Some("{\"object\":\"Склад\",\"mode\":\"shared\"}"),
        );
        assert_eq!(status, 200);
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/locks/acquire",
            Some(&other),
            Some("{\"object\":\"Склад\",\"mode\":\"shared\"}"),
        );
        assert_eq!(status, 200);
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/locks/acquire",
            Some(&other),
            Some("{\"object\":\"Склад\",\"mode\":\"exclusive\"}"),
        );
        assert_eq!(status, 409, "{:?}", json);
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/locks/release",
            Some(&other),
            Some("{\"object\":\"Склад\"}"),
        );
        assert_eq!(status, 200);
        assert_eq!(json.get("released").and_then(Json::as_bool), Some(true));

        // Closing the item releases the lock; the second session can open it.
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/item/close",
            Some(&seed),
            Some("{\"save\":false}"),
        );
        assert_eq!(status, 200);
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/item/open",
            Some(&other),
            Some(&open_body),
        );
        assert_eq!(status, 200, "{:?}", json);
        assert_eq!(
            json.get("fields")
                .and_then(|f| f.get("Комментарий"))
                .and_then(Json::as_str),
            Some("Второй")
        );

        // Logout releases all remaining locks of that session.
        let (status, _) = http_json(addr, "POST", "/api/logout", Some(&seed), None);
        assert_eq!(status, 200);
        let (status, json) = http_json(addr, "GET", "/api/locks", Some(&other), None);
        assert_eq!(status, 200);
        let locks = json.get("locks").and_then(Json::as_array).unwrap();
        // Only the other session's document item lock remains.
        assert_eq!(locks.len(), 1);
        assert_eq!(
            locks[0].get("key").and_then(Json::as_str),
            Some(number.as_str())
        );
    }

    #[test]
    fn bad_input_maps_to_errors_without_panics() {
        let (_server, addr) = demo_server();
        let (status, _) = http_json(addr, "GET", "/api/objects", None, None);
        assert_eq!(status, 401);
        let (status, _) = http_json(addr, "GET", "/api/objects", Some("bogus"), None);
        assert_eq!(status, 401);
        let token = login(addr, "Иван", "");
        let (status, _) = http_json(addr, "GET", "/api/objects", Some(&token), None);
        assert_eq!(status, 200);
        let (status, _) = http_json(addr, "POST", "/api/objects", Some(&token), None);
        assert_eq!(status, 405);
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/catalog/create",
            Some(&token),
            Some("{not json"),
        );
        assert_eq!(status, 400);
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/catalog/create",
            Some(&token),
            Some("{\"catalog\":\"НетТакого\",\"description\":\"x\"}"),
        );
        assert_eq!(status, 404);
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/catalog/create",
            Some(&token),
            Some("{\"catalog\":\"Номенклатура\",\"code\":\"001\",\"description\":\"x\"}"),
        );
        assert_eq!(status, 200);
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/catalog/create",
            Some(&token),
            Some("{\"catalog\":\"Номенклатура\",\"code\":\"001\",\"description\":\"dup\"}"),
        );
        assert_eq!(status, 409, "{:?}", json);
        let (status, _) = http_json(
            addr,
            "GET",
            "/api/catalog/items?catalog=%D0%9D%D0%B5%D1%82",
            Some(&token),
            None,
        );
        assert_eq!(status, 404);
        let (status, _) = http_json(
            addr,
            "GET",
            "/api/register?name=%D0%97%D0%B0%D0%BA%D0%B0%D0%B7%D1%8B",
            Some(&token),
            None,
        );
        assert_eq!(status, 400);
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/query",
            Some(&token),
            Some("{\"query\":\"ВЫБРАТЬ * ИЗ НетТакойТаблицы\"}"),
        );
        assert_eq!(status, 400);
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/query",
            Some(&token),
            Some("{\"query\":\"ВЫБРАТЬ 1 КАК Поле\",\"format\":\"pdf\"}"),
        );
        assert_eq!(status, 400);
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/report/dcs",
            Some(&token),
            Some("{\"object\":\"Заказы\"}"),
        );
        assert_eq!(status, 400);
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/item/field",
            Some(&token),
            Some("{\"name\":\"X\",\"value\":1}"),
        );
        assert_eq!(status, 404);
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/document/post",
            Some(&token),
            Some("{\"document\":\"Заказы\",\"number\":\"00000099\"}"),
        );
        assert_eq!(status, 404);
        // Snapshot save/load and base save errors.
        let dir = std::env::temp_dir().join(format!(
            "remove1c-server-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let snap = dir.join("snap.txt");
        let body = format!("{{\"path\":{}}}", jesc(&snap.to_string_lossy()));
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/snapshot/save",
            Some(&token),
            Some(&body),
        );
        assert_eq!(status, 200);
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/snapshot/load",
            Some(&token),
            Some(&body),
        );
        assert_eq!(status, 200, "{:?}", json);
        assert_eq!(json.get("loaded").and_then(Json::as_bool), Some(true));
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/base/save",
            Some(&token),
            Some("{}"),
        );
        assert_eq!(status, 400);
        let (status, _) = http_json(
            addr,
            "POST",
            "/api/base/save",
            Some(&token),
            Some("{\"path\":\"copy.1CD\"}"),
        );
        assert_eq!(status, 400);
        let (status, json) = http_json(addr, "GET", "/api/base/info", Some(&token), None);
        assert_eq!(status, 200);
        assert_eq!(json.get("sourceBase"), Some(&Json::Null));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_http_does_not_panic() {
        let (_server, addr) = demo_server();
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(b"\r\n\r\n").unwrap();
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw);
        let text = String::from_utf8_lossy(&raw);
        assert!(text.starts_with("HTTP/1.1 400"));
        // Bad percent escapes and missing query fields are handled cleanly.
        let (status, json) = http_json(addr, "GET", "/action?op=enterprise.open", None, None);
        assert_eq!(status, 200);
        assert_eq!(json.get("ok").and_then(Json::as_bool), Some(true));
        let (status, json) = http_json(addr, "GET", "/action?op=enterprise.openSection&path=%ZZ", None, None);
        assert_eq!(status, 200);
        assert_eq!(json.get("ok").and_then(Json::as_bool), Some(true));
    }

    #[test]
    fn shared_config_sessions_isolate_and_snapshot_roundtrip() {
        let state = Arc::new(ServerState::new(Some(user_db()), None));
        {
            let inner = state.lock_inner();
            assert!(inner.shared_config.is_some());
            assert!(state
                .base
                .as_ref()
                .is_some_and(|db| db.config.objects.is_empty()));
        }
        let server = HttpServer::start("127.0.0.1:0", Arc::clone(&state)).unwrap();
        let addr = server.addr;
        // Session 1 is a clerk (can insert); session 2 is a reader.
        let a = login(addr, "Петров", "секрет");
        let b = login(addr, "Иванов", "пароль");

        // Stored sessions keep only a placeholder configuration; the single
        // real configuration stays in the server's shared slot.
        {
            let inner = state.lock_inner();
            assert!(inner.shared_config.is_some());
            assert_eq!(inner.manager.active_count(), 2);
            for cs in inner.sessions.values() {
                assert!(cs.session.uses_shared_config());
                assert!(cs.session.db.config.objects.is_empty());
            }
            assert!(inner.manager.session_memory(1) > 0);
            assert!(inner.manager.session_memory(2) > 0);
            assert!(inner.manager.total_memory_bytes() >= inner.manager.shared_memory());
        }

        // A creates a catalog item; B (same shared base) does not see it.
        let (status, json) = http_json(
            addr,
            "POST",
            "/api/catalog/create",
            Some(&a),
            Some("{\"catalog\":\"Номенклатура\",\"description\":\"A only\"}"),
        );
        assert_eq!(status, 200, "{:?}", json);
        let list_count = |token: &str| -> usize {
            let (status, json) = http_json(
                addr,
                "POST",
                "/api/list/open",
                Some(token),
                Some("{\"object\":\"Номенклатура\"}"),
            );
            assert_eq!(status, 200, "{:?}", json);
            json.get("rows").and_then(Json::as_array).map_or(0, |rows| rows.len())
        };
        assert_eq!(list_count(&a), 1);
        assert_eq!(list_count(&b), 0);
        {
            let inner = state.lock_inner();
            assert!(inner.shared_config.is_some());
            assert!(inner
                .sessions
                .values()
                .all(|cs| cs.session.db.config.objects.is_empty()));
            assert!(inner.manager.session_memory(1) > inner.manager.session_memory(2));
        }

        // Flatten A's state to a snapshot file and load it into B.
        let snap_path = std::env::temp_dir().join(format!(
            "remove1c_w27_6_shared_{}.snap",
            std::process::id()
        ));
        let body = format!(
            "{{\"path\":{}}}",
            jesc(&snap_path.to_string_lossy())
        );
        let (status, json) = http_json(addr, "POST", "/api/snapshot/save", Some(&a), Some(&body));
        assert_eq!(status, 200, "{:?}", json);
        assert_eq!(list_count(&b), 0);
        let load_body = format!(
            "{{\"path\":{}}}",
            jesc(&snap_path.to_string_lossy())
        );
        let (status, json) = http_json(addr, "POST", "/api/snapshot/load", Some(&b), Some(&load_body));
        assert_eq!(status, 200, "{:?}", json);
        assert_eq!(list_count(&b), 1);
        // A keeps its own state; the shared base config is still intact.
        assert_eq!(list_count(&a), 1);
        let _ = std::fs::remove_file(&snap_path);
        {
            let inner = state.lock_inner();
            assert!(inner.shared_config.is_some());
            for cs in inner.sessions.values() {
                assert!(cs.session.db.config.objects.is_empty());
            }
        }

        // Logout closes the session and releases its memory accounting.
        let before_logout = {
            let inner = state.lock_inner();
            inner.manager.total_session_memory()
        };
        let (status, json) = http_json(addr, "POST", "/api/logout", Some(&a), None);
        assert_eq!(status, 200, "{:?}", json);
        {
            let inner = state.lock_inner();
            assert_eq!(inner.manager.active_count(), 1);
            assert_eq!(inner.manager.session_memory(1), 0);
            assert!(inner.manager.total_session_memory() < before_logout);
            assert_eq!(inner.sessions.len(), 1);
        }
        let (status, _) = http_json(addr, "GET", "/api/session", Some(&a), None);
        assert_eq!(status, 401);

        // `/api/action` enterprise.open detaches the session's own (demo)
        // configuration while restoring the shared base configuration.
        let (status, _) = http_json(
            addr,
            "GET",
            "/action?op=enterprise.open",
            Some(&b),
            None,
        );
        assert_eq!(status, 200);
        {
            let inner = state.lock_inner();
            assert!(inner.shared_config.is_some());
        }
        let (status, json) = http_json(addr, "GET", "/api/objects", Some(&b), None);
        assert_eq!(status, 200, "{:?}", json);
        assert!(json
            .get("objects")
            .and_then(Json::as_array)
            .is_some_and(|o| o.iter().any(|x| {
                x.get("name").and_then(Json::as_str) == Some("Номенклатура")
            })));
    }

    #[test]
    fn session_memory_limit_rejects_login_and_oversized_delta() {
        // Limit below the shared base footprint: login fails cleanly.
        let base_bytes = {
            let mut db = api::prepare_shared_base(user_db());
            let bytes = db.estimated_memory_bytes();
            let _ = std::mem::replace(&mut db.config, api::placeholder_configuration());
            bytes
        };
        let state = Arc::new(ServerState::with_limits(
            Some(user_db()),
            None,
            0,
            base_bytes.saturating_sub(1).max(1),
        ));
        let server = HttpServer::start("127.0.0.1:0", Arc::clone(&state)).unwrap();
        let addr = server.addr;
        let (status, json, _) = http(addr, "POST", "/api/login", None, Some("{\"user\":\"Иванов\",\"password\":\"пароль\"}"));
        let json = parse_json(&json).unwrap();
        assert_eq!(status, 429, "{:?}", json);
        assert_eq!(json.get("code").and_then(Json::as_str), Some("session_memory_limit"));
        assert_eq!(state.lock_inner().manager.active_count(), 0);

        // With enough room to log in, a growing session delta beyond the
        // tight limit is rejected and the session closed (memory released).
        let state = Arc::new(ServerState::with_limits(Some(user_db()), None, 0, 0));
        let server = HttpServer::start("127.0.0.1:0", Arc::clone(&state)).unwrap();
        let addr = server.addr;
        let token = login(addr, "Петров", "секрет");
        let current_total = {
            let mut inner = state.lock_inner();
            let total = inner.manager.total_memory_bytes();
            inner.manager.set_memory_limit(total);
            total
        };
        assert!(current_total > 0);
        let (status, json, _) = http(
            addr,
            "POST",
            "/api/catalog/create",
            Some(&token),
            Some("{\"catalog\":\"Номенклатура\",\"description\":\"Too big\"}"),
        );
        let json = parse_json(&json).unwrap();
        assert_eq!(status, 429, "{:?}", json);
        assert_eq!(json.get("code").and_then(Json::as_str), Some("session_memory_limit"));
        {
            let inner = state.lock_inner();
            assert_eq!(inner.manager.active_count(), 0);
            assert_eq!(inner.manager.total_session_memory(), 0);
            assert!(inner.sessions.is_empty());
            assert!(inner.shared_config.is_some());
        }
        let (status, _) = http_json(addr, "GET", "/api/session", Some(&token), None);
        assert_eq!(status, 401);
    }
}
