//! Data-only snapshot persistence for the enterprise runtime.
//!
//! A snapshot stores the DATA part of a [`Db`] (catalogs, documents, registers,
//! constants, enumerations, event log, counters, ...) and never the
//! configuration (`db.config`), so it is independent of 1C's `1CD`/`.dt`
//! formats.
//!
//! The format is line-oriented UTF-8 text:
//!
//! ```text
//! remove1c-data-snapshot 1
//! <record-tag>\t<escaped-field>\t...
//! ...
//! end\t<record-count>
//! ```
//!
//! Every field is backslash-escaped (`\\`, `\"`, `\n`, `\r`, `\t`,
//! `\u{HEX}` for other control characters), so strings may contain any
//! Unicode, newlines, quotes, tabs, carriage returns and backslashes. Values
//! use a small self-delimiting tagged encoding: `U` (Undefined), `N` (Null),
//! `B0`/`B1` (Bool), `F<16 hex digits>` (f64 IEEE-754 bits, lossless),
//! `S"..."` (String), `D"..."` (Date), `R"obj""key"` (Ref), `A[...]` (Array),
//! `T{"k":v,...}` (Structure, sorted keys) and `M[k:v,...]` (Map, insertion
//! order). Records are emitted in deterministic `BTreeMap` order.

use super::db::{
    AccountingEntry, CalculationRecord, CatalogItem, Db, DocumentObject, InformationRecord,
    Movement, ObjectItem, PostingRule, SequenceBoundary, TabularRow,
};
use super::eventlog::{EventLevel, EventLog, EventLogEntry};
use super::rowmap::RowMap;
use super::value::{Ref, Value};
use crate::meta::rights::RlsTemplate;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// First line of every data snapshot file.
pub const DATA_SNAPSHOT_HEADER: &str = "remove1c-data-snapshot 1";

const MAX_VALUE_DEPTH: usize = 512;

// ---------------------------------------------------------------------------
// String escaping
// ---------------------------------------------------------------------------

fn escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn unescape_str(s: &str) -> Result<String, String> {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some(esc) = chars.next() else {
            return Err("unterminated escape sequence".into());
        };
        match esc {
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'u' => {
                if chars.next() != Some('{') {
                    return Err("invalid unicode escape: expected '{'".into());
                }
                let mut hex = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(h) if h.is_ascii_hexdigit() => hex.push(h),
                        Some(h) => {
                            return Err(format!("invalid unicode escape character '{}'", h))
                        }
                        None => return Err("unterminated unicode escape".into()),
                    }
                }
                if hex.is_empty() || hex.len() > 6 {
                    return Err("invalid unicode escape length".into());
                }
                let code = u32::from_str_radix(&hex, 16)
                    .map_err(|_| format!("invalid unicode escape '{}'", hex))?;
                let decoded = char::from_u32(code)
                    .ok_or_else(|| format!("invalid unicode code point U+{}", hex))?;
                out.push(decoded);
            }
            other => return Err(format!("unknown escape sequence '\\{}'", other)),
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Value encoding
// ---------------------------------------------------------------------------

fn runtime_variant_name(v: &Value) -> &'static str {
    match v {
        Value::Query(_) => "Query",
        Value::QueryResult(_) => "QueryResult",
        Value::QuerySelection(_) => "QuerySelection",
        Value::CatalogsRoot => "CatalogsRoot",
        Value::DocumentsRoot => "DocumentsRoot",
        Value::CatalogManager(_) => "CatalogManager",
        Value::DocumentManager(_) => "DocumentManager",
        Value::CatalogObject(_) => "CatalogObject",
        Value::DocumentObject(_) => "DocumentObject",
        Value::TabularSection(_) => "TabularSection",
        Value::TabularRow(_) => "TabularRow",
        Value::ValueTable(_) => "ValueTable",
        Value::ValueTableColumns(_) => "ValueTableColumns",
        Value::ValueTableRow(_) => "ValueTableRow",
        _ => "unknown",
    }
}

fn encode_value(v: &Value) -> Result<String, String> {
    match v {
        Value::Undefined => Ok("U".to_string()),
        Value::Null => Ok("N".to_string()),
        Value::Bool(true) => Ok("B1".to_string()),
        Value::Bool(false) => Ok("B0".to_string()),
        Value::Number(n) => Ok(format!("F{:016x}", n.to_bits())),
        Value::String(s) => Ok(format!("S\"{}\"", escape_str(s))),
        Value::Date(s) => Ok(format!("D\"{}\"", escape_str(s))),
        Value::Ref(r) => Ok(format!(
            "R\"{}\"\"{}\"",
            escape_str(&r.object),
            escape_str(&r.key)
        )),
        Value::Array(items) => {
            let mut out = String::from("A[");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&encode_value(item)?);
            }
            out.push(']');
            Ok(out)
        }
        Value::Structure(map) => {
            let mut out = String::from("T{");
            for (i, (key, val)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('"');
                out.push_str(&escape_str(key));
                out.push_str("\":");
                out.push_str(&encode_value(val)?);
            }
            out.push('}');
            Ok(out)
        }
        Value::Map(pairs) => {
            let mut out = String::from("M[");
            for (i, (key, val)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&encode_value(key)?);
                out.push(':');
                out.push_str(&encode_value(val)?);
            }
            out.push(']');
            Ok(out)
        }
        other => Err(format!(
            "cannot snapshot runtime-only Value variant {} (only data values can be persisted)",
            runtime_variant_name(other)
        )),
    }
}

struct ValueParser<'a> {
    s: &'a str,
    pos: usize,
    line: usize,
}

impl<'a> ValueParser<'a> {
    fn new(s: &'a str, line: usize) -> Self {
        Self { s, pos: 0, line }
    }

    fn err(&self, msg: &str) -> String {
        format!("line {}: bad value: {}", self.line, msg)
    }

    fn rest(&self) -> &'a str {
        &self.s[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn expect(&mut self, expected: char) -> Result<(), String> {
        match self.bump() {
            Some(c) if c == expected => Ok(()),
            Some(c) => Err(self.err(&format!("expected '{}', got '{}'", expected, c))),
            None => Err(self.err(&format!("expected '{}', got end of value", expected))),
        }
    }

    fn parse_quoted(&mut self) -> Result<String, String> {
        self.expect('"')?;
        let mut out = String::new();
        loop {
            let Some(ch) = self.bump() else {
                return Err(self.err("unterminated string"));
            };
            match ch {
                '"' => return Ok(out),
                '\\' => {
                    let Some(esc) = self.bump() else {
                        return Err(self.err("unterminated escape"));
                    };
                    match esc {
                        '\\' => out.push('\\'),
                        '"' => out.push('"'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            if self.bump() != Some('{') {
                                return Err(self.err("invalid unicode escape"));
                            }
                            let mut hex = String::new();
                            loop {
                                match self.bump() {
                                    Some('}') => break,
                                    Some(h) if h.is_ascii_hexdigit() => hex.push(h),
                                    Some(h) => {
                                        return Err(self.err(&format!(
                                            "invalid unicode escape character '{}'",
                                            h
                                        )))
                                    }
                                    None => return Err(self.err("unterminated unicode escape")),
                                }
                            }
                            if hex.is_empty() || hex.len() > 6 {
                                return Err(self.err("invalid unicode escape length"));
                            }
                            let code = u32::from_str_radix(&hex, 16)
                                .map_err(|_| self.err("invalid unicode escape"))?;
                            let decoded = char::from_u32(code)
                                .ok_or_else(|| self.err("invalid unicode code point"))?;
                            out.push(decoded);
                        }
                        other => {
                            return Err(self.err(&format!("unknown escape '\\{}'", other)))
                        }
                    }
                }
                other => out.push(other),
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<Value, String> {
        if depth > MAX_VALUE_DEPTH {
            return Err(self.err("value nesting too deep"));
        }
        let tag = self
            .bump()
            .ok_or_else(|| self.err("empty value encoding"))?;
        match tag {
            'U' => Ok(Value::Undefined),
            'N' => Ok(Value::Null),
            'B' => match self.bump() {
                Some('1') => Ok(Value::Bool(true)),
                Some('0') => Ok(Value::Bool(false)),
                _ => Err(self.err("bad boolean encoding")),
            },
            'F' => {
                let mut hex = String::with_capacity(16);
                for _ in 0..16 {
                    match self.bump() {
                        Some(c) if c.is_ascii_hexdigit() => hex.push(c),
                        _ => return Err(self.err("bad number encoding")),
                    }
                }
                let bits = u64::from_str_radix(&hex, 16)
                    .map_err(|_| self.err("bad number encoding"))?;
                Ok(Value::Number(f64::from_bits(bits)))
            }
            'S' => Ok(Value::String(self.parse_quoted()?)),
            'D' => Ok(Value::Date(self.parse_quoted()?)),
            'R' => {
                let object = self.parse_quoted()?;
                let key = self.parse_quoted()?;
                Ok(Value::Ref(Ref { object, key }))
            }
            'A' => {
                self.expect('[')?;
                let mut items = Vec::new();
                if self.peek() == Some(']') {
                    self.bump();
                    return Ok(Value::Array(items));
                }
                loop {
                    items.push(self.parse_value(depth + 1)?);
                    match self.bump() {
                        Some(',') => continue,
                        Some(']') => break,
                        Some(c) => {
                            return Err(self.err(&format!(
                                "expected ',' or ']' in array, got '{}'",
                                c
                            )))
                        }
                        None => return Err(self.err("unterminated array")),
                    }
                }
                Ok(Value::Array(items))
            }
            'T' => {
                self.expect('{')?;
                let mut map = BTreeMap::new();
                if self.peek() == Some('}') {
                    self.bump();
                    return Ok(Value::Structure(map));
                }
                loop {
                    let key = self.parse_quoted()?;
                    self.expect(':')?;
                    let val = self.parse_value(depth + 1)?;
                    if map.insert(key.clone(), val).is_some() {
                        return Err(self.err(&format!(
                            "duplicate structure key '{}'",
                            escape_str(&key)
                        )));
                    }
                    match self.bump() {
                        Some(',') => continue,
                        Some('}') => break,
                        Some(c) => {
                            return Err(self.err(&format!(
                                "expected ',' or '}}' in structure, got '{}'",
                                c
                            )))
                        }
                        None => return Err(self.err("unterminated structure")),
                    }
                }
                Ok(Value::Structure(map))
            }
            'M' => {
                self.expect('[')?;
                let mut pairs = Vec::new();
                if self.peek() == Some(']') {
                    self.bump();
                    return Ok(Value::Map(pairs));
                }
                loop {
                    let key = self.parse_value(depth + 1)?;
                    self.expect(':')?;
                    let val = self.parse_value(depth + 1)?;
                    pairs.push((key, val));
                    match self.bump() {
                        Some(',') => continue,
                        Some(']') => break,
                        Some(c) => {
                            return Err(self.err(&format!(
                                "expected ',' or ']' in map, got '{}'",
                                c
                            )))
                        }
                        None => return Err(self.err("unterminated map")),
                    }
                }
                Ok(Value::Map(pairs))
            }
            other => Err(self.err(&format!("unknown value tag '{}'", other))),
        }
    }

    fn finish(&self) -> Result<(), String> {
        if self.pos == self.s.len() {
            Ok(())
        } else {
            Err(self.err(&format!(
                "trailing characters after value: '{}'",
                escape_str(self.rest())
            )))
        }
    }
}

// ---------------------------------------------------------------------------
// Snapshot writer
// ---------------------------------------------------------------------------

fn bool_field(b: bool) -> String {
    if b {
        "1".to_string()
    } else {
        "0".to_string()
    }
}

/// Sink for snapshot serialization: either an in-memory string or a streaming
/// writer. Every method returns a `String` error so I/O failures carry the same
/// context as value-encoding failures.
trait SnapshotSink {
    fn write_str(&mut self, s: &str) -> Result<(), String>;
    fn write_escaped(&mut self, s: &str) -> Result<(), String>;
    fn finish(&mut self) -> Result<(), String>;
}

impl<T: SnapshotSink + ?Sized> SnapshotSink for &mut T {
    fn write_str(&mut self, s: &str) -> Result<(), String> {
        (**self).write_str(s)
    }

    fn write_escaped(&mut self, s: &str) -> Result<(), String> {
        (**self).write_escaped(s)
    }

    fn finish(&mut self) -> Result<(), String> {
        (**self).finish()
    }
}

impl SnapshotSink for String {
    fn write_str(&mut self, s: &str) -> Result<(), String> {
        self.push_str(s);
        Ok(())
    }

    fn write_escaped(&mut self, s: &str) -> Result<(), String> {
        self.push_str(&escape_str(s));
        Ok(())
    }

    fn finish(&mut self) -> Result<(), String> {
        Ok(())
    }
}

/// Write `s` with the snapshot field escaping directly to `w` (no intermediate
/// `String`, so large fields do not add a full copy to peak memory).
fn write_escaped_io<W: std::io::Write + ?Sized>(w: &mut W, s: &str) -> std::io::Result<()> {
    let bytes = s.as_bytes();
    let mut start = 0;
    for (idx, ch) in s.char_indices() {
        let escaped = match ch {
            '\\' => Some("\\\\"),
            '"' => Some("\\\""),
            '\n' => Some("\\n"),
            '\r' => Some("\\r"),
            '\t' => Some("\\t"),
            c if c.is_control() => None,
            _ => continue,
        };
        if idx > start {
            w.write_all(&bytes[start..idx])?;
        }
        match escaped {
            Some(rep) => w.write_all(rep.as_bytes())?,
            None => write!(w, "\\u{{{:x}}}", ch as u32)?,
        }
        start = idx + ch.len_utf8();
    }
    if start < bytes.len() {
        w.write_all(&bytes[start..])?;
    }
    Ok(())
}

struct IoSnapshotSink<'a, W: std::io::Write + ?Sized> {
    out: &'a mut W,
}

impl<W: std::io::Write + ?Sized> SnapshotSink for IoSnapshotSink<'_, W> {
    fn write_str(&mut self, s: &str) -> Result<(), String> {
        self.out
            .write_all(s.as_bytes())
            .map_err(|e| format!("writing data snapshot: {}", e))
    }

    fn write_escaped(&mut self, s: &str) -> Result<(), String> {
        write_escaped_io(self.out, s).map_err(|e| format!("writing data snapshot: {}", e))
    }

    fn finish(&mut self) -> Result<(), String> {
        self.out
            .flush()
            .map_err(|e| format!("flushing data snapshot: {}", e))
    }
}

struct Writer<S: SnapshotSink> {
    out: S,
    records: usize,
}

impl<S: SnapshotSink> Writer<S> {
    fn new(mut out: S) -> Result<Self, String> {
        out.write_str(DATA_SNAPSHOT_HEADER)?;
        out.write_str("\n")?;
        Ok(Self { out, records: 0 })
    }

    fn rec(&mut self, tag: &str, fields: &[String]) -> Result<(), String> {
        self.out.write_str(tag)?;
        for field in fields {
            self.out.write_str("\t")?;
            self.out.write_escaped(field)?;
        }
        self.out.write_str("\n")?;
        self.records += 1;
        Ok(())
    }

    fn finish(mut self) -> Result<(), String> {
        let count = self.records.to_string();
        self.rec("end", &[count])?;
        self.out.finish()
    }
}

fn push_value_map(out: &mut Vec<String>, map: &RowMap<Value>) -> Result<(), String> {
    out.push(map.len().to_string());
    for (key, value) in map {
        out.push(key.to_string());
        out.push(encode_value(value)?);
    }
    Ok(())
}

fn push_tabular(
    out: &mut Vec<String>,
    tabular: &RowMap<Vec<TabularRow>>,
) -> Result<(), String> {
    out.push(tabular.len().to_string());
    for (section, rows) in tabular {
        out.push(section.to_string());
        out.push(rows.len().to_string());
        for row in rows {
            push_value_map(out, row)?;
        }
    }
    Ok(())
}

/// Serialize the data part of `db` (never its configuration) to snapshot text.
/// Deterministic output; errors on runtime-only `Value` variants.
fn write_snapshot_data<S: SnapshotSink>(db: &Db, sink: S) -> Result<(), String> {
    let mut w = Writer::new(sink)?;

    w.rec("session_user", &[db.session_user().to_string()])?;
    w.rec("session_date", &[db.session_date().to_string()])?;
    for (name, value) in db.session_parameters() {
        w.rec(
            "session_parameter",
            &[name.clone(), encode_value(value)?],
        )?;
    }
    for template in db.rls_templates() {
        let mut fields = vec![
            template.name.clone(),
            template.params.len().to_string(),
        ];
        fields.extend(template.params.iter().cloned());
        fields.push(template.body.clone());
        w.rec("rls_template", &fields)?;
    }

    for (name, next) in &db.next_catalog_code {
        w.rec("catalog_counter", &[name.clone(), next.to_string()])?;
    }
    for (name, next) in &db.next_document_number {
        w.rec("document_counter", &[name.clone(), next.to_string()])?;
    }
    for (doc_type, source) in &db.document_modules {
        w.rec("document_module", &[doc_type.clone(), source.clone()])?;
    }

    for (name, items) in &db.catalogs {
        w.rec("catalog", &[name.clone()])?;
        for item in items {
            let mut fields = vec![
                name.clone(),
                item.code.clone(),
                item.description.clone(),
                bool_field(item.marked),
            ];
            push_value_map(&mut fields, &item.attrs)?;
            push_tabular(&mut fields, &item.tabular)?;
            w.rec("catalog_item", &fields)?;
        }
    }

    for (doc_type, docs) in &db.documents {
        w.rec("document_type", &[doc_type.clone()])?;
        for doc in docs {
            let mut fields = vec![
                doc_type.clone(),
                doc.number.clone(),
                doc.date.clone(),
                bool_field(doc.posted),
                bool_field(doc.written),
                bool_field(doc.marked),
            ];
            push_value_map(&mut fields, &doc.attrs)?;
            push_tabular(&mut fields, &doc.tabular)?;
            w.rec("document", &fields)?;
        }
    }

    for (name, movements) in &db.registers {
        w.rec("register", &[name.clone()])?;
        for movement in movements {
            let mut fields = vec![
                name.clone(),
                movement.registrar.object.clone(),
                movement.registrar.key.clone(),
            ];
            push_value_map(&mut fields, &movement.dims)?;
            fields.push(movement.resources.len().to_string());
            for (key, value) in &movement.resources {
                fields.push(key.to_string());
                fields.push(format!("{:016x}", value.to_bits()));
            }
            // Trailing field (optional in older snapshots): 0 = приход,
            // 1 = расход.
            fields.push(movement.record_kind.to_string());
            w.rec("movement", &fields)?;
        }
    }

    for (name, records) in &db.information_registers {
        w.rec("information_register", &[name.clone()])?;
        for record in records {
            let mut fields = vec![
                name.clone(),
                match &record.period {
                    Some(_) => "1".to_string(),
                    None => "0".to_string(),
                },
                record.period.clone().unwrap_or_default(),
            ];
            push_value_map(&mut fields, &record.dims)?;
            push_value_map(&mut fields, &record.resources)?;
            w.rec("information_record", &fields)?;
        }
    }

    for (name, entries) in &db.accounting_registers {
        w.rec("accounting_register", &[name.clone()])?;
        for entry in entries {
            let mut fields = vec![
                name.clone(),
                bool_field(entry.recorder.is_some()),
                entry
                    .recorder
                    .as_ref()
                    .map(|r| r.object.clone())
                    .unwrap_or_default(),
                entry
                    .recorder
                    .as_ref()
                    .map(|r| r.key.clone())
                    .unwrap_or_default(),
                entry.line_no.to_string(),
                bool_field(entry.period.is_some()),
                entry.period.clone().unwrap_or_default(),
                encode_value(&entry.debit_account)?,
                encode_value(&entry.credit_account)?,
                entry.debit_subconto.len().to_string(),
            ];
            for value in &entry.debit_subconto {
                fields.push(encode_value(value)?);
            }
            fields.push(entry.credit_subconto.len().to_string());
            for value in &entry.credit_subconto {
                fields.push(encode_value(value)?);
            }
            push_value_map(&mut fields, &entry.dims)?;
            push_value_map(&mut fields, &entry.resources)?;
            w.rec("accounting_entry", &fields)?;
        }
    }

    for (name, value) in &db.constants {
        w.rec("constant", &[name.clone(), encode_value(value)?])?;
    }

    for (name, values) in &db.enumerations {
        w.rec("enumeration", &[name.clone()])?;
        for value in values {
            w.rec("enumeration_entry", &[name.clone(), encode_value(value)?])?;
        }
    }

    // Mapped typed objects (charts, exchange plans, filter criteria).
    for (tag, item_tag, map) in [
        (
            "chart_of_accounts",
            "chart_of_account_item",
            &db.chart_of_accounts,
        ),
        (
            "chart_of_characteristic_types",
            "chart_of_characteristic_type_item",
            &db.chart_of_characteristic_types,
        ),
        (
            "chart_of_calculation_types",
            "chart_of_calculation_type_item",
            &db.chart_of_calculation_types,
        ),
        ("exchange_plans", "exchange_plan_item", &db.exchange_plans),
        (
            "filter_criteria",
            "filter_criterion_item",
            &db.filter_criteria,
        ),
    ] {
        for (name, items) in map {
            w.rec(tag, &[name.clone()])?;
            for item in items {
                let mut fields = vec![
                    name.clone(),
                    item.code.clone(),
                    item.description.clone(),
                    bool_field(item.marked),
                ];
                push_value_map(&mut fields, &item.attrs)?;
                push_tabular(&mut fields, &item.tabular)?;
                w.rec(item_tag, &fields)?;
            }
        }
    }

    // Calculation registers.
    for (name, records) in &db.calculation_registers {
        w.rec("calculation_register", &[name.clone()])?;
        for record in records {
            let mut fields = vec![
                name.clone(),
                bool_field(record.recorder.is_some()),
                record
                    .recorder
                    .as_ref()
                    .map(|r| r.object.clone())
                    .unwrap_or_default(),
                record
                    .recorder
                    .as_ref()
                    .map(|r| r.key.clone())
                    .unwrap_or_default(),
                record.line_no.to_string(),
                bool_field(record.period.is_some()),
                record.period.clone().unwrap_or_default(),
                encode_value(&record.calc_kind)?,
                bool_field(record.active),
                bool_field(record.storno),
            ];
            for value in [
                &record.action_period,
                &record.action_period_from,
                &record.action_period_till,
                &record.base_period_from,
                &record.base_period_till,
            ] {
                fields.push(bool_field(value.is_some()));
                fields.push(value.clone().unwrap_or_default());
            }
            push_value_map(&mut fields, &record.dims)?;
            push_value_map(&mut fields, &record.resources)?;
            w.rec("calculation_record", &fields)?;
        }
    }

    // Sequences.
    for (name, boundaries) in &db.sequences {
        w.rec("sequence", &[name.clone()])?;
        for boundary in boundaries {
            let mut fields = vec![
                name.clone(),
                bool_field(boundary.period.is_some()),
                boundary.period.clone().unwrap_or_default(),
                bool_field(boundary.recorder.is_some()),
                boundary
                    .recorder
                    .as_ref()
                    .map(|r| r.object.clone())
                    .unwrap_or_default(),
                boundary
                    .recorder
                    .as_ref()
                    .map(|r| r.key.clone())
                    .unwrap_or_default(),
            ];
            push_value_map(&mut fields, &boundary.dims)?;
            push_value_map(&mut fields, &boundary.resources)?;
            w.rec("sequence_boundary", &fields)?;
        }
    }

    for rule in &db.posting_rules {
        let mut fields = vec![
            rule.document.clone(),
            rule.tabular_section.clone(),
            rule.register.clone(),
            rule.dim_map.len().to_string(),
        ];
        for (from, to) in &rule.dim_map {
            fields.push(from.clone());
            fields.push(to.clone());
        }
        fields.push(rule.resource_map.len().to_string());
        for (from, to) in &rule.resource_map {
            fields.push(from.clone());
            fields.push(to.clone());
        }
        w.rec("posting_rule", &fields)?;
    }

    for (name, rows) in &db.object_rows {
        w.rec("object_rows_type", &[name.clone()])?;
        for row in rows {
            let mut fields = vec![name.clone()];
            push_value_map(&mut fields, row)?;
            w.rec("object_row", &fields)?;
        }
    }

    w.rec("event_capacity", &[db.event_log.capacity().to_string()])?;
    for entry in db.event_log.entries() {
        w.rec(
            "event",
            &[
                entry.date.clone(),
                entry.level.as_str().to_string(),
                entry.event.clone(),
                entry.user.clone(),
                entry.metadata.clone(),
                entry.data.clone(),
                entry.comment.clone(),
                entry.session.to_string(),
            ],
        )?;
    }

    w.finish()
}

/// Serialize the data part of `db` (never its configuration) to snapshot text.
/// Deterministic output; errors on runtime-only `Value` variants.
pub fn snapshot_data(db: &Db) -> Result<String, String> {
    let mut out = String::new();
    write_snapshot_data(db, &mut out)?;
    Ok(out)
}

/// Stream the data snapshot of `db` to `w` in the exact
/// `remove1c-data-snapshot 1` line format without building the full snapshot
/// as one `String`. The writer is flushed before returning; wrap it in a
/// `BufWriter` for large databases.
pub fn write_data_snapshot<W: std::io::Write>(db: &Db, w: &mut W) -> Result<(), String> {
    write_snapshot_data(db, IoSnapshotSink { out: w })
}

// ---------------------------------------------------------------------------
// Snapshot parser
// ---------------------------------------------------------------------------

struct Fields {
    values: Vec<String>,
    pos: usize,
    line: usize,
}

impl Fields {
    fn next(&mut self, what: &str) -> Result<String, String> {
        match self.values.get(self.pos) {
            Some(v) => {
                self.pos += 1;
                Ok(v.clone())
            }
            None => Err(format!(
                "line {}: missing field: {}",
                self.line, what
            )),
        }
    }

    fn next_usize(&mut self, what: &str) -> Result<usize, String> {
        let raw = self.next(what)?;
        raw.parse::<usize>()
            .map_err(|_| format!("line {}: bad {} '{}': expected unsigned integer", self.line, what, escape_str(&raw)))
    }

    fn next_u64(&mut self, what: &str) -> Result<u64, String> {
        let raw = self.next(what)?;
        raw.parse::<u64>()
            .map_err(|_| format!("line {}: bad {} '{}': expected unsigned integer", self.line, what, escape_str(&raw)))
    }

    fn next_bool(&mut self, what: &str) -> Result<bool, String> {
        let raw = self.next(what)?;
        match raw.as_str() {
            "0" => Ok(false),
            "1" => Ok(true),
            other => Err(format!(
                "line {}: bad {} '{}': expected 0 or 1",
                self.line,
                what,
                escape_str(other)
            )),
        }
    }

    fn next_value(&mut self, what: &str) -> Result<Value, String> {
        let raw = self.next(what)?;
        let mut parser = ValueParser::new(&raw, self.line);
        let value = parser.parse_value(0)?;
        parser.finish()?;
        Ok(value)
    }

    fn has_more(&self) -> bool {
        self.pos < self.values.len()
    }

    fn finish(&self) -> Result<(), String> {
        if self.pos == self.values.len() {
            Ok(())
        } else {
            Err(format!(
                "line {}: unexpected trailing field '{}'",
                self.line,
                escape_str(&self.values[self.pos])
            ))
        }
    }
}

fn read_value_map(f: &mut Fields, what: &str) -> Result<RowMap<Value>, String> {
    let count = f.next_usize(what)?;
    let mut map = RowMap::new();
    for _ in 0..count {
        let key = f.next(what)?;
        let value = f.next_value(what)?;
        if map.contains_key(&key) {
            return Err(format!(
                "line {}: duplicate key '{}' in {}",
                f.line,
                escape_str(&key),
                what
            ));
        }
        map.insert(key, value);
    }
    Ok(map)
}

fn read_tabular(
    f: &mut Fields,
) -> Result<RowMap<Vec<TabularRow>>, String> {
    let section_count = f.next_usize("tabular section count")?;
    let mut tabular = RowMap::new();
    for _ in 0..section_count {
        let section = f.next("tabular section name")?;
        let row_count = f.next_usize("tabular row count")?;
        let mut rows = Vec::with_capacity(row_count.min(1024));
        for _ in 0..row_count {
            rows.push(read_value_map(f, "tabular row")?);
        }
        if tabular.contains_key(&section) {
            return Err(format!(
                "line {}: duplicate tabular section '{}'",
                f.line,
                escape_str(&section)
            ));
        }
        tabular.insert(section, rows);
    }
    Ok(tabular)
}

fn read_object_item_item(f: &mut Fields, what: &str) -> Result<(String, ObjectItem), String> {
    let name = f.next(what)?;
    let code = f.next("item code")?;
    let description = f.next("item description")?;
    let marked = f.next_bool("item marked flag")?;
    let attrs = read_value_map(f, "item attributes")?;
    let tabular = read_tabular(f)?;
    Ok((
        name,
        ObjectItem {
            code,
            description,
            marked,
            attrs,
            tabular,
        },
    ))
}

fn read_optional_date_field(f: &mut Fields, what: &str) -> Result<Option<String>, String> {
    let has = f.next_bool(what)?;
    let text = f.next(what)?;
    Ok(if has { Some(text) } else { None })
}

fn parse_bits(s: &str, line: usize, what: &str) -> Result<f64, String> {
    if s.len() != 16 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "line {}: bad {} '{}': expected 16 hex digits",
            line,
            what,
            escape_str(s)
        ));
    }
    let bits = u64::from_str_radix(s, 16)
        .map_err(|_| format!("line {}: bad {} encoding", line, what))?;
    Ok(f64::from_bits(bits))
}

fn parse_level(s: &str, line: usize) -> Result<EventLevel, String> {
    match s {
        "Information" => Ok(EventLevel::Information),
        "Warning" => Ok(EventLevel::Warning),
        "Error" => Ok(EventLevel::Error),
        other => Err(format!(
            "line {}: unknown event level '{}'",
            line,
            escape_str(other)
        )),
    }
}

struct Parsed {
    catalogs: BTreeMap<String, Vec<CatalogItem>>,
    documents: BTreeMap<String, Vec<DocumentObject>>,
    registers: BTreeMap<String, Vec<Movement>>,
    information_registers: BTreeMap<String, Vec<InformationRecord>>,
    accounting_registers: BTreeMap<String, Vec<AccountingEntry>>,
    constants: BTreeMap<String, Value>,
    enumerations: BTreeMap<String, Vec<Value>>,
    chart_of_accounts: BTreeMap<String, Vec<ObjectItem>>,
    chart_of_characteristic_types: BTreeMap<String, Vec<ObjectItem>>,
    chart_of_calculation_types: BTreeMap<String, Vec<ObjectItem>>,
    exchange_plans: BTreeMap<String, Vec<ObjectItem>>,
    filter_criteria: BTreeMap<String, Vec<ObjectItem>>,
    calculation_registers: BTreeMap<String, Vec<CalculationRecord>>,
    sequences: BTreeMap<String, Vec<SequenceBoundary>>,
    posting_rules: Vec<PostingRule>,
    object_rows: BTreeMap<String, Vec<RowMap<Value>>>,
    document_modules: BTreeMap<String, String>,
    next_catalog_code: BTreeMap<String, u64>,
    next_document_number: BTreeMap<String, u64>,
    session_user: String,
    session_date: String,
    session_parameters: BTreeMap<String, Value>,
    rls_templates: Vec<RlsTemplate>,
    event_capacity: usize,
    event_entries: Vec<EventLogEntry>,
}

impl Parsed {
    fn new() -> Self {
        Self {
            catalogs: BTreeMap::new(),
            documents: BTreeMap::new(),
            registers: BTreeMap::new(),
            information_registers: BTreeMap::new(),
            accounting_registers: BTreeMap::new(),
            constants: BTreeMap::new(),
            enumerations: BTreeMap::new(),
            chart_of_accounts: BTreeMap::new(),
            chart_of_characteristic_types: BTreeMap::new(),
            chart_of_calculation_types: BTreeMap::new(),
            exchange_plans: BTreeMap::new(),
            filter_criteria: BTreeMap::new(),
            calculation_registers: BTreeMap::new(),
            sequences: BTreeMap::new(),
            posting_rules: Vec::new(),
            object_rows: BTreeMap::new(),
            document_modules: BTreeMap::new(),
            next_catalog_code: BTreeMap::new(),
            next_document_number: BTreeMap::new(),
            session_user: String::new(),
            session_date: String::new(),
            session_parameters: BTreeMap::new(),
            rls_templates: Vec::new(),
            event_capacity: 1000,
            event_entries: Vec::new(),
        }
    }
}

fn parse_record(parsed: &mut Parsed, tag: &str, f: &mut Fields) -> Result<(), String> {
    match tag {
        "session_user" => {
            parsed.session_user = f.next("session user")?;
        }
        "session_date" => {
            parsed.session_date = f.next("session date")?;
        }
        "session_parameter" => {
            let name = f.next("session parameter name")?;
            let value = f.next_value("session parameter value")?;
            if parsed.session_parameters.insert(name.clone(), value).is_some() {
                return Err(format!(
                    "line {}: duplicate session parameter '{}'",
                    f.line,
                    escape_str(&name)
                ));
            }
        }
        "rls_template" => {
            let name = f.next("RLS template name")?;
            let count = f.next_usize("RLS template parameter count")?;
            let mut params = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                params.push(f.next("RLS template parameter")?);
            }
            let body = f.next("RLS template body")?;
            if parsed
                .rls_templates
                .iter()
                .any(|existing: &RlsTemplate| existing.name.eq_ignore_ascii_case(&name))
            {
                return Err(format!(
                    "line {}: duplicate RLS template '{}'",
                    f.line,
                    escape_str(&name)
                ));
            }
            parsed.rls_templates.push(RlsTemplate {
                name,
                params,
                body,
            });
        }
        "catalog_counter" => {
            let name = f.next("catalog name")?;
            let next = f.next_u64("catalog counter")?;
            if parsed.next_catalog_code.insert(name.clone(), next).is_some() {
                return Err(format!(
                    "line {}: duplicate catalog counter '{}'",
                    f.line,
                    escape_str(&name)
                ));
            }
        }
        "document_counter" => {
            let name = f.next("document type")?;
            let next = f.next_u64("document counter")?;
            if parsed.next_document_number.insert(name.clone(), next).is_some() {
                return Err(format!(
                    "line {}: duplicate document counter '{}'",
                    f.line,
                    escape_str(&name)
                ));
            }
        }
        "document_module" => {
            let name = f.next("document type")?;
            let source = f.next("module source")?;
            parsed.document_modules.insert(name, source);
        }
        "catalog" => {
            let name = f.next("catalog name")?;
            parsed.catalogs.entry(name).or_default();
        }
        "catalog_item" => {
            let catalog = f.next("catalog name")?;
            let code = f.next("catalog code")?;
            let description = f.next("catalog description")?;
            let marked = f.next_bool("catalog marked flag")?;
            let attrs = read_value_map(f, "catalog attributes")?;
            let tabular = read_tabular(f)?;
            parsed
                .catalogs
                .entry(catalog)
                .or_default()
                .push(CatalogItem {
                    code,
                    description,
                    attrs,
                    marked,
                    tabular,
                });
        }
        "document_type" => {
            let name = f.next("document type")?;
            parsed.documents.entry(name).or_default();
        }
        "document" => {
            let doc_type = f.next("document type")?;
            let number = f.next("document number")?;
            let date = f.next("document date")?;
            let posted = f.next_bool("document posted flag")?;
            let written = f.next_bool("document written flag")?;
            let marked = f.next_bool("document marked flag")?;
            let attrs = read_value_map(f, "document attributes")?;
            let tabular = read_tabular(f)?;
            parsed
                .documents
                .entry(doc_type)
                .or_default()
                .push(DocumentObject {
                    number,
                    date,
                    posted,
                    written,
                    marked,
                    attrs,
                    tabular,
                });
        }
        "register" => {
            let name = f.next("register name")?;
            parsed.registers.entry(name).or_default();
        }
        "movement" => {
            let register = f.next("register name")?;
            let registrar_object = f.next("registrar object")?;
            let registrar_key = f.next("registrar key")?;
            let dims = read_value_map(f, "movement dimensions")?;
            let res_count = f.next_usize("movement resource count")?;
            let mut resources = RowMap::new();
            for _ in 0..res_count {
                let key = f.next("movement resource name")?;
                let raw = f.next("movement resource value")?;
                let value = parse_bits(&raw, f.line, "movement resource")?;
                if resources.contains_key(&key) {
                    return Err(format!(
                        "line {}: duplicate movement resource '{}'",
                        f.line,
                        escape_str(&key)
                    ));
                }
                resources.insert(key, value);
            }
            // Older snapshots have no trailing record-kind field (приход).
            let record_kind = if f.has_more() {
                let raw_kind = f.next("movement record kind")?;
                let kind = raw_kind.parse::<f64>().map_err(|_| {
                    format!(
                        "line {}: bad movement record kind '{}'",
                        f.line,
                        escape_str(&raw_kind)
                    )
                })?;
                if !kind.is_finite() {
                    return Err(format!(
                        "line {}: non-finite movement record kind '{}'",
                        f.line,
                        escape_str(&raw_kind)
                    ));
                }
                kind
            } else {
                0.0
            };
            parsed
                .registers
                .entry(register)
                .or_default()
                .push(Movement {
                    registrar: Ref {
                        object: registrar_object,
                        key: registrar_key,
                    },
                    dims,
                    resources,
                    record_kind,
                });
        }
        "information_register" => {
            let name = f.next("information register name")?;
            parsed.information_registers.entry(name).or_default();
        }
        "information_record" => {
            let register = f.next("information register name")?;
            let has_period = f.next_bool("information record period flag")?;
            let period_text = f.next("information record period")?;
            let period = if has_period { Some(period_text) } else { None };
            let dims = read_value_map(f, "information record dimensions")?;
            let resources = read_value_map(f, "information record resources")?;
            parsed
                .information_registers
                .entry(register)
                .or_default()
                .push(InformationRecord {
                    period,
                    recorder: None,
                    dims,
                    resources,
                });
        }
        "accounting_register" => {
            let name = f.next("accounting register name")?;
            parsed.accounting_registers.entry(name).or_default();
        }
        "accounting_entry" => {
            let register = f.next("accounting register name")?;
            let has_recorder = f.next_bool("accounting entry recorder flag")?;
            let recorder_object = f.next("accounting entry recorder object")?;
            let recorder_key = f.next("accounting entry recorder key")?;
            let recorder = if has_recorder {
                Some(Ref {
                    object: recorder_object,
                    key: recorder_key,
                })
            } else {
                None
            };
            let line_no_usize = f.next_usize("accounting entry line number")?;
            let line_no = u32::try_from(line_no_usize).map_err(|_| {
                format!(
                    "line {}: accounting entry line number {} is out of range",
                    f.line, line_no_usize
                )
            })?;
            let has_period = f.next_bool("accounting entry period flag")?;
            let period_text = f.next("accounting entry period")?;
            let period = if has_period { Some(period_text) } else { None };
            let debit_account = f.next_value("accounting entry debit account")?;
            let credit_account = f.next_value("accounting entry credit account")?;
            let debit_count = f.next_usize("accounting entry debit subconto count")?;
            let mut debit_subconto = Vec::with_capacity(debit_count.min(64));
            for _ in 0..debit_count {
                debit_subconto.push(f.next_value("accounting entry debit subconto")?);
            }
            let credit_count = f.next_usize("accounting entry credit subconto count")?;
            let mut credit_subconto = Vec::with_capacity(credit_count.min(64));
            for _ in 0..credit_count {
                credit_subconto.push(f.next_value("accounting entry credit subconto")?);
            }
            let dims = read_value_map(f, "accounting entry dimensions")?;
            let resources = read_value_map(f, "accounting entry resources")?;
            parsed
                .accounting_registers
                .entry(register)
                .or_default()
                .push(AccountingEntry {
                    recorder,
                    line_no,
                    period,
                    debit_account,
                    credit_account,
                    debit_subconto,
                    credit_subconto,
                    dims,
                    resources,
                });
        }
        "constant" => {
            let name = f.next("constant name")?;
            let value = f.next_value("constant value")?;
            if parsed.constants.insert(name.clone(), value).is_some() {
                return Err(format!(
                    "line {}: duplicate constant '{}'",
                    f.line,
                    escape_str(&name)
                ));
            }
        }
        "enumeration" => {
            let name = f.next("enumeration name")?;
            parsed.enumerations.entry(name).or_default();
        }
        "enumeration_entry" => {
            let name = f.next("enumeration name")?;
            let value = f.next_value("enumeration value")?;
            parsed
                .enumerations
                .entry(name)
                .or_default()
                .push(value);
        }
        "chart_of_accounts" => {
            let name = f.next("chart of accounts name")?;
            parsed.chart_of_accounts.entry(name).or_default();
        }
        "chart_of_account_item" => {
            let (name, item) = read_object_item_item(f, "chart of accounts name")?;
            parsed.chart_of_accounts.entry(name).or_default().push(item);
        }
        "chart_of_characteristic_types" => {
            let name = f.next("chart of characteristic types name")?;
            parsed
                .chart_of_characteristic_types
                .entry(name)
                .or_default();
        }
        "chart_of_characteristic_type_item" => {
            let (name, item) = read_object_item_item(f, "chart of characteristic types name")?;
            parsed
                .chart_of_characteristic_types
                .entry(name)
                .or_default()
                .push(item);
        }
        "chart_of_calculation_types" => {
            let name = f.next("chart of calculation types name")?;
            parsed
                .chart_of_calculation_types
                .entry(name)
                .or_default();
        }
        "chart_of_calculation_type_item" => {
            let (name, item) = read_object_item_item(f, "chart of calculation types name")?;
            parsed
                .chart_of_calculation_types
                .entry(name)
                .or_default()
                .push(item);
        }
        "exchange_plans" => {
            let name = f.next("exchange plan name")?;
            parsed.exchange_plans.entry(name).or_default();
        }
        "exchange_plan_item" => {
            let (name, item) = read_object_item_item(f, "exchange plan name")?;
            parsed.exchange_plans.entry(name).or_default().push(item);
        }
        "filter_criteria" => {
            let name = f.next("filter criterion name")?;
            parsed.filter_criteria.entry(name).or_default();
        }
        "filter_criterion_item" => {
            let (name, item) = read_object_item_item(f, "filter criterion name")?;
            parsed.filter_criteria.entry(name).or_default().push(item);
        }
        "calculation_register" => {
            let name = f.next("calculation register name")?;
            parsed.calculation_registers.entry(name).or_default();
        }
        "calculation_record" => {
            let register = f.next("calculation register name")?;
            let has_recorder = f.next_bool("calculation record recorder flag")?;
            let recorder_object = f.next("calculation record recorder object")?;
            let recorder_key = f.next("calculation record recorder key")?;
            let recorder = if has_recorder {
                Some(Ref {
                    object: recorder_object,
                    key: recorder_key,
                })
            } else {
                None
            };
            let line_no_usize = f.next_usize("calculation record line number")?;
            let line_no = u32::try_from(line_no_usize).map_err(|_| {
                format!(
                    "line {}: calculation record line number {} is out of range",
                    f.line, line_no_usize
                )
            })?;
            let period = read_optional_date_field(f, "calculation record period")?;
            let calc_kind = f.next_value("calculation record calc kind")?;
            let active = f.next_bool("calculation record active flag")?;
            let storno = f.next_bool("calculation record storno flag")?;
            let action_period = read_optional_date_field(f, "calculation record action period")?;
            let action_period_from =
                read_optional_date_field(f, "calculation record action period from")?;
            let action_period_till =
                read_optional_date_field(f, "calculation record action period till")?;
            let base_period_from =
                read_optional_date_field(f, "calculation record base period from")?;
            let base_period_till =
                read_optional_date_field(f, "calculation record base period till")?;
            let dims = read_value_map(f, "calculation record dimensions")?;
            let resources = read_value_map(f, "calculation record resources")?;
            parsed
                .calculation_registers
                .entry(register)
                .or_default()
                .push(CalculationRecord {
                    recorder,
                    line_no,
                    period,
                    calc_kind,
                    active,
                    storno,
                    action_period,
                    action_period_from,
                    action_period_till,
                    base_period_from,
                    base_period_till,
                    dims,
                    resources,
                });
        }
        "sequence" => {
            let name = f.next("sequence name")?;
            parsed.sequences.entry(name).or_default();
        }
        "sequence_boundary" => {
            let sequence = f.next("sequence name")?;
            let period = read_optional_date_field(f, "sequence boundary period")?;
            let has_recorder = f.next_bool("sequence boundary recorder flag")?;
            let recorder_object = f.next("sequence boundary recorder object")?;
            let recorder_key = f.next("sequence boundary recorder key")?;
            let recorder = if has_recorder {
                Some(Ref {
                    object: recorder_object,
                    key: recorder_key,
                })
            } else {
                None
            };
            let dims = read_value_map(f, "sequence boundary dimensions")?;
            let resources = read_value_map(f, "sequence boundary resources")?;
            parsed.sequences.entry(sequence).or_default().push(SequenceBoundary {
                period,
                recorder,
                dims,
                resources,
            });
        }
        "posting_rule" => {
            let document = f.next("posting rule document")?;
            let tabular_section = f.next("posting rule tabular section")?;
            let register = f.next("posting rule register")?;
            let dim_count = f.next_usize("posting rule dimension map size")?;
            let mut dim_map = Vec::new();
            for _ in 0..dim_count {
                let from = f.next("posting rule dimension source")?;
                let to = f.next("posting rule dimension target")?;
                dim_map.push((from, to));
            }
            let resource_count = f.next_usize("posting rule resource map size")?;
            let mut resource_map = Vec::new();
            for _ in 0..resource_count {
                let from = f.next("posting rule resource source")?;
                let to = f.next("posting rule resource target")?;
                resource_map.push((from, to));
            }
            parsed.posting_rules.push(PostingRule {
                document,
                tabular_section,
                register,
                dim_map,
                resource_map,
            });
        }
        "object_rows_type" => {
            let name = f.next("object rows type")?;
            parsed.object_rows.entry(name).or_default();
        }
        "object_row" => {
            let name = f.next("object rows type")?;
            let row = read_value_map(f, "object row")?;
            parsed.object_rows.entry(name).or_default().push(row);
        }
        "event_capacity" => {
            let cap = f.next_usize("event log capacity")?;
            if cap == 0 {
                return Err(format!("line {}: event log capacity must be at least 1", f.line));
            }
            parsed.event_capacity = cap;
        }
        "event" => {
            let date = f.next("event date")?;
            let level_raw = f.next("event level")?;
            let level = parse_level(&level_raw, f.line)?;
            let event = f.next("event name")?;
            let user = f.next("event user")?;
            let metadata = f.next("event metadata")?;
            let data = f.next("event data")?;
            let comment = f.next("event comment")?;
            let session = f.next_u64("event session")?;
            parsed.event_entries.push(EventLogEntry {
                date,
                level,
                event,
                user,
                metadata,
                data,
                comment,
                session,
            });
        }
        other => {
            return Err(format!(
                "line {}: unknown snapshot record '{}'",
                f.line,
                escape_str(other)
            ))
        }
    }
    f.finish()
}

/// Maximum bytes accepted for a single snapshot line (one record). A record
/// embeds its object's fields/tabular sections, so this is generous; it mainly
/// stops a corrupt file without newlines from consuming unbounded memory.
pub const MAX_SNAPSHOT_LINE_BYTES: usize = 128 * 1024 * 1024;

const SNAPSHOT_IO_BUF_BYTES: usize = 64 * 1024;

/// Read one `\n`-terminated line (or the final unterminated line) into `buf`,
/// returning `Ok(false)` at EOF with no data. Fails with a clear error before
/// buffering more than `max_line_bytes`.
fn read_line_limited<R: std::io::BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    line_no: usize,
    max_line_bytes: usize,
) -> Result<bool, String> {
    buf.clear();
    loop {
        let available = reader
            .fill_buf()
            .map_err(|e| format!("line {}: reading snapshot: {}", line_no, e))?;
        if available.is_empty() {
            return Ok(!buf.is_empty());
        }
        let end = available
            .iter()
            .position(|&b| b == b'\n')
            .map(|p| p + 1)
            .unwrap_or(available.len());
        if buf.len().saturating_add(end) > max_line_bytes {
            return Err(format!(
                "line {}: snapshot line exceeds {} byte limit",
                line_no, max_line_bytes
            ));
        }
        let found_newline = available[end - 1] == b'\n';
        buf.extend_from_slice(&available[..end]);
        reader.consume(end);
        if found_newline {
            return Ok(true);
        }
    }
}

fn strip_line_ending(buf: &mut Vec<u8>) {
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
}

fn parse_snapshot_stream_limited<R: std::io::BufRead>(
    mut reader: R,
    max_line_bytes: usize,
) -> Result<Parsed, String> {
    let mut buf = Vec::new();
    if !read_line_limited(&mut reader, &mut buf, 1, max_line_bytes)? {
        return Err("empty snapshot: missing header".into());
    }
    strip_line_ending(&mut buf);
    let header = std::str::from_utf8(&buf).map_err(|e| format!("line 1: invalid UTF-8: {}", e))?;
    if header != DATA_SNAPSHOT_HEADER {
        return Err(format!(
            "unsupported snapshot header '{}': expected '{}'",
            escape_str(header),
            DATA_SNAPSHOT_HEADER
        ));
    }

    let mut parsed = Parsed::new();
    let mut record_count = 0usize;
    let mut saw_end = false;

    for line_no in 2usize.. {
        if !read_line_limited(&mut reader, &mut buf, line_no, max_line_bytes)? {
            break;
        }
        strip_line_ending(&mut buf);
        let line = std::str::from_utf8(&buf)
            .map_err(|e| format!("line {}: invalid UTF-8: {}", line_no, e))?;
        if line.is_empty() {
            continue;
        }
        if saw_end {
            return Err(format!(
                "line {}: unexpected data after end record",
                line_no
            ));
        }
        let mut parts = line.split('\t');
        let tag = parts.next().unwrap_or("");
        let mut fields = Vec::new();
        for part in parts {
            fields.push(
                unescape_str(part)
                    .map_err(|e| format!("line {}: bad field escape: {}", line_no, e))?,
            );
        }
        let mut record = Fields {
            values: fields,
            pos: 0,
            line: line_no,
        };
        if tag == "end" {
            let expected = record.next_usize("end record count")?;
            record.finish()?;
            if expected != record_count {
                return Err(format!(
                    "line {}: end record count {} does not match {} parsed records",
                    line_no, expected, record_count
                ));
            }
            saw_end = true;
            continue;
        }
        parse_record(&mut parsed, tag, &mut record)?;
        record_count += 1;
    }

    if !saw_end {
        return Err("truncated snapshot: missing end record".into());
    }
    if parsed.event_entries.len() > parsed.event_capacity {
        return Err(format!(
            "event log has {} entries, exceeding capacity {}",
            parsed.event_entries.len(),
            parsed.event_capacity
        ));
    }
    Ok(parsed)
}

fn parse_snapshot(text: &str) -> Result<Parsed, String> {
    parse_snapshot_stream_limited(text.as_bytes(), MAX_SNAPSHOT_LINE_BYTES)
}

fn parse_snapshot_stream<R: std::io::BufRead>(reader: R) -> Result<Parsed, String> {
    parse_snapshot_stream_limited(reader, MAX_SNAPSHOT_LINE_BYTES)
}

fn commit_parsed(db: &mut Db, parsed: Parsed) {
    let Parsed {
        catalogs,
        documents,
        registers,
        information_registers,
        accounting_registers,
        constants,
        enumerations,
        chart_of_accounts,
        chart_of_characteristic_types,
        chart_of_calculation_types,
        exchange_plans,
        filter_criteria,
        calculation_registers,
        sequences,
        posting_rules,
        object_rows,
        document_modules,
        next_catalog_code,
        next_document_number,
        session_user,
        session_date,
        session_parameters,
        rls_templates,
        event_capacity,
        event_entries,
    } = parsed;

    let mut event_log = EventLog::new(event_capacity);
    for entry in event_entries {
        event_log.record(entry);
    }

    // All fallible work is complete: commit into the database.
    db.catalogs = catalogs.into();
    db.documents = documents.into();
    db.registers = registers.into();
    db.information_registers = information_registers.into();
    db.accounting_registers = accounting_registers.into();
    db.constants = constants.into();
    db.enumerations = enumerations.into();
    db.chart_of_accounts = chart_of_accounts.into();
    db.chart_of_characteristic_types = chart_of_characteristic_types.into();
    db.chart_of_calculation_types = chart_of_calculation_types.into();
    db.exchange_plans = exchange_plans.into();
    db.filter_criteria = filter_criteria.into();
    db.calculation_registers = calculation_registers.into();
    db.sequences = sequences.into();
    db.posting_rules = posting_rules.into();
    db.object_rows = object_rows.into();
    db.document_modules = document_modules.into();
    db.next_catalog_code = next_catalog_code;
    db.next_document_number = next_document_number;
    db.event_log = event_log.into();
    db.set_session_context(session_user, session_date);
    // Older snapshots contain no session-parameter/RLS-template records:
    // keep the target's runtime RLS state in that case.
    if !session_parameters.is_empty() {
        db.replace_session_parameters(session_parameters);
    }
    if !rls_templates.is_empty() {
        db.replace_rls_templates(rls_templates);
    }
}

/// Parse `text` and replace the data collections of `db` (keeping `db.config`
/// untouched). Atomic: any parse/validation error leaves `db` unchanged.
pub fn apply_snapshot(db: &mut Db, text: &str) -> Result<(), String> {
    let parsed = parse_snapshot(text)?;
    commit_parsed(db, parsed);
    Ok(())
}

/// Parse a snapshot from `r` line by line and replace the data collections of
/// `db` (keeping `db.config` untouched). Atomic: any parse/validation/read
/// error leaves `db` unchanged.
pub fn read_data_snapshot<R: std::io::BufRead>(r: R, db: &mut Db) -> Result<(), String> {
    let parsed = parse_snapshot_stream(r)?;
    commit_parsed(db, parsed);
    Ok(())
}

// ---------------------------------------------------------------------------
// File helpers
// ---------------------------------------------------------------------------

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Save a data snapshot atomically: stream the snapshot into a temporary file
/// in the same directory, flush it, then rename it over `path`. Parent
/// directories are created as needed. The temporary file is removed on any
/// failure; an existing target is untouched until the rename succeeds.
pub fn save_snapshot(db: &Db, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("creating snapshot directory {}: {}", parent.display(), e))?;
        }
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .ok_or_else(|| format!("invalid snapshot path {}", path.display()))?;
    let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(
        ".{}.tmp-{}-{}",
        file_name.to_string_lossy(),
        std::process::id(),
        unique
    ));
    let write_result = (|| -> Result<(), String> {
        let file = std::fs::File::create(&temp)
            .map_err(|e| format!("writing snapshot temp file {}: {}", temp.display(), e))?;
        let mut writer = std::io::BufWriter::with_capacity(SNAPSHOT_IO_BUF_BYTES, file);
        write_data_snapshot(db, &mut writer)
            .map_err(|e| format!("writing snapshot temp file {}: {}", temp.display(), e))?;
        writer
            .flush()
            .map_err(|e| format!("writing snapshot temp file {}: {}", temp.display(), e))?;
        Ok(())
    })();
    if let Err(e) = write_result {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("replacing snapshot {}: {}", path.display(), e));
    }
    Ok(())
}

/// Read snapshot file text. `Ok(None)` when the file does not exist; `Err` on
/// other I/O or UTF-8 errors.
pub fn load_snapshot(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("reading snapshot {}: {}", path.display(), e)),
    }
}

/// Load a snapshot file directly into `db` with buffered line-by-line parsing
/// (no whole-file string). `Ok(false)` when the file does not exist;
/// `Ok(true)` when applied. Atomic: parse/validation errors leave `db`
/// unchanged.
pub fn load_snapshot_into(path: &Path, db: &mut Db) -> Result<bool, String> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("reading snapshot {}: {}", path.display(), e)),
    };
    let reader = std::io::BufReader::with_capacity(SNAPSHOT_IO_BUF_BYTES, file);
    read_data_snapshot(reader, db)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::Db;
    use crate::meta::demo::demo_configuration;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "remove1c-snapshot-{}-{}-{}",
                tag,
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tricky_structure(reference: &Ref) -> Value {
        let mut map = BTreeMap::new();
        map.insert(
            "str".to_string(),
            Value::String(
                "line1\nline2\r\ttab \"quoted\" back\\slash Привет 🌍 \u{1} end".to_string(),
            ),
        );
        map.insert("num".to_string(), Value::Number(-1234.56789));
        map.insert("neg_zero".to_string(), Value::Number(-0.0));
        map.insert("tiny".to_string(), Value::Number(1e-300));
        map.insert("frac".to_string(), Value::Number(0.1 + 0.2));
        map.insert("bool".to_string(), Value::Bool(true));
        map.insert(
            "date".to_string(),
            Value::Date("31.12.2026 23:59:59".to_string()),
        );
        map.insert("ref".to_string(), Value::Ref(reference.clone()));
        map.insert(
            "array".to_string(),
            Value::Array(vec![
                Value::Undefined,
                Value::Null,
                Value::Number(-2.5),
                Value::String(String::new()),
                Value::Array(vec![]),
            ]),
        );
        map.insert(
            "map".to_string(),
            Value::Map(vec![
                (Value::String("k\"1\"".to_string()), Value::Number(42.0)),
                (Value::Number(1.0), Value::Array(vec![])),
                (
                    Value::Ref(reference.clone()),
                    Value::Structure(BTreeMap::new()),
                ),
            ]),
        );
        Value::Structure(map)
    }

    fn sample_db() -> Db {
        let mut db = Db::new(demo_configuration());
        db.set_session_context("Тестер \"Иванов\"\\\n", "20260101120000");
        db.add_posting_rule(PostingRule {
            document: "Заказы".into(),
            tabular_section: "Товары".into(),
            register: "ОстаткиТоваров".into(),
            dim_map: vec![("Номенклатура".into(), "Номенклатура".into())],
            resource_map: vec![("Количество".into(), "Количество".into())],
        });

        let reference = db
            .create_catalog_item("Номенклатура", "", "Товар \"А\"\nстрока\t\\")
            .unwrap();
        {
            let item = db.catalog_item_mut("Номенклатура", &reference.key).unwrap();
            item.marked = true;
            item.attrs.insert("Описание".into(), tricky_structure(&reference));
            item.attrs
                .insert("Пусто".into(), Value::Undefined);
            item.attrs.insert("Ничто".into(), Value::Null);
            let mut row = TabularRow::new();
            row.insert("Цвет".into(), Value::String("красный\r\n\"кот\"".into()));
            row.insert("Вес".into(), Value::Number(-0.125));
            item.tabular_rows_mut("Доп").push(row);
        }
        // Empty catalog map entries must survive too.
        db.catalogs.insert("ПустойСправочник".into(), Vec::new());

        let mut doc = db.new_document("Заказы").unwrap();
        doc.date = "15.12.2026 13:19:13".into();
        doc.attrs.insert(
            "Комментарий".into(),
            Value::String("коммент\nс \"кавычками\"\tи \\".into()),
        );
        let mut row = TabularRow::new();
        row.insert("Номенклатура".into(), Value::Ref(reference.clone()));
        row.insert("Цена".into(), Value::Number(100.0));
        row.insert("Количество".into(), Value::Number(2.0));
        row.insert("Скидка".into(), Value::Number(-0.5));
        row.insert("Сумма".into(), Value::Number(199.0));
        doc.tabular_rows_mut("Товары").push(row);
        let number = db.save_document("Заказы", doc).unwrap();
        db.post_document("Заказы", &number).unwrap();
        if let Some(movement) = db
            .registers
            .get_mut("ОстаткиТоваров")
            .and_then(|v| v.first_mut())
        {
            movement.record_kind = 1.0;
        }

        let mut doc2 = db.new_document("Заказы").unwrap();
        doc2.date = "16.12.2026 00:00:00".into();
        doc2.marked = true;
        doc2.attrs.insert("Комментарий".into(), Value::Null);
        db.save_document("Заказы", doc2).unwrap();

        db.registers.insert("ПустойРегистр".into(), Vec::new());

        db.information_registers.insert(
            "КурсыВалют".into(),
            vec![
                InformationRecord {
                    period: Some("20260101120000".into()),
                    recorder: None,
                    dims: RowMap::from([(
                        "Валюта".into(),
                        Value::String("USD\n$".into()),
                    )]),
                    resources: RowMap::from([
                        ("Курс".into(), Value::Number(90.5)),
                        ("Кратность".into(), Value::Number(1.0)),
                    ]),
                },
                InformationRecord {
                    period: None,
                    recorder: None,
                    dims: RowMap::from([("Валюта".into(), Value::String("EUR".into()))]),
                    resources: RowMap::from([("Курс".into(), Value::Number(99.25))]),
                },
            ],
        );
        db.information_registers
            .insert("ПустойИнфоРегистр".into(), Vec::new());

        db.accounting_registers.insert(
            "БухУчет".into(),
            vec![AccountingEntry {
                recorder: Some(Ref::new("Заказы", &number)),
                line_no: 2,
                period: Some("20261231120000".into()),
                debit_account: Value::String("41\nкавычки \"".into()),
                credit_account: Value::Ref(Ref::new("ПланСчетов", "60")),
                debit_subconto: vec![Value::String("Товар".into())],
                credit_subconto: vec![
                    Value::String("Поставщик".into()),
                    Value::Null,
                ],
                dims: RowMap::from([(
                    "Организация".into(),
                    Value::String("ООО \"Ромашка\"".into()),
                )]),
                resources: RowMap::from([("Сумма".into(), Value::Number(199.25))]),
            }],
        );
        db.accounting_registers
            .insert("ПустойБухРегистр".into(), Vec::new());

        db.constants
            .insert("Организация".into(), Value::String("ООО \"Ромашка\"\n".into()));
        db.constants.insert("СтавкаНДС".into(), Value::Number(20.0));
        db.constants.insert("Флаг".into(), Value::Bool(false));

        db.enumerations.insert(
            "ТипыЦен".into(),
            vec![
                Value::Ref(Ref::new("ТипыЦен", "Оптовая")),
                Value::Ref(Ref::new("ТипыЦен", "Розничная")),
            ],
        );
        db.enumerations.insert("ПустоеПеречисление".into(), Vec::new());

        db.object_rows.insert(
            "ЖурналДокументов".into(),
            vec![
                RowMap::from([
                    ("Документ".into(), Value::Ref(Ref::new("Заказы", &number))),
                    ("Сумма".into(), Value::Number(1.5)),
                    ("Текст".into(), Value::String("a\tb\nc".into())),
                ]),
                RowMap::from([("Пусто".into(), Value::Null)]),
            ],
        );
        db.object_rows.insert("ПустыеСтроки".into(), Vec::new());

        db.set_document_module(
            "Заказы",
            "Процедура ПриЗаписи()\n\t// \" \\ \nКонецПроцедуры\n",
        );
        db
    }

    #[test]
    fn populated_db_round_trip() {
        let db = sample_db();
        let snapshot = snapshot_data(&db).unwrap();
        assert!(snapshot.starts_with(DATA_SNAPSHOT_HEADER));
        assert!(snapshot.ends_with('\n'));
        // Deterministic output.
        assert_eq!(snapshot, snapshot_data(&db).unwrap());

        let mut restored = Db::new(demo_configuration());
        apply_snapshot(&mut restored, &snapshot).unwrap();

        // Whole-data determinism: serializing the restored db yields identical text.
        assert_eq!(snapshot_data(&restored).unwrap(), snapshot);
        assert_eq!(restored.event_log, db.event_log);
        assert!(restored.event_log.len() > 0);
        assert_eq!(restored.session_user(), db.session_user());
        assert_eq!(restored.session_date(), db.session_date());
        assert_eq!(restored.next_catalog_code, db.next_catalog_code);
        assert_eq!(restored.next_document_number, db.next_document_number);
        assert_eq!(restored.next_catalog_code.get("Номенклатура"), Some(&2));
        assert_eq!(restored.next_document_number.get("Заказы"), Some(&3));
        assert_eq!(
            restored.document_module("Заказы"),
            db.document_module("Заказы")
        );

        // Catalog: attrs, tabular rows, marked flag, empty entries.
        let item = restored.catalog_item("Номенклатура", "000000001").unwrap();
        assert_eq!(item.description, "Товар \"А\"\nстрока\t\\");
        assert!(item.marked);
        let reference = Ref::new("Номенклатура", "000000001");
        assert_eq!(item.attrs["Описание"], tricky_structure(&reference));
        assert_eq!(item.attrs["Пусто"], Value::Undefined);
        assert_eq!(item.attrs["Ничто"], Value::Null);
        let rows = item.tabular_rows("Доп");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["Цвет"], Value::String("красный\r\n\"кот\"".into()));
        assert_eq!(rows[0]["Вес"], Value::Number(-0.125));
        assert!(restored.catalogs.contains_key("ПустойСправочник"));
        assert!(restored.catalogs["ПустойСправочник"].is_empty());

        // Documents: attrs, tabular, posted/written/marked.
        let doc = restored.document("Заказы", "00000001").unwrap();
        assert!(doc.posted);
        assert!(doc.written);
        assert!(!doc.marked);
        assert_eq!(doc.date, "15.12.2026 13:19:13");
        assert_eq!(doc.tabular_rows("Товары").len(), 1);
        assert_eq!(
            doc.tabular_rows("Товары")[0]["Номенклатура"],
            Value::Ref(reference.clone())
        );
        assert_eq!(doc.tabular_rows("Товары")[0]["Скидка"], Value::Number(-0.5));
        let doc2 = restored.document("Заказы", "00000002").unwrap();
        assert!(!doc2.posted);
        assert!(doc2.written);
        assert!(doc2.marked);
        assert_eq!(doc2.attrs["Комментарий"], Value::Null);

        // Accumulation movements.
        let movements = restored.register_movements("ОстаткиТоваров");
        assert_eq!(movements.len(), 1);
        assert_eq!(movements[0].registrar, Ref::new("Заказы", "00000001"));
        assert_eq!(movements[0].dims["Номенклатура"], Value::Ref(reference));
        assert_eq!(movements[0].resources["Количество"], 2.0);
        assert_eq!(movements[0].record_kind, 1.0);
        assert!(restored.registers.contains_key("ПустойРегистр"));
        assert!(restored.registers["ПустойРегистр"].is_empty());

        // Information registers, constants, enumerations.
        assert_eq!(
            restored.information_records("КурсыВалют"),
            db.information_records("КурсыВалют")
        );
        let records = restored.information_records("КурсыВалют");
        assert_eq!(records[0].period.as_deref(), Some("20260101120000"));
        assert_eq!(records[1].period, None);
        assert_eq!(
            restored.accounting_entries("БухУчет"),
            db.accounting_entries("БухУчет")
        );
        assert_eq!(
            restored.accounting_entries("БухУчет")[0].line_no,
            2
        );
        assert_eq!(
            restored.accounting_entries("БухУчет")[0].debit_subconto,
            vec![Value::String("Товар".into())]
        );
        assert!(restored
            .accounting_registers
            .contains_key("ПустойБухРегистр"));
        assert_eq!(restored.constants, db.constants);
        assert_eq!(restored.enumerations, db.enumerations);

        // Object rows, posting rules.
        assert_eq!(restored.object_rows, db.object_rows);
        assert_eq!(restored.posting_rules.len(), 1);
        assert_eq!(restored.posting_rules[0].document, "Заказы");
        assert_eq!(
            restored.posting_rules[0].resource_map,
            vec![("Количество".to_string(), "Количество".to_string())]
        );
    }

    #[test]
    fn apply_replaces_existing_data_but_keeps_config() {
        let source = sample_db();
        let snapshot = snapshot_data(&source).unwrap();

        let mut target = Db::new(demo_configuration());
        target.set_session_context("Старый", "19990101000000");
        target
            .create_catalog_item("Номенклатура", "000000099", "СТАРЫЕ ДАННЫЕ")
            .unwrap();
        let mut old_doc = target.new_document("Заказы").unwrap();
        old_doc.number = "00000099".into();
        target.save_document("Заказы", old_doc).unwrap();
        target.constants.insert("СтараяКонстанта".into(), Value::Number(1.0));
        let old_config_objects = target.config.objects.len();

        apply_snapshot(&mut target, &snapshot).unwrap();

        assert!(target.catalog_item("Номенклатура", "000000099").is_none());
        assert!(target.document("Заказы", "00000099").is_none());
        assert!(!target.constants.contains_key("СтараяКонстанта"));
        assert_eq!(snapshot_data(&target).unwrap(), snapshot);
        assert_eq!(target.config.objects.len(), old_config_objects);
        assert_eq!(target.config.name, demo_configuration().name);
        // Next auto code continues from the snapshot counter, not old data.
        let next = target
            .create_catalog_item("Номенклатура", "", "Новый")
            .unwrap();
        assert_eq!(next.key, "000000002");
    }

    #[test]
    fn malformed_snapshot_leaves_db_unchanged() {
        let source = sample_db();
        let valid = snapshot_data(&source).unwrap();

        let mut target = Db::new(demo_configuration());
        target
            .create_catalog_item("Номенклатура", "000000001", "Живые данные")
            .unwrap();
        target.constants.insert("Живая".into(), Value::String("да".into()));
        let baseline = snapshot_data(&target).unwrap();

        // Corrupt a record near the end so earlier records parse into temporaries first.
        let lines: Vec<String> = valid.lines().map(|s| s.to_string()).collect();
        let end_pos = lines.len() - 1;
        let last_data_pos = end_pos - 1;
        assert!(lines[end_pos].starts_with("end\t"));
        let bad_last_joined = {
            let mut fields: Vec<String> =
                lines[last_data_pos].split('\t').map(|s| s.to_string()).collect();
            let last = fields.len() - 1;
            fields[last] = "Znot-a-value".to_string();
            let mut bad_lines = lines.clone();
            bad_lines[last_data_pos] = fields.join("\t");
            bad_lines.join("\n")
        };

        let wrong_version = valid.replace(DATA_SNAPSHOT_HEADER, "remove1c-data-snapshot 2");
        let truncated = lines[..end_pos].join("\n");
        let wrong_count = {
            let mut l = lines.clone();
            l[end_pos] = "end\t999999".to_string();
            l.join("\n")
        };
        let trailing = format!("{}\n{}\n", valid, "extra\tdata");
        let unknown_tag = {
            let mut l = lines.clone();
            l[1] = "bogus_record\t1\t2".to_string();
            l.join("\n")
        };
        let bad_escape = {
            let mut l = lines.clone();
            l[1] = "session_user\tbad\\q".to_string();
            l.join("\n")
        };
        let empty = String::new();
        let header_only = format!("{DATA_SNAPSHOT_HEADER}\n");

        let cases: Vec<(&str, String)> = vec![
            ("empty", empty),
            ("header only", header_only),
            ("wrong header", "wrong header\nend\t0\n".to_string()),
            ("wrong version", wrong_version),
            ("truncated", truncated),
            ("wrong end count", wrong_count),
            ("trailing after end", trailing),
            ("unknown tag", unknown_tag),
            ("bad escape", bad_escape),
            ("bad field near end", bad_last_joined),
        ];

        for (label, bad) in cases {
            let err = apply_snapshot(&mut target, &bad)
                .expect_err(&format!("{} should be rejected", label));
            assert!(!err.is_empty(), "{}: empty error", label);
            assert_eq!(
                snapshot_data(&target).unwrap(),
                baseline,
                "{}: db changed after failed apply",
                label
            );
        }
    }

    #[test]
    fn opaque_runtime_values_are_rejected() {
        let runtime_values = vec![
            ("Query", Value::Query(1)),
            ("QueryResult", Value::QueryResult(2)),
            ("QuerySelection", Value::QuerySelection(3)),
            ("CatalogsRoot", Value::CatalogsRoot),
            ("DocumentsRoot", Value::DocumentsRoot),
            ("CatalogManager", Value::CatalogManager("Номенклатура".into())),
            ("DocumentManager", Value::DocumentManager("Заказы".into())),
            ("CatalogObject", Value::CatalogObject(4)),
            ("DocumentObject", Value::DocumentObject(5)),
            ("TabularSection", Value::TabularSection(6)),
            ("TabularRow", Value::TabularRow(7)),
            ("ValueTable", Value::ValueTable(8)),
            ("ValueTableColumns", Value::ValueTableColumns(9)),
            ("ValueTableRow", Value::ValueTableRow(10)),
        ];
        for (name, value) in runtime_values {
            let mut db = Db::new(demo_configuration());
            db.constants.insert("Плохое".into(), value);
            let err = snapshot_data(&db).unwrap_err();
            assert!(
                err.contains(name),
                "error for {} should name the variant, got: {}",
                name,
                err
            );
            assert!(err.contains("cannot snapshot"), "{}", err);

            // Rejected in nested positions too.
            let mut nested = Db::new(demo_configuration());
            nested.constants.insert(
                "Вложенное".into(),
                Value::Array(vec![Value::Structure(BTreeMap::from([(
                    "x".into(),
                    Value::ValueTable(11),
                )]))]),
            );
            let err = snapshot_data(&nested).unwrap_err();
            assert!(err.contains("ValueTable"), "{}", err);
        }

        // A save with an opaque value must not create or overwrite the file.
        let mut db = Db::new(demo_configuration());
        db.constants.insert("Плохое".into(), Value::Query(1));
        let dir = TempDir::new("opaque");
        let path = dir.0.join("bad.snap");
        assert!(save_snapshot(&db, &path).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn save_and_load_snapshot_file_round_trip() {
        let db = sample_db();
        let snapshot = snapshot_data(&db).unwrap();
        let dir = TempDir::new("file");
        let path = dir.0.join("nested").join("data.snapshot");

        save_snapshot(&db, &path).unwrap();
        assert!(path.exists());
        let loaded = load_snapshot(&path).unwrap().expect("snapshot exists");
        assert_eq!(loaded, snapshot);

        let mut restored = Db::new(demo_configuration());
        apply_snapshot(&mut restored, &loaded).unwrap();
        assert_eq!(snapshot_data(&restored).unwrap(), snapshot);

        // Overwriting an existing snapshot replaces it atomically.
        let mut updated = db.clone();
        updated.constants.insert("Новая".into(), Value::Number(-3.25));
        let updated_snapshot = snapshot_data(&updated).unwrap();
        save_snapshot(&updated, &path).unwrap();
        assert_eq!(
            load_snapshot(&path).unwrap().unwrap(),
            updated_snapshot
        );
        let mut reloaded = Db::new(demo_configuration());
        apply_snapshot(&mut reloaded, &load_snapshot(&path).unwrap().unwrap()).unwrap();
        assert_eq!(
            reloaded.constants.get("Новая"),
            Some(&Value::Number(-3.25))
        );

        // No leftover temporary files.
        let entries: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["data.snapshot".to_string()]);

        // Missing file is Ok(None).
        let missing = dir.0.join("does-not-exist.snap");
        assert!(load_snapshot(&missing).unwrap().is_none());
    }

    #[test]
    fn value_escaping_edge_cases_round_trip() {
        let mut db = Db::new(demo_configuration());
        let strings = [
            "",
            "plain",
            "new\nline",
            "carriage\rreturn",
            "tab\there",
            "quote\"here",
            "back\\slash \\n not newline",
            "mixed\r\n\t\"\\",
            "юникод 😀 日本語",
            "control\u{0}\u{1}\u{1f}\u{7f}end",
            "looks like a record\nend\t42\n",
        ];
        for (i, s) in strings.iter().enumerate() {
            db.constants
                .insert(format!("k{i}\t\"\\\n"), Value::String((*s).to_string()));
        }
        db.constants.insert(
            "numbers".into(),
            Value::Array(vec![
                Value::Number(f64::MIN_POSITIVE),
                Value::Number(f64::MAX),
                Value::Number(-0.0),
                Value::Number(0.0),
                Value::Number(1.0 / 3.0),
                Value::Number(-123456789.987654),
                Value::Number(1e-320),
            ]),
        );

        let snapshot = snapshot_data(&db).unwrap();
        let mut restored = Db::new(demo_configuration());
        apply_snapshot(&mut restored, &snapshot).unwrap();
        assert_eq!(restored.constants, db.constants);
        for (i, s) in strings.iter().enumerate() {
            let key = format!("k{i}\t\"\\\n");
            assert_eq!(
                restored.constants.get(&key),
                Some(&Value::String((*s).to_string()))
            );
        }
        // -0.0 bit pattern preserved.
        let Value::Array(nums) = &restored.constants["numbers"] else {
            panic!("expected array");
        };
        match &nums[2] {
            Value::Number(n) => assert!(n.is_sign_negative() && *n == 0.0),
            other => panic!("unexpected {:?}", other),
        }
    }

    #[test]
    fn crlf_snapshot_text_is_accepted() {
        let db = sample_db();
        let snapshot = snapshot_data(&db).unwrap();
        let crlf = snapshot.replace('\n', "\r\n");
        let mut restored = Db::new(demo_configuration());
        apply_snapshot(&mut restored, &crlf).unwrap();
        assert_eq!(snapshot_data(&restored).unwrap(), snapshot);
    }

    #[test]
    fn session_api_snapshot_round_trip() {
        use crate::api::Session;

        let mut source = Session::new();
        source.seed_gui_demo();
        let snapshot = source.data_snapshot().unwrap();

        let mut target = Session::new();
        target.load_data_snapshot(&snapshot).unwrap();
        assert_eq!(target.data_snapshot().unwrap(), snapshot);
        assert_eq!(target.db.catalog_items("Номенклатура").len(), 2);
        assert_eq!(target.db.documents("Заказы").len(), 2);

        let dir = TempDir::new("api");
        let path = dir.0.join("sub").join("session.snap");
        target.save_data_snapshot(&path).unwrap();

        let mut loaded = Session::new();
        assert!(loaded.load_data_snapshot_file(&path).unwrap());
        assert_eq!(loaded.data_snapshot().unwrap(), snapshot);

        let missing = dir.0.join("missing.snap");
        assert!(!loaded.load_data_snapshot_file(&missing).unwrap());
        assert_eq!(loaded.data_snapshot().unwrap(), snapshot);
    }

    fn sample_raw_store() -> crate::core::raw_store::RawTableStore {
        use crate::core::raw_store::{RawTable, RawTableStore, RawValue};
        let mut store = RawTableStore::new();
        store.insert(RawTable {
            name: "Reference53".into(),
            schema_name: "Reference53".into(),
            kind: "N".into(),
            owner: String::new(),
            fields: vec!["ID".into(), "Code".into()],
            field_types: vec![
                vec!["R->Reference53".into()],
                vec!["S".into()],
            ],
            rows: vec![vec![
                RawValue::Guid([7; 16]),
                RawValue::String("777".into()),
            ]],
            prefixes: Vec::new(),
        });
        store
    }

    #[test]
    fn snapshots_ignore_raw_tables_and_apply_snapshot_preserves_them() {
        use crate::core::raw_store::RawValue;

        let source = sample_db();
        let text = snapshot_data(&source).unwrap();

        // A Db with raw tables serializes exactly like one without them: raw
        // tables are part of the source dump, not of the data snapshot.
        let mut source_with_raw = sample_db();
        source_with_raw.set_raw_tables(sample_raw_store());
        assert_eq!(snapshot_data(&source_with_raw).unwrap(), text);

        // Applying a snapshot replaces the enterprise data but keeps the raw
        // tables attached to the database.
        let mut target = Db::new(demo_configuration());
        target.set_raw_tables(sample_raw_store());
        apply_snapshot(&mut target, &text).unwrap();
        assert_eq!(snapshot_data(&target).unwrap(), text);
        let raw = target.raw_table("Reference53").expect("raw preserved");
        assert_eq!(raw.row_count(), 1);
        assert_eq!(
            raw.field_value(0, "Code"),
            Some(&RawValue::String("777".into()))
        );

        // A failed apply leaves the raw tables untouched too.
        let err = apply_snapshot(&mut target, "not a snapshot").unwrap_err();
        assert!(!err.is_empty());
        assert!(target.raw_table("Reference53").is_some());
    }

    #[test]
    fn snapshot_round_trips_session_parameters_and_rls_templates() {
        use crate::meta::rights::RlsTemplate;

        let mut source = sample_db();
        assert!(!snapshot_data(&source).unwrap().contains("rls_template"));
        source.set_session_parameter("&Код", Value::String("002".into()));
        source.set_session_parameter("Флаг", Value::Bool(true));
        let template = RlsTemplate::from_signature(
            "ДляОбъекта(ПолеОбъекта)",
            "#Если &Флаг #Тогда\n\tГДЕ #ПолеОбъекта = &Код #Иначе ГДЕ ЛОЖЬ #КонецЕсли",
        );
        source.set_rls_templates([template.clone()]);
        let text = snapshot_data(&source).unwrap();
        assert!(text.contains("session_parameter"));
        assert!(text.contains("rls_template"));

        let mut target = Db::new(demo_configuration());
        apply_snapshot(&mut target, &text).unwrap();
        assert_eq!(
            target.session_parameter("код"),
            Some(Value::String("002".into()))
        );
        assert_eq!(target.session_parameter("Флаг"), Some(Value::Bool(true)));
        assert_eq!(target.rls_templates(), &[template.clone()]);
        assert_eq!(snapshot_data(&target).unwrap(), text);

        // An older snapshot without runtime-state records preserves the
        // target's existing session parameters/templates.
        let plain = snapshot_data(&sample_db()).unwrap();
        assert!(!plain.contains("session_parameter"));
        assert!(!plain.contains("rls_template"));
        apply_snapshot(&mut target, &plain).unwrap();
        assert_eq!(
            target.session_parameter("Код"),
            Some(Value::String("002".into()))
        );
        assert_eq!(target.rls_templates(), &[template]);
        assert_eq!(snapshot_data(&target).unwrap(), text);
    }

    #[test]
    fn snapshot_round_trips_remaining_object_kinds_and_is_backward_compatible() {
        let mut source = sample_db();
        source.chart_of_accounts.insert(
            "ChartA".into(),
            vec![ObjectItem {
                code: "01".into(),
                description: "Main".into(),
                marked: false,
                attrs: RowMap::from([("Flag".into(), Value::Bool(true))]),
                tabular: RowMap::new(),
            }],
        );
        source.chart_of_characteristic_types.insert(
            "CharA".into(),
            vec![ObjectItem {
                code: "C1".into(),
                description: "Char".into(),
                marked: true,
                attrs: RowMap::new(),
                tabular: RowMap::from([(
                    "Lines".into(),
                    vec![RowMap::from([("Note".into(), Value::String("x".into()))])],
                )]),
            }],
        );
        source.chart_of_calculation_types.insert(
            "CalcChart".into(),
            vec![ObjectItem {
                code: "K1".into(),
                description: "Kind".into(),
                marked: false,
                attrs: RowMap::new(),
                tabular: RowMap::new(),
            }],
        );
        source.exchange_plans.insert(
            "PlanA".into(),
            vec![ObjectItem {
                code: "N1".into(),
                description: "Node".into(),
                marked: false,
                attrs: RowMap::from([("Link".into(), Value::String("l".into()))]),
                tabular: RowMap::new(),
            }],
        );
        source.filter_criteria.insert(
            "FilterA".into(),
            vec![ObjectItem {
                code: "F1".into(),
                description: "Filter".into(),
                marked: true,
                attrs: RowMap::new(),
                tabular: RowMap::new(),
            }],
        );
        source.calculation_registers.insert(
            "CalcReg".into(),
            vec![CalculationRecord {
                recorder: Some(Ref::new("Doc", "1")),
                line_no: 1,
                period: Some("10.01.2026 12:00:00".into()),
                calc_kind: Value::Ref(Ref::new("CalcChart", "K1")),
                active: true,
                storno: false,
                action_period: Some("01.01.2026 00:00:00".into()),
                action_period_from: Some("10.01.2026 00:00:00".into()),
                action_period_till: Some("31.01.2026 00:00:00".into()),
                base_period_from: None,
                base_period_till: None,
                dims: RowMap::from([("Org".into(), Value::Ref(Ref::new("Org", "O1")))]),
                resources: RowMap::from([("Amount".into(), Value::Number(10.5))]),
            }],
        );
        source.sequences.insert(
            "SeqA".into(),
            vec![SequenceBoundary {
                period: Some("01.02.2026 9:00:00".into()),
                recorder: None,
                dims: RowMap::from([("Org".into(), Value::String("OrgA".into()))]),
                resources: RowMap::from([("Val".into(), Value::Number(2.5))]),
            }],
        );
        let text = snapshot_data(&source).unwrap();
        for tag in [
            "chart_of_accounts",
            "chart_of_account_item",
            "chart_of_characteristic_types",
            "chart_of_characteristic_type_item",
            "chart_of_calculation_types",
            "chart_of_calculation_type_item",
            "exchange_plans",
            "exchange_plan_item",
            "filter_criteria",
            "filter_criterion_item",
            "calculation_register",
            "calculation_record",
            "sequence",
            "sequence_boundary",
        ] {
            assert!(text.contains(tag), "snapshot missing tag {}", tag);
        }
        let mut target = Db::new(demo_configuration());
        apply_snapshot(&mut target, &text).unwrap();
        assert_eq!(target.chart_of_accounts, source.chart_of_accounts);
        assert_eq!(
            target.chart_of_characteristic_types,
            source.chart_of_characteristic_types
        );
        assert_eq!(
            target.chart_of_calculation_types,
            source.chart_of_calculation_types
        );
        assert_eq!(target.exchange_plans, source.exchange_plans);
        assert_eq!(target.filter_criteria, source.filter_criteria);
        assert_eq!(
            target.calculation_registers,
            source.calculation_registers
        );
        assert_eq!(target.sequences, source.sequences);
        assert_eq!(snapshot_data(&target).unwrap(), text);

        // Old snapshots have none of the new records: they still load and
        // reset the new typed stores to empty.
        let plain = snapshot_data(&sample_db()).unwrap();
        assert!(!plain.contains("chart_of_account_item"));
        assert!(!plain.contains("calculation_record"));
        assert!(!plain.contains("sequence_boundary"));
        apply_snapshot(&mut target, &plain).unwrap();
        assert!(target.chart_of_accounts.is_empty());
        assert!(target.chart_of_characteristic_types.is_empty());
        assert!(target.chart_of_calculation_types.is_empty());
        assert!(target.exchange_plans.is_empty());
        assert!(target.filter_criteria.is_empty());
        assert!(target.calculation_registers.is_empty());
        assert!(target.sequences.is_empty());
    }

    #[test]
    fn streaming_writer_matches_snapshot_data_and_reader_round_trips() {
        let db = sample_db();
        let expected = snapshot_data(&db).unwrap();

        let mut bytes = Vec::new();
        write_data_snapshot(&db, &mut bytes).unwrap();
        assert_eq!(String::from_utf8(bytes.clone()).unwrap(), expected);

        // Same path as save_snapshot: a BufWriter in front of the sink.
        let mut buffered = std::io::BufWriter::new(Vec::new());
        write_data_snapshot(&db, &mut buffered).unwrap();
        assert_eq!(buffered.into_inner().unwrap(), bytes);

        let mut restored = Db::new(demo_configuration());
        read_data_snapshot(std::io::Cursor::new(&bytes), &mut restored).unwrap();
        assert_eq!(snapshot_data(&restored).unwrap(), expected);

        // Tiny BufReader chunks split lines and escapes at arbitrary boundaries.
        let tiny = std::io::BufReader::with_capacity(7, bytes.as_slice());
        let mut restored2 = Db::new(demo_configuration());
        read_data_snapshot(tiny, &mut restored2).unwrap();
        assert_eq!(snapshot_data(&restored2).unwrap(), expected);

        // Missing snapshot file reports Ok(false) without touching the db.
        let dir = TempDir::new("stream-missing");
        let baseline = snapshot_data(&restored2).unwrap();
        assert!(!load_snapshot_into(&dir.0.join("missing.snap"), &mut restored2).unwrap());
        assert_eq!(snapshot_data(&restored2).unwrap(), baseline);
    }

    #[test]
    fn streaming_empty_db_crlf_and_unterminated_last_line() {
        let empty = Db::new(demo_configuration());
        let empty_text = snapshot_data(&empty).unwrap();
        let mut bytes = Vec::new();
        write_data_snapshot(&empty, &mut bytes).unwrap();
        assert_eq!(String::from_utf8(bytes).unwrap(), empty_text);

        let mut restored = Db::new(demo_configuration());
        read_data_snapshot(std::io::Cursor::new(empty_text.as_bytes()), &mut restored).unwrap();
        assert_eq!(snapshot_data(&restored).unwrap(), empty_text);

        let source = sample_db();
        let text = snapshot_data(&source).unwrap();
        let crlf = text.replace('\n', "\r\n");
        let crlf_no_final = crlf.trim_end_matches("\r\n").to_string();
        for variant in [crlf, crlf_no_final] {
            let mut target = Db::new(demo_configuration());
            read_data_snapshot(std::io::Cursor::new(variant.into_bytes()), &mut target).unwrap();
            assert_eq!(snapshot_data(&target).unwrap(), text);
        }

        // Empty input is rejected clearly and leaves the db unchanged.
        let mut target = Db::new(demo_configuration());
        let err = read_data_snapshot(std::io::Cursor::new(Vec::<u8>::new()), &mut target).unwrap_err();
        assert!(err.contains("empty snapshot"), "{}", err);
        assert_eq!(snapshot_data(&target).unwrap(), empty_text);
    }

    #[test]
    fn streaming_reader_rejects_corrupt_input_atomically() {
        let valid = snapshot_data(&sample_db()).unwrap();
        let lines: Vec<String> = valid.lines().map(str::to_string).collect();
        let end_pos = lines.len() - 1;
        assert!(lines[end_pos].starts_with("end\t"));

        let truncated = lines[..end_pos].join("\n");
        let wrong_count = {
            let mut l = lines.clone();
            l[end_pos] = "end\t999".to_string();
            l.join("\n")
        };
        let trailing = format!("{}\nextra\tdata\n", valid);
        let bad_header = valid.replace(DATA_SNAPSHOT_HEADER, "remove1c-data-snapshot 2");
        let bad_utf8 = {
            let mut bytes = valid.clone().into_bytes();
            bytes.extend_from_slice(&[b'\n', 0xff, 0xfe, b'\n']);
            bytes
        };
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("truncated", truncated.into_bytes()),
            ("wrong end count", wrong_count.into_bytes()),
            ("trailing after end", trailing.into_bytes()),
            ("bad header", bad_header.into_bytes()),
            ("invalid utf8", bad_utf8),
        ];

        let mut target = Db::new(demo_configuration());
        target.constants.insert("keep".into(), Value::Number(7.0));
        let baseline = snapshot_data(&target).unwrap();
        for (label, bytes) in cases {
            let err = read_data_snapshot(std::io::Cursor::new(bytes), &mut target)
                .expect_err(&format!("{} should be rejected", label));
            assert!(!err.is_empty(), "{}: empty error", label);
            assert_eq!(
                snapshot_data(&target).unwrap(),
                baseline,
                "{}: db changed after failed streaming apply",
                label
            );
        }

        // A single over-long line is rejected before unbounded buffering.
        let too_long =
            "remove1c-data-snapshot 1\nthis-line-is-definitely-longer-than-limit\nend\t1\n";
        let limit = DATA_SNAPSHOT_HEADER.len() + 1;
        let err = match parse_snapshot_stream_limited(std::io::Cursor::new(too_long), limit) {
            Ok(_) => panic!("over-long line should be rejected"),
            Err(e) => e,
        };
        assert!(err.contains("line 2"), "{}", err);
        assert!(err.contains("byte limit"), "{}", err);
    }

    #[test]
    fn atomic_save_failure_leaves_no_temp_files() {
        // Serialization failure mid-stream: temp is removed and no target exists.
        let mut db = Db::new(demo_configuration());
        db.constants.insert("bad".into(), Value::Query(1));
        let dir = TempDir::new("atomic-fail");
        let path = dir.0.join("data.snap");
        let err = save_snapshot(&db, &path).unwrap_err();
        assert!(err.contains("Query"), "{}", err);
        assert!(!path.exists());
        let entries: Vec<String> = std::fs::read_dir(&dir.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(entries.is_empty(), "leftover files: {:?}", entries);

        // Rename failure (target is a directory) also removes the temp file.
        let valid = sample_db();
        let target_dir = dir.0.join("target-is-dir");
        std::fs::create_dir(&target_dir).unwrap();
        let err = save_snapshot(&valid, &target_dir).unwrap_err();
        assert!(!err.is_empty());
        assert!(target_dir.is_dir());
        let entries: Vec<String> = std::fs::read_dir(&dir.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["target-is-dir".to_string()]);
    }

    struct LimitedWriter {
        remaining: usize,
    }

    impl std::io::Write for LimitedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.remaining == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "disk full",
                ));
            }
            let n = buf.len().min(self.remaining);
            self.remaining -= n;
            Ok(n)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn streaming_writer_propagates_io_errors() {
        let db = sample_db();
        let mut writer = LimitedWriter { remaining: 64 };
        let err = write_data_snapshot(&db, &mut writer).unwrap_err();
        assert!(err.contains("writing data snapshot"), "{}", err);
        assert!(err.contains("disk full"), "{}", err);
    }

    #[test]
    fn older_snapshot_without_optional_fields_loads() {
        // Early-format snapshot: no optional movement record_kind field, no
        // session_parameter/rls_template records, none of the newer stores.
        let text = concat!(
            "remove1c-data-snapshot 1\n",
            "session_user\tOldUser\n",
            "session_date\t20200102030405\n",
            "catalog\tТовары\n",
            "catalog_item\tТовары\t0001\tСтарый товар\t0\t0\t0\n",
            "register\tОстатки\n",
            "movement\tОстатки\tДокумент\t0001\t0\t0\n",
            "end\t6\n",
        );
        let mut db = Db::new(demo_configuration());
        read_data_snapshot(std::io::Cursor::new(text.as_bytes()), &mut db).unwrap();
        assert_eq!(db.session_user(), "OldUser");
        assert_eq!(db.session_date(), "20200102030405");
        let items = db.catalog_items("Товары");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].code, "0001");
        assert_eq!(items[0].description, "Старый товар");
        assert!(!items[0].marked);
        let movements = db.register_movements("Остатки");
        assert_eq!(movements.len(), 1);
        assert_eq!(movements[0].record_kind, 0.0);
        assert_eq!(movements[0].registrar, Ref::new("Документ", "0001"));

        // The string parser accepts the same legacy text.
        let mut db2 = Db::new(demo_configuration());
        apply_snapshot(&mut db2, text).unwrap();
        assert_eq!(snapshot_data(&db2).unwrap(), snapshot_data(&db).unwrap());
    }

    #[test]
    fn session_load_snapshot_file_streams_and_is_atomic() {
        use crate::api::Session;

        let mut source = Session::new();
        source.seed_gui_demo();
        let snapshot = source.data_snapshot().unwrap();
        let dir = TempDir::new("session-stream");
        let path = dir.0.join("data.snapshot");
        source.save_data_snapshot(&path).unwrap();

        let mut target = Session::new();
        assert!(target.load_data_snapshot_file(&path).unwrap());
        assert_eq!(target.data_snapshot().unwrap(), snapshot);

        // Corrupt/truncated file: clear error and target unchanged.
        let corrupt_path = dir.0.join("corrupt.snapshot");
        std::fs::write(&corrupt_path, &snapshot.as_bytes()[..snapshot.len() / 2]).unwrap();
        let before = target.data_snapshot().unwrap();
        let err = target.load_data_snapshot_file(&corrupt_path).unwrap_err();
        assert!(!err.is_empty());
        assert_eq!(target.data_snapshot().unwrap(), before);
    }
}
