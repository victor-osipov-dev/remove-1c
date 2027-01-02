//! First slice of the `1Cv8.1CD` metadata loader.
//!
//! Findings verified on `InfoBaseClone/1Cv8.1CD` (8.3.8.0, 8192-byte pages):
//!
//! * `DBSCHEMA` (`SERIALIZEDDATA`, binary blob) is plain UTF-8 with a BOM and
//!   uses 1C's internal JSON-like serialization (lists in `{}`, quoted strings,
//!   decimal integers, unquoted GUID atoms, `#base64:` atoms). It describes the
//!   *database table schema* rather than the human-readable configuration tree:
//!   table `Reference53` -> physical `_Reference53`, `Document56` -> `_Document56`,
//!   subtables `VT57` -> `_Document56_VT57`, fields with types (`S`,`N`,`B`,`L`,
//!   `T`,`V`,`R`,`E`), indexes and table category (`S` system / `R` reference).
//! * `PARAMS` is a file store (FILENAME, dates, size, BINARYDATA blob, PARTNO).
//!   Plain values (`locale.inf`, `ibparams.inf`, `siVersions`, ...) are UTF-8 BOM
//!   + the same V8 serialization. Other values (`DBNames`, `*.si`, `*.ui`) are
//!   raw DEFLATE (RFC 1951, no zlib/gzip header) or base64 text.
//! * `CONFIG` rows are files named by GUID / `GUID.0` / `root` / `version` /
//!   `versions`; their blobs are raw DEFLATE too. Inflating them yields the
//!   configuration metadata (`root` -> `{2,<config GUID>,}` and object records
//!   with names such as `Номенклатура`, `Заказы`, their attributes and forms).
//!
//! Slice 2: [`crate::storage::deflate::inflate_raw`] decodes the raw DEFLATE
//! payloads. `PARAMS` DBNames and `*.si` name maps are parsed into
//! [`DatabaseInfo`], and `CONFIG` metadata files are decoded into a real
//! [`Configuration`] via [`load_configuration`].
//!
//! Confirmed on the real infobase:
//! * `PARAMS/DBNames` inflates to `{63,{62,{guid,name,id},...}}` mapping table
//!   ids (`Reference`+53 -> `Reference53`, `Document`+56 -> `Document56`,
//!   `VT`+57 -> `VT57`, `LineNo`+58, `Fld`+59..63).
//! * The `.si` mapping blob (discovered by content, not hardcoded) maps
//!   `Catalog.Номенклатура` -> `Reference53`/53 and `Document.Заказы` ->
//!   `Document56`/56 with object and reference-type GUIDs.
//! * `CONFIG` metadata files are UTF-8 BOM + V8 serialization after raw
//!   DEFLATE. Object metadata files contain a name descriptor
//!   `{3,{1,0,<object guid>},"Name",{1,"ru","Synonym"},"",...}`, nested
//!   attribute descriptors `{2,<name desc>,{"Pattern",<type>}}` and tabular
//!   section headers `{11,guids...,<name desc>,...}`. Form metadata files are
//!   `{1,{0,{13,<name desc>,...}}}`.
//!
//! Real accounting configuration (`AccBase/1Cv8.1CD`): CONFIG holds 35 864+
//! V8 files. Plain `<guid>` streams are metadata elements; `<guid>.0` is the
//! element's main resource (form layout for forms, a `MOXCEL` spreadsheet
//! template for many objects), `<guid>.1` help/HTML, `<guid>.1c` a value-table
//! descriptor. Form metadata is `{1,{0,{12,{1,{0,0,guid},"Имя",{1,"ru","Синоним"},
//! ...}},0,...},0}` (tag 12 instead of the demo's 13). Managed-form layouts start
//! with tag 3: `{3,[root item],"#Область ...",[attributes],...}` where the root
//! item is a single nested record (tag 49) rather than a list of items.
//!
//! Modeled/unresolved decisions: form kind is inferred from the form name
//! (`ФормаСписка` -> List, `Выбора` -> Choice, else Item); configuration
//! version uses the numeric value from the CONFIG `version` file; document
//! number length is taken from DBSCHEMA's `Number` field when present.
//! Document `posting`/`number_auto` are decoded from the document metadata
//! header (`h[19]` Posting Allow/Deny, `h[15]` Autonumbering; verified via
//! 1C configurator XML dumps, see [`crate::meta::config_headers::DocumentHeader`]).
//! Common forms are decoded from CONFIG metadata class 4 (`CommonFormDef`,
//! exposed through [`Configuration::common_forms`]); class 4 also carries web
//! services (`{1,[4,"http://...",...]}`) which are rejected by the decoder,
//! and class 13 is object-form metadata, not a common form. Kinds without an
//! [`ObjectKind`] variant are reported by [`unmodeled_object_kinds`]
//! and [`db_name_prefixes`] instead of being forced into the model.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use crate::meta::config_headers::{
    collect_all_named_descs, collect_guid_tokens, find_named_desc, is_guid_token, named_desc,
    value_token, CatalogHeader, Class2Header, CommonFormHeader, CommonFormKind, DocumentHeader,
    NamedDesc, ObjectHeader, RoleRightsFile, SequenceHeader,
};
use crate::meta::{
    kind_extras_key, Attribute, AttributeRole, CommonFormDef, CommonModule, Configuration,
    ConfigurationRlsTemplate, DcsTemplateDef, FormKind, FormMeta, FunctionalOptionStorage,
    MetaCommand, MetaTemplate,
    MetadataObject, MetadataRef, ObjectExtras, ObjectKind, COMMON_FORMS_EXTRAS_KEY,
    COMMON_TEMPLATES_EXTRAS_KEY, COMPILED_COMMON_MODULES_EXTRAS_KEY, FORM_TYPE_GUIDS_EXTRAS_KEY,
    FUNCTIONAL_OPTION_STORAGE_EXTRAS_KEY, RLS_TEMPLATES_EXTRAS_KEY,
    PrintTemplateDef, RoleRights, Subsystem, TabularSection, TypeDef,
};
use crate::storage::cf::CfFile;
use crate::storage::deflate::inflate_raw;
use crate::storage::dt::DtValue;
use crate::storage::{Cd1BlobRef, Cd1File, Cd1Row, Cd1Table, Cd1Value, DateTime};

// W28-4: compiled module `image` parser/disassembler/evaluator lives in
// `compiled.rs`; it is declared here (instead of `meta/mod.rs`, owned by a
// parallel wave task) and its public items are re-exported from this loader.
#[path = "compiled.rs"]
mod compiled;
pub use compiled::{
    opcode_name, CompiledCommand, CompiledConst, CompiledEvalError, CompiledHost, CompiledInfo,
    CompiledModule, CompiledModuleCounts, CompiledProc, CompiledValue, CompiledVar, CompiledVm,
};

/// Stream table rows through the paged 1CD reader; the callback gets the row
/// index and a borrowed reusable row buffer. Callback errors (`String`) are
/// returned verbatim, reader errors are stringified.
fn visit_rows_checked<F>(file: &Cd1File, table: &Cd1Table, mut f: F) -> Result<(), String>
where
    F: FnMut(usize, &Cd1Row) -> Result<(), String>,
{
    let mut error: Option<String> = None;
    let mut index = 0usize;
    let res = file.visit_rows(table, |row| {
        let current = index;
        index += 1;
        if let Err(e) = f(current, row) {
            error = Some(e);
            return Err(crate::storage::cd1::Cd1Error::BadValue("row visitor aborted".into()));
        }
        Ok(())
    });
    if let Some(e) = error {
        return Err(e);
    }
    res.map_err(|e| e.to_string())
}

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

/// A value in 1C's internal JSON-like serialization.
#[derive(Debug, Clone, PartialEq)]
pub enum V8Value {
    Str(String),
    Num(f64),
    Bool(bool),
    /// Bare token: unquoted GUIDs and `#base64:` payloads observed in real data.
    Atom(String),
    List(Vec<V8Value>),
}

impl V8Value {
    pub fn as_list(&self) -> Option<&[V8Value]> {
        match self {
            V8Value::List(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            V8Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_atom(&self) -> Option<&str> {
        match self {
            V8Value::Atom(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            V8Value::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            V8Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// Parse 1C's internal JSON-like text (BOM optional).
pub fn parse_v8_json(text: &str) -> Result<V8Value, String> {
    let text = strip_bom(text);
    let mut parser = V8Parser {
        text,
        pos: 0,
        depth: 0,
    };
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.text.len() {
        return Err(format!(
            "trailing data after V8 value at byte {}",
            parser.pos
        ));
    }
    Ok(value)
}

struct V8Parser<'a> {
    text: &'a str,
    pos: usize,
    depth: usize,
}

const MAX_DEPTH: usize = 256;

impl<'a> V8Parser<'a> {
    fn bytes(&self) -> &'a [u8] {
        self.text.as_bytes()
    }

    fn skip_ws(&mut self) {
        while self.pos < self.text.len() {
            match self.bytes()[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes().get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<V8Value, String> {
        self.skip_ws();
        match self.peek() {
            None => Err("unexpected end of V8 text".to_string()),
            Some(b'{') => self.parse_list(),
            Some(b'"') => self.parse_string(),
            Some(b'#') if self.text[self.pos..].starts_with("#base64:") => {
                self.parse_base64_atom()
            }
            Some(_) => self.parse_atom(),
        }
    }

    fn parse_list(&mut self) -> Result<V8Value, String> {
        self.pos += 1; // '{'
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(format!("V8 list nesting too deep at byte {}", self.pos));
        }
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(V8Value::List(items));
        }
        loop {
            self.skip_ws();
            // V8 text may omit an element between commas (for example
            // `{0,0,0,0},0,,60,` in real MXL style tables). Keep the position
            // with an empty atom so later indices stay aligned.
            if self.peek() == Some(b',') {
                items.push(V8Value::Atom(String::new()));
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(V8Value::List(items));
                }
                continue;
            }
            if self.peek() == Some(b'}') {
                self.pos += 1;
                self.depth -= 1;
                return Ok(V8Value::List(items));
            }
            let value = self.parse_value()?;
            items.push(value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        self.pos += 1;
                        self.depth -= 1;
                        return Ok(V8Value::List(items));
                    }
                }
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(V8Value::List(items));
                }
                Some(c) => {
                    return Err(format!(
                        "expected ',' or '}}' in V8 list at byte {} (got {:?})",
                        self.pos, c as char
                    ))
                }
                None => return Err("unterminated V8 list".to_string()),
            }
        }
    }

    fn parse_string(&mut self) -> Result<V8Value, String> {
        self.pos += 1; // opening '"'
        let bytes = self.bytes();
        let content_start = self.pos;
        let mut out: Option<String> = None;
        let mut chunk_start = content_start;
        loop {
            let rest = &bytes[self.pos..];
            let Some(rel) = rest.iter().position(|&b| b == b'"') else {
                return Err("unterminated V8 string".to_string());
            };
            let quote = self.pos + rel;
            if quote + 1 < bytes.len() && bytes[quote + 1] == b'"' {
                let buffer = out.get_or_insert_with(|| {
                    String::with_capacity(quote - chunk_start + 16)
                });
                buffer.push_str(&self.text[chunk_start..quote]);
                buffer.push('"');
                self.pos = quote + 2;
                chunk_start = self.pos;
                continue;
            }
            let value = match out {
                Some(mut buffer) => {
                    buffer.push_str(&self.text[chunk_start..quote]);
                    buffer
                }
                None => self.text[chunk_start..quote].to_string(),
            };
            self.pos = quote + 1;
            return Ok(V8Value::Str(value));
        }
    }

    fn parse_base64_atom(&mut self) -> Result<V8Value, String> {
        self.pos += "#base64:".len();
        let bytes = self.bytes();
        let payload_start = self.pos;
        let mut has_ws = false;
        while self.pos < bytes.len() {
            let b = bytes[self.pos];
            if b == b',' || b == b'}' {
                break;
            }
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                has_ws = true;
            }
            self.pos += 1;
        }
        let mut out = String::with_capacity(8 + self.pos - payload_start);
        out.push_str("#base64:");
        if !has_ws {
            out.push_str(&self.text[payload_start..self.pos]);
        } else {
            // Preserve the original byte-to-char behaviour for odd payloads.
            for &b in &bytes[payload_start..self.pos] {
                if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    out.push(b as char);
                }
            }
        }
        Ok(V8Value::Atom(out))
    }

    fn parse_atom(&mut self) -> Result<V8Value, String> {
        let bytes = self.bytes();
        let start = self.pos;
        while self.pos < bytes.len() {
            match bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' | b'{' | b'}' | b',' => break,
                _ => self.pos += 1,
            }
        }
        if self.pos == start {
            return Err(format!(
                "unexpected character {:?} at byte {}",
                bytes.get(self.pos).copied().unwrap_or(0) as char, self.pos
            ));
        }
        let token = &self.text[start..self.pos];
        match token {
            "true" => Ok(V8Value::Bool(true)),
            "false" => Ok(V8Value::Bool(false)),
            _ => {
                let token_bytes = token.as_bytes();
                let (negative, digits) = match token_bytes.first() {
                    Some(b'-') => (true, &token_bytes[1..]),
                    _ => (false, token_bytes),
                };
                if !digits.is_empty()
                    && digits.len() <= 15
                    && digits.iter().all(|b| b.is_ascii_digit())
                {
                    let mut value = 0i64;
                    for &b in digits {
                        value = value * 10 + i64::from(b - b'0');
                    }
                    let number = if negative { -(value as f64) } else { value as f64 };
                    return Ok(V8Value::Num(number));
                }
                if is_number_literal(token) {
                    return token
                        .parse::<f64>()
                        .map(V8Value::Num)
                        .map_err(|_| format!("bad V8 number {:?}", token));
                }
                Ok(V8Value::Atom(token.to_string()))
            }
        }
    }
}

fn is_number_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && b[i] == b'-' {
        i += 1;
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == int_start {
        return false;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return false;
        }
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return false;
        }
    }
    i == b.len()
}

/// Parsed `DBSCHEMA` table schema (the database layout, not the configuration tree).
#[derive(Debug, Clone, PartialEq)]
pub struct DbSchema {
    pub version: i64,
    pub tables: Vec<SchemaTable>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SchemaTable {
    /// Schema name without the leading underscore (`Reference53`).
    pub name: String,
    /// `"N"` for a top-level table, `"I"` for an inline/sub-table (tabular section).
    pub kind: String,
    /// Numeric table id encoded in the name, e.g. `53` -> `_Reference53`; `0` for sub-tables.
    pub id: u32,
    /// Empty for top-level tables; owning table name for sub-tables (`Document56`).
    pub owner: String,
    pub fields: Vec<SchemaField>,
    pub sub_tables: Vec<SchemaTable>,
    pub indexes: Vec<SchemaIndex>,
    /// Table category observed in DBSCHEMA: `"S"` (system) or `"R"` (reference/data).
    pub category: String,
    /// Leading flag in the table tail (observed `1` for all real tables).
    pub flags: i64,
}

impl SchemaTable {
    /// Name of the physical 1CD table (`_Reference53`, `_Document56_VT57`).
    pub fn physical_name(&self) -> String {
        if self.kind == "I" && !self.owner.is_empty() {
            format!("_{}_{}", self.owner, self.name)
        } else {
            format!("_{}", self.name)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SchemaField {
    pub name: String,
    /// Raw field flag; in real data `1` matches the physical table's NULL flag.
    pub nullable: bool,
    pub types: Vec<SchemaType>,
    pub default_value: String,
    pub extra: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SchemaType {
    /// 1C type code: `S` string, `N` number, `B` bytes, `L` bool, `T` date/time,
    /// `V` version, `R` reference, `E` generic/entity reference.
    pub code: String,
    /// Second type element as stored (strings often have bit `0x8000_0000` set).
    pub size_raw: u32,
    /// `size_raw & 0x7fff_ffff` (matches physical column length: Code 9, Description 25).
    pub length: u32,
    /// Third element (decimal places for numeric fields).
    pub precision: u32,
    /// Target schema table for reference types (`Reference53`), else empty.
    pub ref_table: String,
    /// Fifth element of a reference type (observed 2 for table IDs, 3 for VT fields, 4 for generic).
    pub ref_kind: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SchemaIndex {
    pub name: String,
    pub unique: bool,
    pub fields: Vec<String>,
}

impl DbSchema {
    pub fn from_value(value: &V8Value) -> Result<DbSchema, String> {
        let top = expect_list(value, "DBSCHEMA root")?;
        if top.len() < 2 {
            return Err(format!(
                "DBSCHEMA root must have 2 elements, got {}",
                top.len()
            ));
        }
        let version = expect_i64(&top[0], "DBSCHEMA version")?;
        let body = expect_list(&top[1], "DBSCHEMA table list")?;
        if body.is_empty() {
            return Err("DBSCHEMA table list is empty".to_string());
        }
        let declared = expect_i64(&body[0], "DBSCHEMA table count")?;
        if declared < 0 {
            return Err(format!("negative DBSCHEMA table count {}", declared));
        }
        let mut tables = Vec::with_capacity(body.len().saturating_sub(1));
        for item in &body[1..] {
            tables.push(parse_schema_table(item)?);
        }
        if declared as usize != tables.len() {
            return Err(format!(
                "DBSCHEMA declares {} tables but contains {}",
                declared,
                tables.len()
            ));
        }
        Ok(DbSchema { version, tables })
    }

    pub fn table(&self, name: &str) -> Option<&SchemaTable> {
        self.tables.iter().find(|t| t.name == name)
    }

    pub fn all_tables<'a>(&'a self, out: &mut Vec<&'a SchemaTable>) {
        fn walk<'a>(table: &'a SchemaTable, out: &mut Vec<&'a SchemaTable>) {
            out.push(table);
            for sub in &table.sub_tables {
                walk(sub, out);
            }
        }
        for table in &self.tables {
            walk(table, out);
        }
    }
}

fn expect_list<'a>(v: &'a V8Value, ctx: &str) -> Result<&'a [V8Value], String> {
    v.as_list()
        .ok_or_else(|| format!("{}: expected list, got {:?}", ctx, v))
}

fn expect_str<'a>(v: &'a V8Value, ctx: &str) -> Result<&'a str, String> {
    v.as_str()
        .ok_or_else(|| format!("{}: expected string, got {:?}", ctx, v))
}

fn expect_i64(v: &V8Value, ctx: &str) -> Result<i64, String> {
    let n = v
        .as_f64()
        .ok_or_else(|| format!("{}: expected number, got {:?}", ctx, v))?;
    if !n.is_finite() || n.fract() != 0.0 || n < i64::MIN as f64 || n > i64::MAX as f64 {
        return Err(format!("{}: expected integer, got {}", ctx, n));
    }
    Ok(n as i64)
}

fn expect_u32(v: &V8Value, ctx: &str) -> Result<u32, String> {
    let n = expect_i64(v, ctx)?;
    if n < 0 || n > u32::MAX as i64 {
        return Err(format!("{}: out of u32 range: {}", ctx, n));
    }
    Ok(n as u32)
}

fn parse_counted_list<'a>(v: &'a V8Value, ctx: &str) -> Result<&'a [V8Value], String> {
    let list = expect_list(v, ctx)?;
    if list.is_empty() {
        return Err(format!("{}: empty counted list", ctx));
    }
    let declared = expect_i64(&list[0], ctx)?;
    if declared < 0 || declared as usize != list.len() - 1 {
        return Err(format!(
            "{}: declared count {} does not match {} items",
            ctx,
            declared,
            list.len() - 1
        ));
    }
    Ok(&list[1..])
}

fn parse_schema_table(value: &V8Value) -> Result<SchemaTable, String> {
    let list = expect_list(value, "schema table")?;
    if list.len() < 9 {
        return Err(format!(
            "schema table: expected at least 9 elements, got {}",
            list.len()
        ));
    }
    let name = expect_str(&list[0], "table name")?.to_string();
    let kind = expect_str(&list[1], "table kind")?.to_string();
    let id = expect_u32(&list[2], "table id")?;
    let owner = expect_str(&list[3], "table owner")?.to_string();

    let field_items = parse_counted_list(&list[4], "table fields")?;
    let mut fields = Vec::with_capacity(field_items.len());
    for f in field_items {
        fields.push(parse_schema_field(f)?);
    }

    let sub_items = parse_counted_list(&list[5], "table sub_tables")?;
    let mut sub_tables = Vec::with_capacity(sub_items.len());
    for st in sub_items {
        sub_tables.push(parse_schema_table(st)?);
    }

    let index_items = parse_counted_list(&list[6], "table indexes")?;
    let mut indexes = Vec::with_capacity(index_items.len());
    for ix in index_items {
        indexes.push(parse_schema_index(ix)?);
    }

    let flags = expect_i64(&list[7], "table flags")?;
    let category = expect_str(&list[8], "table category")?.to_string();

    Ok(SchemaTable {
        name,
        kind,
        id,
        owner,
        fields,
        sub_tables,
        indexes,
        category,
        flags,
    })
}

fn parse_schema_field(value: &V8Value) -> Result<SchemaField, String> {
    let list = expect_list(value, "schema field")?;
    if list.len() < 4 {
        return Err(format!(
            "schema field: expected at least 4 elements, got {}",
            list.len()
        ));
    }
    let name = expect_str(&list[0], "field name")?.to_string();
    let nullable = expect_i64(&list[1], "field flag")? != 0;
    let type_items = parse_counted_list(&list[2], "field types")?;
    let mut types = Vec::with_capacity(type_items.len());
    for ty in type_items {
        types.push(parse_schema_type(ty)?);
    }
    let default_value = expect_str(&list[3], "field default")?.to_string();
    let extra = list.get(4).and_then(|v| expect_i64(v, "field extra").ok()).unwrap_or(0);
    Ok(SchemaField {
        name,
        nullable,
        types,
        default_value,
        extra,
    })
}

fn parse_schema_type(value: &V8Value) -> Result<SchemaType, String> {
    let list = expect_list(value, "schema type")?;
    if list.len() < 4 {
        return Err(format!(
            "schema type: expected at least 4 elements, got {}",
            list.len()
        ));
    }
    let code = expect_str(&list[0], "type code")?.to_string();
    let size_raw = expect_u32(&list[1], "type size")?;
    let precision = expect_u32(&list[2], "type precision")?;
    let ref_table = expect_str(&list[3], "type ref table")?.to_string();
    let ref_kind = list.get(4).and_then(|v| expect_i64(v, "type ref kind").ok()).unwrap_or(0);
    Ok(SchemaType {
        code,
        size_raw,
        length: size_raw & 0x7fff_ffff,
        precision,
        ref_table,
        ref_kind,
    })
}

fn parse_schema_index(value: &V8Value) -> Result<SchemaIndex, String> {
    let list = expect_list(value, "schema index")?;
    if list.len() < 3 {
        return Err(format!(
            "schema index: expected at least 3 elements, got {}",
            list.len()
        ));
    }
    let name = expect_str(&list[0], "index name")?.to_string();
    let unique = expect_i64(&list[1], "index unique")? != 0;
    let field_items = parse_counted_list(&list[2], "index fields")?;
    let mut fields = Vec::with_capacity(field_items.len());
    for f in field_items {
        fields.push(expect_str(f, "index field")?.to_string());
    }
    Ok(SchemaIndex {
        name,
        unique,
        fields,
    })
}

/// Converts the `DBSchema` value of a `.dt` dump into the same [`V8Value`]
/// tree that the `DBSCHEMA` text of a `1Cv8.1CD` parses into, so
/// [`DbSchema::from_value`] can be reused.
///
/// The DT stream stores single-character codes as their ASCII numbers
/// (`78` for `"N"`, `83` for `"S"`, ...) and uses `0` instead of `""` for
/// absent owner/default/reference-table strings; those positions are
/// normalized here.
pub fn db_schema_from_dt(value: &DtValue) -> Result<DbSchema, String> {
    let converted = dt_to_v8(value);
    DbSchema::from_value(&normalize_schema_value(converted))
}

fn format_dt_guid(g: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(36);
    let ordered = [
        g[3], g[2], g[1], g[0], g[5], g[4], g[7], g[6], g[8], g[9], g[10], g[11], g[12], g[13],
        g[14], g[15],
    ];
    for (index, &byte) in ordered.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn dt_to_v8(value: &DtValue) -> V8Value {
    match value {
        DtValue::Num(n) => V8Value::Num(*n as f64),
        DtValue::Str(s) => V8Value::Str(s.clone()),
        DtValue::Bin(b) => V8Value::Str(String::from_utf8_lossy(b).into_owned()),
        DtValue::Guid(g) => V8Value::Atom(format_dt_guid(g)),
        DtValue::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(dt_to_v8(item));
            }
            V8Value::List(out)
        }
    }
}

/// Turns an ASCII code number into the one-character string used by V8 text.
fn schema_code(value: V8Value) -> V8Value {
    match value {
        V8Value::Num(n) if (32.0..=126.0).contains(&n) => {
            V8Value::Str(((n as u8) as char).to_string())
        }
        other => other,
    }
}

/// Keeps strings, maps numbers to their text (absent values are `0` -> `""`).
fn schema_text(value: V8Value) -> V8Value {
    match value {
        V8Value::Str(s) => V8Value::Str(s),
        V8Value::Num(n) if n == 0.0 => V8Value::Str(String::new()),
        V8Value::Num(n) => V8Value::Str(n.to_string()),
        other => other,
    }
}

fn map_counted(mut value: V8Value, f: impl Fn(V8Value) -> V8Value) -> V8Value {
    let V8Value::List(items) = &mut value else {
        return value;
    };
    for slot in items.iter_mut().skip(1) {
        let item = std::mem::replace(slot, V8Value::Num(0.0));
        *slot = f(item);
    }
    value
}

fn normalize_schema_value(value: V8Value) -> V8Value {
    let V8Value::List(items) = value else {
        return value;
    };
    if items.len() < 2 {
        return V8Value::List(items);
    }
    let mut iter = items.into_iter();
    let first = iter.next().unwrap();
    let second = iter.next().unwrap();
    V8Value::List(vec![first, map_counted(second, normalize_schema_table)])
}

fn normalize_schema_table(value: V8Value) -> V8Value {
    let V8Value::List(mut items) = value else {
        return value;
    };
    if items.len() > 8 {
        let old = std::mem::replace(&mut items[1], V8Value::Num(0.0));
        items[1] = schema_code(old);
        let old = std::mem::replace(&mut items[3], V8Value::Num(0.0));
        items[3] = schema_text(old);
        let old = std::mem::replace(&mut items[4], V8Value::Num(0.0));
        items[4] = map_counted(old, normalize_schema_field);
        let old = std::mem::replace(&mut items[5], V8Value::Num(0.0));
        items[5] = map_counted(old, normalize_schema_table);
        let old = std::mem::replace(&mut items[8], V8Value::Num(0.0));
        items[8] = schema_code(old);
    }
    V8Value::List(items)
}

fn normalize_schema_field(value: V8Value) -> V8Value {
    let V8Value::List(mut items) = value else {
        return value;
    };
    if items.len() > 3 {
        let old = std::mem::replace(&mut items[2], V8Value::Num(0.0));
        items[2] = map_counted(old, normalize_schema_type);
        let old = std::mem::replace(&mut items[3], V8Value::Num(0.0));
        items[3] = schema_text(old);
    }
    V8Value::List(items)
}

fn normalize_schema_type(value: V8Value) -> V8Value {
    let V8Value::List(mut items) = value else {
        return value;
    };
    if items.len() > 3 {
        let old = std::mem::replace(&mut items[0], V8Value::Num(0.0));
        items[0] = schema_code(old);
        let old = std::mem::replace(&mut items[3], V8Value::Num(0.0));
        items[3] = schema_text(old);
    }
    V8Value::List(items)
}

/// Read and decode the `DBSCHEMA` row blob into text (UTF-8 BOM stripped).
pub fn load_dbschema(file: &Cd1File) -> Result<String, String> {
    let table = file
        .table("DBSCHEMA")
        .ok_or_else(|| "DBSCHEMA table not found".to_string())?;
    let mut first: Option<Cd1Row> = None;
    visit_rows_checked(file, table, |_, row| {
        if !row.is_empty() && first.is_none() {
            first = Some(row.clone());
        }
        Ok(())
    })
    .map_err(|e| format!("DBSCHEMA rows: {}", e))?;
    let row = first.ok_or_else(|| "DBSCHEMA has no non-empty rows".to_string())?;
    let value = file
        .value(table, &row, "SERIALIZEDDATA")
        .map_err(|e| format!("DBSCHEMA.SERIALIZEDDATA: {}", e))?;
    let bytes = match file.resolve_blob(table, &value) {
        Some(Ok(b)) => b,
        Some(Err(e)) => return Err(format!("DBSCHEMA blob: {}", e)),
        None => {
            return Err(format!(
                "DBSCHEMA.SERIALIZEDDATA is not a blob: {:?}",
                value
            ))
        }
    };
    let text = String::from_utf8(bytes).map_err(|e| format!("DBSCHEMA is not UTF-8: {}", e))?;
    Ok(strip_bom(&text).to_string())
}

/// Parse `DBSCHEMA` text into the structured table schema.
pub fn parse_db_schema(text: &str) -> Result<DbSchema, String> {
    let value = parse_v8_json(text)?;
    DbSchema::from_value(&value)
}

/// Stored representation of a `PARAMS` (or `CONFIG`) payload.
#[derive(Debug, Clone, PartialEq)]
pub enum ParamPayload {
    /// Payload was UTF-8 V8 text (optionally BOM-prefixed) and parsed successfully.
    V8(V8Value),
    /// Payload was UTF-8 text but not V8 serialization (e.g. base64 `.ui` content).
    Text(String),
    /// Payload was not plain UTF-8 text. In real `PARAMS`/`CONFIG` blobs this is
    /// raw DEFLATE (RFC 1951) without zlib/gzip wrapper; inflate is TODO.
    Binary { bytes: usize },
}

fn classify_explicit_text_payload(bytes: &[u8]) -> Option<ParamPayload> {
    if bytes.starts_with(UTF8_BOM) {
        let s = String::from_utf8_lossy(&bytes[UTF8_BOM.len()..]);
        if s.trim_start().starts_with('{') {
            if let Ok(v) = parse_v8_json(&s) {
                return Some(ParamPayload::V8(v));
            }
        }
        return Some(ParamPayload::Text(s.into_owned()));
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        if s.trim_start().starts_with('{') {
            if let Ok(v) = parse_v8_json(s) {
                return Some(ParamPayload::V8(v));
            }
        }
    }
    None
}

fn classify_param_payload(bytes: &[u8]) -> ParamPayload {
    if let Some(payload) = classify_explicit_text_payload(bytes) {
        return payload;
    }
    if let Ok(inflated) = inflate_raw(bytes) {
        if let Some(payload) = classify_explicit_text_payload(&inflated) {
            return payload;
        }
        if let Ok(s) = String::from_utf8(inflated) {
            return ParamPayload::Text(s);
        }
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return ParamPayload::Text(s.to_string());
    }
    ParamPayload::Binary { bytes: bytes.len() }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DbParamInfo {
    pub filename: String,
    pub creation: Option<DateTime>,
    pub modified: Option<DateTime>,
    pub attributes: i64,
    pub data_size: u64,
    pub partno: i64,
    pub payload: ParamPayload,
}

/// One entry from `PARAMS/DBNames`: internal table/field name and numeric id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbNameEntry {
    pub guid: String,
    pub name: String,
    pub id: u32,
}

/// Parse the inflated `DBNames` payload: `{<outer>,{<count>,{guid,name,id},...}}`.
pub fn parse_db_names(value: &V8Value) -> Result<Vec<DbNameEntry>, String> {
    let top = expect_list(value, "DBNames root")?;
    if top.len() < 2 {
        return Err(format!(
            "DBNames root: expected at least 2 elements, got {}",
            top.len()
        ));
    }
    let body = expect_list(&top[1], "DBNames entries")?;
    if body.is_empty() {
        return Err("DBNames entries list is empty".to_string());
    }
    let declared = expect_i64(&body[0], "DBNames count")?;
    if declared < 0 || declared as usize != body.len() - 1 {
        return Err(format!(
            "DBNames: declared count {} does not match {} entries",
            declared,
            body.len() - 1
        ));
    }
    let mut out = Vec::with_capacity(body.len() - 1);
    for item in &body[1..] {
        let list = expect_list(item, "DBNames entry")?;
        if list.len() < 3 {
            return Err(format!(
                "DBNames entry: expected at least 3 elements, got {}",
                list.len()
            ));
        }
        let guid = value_token(&list[0])
            .ok_or_else(|| format!("DBNames entry guid: unexpected {:?}", list[0]))?
            .to_string();
        let name = expect_str(&list[1], "DBNames entry name")?.to_string();
        let id = expect_u32(&list[2], "DBNames entry id")?;
        out.push(DbNameEntry { guid, name, id });
    }
    Ok(out)
}

/// Human-readable object -> table mapping found in a PARAMS `*.si` payload:
/// `"Catalog.Номенклатура"` -> `Reference53` (id 53) and object/type GUIDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaObjectMapping {
    pub source_file: String,
    /// English metadata prefix, e.g. `Catalog` or `Document`.
    pub kind: String,
    /// Object name part after the dot, e.g. `Номенклатура`.
    pub name: String,
    /// Full canonical name, e.g. `Catalog.Номенклатура`.
    pub canonical_name: String,
    /// Localized display string from the mapping, e.g. `Справочник.Номенклатура`.
    pub display_name: String,
    pub object_guid: String,
    /// `DBSCHEMA` table name without underscore, e.g. `Reference53`.
    pub table_name: String,
    pub table_id: u32,
    /// Reference type GUID used by attribute `{"Pattern",{"#",<type_guid>}}`.
    pub type_guid: String,
}

impl MetaObjectMapping {
    pub fn object_kind(&self) -> Option<ObjectKind> {
        object_kind_from_prefix(&self.kind)
    }
}

fn object_kind_from_prefix(prefix: &str) -> Option<ObjectKind> {
    match prefix {
        "Catalog" => Some(ObjectKind::Catalog),
        "Document" => Some(ObjectKind::Document),
        "DocumentJournal" => Some(ObjectKind::DocumentJournal),
        "BusinessProcess" => Some(ObjectKind::BusinessProcess),
        "Task" => Some(ObjectKind::Task),
        "Enum" => Some(ObjectKind::Enumeration),
        "AccumulationRegister" => Some(ObjectKind::AccumulationRegister),
        "InformationRegister" => Some(ObjectKind::InformationRegister),
        "Report" => Some(ObjectKind::Report),
        "DataProcessor" => Some(ObjectKind::DataProcessor),
        "Constant" => Some(ObjectKind::Constant),
        "ChartOfAccounts" => Some(ObjectKind::ChartOfAccounts),
        "ChartOfCharacteristicTypes" => Some(ObjectKind::ChartOfCharacteristicTypes),
        "ChartOfCalculationTypes" => Some(ObjectKind::ChartOfCalculationTypes),
        "AccountingRegister" => Some(ObjectKind::AccountingRegister),
        "CalculationRegister" => Some(ObjectKind::CalculationRegister),
        "ExchangePlan" => Some(ObjectKind::ExchangePlan),
        "FilterCriterion" => Some(ObjectKind::FilterCriterion),
        "Sequence" => Some(ObjectKind::Sequence),
        "ExternalDataSource" => Some(ObjectKind::ExternalDataSource),
        _ => None,
    }
}

/// A metadata kind seen in a real infobase that [`ObjectKind`] cannot model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmodeledKind {
    pub kind: String,
    pub count: usize,
}

/// Count `.si` mapping kinds that have no [`ObjectKind`] variant.
///
/// The chart/register/exchange-plan/sequence/filter-criterion prefixes are now
/// modeled; this reports only truly unknown mapping kinds (if any).
pub fn unmodeled_object_kinds(mappings: &[MetaObjectMapping]) -> Vec<UnmodeledKind> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for mapping in mappings {
        if mapping.object_kind().is_some() {
            continue;
        }
        match counts.iter_mut().find(|(kind, _)| kind == &mapping.kind) {
            Some((_, count)) => *count += 1,
            None => counts.push((mapping.kind.clone(), 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    counts
        .into_iter()
        .map(|(kind, count)| UnmodeledKind { kind, count })
        .collect()
}

/// Group `DBNames` entries by the alphabetic prefix of the table name
/// (`Reference`, `Document`, `DocumentJournal`, `AccRg`, ...), ignoring the
/// zero GUID placeholder entries. Sorted by count descending, then name.
///
/// This is the raw physical view used to report kinds the metadata model does
/// not cover; auxiliary tables (`Fld`, `ByField`, `VT`, `LineNo`) are included.
pub fn db_name_prefixes(db_names: &[DbNameEntry]) -> Vec<(String, usize)> {
    const ZERO_GUID: &str = "00000000-0000-0000-0000-000000000000";
    let mut counts: Vec<(String, usize)> = Vec::new();
    for entry in db_names {
        if entry.guid == ZERO_GUID {
            continue;
        }
        let prefix: String = entry
            .name
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect();
        if prefix.is_empty() {
            continue;
        }
        match counts.iter_mut().find(|(p, _)| p == &prefix) {
            Some((_, count)) => *count += 1,
            None => counts.push((prefix, 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    counts
}

fn make_mapping(
    canonical_name: String,
    display_name: String,
    object_guid: String,
    table_name: String,
    table_id: u32,
    type_guid: String,
    source: &str,
) -> Option<MetaObjectMapping> {
    if !canonical_name.contains('.') {
        return None;
    }
    let (kind, name) = canonical_name.split_once('.')?;
    if kind.is_empty() || name.is_empty() {
        return None;
    }
    Some(MetaObjectMapping {
        source_file: source.to_string(),
        kind: kind.to_string(),
        name: name.to_string(),
        canonical_name,
        display_name,
        object_guid,
        table_name,
        table_id,
        type_guid,
    })
}

fn parse_mapping_record(record: &[V8Value], source: &str) -> Option<MetaObjectMapping> {
    if record.len() != 8 {
        return None;
    }
    let canonical_name = record[0].as_str()?.to_string();
    let display_name = record[1].as_str()?.to_string();
    let object_guid = value_token(&record[2])?.to_string();
    record[3].as_f64()?;
    record[4].as_f64()?;
    let table_name = record[5].as_str()?.to_string();
    let table_id_num = record[6].as_f64()?;
    let type_guid = value_token(&record[7])?.to_string();
    if table_name.is_empty() {
        return None;
    }
    if !table_id_num.is_finite()
        || table_id_num.fract() != 0.0
        || table_id_num < 0.0
        || table_id_num > u32::MAX as f64
    {
        return None;
    }
    make_mapping(
        canonical_name,
        display_name,
        object_guid,
        table_name,
        table_id_num as u32,
        type_guid,
        source,
    )
}

fn canonical_has_single_dot(canonical: &str) -> bool {
    let Some((kind, name)) = canonical.split_once('.') else {
        return false;
    };
    !kind.is_empty()
        && !name.is_empty()
        && !name.contains('.')
        && kind.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Parse the flat `.si` mapping block used by real 8.3 dumps:
/// `{<record_count>, canonical, display, object_guid, kind_flag, table_flag,
///   [table_name, table_id, type_guid], ...}` where main object records
/// (`kind_flag == 1`) are interleaved with variable-length sub-records
/// (`kind_flag >= 2`: `.Changes`, `.SliceFirst`, `.Turnovers`, ...).
///
/// Only main object records (canonical `Kind.Name`) become mappings. Returns
/// `true` when the list was recognized as a flat block (record units match
/// the declared count), even if it contained no main records (for example a
/// sub-record-only list).
fn parse_flat_mapping_list(
    items: &[V8Value],
    source: &str,
    out: &mut Vec<MetaObjectMapping>,
) -> bool {
    if items.len() < 2 {
        return false;
    }
    let Some(declared_f) = items[0].as_f64() else {
        return false;
    };
    if !declared_f.is_finite()
        || declared_f.fract() != 0.0
        || declared_f <= 0.0
        || declared_f > usize::MAX as f64
    {
        return false;
    }
    let declared = declared_f as usize;
    let mut parsed = Vec::new();
    let mut i = 1usize;
    let mut records = 0usize;
    while i < items.len() {
        if i + 4 >= items.len() {
            return false;
        }
        let Some(canonical) = value_token(&items[i]) else {
            return false;
        };
        if value_token(&items[i + 1]).is_none() {
            return false;
        }
        let Some(object_guid) = value_token(&items[i + 2]) else {
            return false;
        };
        if !is_guid_token(object_guid) {
            return false;
        }
        let Some(code_f) = items[i + 3].as_f64() else {
            return false;
        };
        let Some(flag_f) = items[i + 4].as_f64() else {
            return false;
        };
        if !code_f.is_finite()
            || code_f.fract() != 0.0
            || !flag_f.is_finite()
            || flag_f.fract() != 0.0
        {
            return false;
        }
        let code = code_f as i64;
        let flag = flag_f as i64;
        match (code, flag) {
            // Main object with data table (8 fields), or a table-bearing
            // sub-record such as `.Points`/`.Boundaries`/external table.
            (_, 0) => {
                if i + 7 >= items.len() {
                    return false;
                }
                let Some(table_name) = value_token(&items[i + 5]) else {
                    return false;
                };
                let Some(table_id_f) = items[i + 6].as_f64() else {
                    return false;
                };
                if value_token(&items[i + 7]).is_none()
                    || !table_id_f.is_finite()
                    || table_id_f.fract() != 0.0
                    || table_id_f < 0.0
                    || table_id_f > u32::MAX as f64
                {
                    return false;
                }
                if code == 1
                    && !table_name.is_empty()
                    && canonical_has_single_dot(canonical)
                {
                    let display = value_token(&items[i + 1]).unwrap_or(canonical);
                    let type_guid =
                        value_token(&items[i + 7]).unwrap_or_default().to_string();
                    if let Some(mapping) = make_mapping(
                        canonical.to_string(),
                        display.to_string(),
                        object_guid.to_string(),
                        table_name.to_string(),
                        table_id_f as u32,
                        type_guid,
                        source,
                    ) {
                        parsed.push(mapping);
                    }
                }
                i += 8;
                records += 1;
            }
            // Main object without a data table (FilterCriterion: 5 fields).
            (1, 1) => {
                if canonical_has_single_dot(canonical) {
                    let display = value_token(&items[i + 1]).unwrap_or(canonical);
                    if let Some(mapping) = make_mapping(
                        canonical.to_string(),
                        display.to_string(),
                        object_guid.to_string(),
                        String::new(),
                        0,
                        String::new(),
                        source,
                    ) {
                        parsed.push(mapping);
                    }
                }
                i += 5;
                records += 1;
            }
            // Table-less sub-record (5 fields): `.Changes`, slices, turnovers...
            (2.., 1) => {
                i += 5;
                records += 1;
            }
            _ => return false,
        }
    }
    if records == declared {
        out.extend(parsed);
        true
    } else {
        false
    }
}

fn find_mapping_lists(value: &V8Value, source: &str, out: &mut Vec<MetaObjectMapping>) {
    let V8Value::List(items) = value else {
        return;
    };
    if parse_flat_mapping_list(items, source, out) {
        return;
    }
    if items.len() >= 9 && (items.len() - 1) % 8 == 0 {
        if let Some(count) = items[0].as_f64() {
            if count >= 0.0 && count == ((items.len() - 1) / 8) as f64 {
                let mut parsed = Vec::with_capacity(items.len() / 8);
                let mut ok = true;
                for chunk in items[1..].chunks_exact(8) {
                    match parse_mapping_record(chunk, source) {
                        Some(mapping) => parsed.push(mapping),
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok && !parsed.is_empty() {
                    // Drop change-table-only lists when the same payload also
                    // carries the main flat register mapping.
                    out.extend(parsed);
                    return;
                }
            }
        }
    }
    for item in items {
        find_mapping_lists(item, source, out);
    }
}

fn is_change_only_mapping(mapping: &MetaObjectMapping) -> bool {
    mapping.canonical_name.ends_with(".Changes")
        || mapping.table_name.to_ascii_lowercase().contains("chngr")
}

/// Parse any mapping lists contained in one V8 value.
pub fn parse_name_mapping(source_file: &str, value: &V8Value) -> Vec<MetaObjectMapping> {
    let mut out = Vec::new();
    find_mapping_lists(value, source_file, &mut out);
    if out.iter().any(|m| !is_change_only_mapping(m)) {
        out.retain(|m| !is_change_only_mapping(m));
    }
    out
}

fn extract_name_mappings(params: &[DbParamInfo]) -> Vec<MetaObjectMapping> {
    let mut out = Vec::new();
    for param in params {
        if !param.filename.to_ascii_lowercase().ends_with(".si") {
            continue;
        }
        if let ParamPayload::V8(value) = &param.payload {
            let mut parsed = parse_name_mapping(&param.filename, value);
            out.append(&mut parsed);
        }
    }
    out
}

fn extract_db_names(params: &[DbParamInfo]) -> Result<Vec<DbNameEntry>, String> {
    let Some(param) = params
        .iter()
        .find(|p| p.filename.eq_ignore_ascii_case("DBNames"))
    else {
        return Ok(Vec::new());
    };
    match &param.payload {
        ParamPayload::V8(value) => parse_db_names(value),
        ParamPayload::Text(_) => Err("DBNames payload is text, expected V8".to_string()),
        ParamPayload::Binary { bytes } => {
            Err(format!("DBNames payload was not decoded ({} bytes)", bytes))
        }
    }
}

/// Summary of a physical table stored in the 1CD file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbTableSummary {
    pub name: String,
    pub field_count: usize,
    pub row_length: usize,
    pub data_page: u32,
    pub blob_page: u32,
    pub index_page: u32,
    pub total_rows: usize,
    pub used_rows: usize,
}

/// An object/table from `DBSCHEMA` resolved to an existing physical table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmedObject {
    pub schema_table: String,
    pub physical_table: String,
    pub table_kind: String,
    pub table_id: u32,
    pub owner: String,
    pub fields: Vec<String>,
    pub indexes: Vec<String>,
    pub total_rows: usize,
    pub used_rows: usize,
}

/// Result of inspecting a real `1Cv8.1CD` file.
#[derive(Debug, Clone, PartialEq)]
pub struct DatabaseInfo {
    pub version: String,
    pub page_size: u32,
    pub total_pages: u32,
    pub locale: String,
    pub tables: Vec<DbTableSummary>,
    pub schema: DbSchema,
    pub params: Vec<DbParamInfo>,
    pub objects: Vec<ConfirmedObject>,
    /// `PARAMS/DBNames` (inflated raw DEFLATE) table-id name entries.
    pub db_names: Vec<DbNameEntry>,
    /// Human-readable object -> table/type mappings discovered in PARAMS `.si` files.
    pub name_mappings: Vec<MetaObjectMapping>,
}

fn value_datetime(value: Cd1Value) -> Option<DateTime> {
    match value {
        Cd1Value::DateTime(d) => Some(d),
        _ => None,
    }
}

/// Read all non-empty rows of `PARAMS`, resolving blobs and parsing plain V8 text.
pub fn load_params(file: &Cd1File) -> Result<Vec<DbParamInfo>, String> {
    let table = match file.table("PARAMS") {
        Some(t) => t,
        None => return Ok(Vec::new()),
    };
    let mut out = Vec::new();
    visit_rows_checked(file, table, |i, row| {
        if row.is_empty() {
            return Ok(());
        }
        let filename = match file
            .value(table, row, "FILENAME")
            .map_err(|e| format!("PARAMS row {} FILENAME: {}", i, e))?
        {
            Cd1Value::Text(s) => s,
            other => {
                return Err(format!(
                    "PARAMS row {} FILENAME: expected text, got {:?}",
                    i, other
                ))
            }
        };
        let creation = value_datetime(
            file.value(table, row, "CREATION")
                .map_err(|e| format!("PARAMS row {} CREATION: {}", i, e))?,
        );
        let modified = value_datetime(
            file.value(table, row, "MODIFIED")
                .map_err(|e| format!("PARAMS row {} MODIFIED: {}", i, e))?,
        );
        let attributes = file
            .value(table, row, "ATTRIBUTES")
            .ok()
            .and_then(|v| v.as_number())
            .unwrap_or(0.0) as i64;
        let data_size = file
            .value(table, row, "DATASIZE")
            .ok()
            .and_then(|v| v.as_number())
            .unwrap_or(0.0) as u64;
        let partno = file
            .value(table, row, "PARTNO")
            .ok()
            .and_then(|v| v.as_number())
            .unwrap_or(0.0) as i64;
        let blob_value = file
            .value(table, row, "BINARYDATA")
            .map_err(|e| format!("PARAMS row {} BINARYDATA: {}", i, e))?;
        let bytes = match file.resolve_blob(table, &blob_value) {
            Some(Ok(b)) => b,
            Some(Err(e)) => return Err(format!("PARAMS row {} BINARYDATA: {}", i, e)),
            None => Vec::new(),
        };
        let payload = classify_param_payload(&bytes);
        out.push(DbParamInfo {
            filename,
            creation,
            modified,
            attributes,
            data_size,
            partno,
            payload,
        });
        Ok(())
    })
    .map_err(|e| format!("PARAMS rows: {}", e))?;
    Ok(out)
}

fn collect_objects(
    table: &SchemaTable,
    summaries: &[DbTableSummary],
    out: &mut Vec<ConfirmedObject>,
) {
    let physical = table.physical_name();
    if let Some(summary) = summaries
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(&physical))
    {
        out.push(ConfirmedObject {
            schema_table: table.name.clone(),
            physical_table: summary.name.clone(),
            table_kind: table.kind.clone(),
            table_id: table.id,
            owner: table.owner.clone(),
            fields: table.fields.iter().map(|f| f.name.clone()).collect(),
            indexes: table.indexes.iter().map(|ix| ix.name.clone()).collect(),
            total_rows: summary.total_rows,
            used_rows: summary.used_rows,
        });
    }
    for sub in &table.sub_tables {
        collect_objects(sub, summaries, out);
    }
}

/// Inspect the file: header, physical table stats, `DBSCHEMA` schema and
/// `PARAMS` entries, resolving schema tables to physical tables.
pub fn inspect_database(file: &Cd1File) -> Result<DatabaseInfo, String> {
    let schema_text = load_dbschema(file)?;
    let schema = parse_db_schema(&schema_text)?;

    let mut tables = Vec::with_capacity(file.tables.len());
    for t in &file.tables {
        let total_rows = file
            .row_count(t)
            .map_err(|e| format!("table {} rows: {}", t.name, e))?;
        let mut used_rows = 0usize;
        visit_rows_checked(file, t, |_, row| {
            if !row.is_empty() {
                used_rows += 1;
            }
            Ok(())
        })
        .map_err(|e| format!("table {} rows: {}", t.name, e))?;
        tables.push(DbTableSummary {
            name: t.name.clone(),
            field_count: t.fields.len(),
            row_length: t.row_length,
            data_page: t.data_page,
            blob_page: t.blob_page,
            index_page: t.index_page,
            total_rows,
            used_rows,
        });
    }

    let mut objects = Vec::new();
    for table in &schema.tables {
        collect_objects(table, &tables, &mut objects);
    }

    let params = load_params(file)?;
    let db_names = extract_db_names(&params)?;
    let name_mappings = extract_name_mappings(&params);

    Ok(DatabaseInfo {
        version: file.version_string(),
        page_size: file.page_size,
        total_pages: file.total_pages,
        locale: file.locale.clone(),
        tables,
        schema,
        params,
        objects,
        db_names,
        name_mappings,
    })
}

// ---------------------------------------------------------------------------
// CONFIG metadata decoding (slice 2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct ConfigFile {
    pub(crate) filename: String,
    pub(crate) value: V8Value,
    /// The decoded V8 text mentions the configuration root name; only such
    /// files need the recursive descriptor scan.
    pub(crate) has_config_name: bool,
}

/// Offset where a CONFIG payload's V8 text starts, if the payload is V8 text.
///
/// Most metadata files are a UTF-8 BOM followed by the V8 value. Spreadsheet
/// templates (`.mxl`) are wrapped in a `MOXCEL` container whose header precedes
/// the same BOM + V8 text. XML forms, module sources and other binary resources
/// are not V8 text and are skipped by the caller.
fn v8_payload_offset(bytes: &[u8]) -> Option<usize> {
    if bytes.starts_with(UTF8_BOM) || bytes.starts_with(b"{") {
        return Some(0);
    }
    if bytes.starts_with(b"MOXCEL") {
        return bytes.windows(3).position(|w| w == UTF8_BOM);
    }
    None
}

/// Reads every row of the `CONFIG` file store as `(filename, raw bytes)`.
///
/// Metadata files and resources (form layouts, modules, templates, role
/// rights, ...) live in the same table; the raw bytes are kept compressed
/// exactly as stored, matching the `.dt` `Config` folder representation.
pub(crate) fn load_config_entries(
    file: &Cd1File,
) -> Result<Vec<crate::storage::dt::DtEntry>, String> {
    let table = match file.table("CONFIG") {
        Some(t) => t,
        None => return Ok(Vec::new()),
    };
    let mut out = Vec::new();
    visit_rows_checked(file, table, |i, row| {
        if row.is_empty() {
            return Ok(());
        }
        let filename = match file
            .value(table, row, "FILENAME")
            .map_err(|e| format!("CONFIG row {} FILENAME: {}", i, e))?
        {
            Cd1Value::Text(s) => s,
            other => {
                return Err(format!(
                    "CONFIG row {} FILENAME: expected text, got {:?}",
                    i, other
                ))
            }
        };
        let blob_value = file
            .value(table, row, "BINARYDATA")
            .map_err(|e| format!("CONFIG row {} BINARYDATA: {}", i, e))?;
        let raw = match file.resolve_blob(table, &blob_value) {
            Some(Ok(b)) => b,
            Some(Err(e)) => return Err(format!("CONFIG row {} BINARYDATA: {}", i, e)),
            None => Vec::new(),
        };
        out.push(crate::storage::dt::DtEntry {
            name: filename,
            data: raw,
        });
        Ok(())
    })
    .map_err(|e| format!("CONFIG rows: {}", e))?;
    Ok(out)
}

/// Lightweight reference to one `CONFIG` row (name + blob location); the raw
/// payload is resolved from the paged 1CD reader only when a pass needs it.
struct ConfigEntryRef {
    name: String,
    blob: Option<Cd1BlobRef>,
}

fn load_config_entry_refs(file: &Cd1File) -> Result<Vec<ConfigEntryRef>, String> {
    let table = match file.table("CONFIG") {
        Some(t) => t,
        None => return Ok(Vec::new()),
    };
    let mut out = Vec::new();
    visit_rows_checked(file, table, |i, row| {
        if row.is_empty() {
            return Ok(());
        }
        let filename = match file
            .value(table, row, "FILENAME")
            .map_err(|e| format!("CONFIG row {} FILENAME: {}", i, e))?
        {
            Cd1Value::Text(s) => s,
            other => {
                return Err(format!(
                    "CONFIG row {} FILENAME: expected text, got {:?}",
                    i, other
                ))
            }
        };
        let blob_value = file
            .value(table, row, "BINARYDATA")
            .map_err(|e| format!("CONFIG row {} BINARYDATA: {}", i, e))?;
        let blob = match blob_value {
            Cd1Value::Blob(b) => Some(b),
            _ => None,
        };
        out.push(ConfigEntryRef {
            name: filename,
            blob,
        });
        Ok(())
    })
    .map_err(|e| format!("CONFIG rows: {}", e))?;
    Ok(out)
}

fn resolve_config_entry(
    file: &Cd1File,
    table: &Cd1Table,
    entry: &ConfigEntryRef,
) -> Result<Vec<u8>, String> {
    match entry.blob {
        Some(b) => file
            .read_blob_data(table.blob_page, b.chunk, b.size)
            .map_err(|e| format!("CONFIG {} BINARYDATA: {}", entry.name, e)),
        None => Ok(Vec::new()),
    }
}

pub(crate) fn load_config_files(file: &Cd1File) -> Result<Vec<ConfigFile>, String> {
    let entries = load_config_entries(file)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| decode_config_file(entry.name, &entry.data))
        .collect())
}

/// Decodes one CONFIG file-store payload: raw DEFLATE (or already-inflated
/// V8 text), then the V8 metadata text. Returns `None` for binary resources
/// (XML forms, `MOXCEL` templates, module sources) that are not V8 metadata.
pub(crate) fn decode_config_file(filename: String, raw: &[u8]) -> Option<ConfigFile> {
    if raw.is_empty() {
        return None;
    }
    let decoded = match inflate_raw(raw) {
        Ok(inflated) => inflated,
        Err(_) if raw.starts_with(UTF8_BOM) => raw.to_vec(),
        // A few real payloads use a DEFLATE variant we cannot inflate;
        // they are binary resources, not metadata, so skip them.
        Err(_) => return None,
    };
    // CONFIG mixes V8 metadata with XML forms, module sources and other
    // binary resources in the same table. Only decode the V8 text ones.
    let start = v8_payload_offset(&decoded)?;
    let text = std::str::from_utf8(&decoded[start..]).ok()?;
    if !text
        .trim_start_matches('\u{feff}')
        .trim_start()
        .starts_with('{')
    {
        return None;
    }
    let has_config_name = text.contains("Конфигурация");
    let value = parse_v8_json(text).ok()?;
    Some(ConfigFile {
        filename,
        value,
        has_config_name,
    })
}

const MODULE_KEYWORDS: [&str; 27] = [
    "Процедура",
    "Функция",
    "//",
    "Перем",
    "#Область",
    "#Если",
    "#Вставка",
    "#Удаление",
    "#Использовать",
    "&НаКлиенте",
    "&НаСервере",
    "&НаСервереБезКонтекста",
    "&НаКлиентеНаСервереБезКонтекста",
    "&Асинх",
    // English BSL spellings of the same module-start tokens.
    "Procedure",
    "Function",
    "Var",
    "#Region",
    "#If",
    "#Insert",
    "#Delete",
    "#Use",
    "&AtClient",
    "&AtServer",
    "&AtServerNoContext",
    "&AtClientAtServerNoContext",
    "&Asynch",
];

fn is_module_start(trimmed: &str) -> bool {
    let starts_any = |text: &str| MODULE_KEYWORDS.iter().any(|kw| text.starts_with(kw));
    starts_any(trimmed)
}

/// Magic prefix of 1C's binary module container (observed on real object
/// module resources that are not stored as plain BSL text):
/// `FF FF FF 7F 00 02 00 00 01 00 00 00 00 00 00 00`. It is the header of a
/// legacy 1C block container (page size 0x200): a TOC block at offset 0x10
/// with 12-byte `(header_block, data_block, reserved)` records, named header
/// blocks (`info`, `text`) and data blocks whose header is
/// `CRLF <logical hex> <physical hex> <next hex> CRLF`.
const MODULE_CONTAINER_MAGIC: [u8; 4] = [0xFF, 0xFF, 0xFF, 0x7F];

/// Parse a binary module container into its logical payload chunks. Returns
/// `None` when the payload does not have valid container framing.
///
/// Each data block stores `<logical>` meaningful bytes in a `<physical>` byte
/// block. When `logical < physical` the rest of the physical block is
/// uninitialised padding: 1C reuses 512-byte pages without clearing them, so
/// it can contain stale bytes of a previously written stream (another module,
/// V8 serialization, ...). Only the `logical` bytes (and continuation blocks
/// linked by `next`) belong to the stream; including padding corrupts module
/// texts with trailing garbage or, for modules whose real text is empty
/// (BOM only), fabricates a truncated module out of stale bytes.
fn module_container_named_payloads(data: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    if data.len() < 16 || !data.starts_with(&MODULE_CONTAINER_MAGIC) {
        return None;
    }
    // Real module containers use the legacy 1C block container layout, so the
    // .cf reader can follow the TOC, decode block chains and truncate each
    // stream to its logical size. Data blocks here are stored uncompressed.
    if let Ok(mut cf) =
        crate::storage::cf::CfReader::from_reader(std::io::Cursor::new(data))
    {
        let names: Vec<String> = cf.names().into_iter().map(str::to_string).collect();
        let mut chunks = Vec::with_capacity(names.len());
        let mut readable = true;
        for name in names {
            match cf.read_entry(&name) {
                Ok(bytes) => chunks.push((name, bytes)),
                Err(_) => {
                    readable = false;
                    break;
                }
            }
        }
        if readable && !chunks.is_empty() {
            return Some(chunks);
        }
    }
    // Fallback for minimal synthetic containers that place block records
    // directly after the 16-byte header without a TOC. The header fields are
    // still `<logical> <physical> <next>`; truncate each block to `logical`.
    let mut pos = 16usize;
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    while pos < data.len() {
        if data.get(pos..pos + 2)? != b"\r\n" {
            return None;
        }
        pos += 2;
        let rest = &data[pos..];
        let rel_end = rest.windows(2).position(|w| w == b"\r\n")?;
        let line = std::str::from_utf8(&rest[..rel_end]).ok()?;
        pos += rel_end + 2;
        let mut parts = line.split_whitespace();
        let logical = parts.next()?;
        let physical = parts.next()?;
        let marker = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let logical = usize::try_from(u64::from_str_radix(logical, 16).ok()?).ok()?;
        let physical = usize::try_from(u64::from_str_radix(physical, 16).ok()?).ok()?;
        if u64::from_str_radix(marker, 16).ok()? != 0x7fff_ffff {
            return None;
        }
        let end = pos.checked_add(physical)?;
        if end > data.len() {
            return None;
        }
        let take = logical.min(physical);
        out.push((format!("chunk{}", out.len()), data[pos..pos + take].to_vec()));
        pos = end;
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn module_container_payloads(data: &[u8]) -> Option<Vec<Vec<u8>>> {
    module_container_named_payloads(data)
        .map(|chunks| chunks.into_iter().map(|(_, bytes)| bytes).collect())
}

/// A compiled common module (CONFIG metadata class 12) extracted from its
/// `<guid>.0` `image`/`info` container together with the parsed image.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledCommonModule {
    /// Lower-case metadata descriptor GUID.
    pub guid: String,
    /// Metadata name (for example `уатЗащищенныеФункцииСервер`).
    pub name: String,
    /// Parsed `image` stream (plus the adjacent `info` stream, if present).
    pub module: CompiledModule,
}

/// Decode a CONFIG `.0` resource payload as a compiled module container.
///
/// Accepts the raw stored bytes (compressed or uncompressed container), reads
/// the legacy 1C block container streams, and parses the `image` stream. The
/// optional `info` stream is parsed as well and attached to
/// [`CompiledModule::info`].
///
/// Returns `None` when the payload has no `image` stream (ordinary BSL source,
/// form layouts, templates, ...). Returns `Some(Err(..))` when an `image`
/// stream exists but is malformed or unsupported; nothing is guessed.
pub fn compiled_module_from_resource(raw: &[u8]) -> Option<Result<CompiledModule, String>> {
    if raw.is_empty() {
        return None;
    }
    let decoded = decode_config_resource(raw);
    compiled_module_from_decoded_resource(&decoded)
}

fn compiled_module_from_decoded_resource(
    decoded: &[u8],
) -> Option<Result<CompiledModule, String>> {
    if !decoded.starts_with(&MODULE_CONTAINER_MAGIC) {
        return None;
    }
    let chunks = module_container_named_payloads(decoded)?;
    let mut image: Option<Vec<u8>> = None;
    let mut info: Option<Vec<u8>> = None;
    for (name, bytes) in chunks {
        if name.eq_ignore_ascii_case("image") {
            if image.is_none() {
                image = Some(bytes);
            }
        } else if name.eq_ignore_ascii_case("info") && info.is_none() {
            info = Some(bytes);
        }
    }
    let image = image?;
    Some(CompiledModule::from_image_with_info(
        &image,
        info.as_deref(),
    ))
}

/// Reads compiled common modules from a `.cf` configuration.
///
/// Only dot-less metadata entries (decoded to find class-12 common module
/// descriptors) and the matching `<guid>.0` resources are read; other CONFIG
/// resources are not inflated. Modules whose `.0` resource is ordinary BSL
/// source or has no `image` stream are skipped. Modules are returned sorted by
/// name (case-insensitive), then GUID.
pub fn load_compiled_common_modules_from_cf(
    path: &Path,
) -> Result<Vec<CompiledCommonModule>, String> {
    let mut cf = CfFile::open(path)
        .map_err(|e| format!("open .cf {}: {}", path.display(), e))?;
    let metadata_indices: Vec<(usize, String)> = cf
        .entries()
        .iter()
        .enumerate()
        .filter(|(_, entry)| !entry.name.contains('.'))
        .map(|(index, entry)| (index, entry.name.clone()))
        .collect();
    let mut files: Vec<ConfigFile> = Vec::new();
    for (index, name) in metadata_indices {
        let raw = cf
            .read_entry_at(index)
            .map_err(|e| format!("read .cf metadata '{}': {}", name, e))?;
        if let Some(file) = decode_config_file(name, &raw) {
            files.push(file);
        }
    }
    let mut zero_indices: HashMap<String, usize> = HashMap::new();
    for (index, entry) in cf.entries().iter().enumerate() {
        if entry.name.ends_with(".0") {
            zero_indices
                .entry(entry.name.to_ascii_lowercase())
                .or_insert(index);
        }
    }
    collect_compiled_common_modules(&files, |candidate| {
        let Some(&index) = zero_indices.get(&candidate.to_ascii_lowercase()) else {
            return Ok(None);
        };
        cf.read_entry_at(index)
            .map(|data| Some(std::borrow::Cow::Owned(data)))
            .map_err(|e| format!("read .cf resource '{}': {}", candidate, e))
    })
}

/// Same extraction as [`load_compiled_common_modules_from_cf`] over already
/// read CONFIG entries (`name` + raw stored bytes), matching the `.dt`/`.cf`
/// `DtEntry` representation. Useful for tests and callers that stream entries.
pub fn compiled_common_modules_from_entries(
    entries: &[crate::storage::dt::DtEntry],
) -> Result<Vec<CompiledCommonModule>, String> {
    let files: Vec<ConfigFile> = entries
        .iter()
        .filter(|entry| !entry.name.contains('.'))
        .filter_map(|entry| decode_config_file(entry.name.clone(), &entry.data))
        .collect();
    let (modules, errors) = compiled_common_modules_from_files_and_entries(&files, entries);
    match errors.into_iter().next() {
        Some(error) => Err(error),
        None => Ok(modules),
    }
}

/// Extracts compiled common modules from already-decoded metadata `files` and
/// already-read CONFIG `entries` (any mix of metadata/resource rows; only
/// `.0` resource rows are looked up).
///
/// Unlike the strict public APIs this tolerates malformed images: parsing and
/// read errors are returned alongside the successfully parsed modules so
/// configuration loading can record them without failing the whole load.
fn compiled_common_modules_from_files_and_entries(
    files: &[ConfigFile],
    entries: &[crate::storage::dt::DtEntry],
) -> (Vec<CompiledCommonModule>, Vec<String>) {
    let mut zero_indices: HashMap<String, usize> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        if entry.name.ends_with(".0") {
            zero_indices
                .entry(entry.name.to_ascii_lowercase())
                .or_insert(index);
        }
    }
    collect_compiled_common_modules_impl(files, |candidate| {
        Ok(zero_indices
            .get(&candidate.to_ascii_lowercase())
            .map(|&index| std::borrow::Cow::Borrowed(entries[index].data.as_slice())))
    })
}

/// Cheap check whether a raw CONFIG `.0` payload could be a legacy named
/// module/container block. Ordinary BSL module resources are rejected after
/// inflating only a short prefix, so compiled-module extraction does not
/// re-inflate every common module source during a configuration load.
fn raw_may_be_module_container(raw: &[u8]) -> bool {
    if raw.is_empty() {
        return false;
    }
    if raw.starts_with(&MODULE_CONTAINER_MAGIC) {
        return true;
    }
    if raw_starts_like_module(raw) {
        return false;
    }
    const PREFIX: usize = 256;
    match inflate_raw_prefix(raw, PREFIX) {
        Ok((prefix, _)) => prefix.starts_with(&MODULE_CONTAINER_MAGIC),
        // Not raw DEFLATE at the start: plain text/layout or another
        // encoding; let the full decoder decide.
        Err(_) => true,
    }
}

fn collect_compiled_common_modules<'a, F>(
    files: &[ConfigFile],
    read_resource: F,
) -> Result<Vec<CompiledCommonModule>, String>
where
    F: FnMut(&str) -> Result<Option<std::borrow::Cow<'a, [u8]>>, String>,
{
    let (modules, errors) = collect_compiled_common_modules_impl(files, read_resource);
    match errors.into_iter().next() {
        Some(error) => Err(error),
        None => Ok(modules),
    }
}

fn collect_compiled_common_modules_impl<'a, F>(
    files: &[ConfigFile],
    mut read_resource: F,
) -> (Vec<CompiledCommonModule>, Vec<String>)
where
    F: FnMut(&str) -> Result<Option<std::borrow::Cow<'a, [u8]>>, String>,
{
    let mut targets: Vec<(String, String, String)> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for cf in files {
        let Some((desc, _)) = decode_common_module_metadata(&cf.value) else {
            continue;
        };
        let guid = desc.guid.to_ascii_lowercase();
        if !seen.insert(guid.clone()) {
            continue;
        }
        targets.push((guid, desc.name, cf.filename.to_ascii_lowercase()));
    }
    let mut out: Vec<CompiledCommonModule> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    for (guid, name, filename) in targets {
        let mut candidates: Vec<String> = Vec::new();
        for candidate in [
            format!("{guid}.0"),
            format!("{filename}.0"),
            format!("{}.0", name.to_ascii_lowercase()),
        ] {
            if !candidate.is_empty() && !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        for candidate in candidates {
            let raw = match read_resource(&candidate) {
                Ok(Some(raw)) => raw,
                Ok(None) => continue,
                Err(e) => {
                    errors.push(format!("compiled common module {}: {}", name, e));
                    break;
                }
            };
            let raw = raw.as_ref();
            if raw_may_be_module_container(raw) {
                if let Some(result) = compiled_module_from_resource(raw) {
                    match result {
                        Ok(module) => out.push(CompiledCommonModule {
                            guid: guid.clone(),
                            name: name.clone(),
                            module,
                        }),
                        Err(e) => errors.push(format!(
                            "compiled common module {} ({}): {}",
                            name, candidate, e
                        )),
                    }
                }
            }
            break;
        }
    }
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.guid.cmp(&b.guid))
    });
    (out, errors)
}

/// Metadata class-12 common module resource targets for the main load pass:
/// maps the first existing `<guid>.0`/`<filename>.0`/`<name>.0` resource name
/// to the common module it belongs to.
struct CompiledModuleTargets {
    /// `(guid, name)` in deterministic metadata-file order.
    targets: Vec<(String, String)>,
    /// Lower-case candidate resource name -> target index.
    by_resource: HashMap<String, usize>,
}

fn compiled_module_targets(
    files: &[ConfigFile],
    entries: &[crate::storage::dt::DtEntry],
) -> CompiledModuleTargets {
    let mut zero_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    for entry in entries {
        if entry.name.ends_with(".0") {
            zero_names.insert(entry.name.to_ascii_lowercase());
        }
    }
    let mut targets: Vec<(String, String)> = Vec::new();
    let mut candidates_per_target: Vec<Vec<String>> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for cf in files {
        let Some((desc, _)) = decode_common_module_metadata(&cf.value) else {
            continue;
        };
        let guid = desc.guid.to_ascii_lowercase();
        if !seen.insert(guid.clone()) {
            continue;
        }
        let filename = cf.filename.to_ascii_lowercase();
        let name = desc.name;
        candidates_per_target.push(vec![
            format!("{guid}.0"),
            format!("{filename}.0"),
            format!("{}.0", name.to_ascii_lowercase()),
        ]);
        targets.push((guid, name));
    }
    let mut by_resource: HashMap<String, usize> = HashMap::new();
    for (index, candidates) in candidates_per_target.into_iter().enumerate() {
        for candidate in candidates {
            if candidate.is_empty() || !zero_names.contains(&candidate) {
                continue;
            }
            by_resource.entry(candidate).or_insert(index);
            break;
        }
    }
    CompiledModuleTargets {
        targets,
        by_resource,
    }
}

/// One compiled module parse result produced while the main resource pass
/// decodes a candidate `.0` resource (reusing the decoded bytes).
struct CompiledCapture {
    target_index: usize,
    module_name: String,
    entry_name: String,
    result: Result<CompiledModule, String>,
}

/// Decodes one `.0` resource for module extraction. When the resource is the
/// chosen candidate of a metadata class-12 common module, also inspects the
/// same decoded bytes for a compiled `image` stream instead of inflating the
/// resource a second time.
fn decode_module_entry_with_compiled(
    entry: &crate::storage::dt::DtEntry,
    targets: Option<&CompiledModuleTargets>,
) -> (Option<(String, String)>, Option<CompiledCapture>) {
    let target_index = targets.and_then(|targets| {
        targets
            .by_resource
            .get(&entry.name.to_ascii_lowercase())
            .copied()
    });
    let Some(target_index) = target_index else {
        return (module_from_entry(entry), None);
    };
    let Some(decoded) = decode_module_like_entry(entry) else {
        return (None, None);
    };
    let module = module_text_from_decoded(&decoded).map(|source| {
        let base = entry
            .name
            .split('.')
            .next()
            .unwrap_or(&entry.name)
            .to_ascii_lowercase();
        (base, source)
    });
    let module_name = targets
        .and_then(|targets| targets.targets.get(target_index))
        .map(|(_, name)| name.clone())
        .unwrap_or_default();
    let compiled = compiled_module_from_decoded_resource(&decoded).map(|result| CompiledCapture {
        target_index,
        module_name,
        entry_name: entry.name.clone(),
        result,
    });
    (module, compiled)
}

fn finish_compiled_captures(
    mut captures: Vec<CompiledCapture>,
) -> (BTreeMap<String, Arc<CompiledModule>>, Vec<String>) {
    captures.sort_by_key(|capture| capture.target_index);
    let mut modules: BTreeMap<String, Arc<CompiledModule>> = BTreeMap::new();
    let mut errors: Vec<String> = Vec::new();
    for capture in captures {
        match capture.result {
            Ok(module) => {
                modules
                    .entry(capture.module_name)
                    .or_insert_with(|| Arc::new(module));
            }
            Err(error) => errors.push(format!(
                "compiled common module {} ({}): {}",
                capture.module_name, capture.entry_name, error
            )),
        }
    }
    (modules, errors)
}

fn module_from_container(decoded: &[u8]) -> Option<String> {
    let chunks = module_container_payloads(decoded)?;
    let mut best: Option<String> = None;
    for chunk in chunks {
        let Ok(text) = std::str::from_utf8(&chunk) else {
            continue;
        };
        let without_bom = text.trim_start_matches('\u{feff}');
        if is_module_start(without_bom.trim_start())
            && best
                .as_ref()
                .map_or(true, |current| without_bom.len() > current.len())
        {
            best = Some(without_bom.to_string());
        }
    }
    best
}

/// Decode a CONFIG resource payload: raw DEFLATE when compressed, or the raw
/// bytes when the resource is stored uncompressed (plain BSL text or a binary
/// container).
fn decode_config_resource(raw: &[u8]) -> Vec<u8> {
    if raw.starts_with(&MODULE_CONTAINER_MAGIC) {
        return raw.to_vec();
    }
    // Synthetic/uncompressed CONFIG resources can already be plain UTF-8
    // BSL/layout text (with or without BOM). Detect them before trying raw
    // DEFLATE, since arbitrary text can coincidentally look like a stream.
    if let Ok(text) = std::str::from_utf8(raw) {
        let trimmed = text.trim_start_matches('\u{feff}').trim_start();
        if is_module_start(trimmed)
            || trimmed.starts_with('{')
            || trimmed.starts_with("MOXCEL")
        {
            return raw.to_vec();
        }
    }
    match inflate_raw(raw) {
        Ok(inflated) => inflated,
        Err(_) => raw.to_vec(),
    }
}

fn module_text_from_decoded(decoded: &[u8]) -> Option<String> {
    if decoded.starts_with(&MODULE_CONTAINER_MAGIC) {
        return module_from_container(decoded);
    }
    let text = std::str::from_utf8(decoded).ok()?;
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    if !is_module_start(trimmed) {
        return None;
    }
    Some(text.trim_start_matches('\u{feff}').to_string())
}

/// Inflate at most `limit` bytes of a raw DEFLATE stream.
///
/// Returns `(prefix, finished)`; `finished` is true when the whole stream was
/// decoded within `limit` bytes. Used to reject binary `.0` resources without
/// inflating their full (often multi-MB) contents.
pub(crate) fn inflate_raw_prefix(data: &[u8], limit: usize) -> Result<(Vec<u8>, bool), String> {
    let limit = limit.max(1);
    let mut dec = flate2::Decompress::new(false);
    let mut buf = vec![0u8; limit];
    let mut out = Vec::with_capacity(limit);
    let mut input_pos = 0usize;
    loop {
        if out.len() >= limit {
            return Ok((out, false));
        }
        let before_in = dec.total_in();
        let before_out = dec.total_out();
        let status = dec
            .decompress(
                &data[input_pos..],
                &mut buf[..limit - out.len()],
                flate2::FlushDecompress::None,
            )
            .map_err(|e| format!("DEFLATE error: {}", e))?;
        let consumed = (dec.total_in() - before_in) as usize;
        let produced = (dec.total_out() - before_out) as usize;
        out.extend_from_slice(&buf[..produced]);
        input_pos += consumed;
        match status {
            flate2::Status::StreamEnd => return Ok((out, true)),
            flate2::Status::Ok | flate2::Status::BufError => {
                if consumed == 0 && produced == 0 {
                    return Err("unexpected end of DEFLATE stream".to_string());
                }
            }
        }
    }
}

/// Whether the raw (un-inflated) bytes themselves begin with a BSL module
/// keyword. Such entries must go through the full decoder so a failed inflate
/// can still fall back to the raw text, matching `inflate_raw`.
fn raw_starts_like_module(data: &[u8]) -> bool {
    let mut rest = data;
    if rest.starts_with(UTF8_BOM) {
        rest = &rest[UTF8_BOM.len()..];
    }
    while let Some((&b, tail)) = rest.split_first() {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            rest = tail;
        } else {
            break;
        }
    }
    MODULE_KEYWORDS
        .iter()
        .any(|kw| rest.starts_with(kw.as_bytes()))
}

/// Decoded bytes of a `.0` resource when it carries a BSL module source or a
/// legacy named-stream module container; `None` for binary/layout resources.
/// The same decoded buffer can be inspected for a compiled `image` stream
/// without inflating the resource twice.
fn decode_module_like_entry(entry: &crate::storage::dt::DtEntry) -> Option<Vec<u8>> {
    if raw_starts_like_module(&entry.data)
        || entry.data.starts_with(&MODULE_CONTAINER_MAGIC)
    {
        return Some(decode_config_resource(&entry.data));
    }
    const PREFIX: usize = 256;
    let (prefix, _) = match inflate_raw_prefix(&entry.data, PREFIX) {
        Ok(result) => result,
        Err(_) => return Some(decode_config_resource(&entry.data)),
    };
    if prefix.starts_with(&MODULE_CONTAINER_MAGIC) {
        return Some(decode_config_resource(&entry.data));
    }
    let text_prefix = match std::str::from_utf8(&prefix) {
        Ok(s) => s,
        Err(e) => {
            if e.error_len().is_some() {
                // The full payload cannot be valid UTF-8 text and is not the
                // known binary module container format.
                return None;
            }
            // Incomplete UTF-8 sequence at the cut point: inspect the valid head.
            std::str::from_utf8(&prefix[..e.valid_up_to()]).ok()?
        }
    };
    let trimmed = text_prefix.trim_start_matches('\u{feff}').trim_start();
    if trimmed.is_empty() {
        // Only BOM/whitespace in the prefix (or a cut multi-byte character):
        // fall back to the full decode to be certain.
        return Some(decode_config_resource(&entry.data));
    }
    let ambiguous = MODULE_KEYWORDS
        .iter()
        .any(|kw| kw.starts_with(trimmed) || trimmed.starts_with(kw));
    if ambiguous {
        // Either a module (must validate the whole UTF-8 stream and keep the
        // full source) or a prefix that ends inside a keyword.
        return Some(decode_config_resource(&entry.data));
    }
    None
}

/// Detects whether a `.0` resource carries BSL module source. Most `.0`
/// resources in a real base are large binary templates/layouts whose first
/// bytes already rule out a module keyword, so only a short prefix is
/// inflated for them.
fn module_from_entry(entry: &crate::storage::dt::DtEntry) -> Option<(String, String)> {
    let decoded = decode_module_like_entry(entry)?;
    let source = module_text_from_decoded(&decoded)?;
    let base = entry
        .name
        .split('.')
        .next()
        .unwrap_or(&entry.name)
        .to_ascii_lowercase();
    Some((base, source))
}

fn process_config_entry(
    entry: &crate::storage::dt::DtEntry,
) -> (Option<ConfigFile>, Option<(String, String)>) {
    if !entry.name.contains('.') {
        return (decode_config_file(entry.name.clone(), &entry.data), None);
    }
    if !entry.name.ends_with(".0") {
        return (None, None);
    }
    (None, module_from_entry(entry))
}

/// Decode a form `.0` layout once and also run the module check on the same
/// decoded text, so form layouts are not inflated and parsed twice.
#[cfg(test)]
fn decode_form_resource(
    entry: &crate::storage::dt::DtEntry,
) -> (Option<(String, String)>, Option<crate::meta::form_layout::FormLayout>) {
    decode_form_resource_cached(entry, None)
}

/// Loader cache for decoded form layouts. Returns `None` when the forms cache
/// is disabled in the storage settings or no usable cache directory exists;
/// callers then parse directly. When `base_path` is known the cache lives in
/// the per-base directory (`<cache_dir>/<base_hash>`), otherwise in an
/// explicit shared subdirectory whose entries are still validated by their
/// source fingerprint (entry name + raw bytes), so different configs can
/// never be confused with one another.
fn form_layout_cache_for_base(
    base_path: Option<&std::path::Path>,
) -> Option<crate::core::cache::Cache> {
    let settings = crate::core::storage::storage_settings();
    if !settings.forms_cache {
        return None;
    }
    if settings.cache_dir.as_os_str().is_empty() {
        return None;
    }
    match base_path {
        Some(path) => Some(crate::core::cache::Cache::for_base_with_settings(
            path, &settings,
        )),
        None => Some(crate::core::cache::Cache::with_settings(
            settings.cache_dir.join("config-forms"),
            &settings,
        )),
    }
}

fn decode_form_resource_cached(
    entry: &crate::storage::dt::DtEntry,
    cache: Option<&crate::core::cache::Cache>,
) -> (Option<(String, String)>, Option<crate::meta::form_layout::FormLayout>) {
    // Fast path: a valid cached layout for the same source allows skipping the
    // resource inflate and V8 parse entirely. Cache entries are only written
    // for text form-layout resources, which never carry a standalone module.
    if let Some(cache) = cache {
        let source = crate::core::cache::SourceFingerprint::from_label_bytes(
            &entry.name,
            &entry.data,
        );
        if let Some(bytes) = cache.get(
            crate::meta::form_layout::FORM_LAYOUT_CACHE_NAMESPACE,
            &entry.name,
            &source,
        ) {
            if let Ok(layout) = crate::meta::form_layout::FormLayout::decode_binary(&bytes) {
                return (None, Some(layout));
            }
        }
    }
    let decoded = decode_config_resource(&entry.data);
    let base = || {
        entry
            .name
            .split('.')
            .next()
            .unwrap_or(&entry.name)
            .to_ascii_lowercase()
    };
    if decoded.starts_with(&MODULE_CONTAINER_MAGIC) {
        // Old ordinary forms store both the form layout and its module in one
        // block container (named entries `form` and `module`). Keep the
        // layout and module from their chunks instead of dropping the layout.
        let chunks = module_container_named_payloads(&decoded).unwrap_or_default();
        let mut module: Option<String> = None;
        let mut layout: Option<crate::meta::form_layout::FormLayout> = None;
        for (name, chunk) in chunks {
            let Ok(text) = std::str::from_utf8(&chunk) else {
                continue;
            };
            let without_bom = text.trim_start_matches('\u{feff}');
            let trimmed = without_bom.trim_start();
            if is_module_start(trimmed) {
                let better = match &module {
                    None => true,
                    Some(current) => {
                        name.eq_ignore_ascii_case("module")
                            || without_bom.len() > current.len()
                    }
                };
                if better {
                    module = Some(without_bom.to_string());
                }
            } else if trimmed.starts_with('{') {
                // Layout chunk: V8 JSON form tree (managed forms) or an old
                // ordinary-form tree (tags 25/26/27); both parse into a
                // FormLayout with at least title/structure preserved.
                if let Ok(value) = parse_v8_json(trimmed) {
                    let parsed = crate::meta::form_layout::parse_form_layout(&value);
                    if layout.is_none() || name.eq_ignore_ascii_case("form") {
                        layout = Some(parsed);
                    }
                }
            }
        }
        if module.is_none() {
            module = module_from_container(&decoded);
        }
        return (module.map(|source| (base(), source)), layout);
    }
    let Ok(text) = std::str::from_utf8(&decoded) else {
        return (None, None);
    };
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    let module = if is_module_start(trimmed) {
        Some((base(), text.trim_start_matches('\u{feff}').to_string()))
    } else {
        None
    };
    let layout = match cache {
        Some(cache) => {
            let source = crate::core::cache::SourceFingerprint::from_label_bytes(
                &entry.name,
                &entry.data,
            );
            crate::meta::form_layout::parse_form_layout_text_cached(
                cache,
                crate::meta::form_layout::FORM_LAYOUT_CACHE_NAMESPACE,
                &entry.name,
                &source,
                text,
            )
            .ok()
        }
        None => parse_v8_json(text)
            .ok()
            .map(|value| crate::meta::form_layout::parse_form_layout(&value)),
    };
    (module, layout)
}

/// CONFIG collection tags observed in real 8.3 object files.
const COLLECTION_TEMPLATES: &str = "3daea016-69b7-4ed4-9453-127911372fe6";
const COLLECTION_CATALOG_COMMANDS: &str = "4fe87c89-9ad4-43f6-9fdb-9dc83b3879c6";
const COLLECTION_DOCUMENT_COMMANDS: &str = "b544fc6a-2ba3-4885-8fb2-cb289fb6d65e";
const COLLECTION_EXCHANGE_CONTENT: &str = "52293f4b-f98c-43ea-a80f-41047ae7ab58";
/// Synthetic metadata class code for templates (CONFIG class 2 files with the
/// template header shape) so they are distinguishable from functional options,
/// which share the raw header code 2.
pub(crate) const METADATA_CLASS_TEMPLATE: i64 = 102;
/// Synthetic class code for CONFIG class 2 files with neither the template nor
/// the functional-option header shape (forms/help-like payloads); kept out of
/// the functional-options list.
pub(crate) const METADATA_CLASS_OTHER_2: i64 = 103;
/// Synthetic class code for CONFIG class 2 common-command records (distinct
/// from functional options, with which they share the raw class code 2).
pub(crate) const METADATA_CLASS_COMMON_COMMAND: i64 = 104;

/// Metadata class code used by [`parse_subsystems_impl`]: templates get the
/// synthetic [`METADATA_CLASS_TEMPLATE`] code instead of the shared raw code 2.
fn metadata_ref_class_code(value: &V8Value) -> Option<i64> {
    let raw = metadata_class_code(value)?;
    if raw == 2 {
        match Class2Header::decode(value) {
            Some(Class2Header::Template(_))
            | Some(Class2Header::DcsTemplate(_))
            | Some(Class2Header::OtherTemplate(_, _)) => Some(METADATA_CLASS_TEMPLATE),
            Some(Class2Header::FunctionalOption(_)) => Some(raw),
            Some(Class2Header::CommonCommand(_)) => Some(METADATA_CLASS_COMMON_COMMAND),
            None => Some(METADATA_CLASS_OTHER_2),
        }
    } else {
        Some(raw)
    }
}

/// Top-level object collection `[<tag guid>, count, items...]`.
fn object_collection<'a>(value: &'a V8Value, tag: &str) -> Option<&'a [V8Value]> {
    let top = value.as_list()?;
    for coll in top.iter().skip(2) {
        let Some(items) = coll.as_list() else {
            continue;
        };
        if items.len() < 2 {
            continue;
        }
        if let Some(V8Value::Atom(t)) = items.first() {
            if t.eq_ignore_ascii_case(tag) {
                return Some(&items[2..]);
            }
        }
    }
    None
}

/// Commands embedded in a catalog/document metadata file. Other object kinds
/// do not have decoded command collection tags yet and yield no commands.
fn extract_object_commands(value: &V8Value, kind: &ObjectKind) -> Vec<MetaCommand> {
    let tag = match kind {
        ObjectKind::Catalog => COLLECTION_CATALOG_COMMANDS,
        ObjectKind::Document => COLLECTION_DOCUMENT_COMMANDS,
        _ => return Vec::new(),
    };
    let Some(items) = object_collection(value, tag) else {
        return Vec::new();
    };
    let mut out: Vec<MetaCommand> = Vec::new();
    for item in items {
        if let Some(desc) = find_named_desc(item) {
            if !out.iter().any(|c| c.name == desc.name) {
                out.push(MetaCommand {
                    name: desc.name,
                    synonym: desc.synonym,
                });
            }
        }
    }
    out
}

/// GUIDs of templates referenced by an object metadata file.
fn extract_object_template_guids(value: &V8Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(items) = object_collection(value, COLLECTION_TEMPLATES) else {
        return out;
    };
    for item in items {
        let guid = match item {
            V8Value::Atom(s) | V8Value::Str(s) if is_guid_token(s) => s.to_ascii_lowercase(),
            _ => continue,
        };
        if !out.contains(&guid) {
            out.push(guid);
        }
    }
    out
}

/// Attach decoded data composition (СКД) templates to the metadata objects
/// that reference them. References live in the object's template collection
/// (`3daea016-…`) and, on some platform versions, in header slots; scanning
/// the object's GUID tokens and intersecting them with the DCS template GUIDs
/// covers both without hardcoding header indices.
fn attach_dcs_templates(
    extras: &mut HashMap<String, ObjectExtras>,
    objects: &[ExtrasObject<'_>],
    guid_to_name: &HashMap<String, String>,
    templates: &[DcsTemplateDef],
) {
    if templates.is_empty() {
        return;
    }
    let by_guid: HashMap<&str, usize> = templates
        .iter()
        .enumerate()
        .map(|(index, template)| (template.guid.as_str(), index))
        .collect();
    for obj in objects {
        let Some(name) = guid_to_name.get(obj.guid) else {
            continue;
        };
        let mut tokens = Vec::new();
        collect_guid_tokens(obj.value, &mut tokens);
        let mut attached: Vec<DcsTemplateDef> = Vec::new();
        for token in tokens {
            let Some(&index) = by_guid.get(token.as_str()) else {
                continue;
            };
            if !attached
                .iter()
                .any(|template| template.guid == templates[index].guid)
            {
                attached.push(templates[index].clone());
            }
        }
        if !attached.is_empty() {
            extras.entry(name.clone()).or_default().dcs_templates = attached;
        }
    }
}

struct ExtrasObject<'a> {
    guid: &'a str,
    kind: ObjectKind,
    value: &'a V8Value,
}

/// Storage object GUID of a functional option CONFIG record
/// (`[2, desc, storage_guid, {content}, 1]`). Returns `None` when the header
/// does not carry a GUID token in the storage slot.
fn functional_option_storage_guid(value: &V8Value) -> Option<String> {
    let top = value.as_list()?;
    let header = top.get(1)?.as_list()?;
    if header.first()?.as_f64() != Some(2.0) || header.get(1)?.as_list().is_none() {
        return None;
    }
    let token = match header.get(2)? {
        V8Value::Atom(s) | V8Value::Str(s) => s.as_str(),
        _ => return None,
    };
    is_guid_token(token).then(|| token.to_ascii_lowercase())
}

/// Decode object-specific metadata for all loaded objects: commands,
/// templates, functional options, catalog owners/hierarchy/input fields,
/// based-on links, document registers and journals, register registrars and
/// exchange-plan membership. `guid_to_name` contains only objects present in
/// the resulting configuration (unmodeled kinds are excluded).
fn collect_object_extras(
    files: &[ConfigFile],
    objects: &[ExtrasObject<'_>],
    guid_to_name: &HashMap<String, String>,
    mappings: &[MetaObjectMapping],
) -> HashMap<String, ObjectExtras> {
    let mut template_names: HashMap<String, (String, String)> = HashMap::new();
    let mut options: Vec<(String, NamedDesc, Vec<String>, Option<String>)> = Vec::new();
    // Every named metadata file by descriptor GUID: (class code, name, synonym).
    let mut all_meta: HashMap<String, (i64, String, String)> = HashMap::new();
    for cf in files {
        let raw_code = metadata_class_code(&cf.value).unwrap_or(-999);
        match Class2Header::decode(&cf.value) {
            Some(Class2Header::Template(desc))
            | Some(Class2Header::DcsTemplate(desc))
            | Some(Class2Header::OtherTemplate(desc, _)) => {
                let guid = desc.guid.to_ascii_lowercase();
                template_names
                    .entry(guid.clone())
                    .or_insert((desc.name.clone(), desc.synonym.clone()));
                all_meta
                    .entry(guid)
                    .or_insert((METADATA_CLASS_TEMPLATE, desc.name, desc.synonym));
            }
            Some(Class2Header::FunctionalOption(desc)) => {
                let mut tokens = Vec::new();
                collect_guid_tokens(&cf.value, &mut tokens);
                tokens.sort();
                tokens.dedup();
                all_meta
                    .entry(desc.guid.to_ascii_lowercase())
                    .or_insert((2, desc.name.clone(), desc.synonym.clone()));
                let storage_guid = functional_option_storage_guid(&cf.value);
                options.push((desc.guid.to_ascii_lowercase(), desc, tokens, storage_guid));
            }
            Some(Class2Header::CommonCommand(desc)) => {
                all_meta.entry(desc.guid.to_ascii_lowercase()).or_insert((
                    METADATA_CLASS_COMMON_COMMAND,
                    desc.name.clone(),
                    desc.synonym.clone(),
                ));
            }
            None => {
                if let Some(desc) = object_metadata_info(&cf.value)
                    .map(|(d, _, _)| d)
                    .or_else(|| form_metadata_desc(&cf.value))
                    .or_else(|| find_named_desc(&cf.value))
                {
                    all_meta
                        .entry(desc.guid.to_ascii_lowercase())
                        .or_insert((raw_code, desc.name, desc.synonym));
                }
            }
        }
    }

    // Reference type GUIDs from PARAMS `.si` mappings point to the same object
    // (for example sequence content lists documents by reference type GUID).
    let mut ref_target_to_name: HashMap<String, String> = guid_to_name.clone();
    for mapping in mappings {
        let key = mapping.object_guid.to_ascii_lowercase();
        let Some(name) = guid_to_name.get(&key) else {
            continue;
        };
        if mapping.type_guid.is_empty() {
            continue;
        }
        let type_key = mapping.type_guid.to_ascii_lowercase();
        let info = all_meta.get(&key).cloned().unwrap_or((0, name.clone(), name.clone()));
        all_meta.entry(type_key.clone()).or_insert(info);
        ref_target_to_name.entry(type_key).or_insert_with(|| name.clone());
    }

    // Descriptor GUIDs nested inside object files (attributes, tabular
    // sections, ...) -> owning object name. Sequence content lists documents
    // through the descriptors of their attributes (for example the
    // «Контрагент» attribute of each document).
    let mut descriptor_owner: HashMap<String, String> = HashMap::new();
    // Nested descriptors (attributes, tabular section attributes, register
    // dimensions/resources, ...) -> (owning object name, kind, descriptor
    // name), used to classify functional option storages that point at a
    // catalog attribute / register resource instead of a top-level object.
    let mut descriptor_details: HashMap<String, (String, ObjectKind, String)> = HashMap::new();
    for obj in objects {
        let Some(name) = guid_to_name.get(obj.guid) else {
            continue;
        };
        let mut descs: HashMap<String, (String, String)> = HashMap::new();
        collect_all_named_descs(obj.value, &mut descs);
        for (guid, (dname, _)) in &descs {
            descriptor_owner
                .entry(guid.clone())
                .or_insert_with(|| name.clone());
            descriptor_details
                .entry(guid.clone())
                .or_insert_with(|| (name.clone(), obj.kind.clone(), dname.clone()));
        }
    }
    let object_kind_by_guid: HashMap<&str, &ObjectKind> = objects
        .iter()
        .map(|o| (o.guid, &o.kind))
        .collect();

    let mut extras: HashMap<String, ObjectExtras> = HashMap::new();
    let mut registrars_by_register: HashMap<String, Vec<MetadataRef>> = HashMap::new();
    let mapping_by_guid: HashMap<String, &MetaObjectMapping> = mappings
        .iter()
        .map(|m| (m.object_guid.to_ascii_lowercase(), m))
        .collect();
    for obj in objects {
        let Some(name) = guid_to_name.get(obj.guid) else {
            continue;
        };
        let commands = extract_object_commands(obj.value, &obj.kind);
        let templates: Vec<MetaTemplate> = extract_object_template_guids(obj.value)
            .into_iter()
            .filter_map(|g| {
                template_names.get(&g).map(|(name, synonym)| MetaTemplate {
                    guid: g.clone(),
                    name: name.clone(),
                    synonym: synonym.clone(),
                })
            })
            .collect();
        let (owners, based_on, input_fields, hierarchical, registers) = match obj.kind {
            ObjectKind::Catalog => match CatalogHeader::decode(obj.value) {
                Ok(header) => (
                    header.owners(&all_meta),
                    header.based_on(&all_meta),
                    header.input_fields(),
                    header.hierarchical(),
                    Vec::new(),
                ),
                Err(_) => (Vec::new(), Vec::new(), Vec::new(), None, Vec::new()),
            },
            ObjectKind::Document => match DocumentHeader::decode(obj.value) {
                Ok(header) => (
                    Vec::new(),
                    header.based_on(&all_meta),
                    header.input_fields(),
                    None,
                    header.registers(&all_meta),
                ),
                Err(_) => (Vec::new(), Vec::new(), Vec::new(), None, Vec::new()),
            },
            _ => (Vec::new(), Vec::new(), Vec::new(), None, Vec::new()),
        };
        if obj.kind == ObjectKind::Document && !registers.is_empty() {
            if let Some((code, doc_name, doc_syn)) = all_meta.get(obj.guid) {
                let doc_ref = MetadataRef {
                    guid: obj.guid.to_string(),
                    kind_code: *code,
                    name: doc_name.clone(),
                    synonym: doc_syn.clone(),
                };
                for reg in &registers {
                    if !guid_to_name.contains_key(&reg.guid) {
                        continue;
                    }
                    let list = registrars_by_register.entry(reg.guid.clone()).or_default();
                    if !list.iter().any(|r| r.guid == doc_ref.guid) {
                        list.push(doc_ref.clone());
                    }
                }
            }
        }
        let has_data = !commands.is_empty()
            || !templates.is_empty()
            || !owners.is_empty()
            || !based_on.is_empty()
            || !input_fields.is_empty()
            || hierarchical.is_some()
            || !registers.is_empty();
        if has_data {
            let entry = extras.entry(name.clone()).or_default();
            entry.commands = commands;
            entry.templates = templates;
            entry.owners = owners;
            entry.based_on = based_on;
            entry.input_fields = input_fields;
            entry.hierarchical = hierarchical;
            entry.registers = registers;
        }
    }

    // Accumulation registers: documents that move this register.
    for (reg_guid, docs) in registrars_by_register {
        if let Some(name) = guid_to_name.get(&reg_guid) {
            let entry = extras.entry(name.clone()).or_default();
            let mut docs = docs;
            docs.sort_by(|a, b| {
                a.name
                    .cmp(&b.name)
                    .then_with(|| a.synonym.cmp(&b.synonym))
                    .then_with(|| a.guid.cmp(&b.guid))
            });
            entry.registrars = docs;
        }
    }

    // Functional options whose content GUID list includes the object, plus
    // the functional option -> storage object map (slot 2 of the record
    // header references the constant / attribute / register resource that
    // holds the option value).
    let mut fo_storages: std::collections::BTreeMap<String, FunctionalOptionStorage> =
        std::collections::BTreeMap::new();
    for (guid, desc, tokens, storage_guid) in options {
        if let Some(sg) = storage_guid {
            let storage = match object_kind_by_guid.get(sg.as_str()) {
                Some(ObjectKind::Constant) => all_meta
                    .get(&sg)
                    .map(|(_, name, _)| name.clone())
                    .or_else(|| guid_to_name.get(&sg).cloned())
                    .map(FunctionalOptionStorage::Constant)
                    .unwrap_or(FunctionalOptionStorage::Unresolved(sg.clone())),
                Some(kind) => match descriptor_details.get(&sg) {
                    Some((owner, owner_kind, attr)) => FunctionalOptionStorage::Attribute {
                        owner_kind: owner_kind.clone(),
                        owner: owner.clone(),
                        attribute: attr.clone(),
                    },
                    None => {
                        // A top-level non-constant object: keep the owning
                        // object kind/name with the option name as attribute
                        // only when the object is a catalog (attribute
                        // storage is resolved through nested descriptors in
                        // real bases; this is a structural fallback).
                        let owner = guid_to_name
                            .get(&sg)
                            .or_else(|| all_meta.get(&sg).map(|(_, n, _)| n))
                            .cloned()
                            .unwrap_or_default();
                        if **kind == ObjectKind::Catalog && !owner.is_empty() {
                            FunctionalOptionStorage::Attribute {
                                owner_kind: (**kind).clone(),
                                owner,
                                attribute: desc.name.clone(),
                            }
                        } else {
                            FunctionalOptionStorage::Unresolved(sg.clone())
                        }
                    }
                },
                None => match descriptor_details.get(&sg) {
                    Some((owner, owner_kind, attr)) => FunctionalOptionStorage::Attribute {
                        owner_kind: owner_kind.clone(),
                        owner: owner.clone(),
                        attribute: attr.clone(),
                    },
                    None => FunctionalOptionStorage::Unresolved(sg.clone()),
                },
            };
            fo_storages.insert(desc.name.clone(), storage);
        }
        let option_ref = MetadataRef {
            guid,
            kind_code: 2,
            name: desc.name,
            synonym: desc.synonym,
        };
        for token in tokens {
            let Some(name) = guid_to_name.get(&token) else {
                continue;
            };
            let entry = extras.entry(name.clone()).or_default();
            if !entry
                .functional_options
                .iter()
                .any(|r| r.guid == option_ref.guid)
            {
                entry.functional_options.push(option_ref.clone());
            }
        }
    }
    if !fo_storages.is_empty() {
        extras
            .entry(FUNCTIONAL_OPTION_STORAGE_EXTRAS_KEY.to_string())
            .or_default()
            .functional_option_storages = fo_storages;
    }

    // Document journals (class 26): header field 6 lists the documents that
    // belong to the journal -> attach the journal to each such document.
    for cf in files {
        let Ok(header) = ObjectHeader::decode(&cf.value) else {
            continue;
        };
        if object_kind_from_header(&cf.value, header.header_code())
            != Some(ObjectKind::DocumentJournal)
        {
            continue;
        }
        let Some(desc) = header
            .descriptor()
            .or_else(|| find_named_desc(&cf.value))
        else {
            continue;
        };
        let tokens = header.unique_sorted_guid_tokens_at(6);
        if tokens.is_empty() {
            continue;
        }
        let journal_ref = MetadataRef {
            guid: desc.guid.to_ascii_lowercase(),
            kind_code: 26,
            name: desc.name,
            synonym: desc.synonym,
        };
        for token in tokens {
            let Some(name) = guid_to_name.get(&token) else {
                continue;
            };
            let entry = extras.entry(name.clone()).or_default();
            if !entry
                .journals
                .iter()
                .any(|r| r.guid == journal_ref.guid)
            {
                entry.journals.push(journal_ref.clone());
            }
        }
    }

    // Sequences (CONFIG class 14 with the sequence header shape `[14, guid x4,
    // {2, desc, type}, content...]`): header field 6 lists the documents that
    // belong to the sequence.
    for cf in files {
        let Ok(seq) = SequenceHeader::decode(&cf.value) else {
            continue;
        };
        let tokens = seq.content_guids();
        if tokens.is_empty() {
            continue;
        }
        let seq_ref = MetadataRef {
            guid: seq.guid().to_ascii_lowercase(),
            kind_code: seq.kind_code(),
            name: seq.name().to_string(),
            synonym: seq.synonym().to_string(),
        };
        for token in tokens {
            let Some(name) = ref_target_to_name
                .get(&token)
                .or_else(|| descriptor_owner.get(&token))
            else {
                continue;
            };
            let entry = extras.entry(name.clone()).or_default();
            if !entry.sequences.iter().any(|s| s.guid == seq_ref.guid) {
                entry.sequences.push(seq_ref.clone());
            }
        }
    }

    // Role rights: CONFIG `<role_guid>.<n>` files contain the rights granted
    // to the role over objects and the configuration root. Class 6 is shared
    // with new-format sequences, so only role-shaped class 6 files qualify.
    let role_meta: HashMap<String, (String, String)> = files
        .iter()
        .filter(|cf| is_role_metadata(&cf.value))
        .filter_map(|cf| {
            let desc = object_metadata_info(&cf.value)
                .map(|(d, _, _)| d)
                .or_else(|| find_named_desc(&cf.value));
            match desc {
                Some(d) => Some((
                    d.guid.to_ascii_lowercase(),
                    (d.name, d.synonym),
                )),
                None if is_guid_token(&cf.filename) => Some((
                    cf.filename.to_ascii_lowercase(),
                    (cf.filename.clone(), cf.filename.clone()),
                )),
                None => None,
            }
        })
        .collect();
    let mut rights_by_object: HashMap<String, Vec<RoleRights>> = HashMap::new();
    let mut row_restrictions_by_object: HashMap<String, BTreeMap<String, Vec<String>>> =
        HashMap::new();
    let mut rls_templates: Vec<ConfigurationRlsTemplate> = Vec::new();
    for cf in files {
        let Some((base, suffix)) = cf.filename.rsplit_once('.') else {
            continue;
        };
        if !suffix.chars().all(|c| c.is_ascii_digit()) || !is_guid_token(base) {
            continue;
        }
        let role_guid = base.to_ascii_lowercase();
        let Some((role_name, _)) = role_meta.get(&role_guid) else {
            continue;
        };
        let rights_file = RoleRightsFile::parse(&cf.value);
        for entry in rights_file.entries() {
            if !guid_to_name.contains_key(&entry.object_guid) {
                continue;
            }
            let list = rights_by_object.entry(entry.object_guid.clone()).or_default();
            if !list.iter().any(|r| r.role_guid == role_guid) {
                list.push(RoleRights {
                    role_guid: role_guid.clone(),
                    role_name: role_name.clone(),
                    granted_rights: entry
                        .granted_rights
                        .iter()
                        .map(|guid| guid.as_str().to_string())
                        .collect(),
                });
            }
        }
        // Row-level restrictions decoded from the same role resource: attach
        // them to the object under the role name used by RightsManager.
        for restriction in rights_file.restrictions() {
            if !guid_to_name.contains_key(&restriction.object_guid) {
                continue;
            }
            let per_role = row_restrictions_by_object
                .entry(restriction.object_guid.clone())
                .or_default();
            let expressions = per_role.entry(role_name.clone()).or_default();
            if !expressions
                .iter()
                .any(|existing| existing == &restriction.expression)
            {
                expressions.push(restriction.expression.clone());
            }
        }
        // Access-restriction templates declared by the role resource: keep
        // them (with the declaring role) on the configuration-level entry so
        // Db::new can register them for RLS expansion for every loading path.
        for template in rights_file.templates() {
            let entry = ConfigurationRlsTemplate {
                role_guid: role_guid.clone(),
                role_name: role_name.clone(),
                signature: template.signature.clone(),
                name: template.name.clone(),
                params: template.params.clone(),
                body: template.body.clone(),
            };
            if !rls_templates.iter().any(|existing| existing == &entry) {
                rls_templates.push(entry);
            }
        }
    }
    let mut rights_objects: Vec<(String, Vec<RoleRights>)> = rights_by_object.into_iter().collect();
    rights_objects.sort_by(|a, b| a.0.cmp(&b.0));
    for (obj_guid, mut roles) in rights_objects {
        let Some(name) = guid_to_name.get(&obj_guid) else {
            continue;
        };
        roles.sort_by(|a, b| {
            a.role_name
                .cmp(&b.role_name)
                .then_with(|| a.role_guid.cmp(&b.role_guid))
        });
        extras.entry(name.clone()).or_default().rights = roles;
    }
    let mut restriction_objects: Vec<(String, BTreeMap<String, Vec<String>>)> =
        row_restrictions_by_object.into_iter().collect();
    restriction_objects.sort_by(|a, b| a.0.cmp(&b.0));
    for (obj_guid, roles) in restriction_objects {
        let Some(name) = guid_to_name.get(&obj_guid) else {
            continue;
        };
        let entry = extras.entry(name.clone()).or_default();
        for (role_name, expressions) in roles {
            let list = entry.row_restrictions.entry(role_name).or_default();
            for expression in expressions {
                if !list.iter().any(|existing| existing == &expression) {
                    list.push(expression);
                }
            }
        }
    }

    if !rls_templates.is_empty() {
        rls_templates.sort_by(|a, b| {
            a.role_name
                .cmp(&b.role_name)
                .then_with(|| a.role_guid.cmp(&b.role_guid))
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.signature.cmp(&b.signature))
                .then_with(|| a.body.cmp(&b.body))
        });
        let entry = extras
            .entry(RLS_TEMPLATES_EXTRAS_KEY.to_string())
            .or_default();
        entry.rls_templates = rls_templates;
    }

    // Exchange plans (class 35 in some bases, 36 in the new numbering): the
    // content collection lists the objects included in the exchange plan;
    // attach the plan to each loaded object.
    let mut plans_by_name: HashMap<String, Vec<MetadataRef>> = HashMap::new();
    for cf in files {
        let code = metadata_class_code(&cf.value);
        if !matches!(code, Some(35) | Some(36)) {
            continue;
        }
        let Some(desc) = object_metadata_info(&cf.value)
            .map(|(d, _, _)| d)
            .or_else(|| find_named_desc(&cf.value))
        else {
            continue;
        };
        let mapped_kind = mapping_by_guid
            .get(&desc.guid.to_ascii_lowercase())
            .map(|m| m.kind.as_str());
        let is_plan = match mapped_kind {
            Some(kind) => kind == "ExchangePlan",
            None => {
                code == Some(36) || object_collection(&cf.value, COLLECTION_EXCHANGE_CONTENT).is_some()
            }
        };
        if !is_plan {
            continue;
        }
        let Some(items) = object_collection(&cf.value, COLLECTION_EXCHANGE_CONTENT) else {
            continue;
        };
        let plan_ref = MetadataRef {
            guid: desc.guid.to_ascii_lowercase(),
            kind_code: code.unwrap_or(35),
            name: desc.name,
            synonym: desc.synonym,
        };
        for item in items {
            let Some(included) = find_named_desc(item) else {
                continue;
            };
            let list = plans_by_name.entry(included.name).or_default();
            if !list.iter().any(|r| r.guid == plan_ref.guid) {
                list.push(plan_ref.clone());
            }
        }
    }
    for (obj_name, plans) in plans_by_name {
        if !guid_to_name.values().any(|n| n == &obj_name) {
            continue;
        }
        extras.entry(obj_name).or_default().exchange_plans = plans;
    }

    for entry in extras.values_mut() {
        entry.functional_options.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.synonym.cmp(&b.synonym))
                .then_with(|| a.guid.cmp(&b.guid))
        });
        entry.journals.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.guid.cmp(&b.guid))
        });
        entry.exchange_plans.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.guid.cmp(&b.guid))
        });
        entry.sequences.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.guid.cmp(&b.guid))
        });
    }
    extras
}

/// `{0,{3,{1,0,<guid>},"Name",{1,"ru","Synonym"},...}}`
fn name_container_desc(value: &V8Value) -> Option<NamedDesc> {
    let list = value.as_list()?;
    if list.len() >= 2 && list[0].as_f64() == Some(0.0) {
        named_desc(&list[1])
    } else {
        None
    }
}

fn form_metadata_desc(value: &V8Value) -> Option<NamedDesc> {
    let top = value.as_list()?;
    if top.len() < 2 || top[0].as_f64() != Some(1.0) {
        return None;
    }
    let mut header = top[1].as_list()?;
    // Real 8.3 configurations wrap managed form metadata (typically the forms
    // of reports and data processors) in one more header level:
    // `{1,{1,{0,{12|13|14,<desc>,...},{0}}},0}` instead of
    // `{1,{0,{12|13|14,<desc>,...}},0}`. Unwrap those `[1, <inner>]` levels
    // until the `[0, <tag record>]` or direct legacy header is reached.
    let mut unwrapped = 0;
    while header.first().and_then(|v| v.as_f64()) == Some(1.0) && unwrapped < 4 {
        header = header.get(1)?.as_list()?;
        unwrapped += 1;
    }
    // Main descriptor container `{0,{12|13|14,<desc>,...},...}`. Tag 13 in
    // demo/older bases, 12 in the accounting configuration, 14 in HRM 3.1.
    if header.len() >= 2 && header[0].as_f64() == Some(0.0) {
        let inner = header[1].as_list()?;
        if inner.len() < 2 || !matches!(inner[0].as_f64(), Some(12.0) | Some(13.0) | Some(14.0)) {
            return None;
        }
        return named_desc(&inner[1]);
    }
    // Legacy direct form header `{1,{13,{3,<desc>,...},...},0}` observed on
    // business processes in UATPro/HRM. Class 12 is a common module and class
    // 14 a constant/filter criterion, so only 13 is accepted here.
    if header.len() >= 2 && header[0].as_f64() == Some(13.0) {
        return named_desc(&header[1]);
    }
    None
}

fn object_metadata_info(value: &V8Value) -> Option<(NamedDesc, Option<String>, Option<i64>)> {
    let top = value.as_list()?;
    if top.len() < 3 || top[0].as_f64() != Some(1.0) {
        return None;
    }
    let header = top[1].as_list()?;
    if header.len() < 2 {
        return None;
    }
    // The main descriptor is nested inside the header payload in real 8.3
    // metadata (e.g. header = [14, {27,{2,{1,{0,0,guid},"Name",...},...},...}]),
    // so search the header recursively for the first named descriptor.
    let desc = header[1..].iter().find_map(find_named_desc)?;
    let type_guid = header.get(3).and_then(value_token).map(str::to_string);
    let header_code = header[0].as_f64().map(|n| n as i64);
    Some((desc, type_guid, header_code))
}

/// Direct GUID tokens of the metadata header's positional slots. The slot that
/// carries the reference-type GUID (used by attribute `{"Pattern",{"#",guid}}`
/// records) differs by kind: catalogs/documents use `header[3]`, enumerations
/// `header[1]`, tasks/business processes `header[5]`, chart kinds `header[4]`.
/// Without Params `.si` mappings (`.cf` files) these aliases let reference
/// attributes resolve to their object names.
fn header_type_guid_aliases(value: &V8Value) -> Vec<String> {
    let Some(top) = value.as_list() else {
        return Vec::new();
    };
    if top.first().and_then(|v| v.as_f64()) != Some(1.0) {
        return Vec::new();
    }
    let Some(header) = top.get(1).and_then(V8Value::as_list) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for slot in header.iter().skip(1) {
        let Some(token) = value_token(slot) else {
            continue;
        };
        if is_guid_token(token) {
            let lower = token.to_ascii_lowercase();
            if !out.contains(&lower) {
                out.push(lower);
            }
        }
    }
    out
}

fn collect_named_descs(value: &V8Value, out: &mut Vec<NamedDesc>) {
    if let Some(desc) = named_desc(value) {
        out.push(desc);
        return;
    }
    if let V8Value::List(items) = value {
        for item in items {
            collect_named_descs(item, out);
        }
    }
}

fn collect_form_refs(
    value: &V8Value,
    forms_by_guid: &HashMap<String, FormMeta>,
    out: &mut Vec<String>,
    seen: &mut Vec<String>,
) {
    match value {
        V8Value::Atom(token) | V8Value::Str(token) => {
            let key = token.to_ascii_lowercase();
            if forms_by_guid.contains_key(&key) && !seen.contains(&key) {
                seen.push(key.clone());
                out.push(key);
            }
        }
        V8Value::List(items) => {
            for item in items {
                collect_form_refs(item, forms_by_guid, out, seen);
            }
        }
        _ => {}
    }
}

fn find_ts_desc(value: &V8Value) -> Option<NamedDesc> {
    if let V8Value::List(items) = value {
        if items.len() > 5 && items[0].as_f64() == Some(11.0) {
            if let Some(desc) = name_container_desc(&items[5]) {
                return Some(desc);
            }
        }
        for item in items {
            if let Some(desc) = find_ts_desc(item) {
                return Some(desc);
            }
        }
    }
    None
}

fn num_u32(value: Option<&V8Value>) -> u32 {
    value
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite() && *n >= 0.0 && *n <= u32::MAX as f64)
        .map(|n| n as u32)
        .unwrap_or(0)
}

fn parse_type_spec(value: &V8Value, type_map: &HashMap<String, String>) -> TypeDef {
    let Some(list) = value.as_list() else {
        return TypeDef::Any;
    };
    let Some(code) = list.first().and_then(|v| v.as_str()) else {
        return TypeDef::Any;
    };
    match code {
        "N" => TypeDef::Number {
            length: num_u32(list.get(1)),
            precision: num_u32(list.get(2)),
        },
        "S" => TypeDef::String {
            length: num_u32(list.get(1)),
        },
        "D" => {
            // Internal date pattern: `{"D"}` is date/time, `{"D","D"}`
            // sets date composition to Date (date only, time truncated).
            if list.get(1).and_then(|v| v.as_str()) == Some("D") {
                TypeDef::DateOnly
            } else {
                TypeDef::Date
            }
        }
        "T" => TypeDef::Date,
        "B" | "L" => TypeDef::Boolean,
        "#" => {
            let guid = list
                .get(1)
                .and_then(value_token)
                .map(str::to_ascii_lowercase);
            if let Some(g) = guid.as_deref() {
                if matches!(
                    crate::meta::standard_form_type_guid(g),
                    Some(crate::meta::FormType::Uuid)
                ) {
                    return TypeDef::Uuid;
                }
            }
            match guid.and_then(|g| type_map.get(&g)) {
                Some(object) => TypeDef::Ref {
                    object: object.clone(),
                },
                None => TypeDef::Any,
            }
        }
        _ => TypeDef::Any,
    }
}

fn parse_pattern_type(value: &V8Value, type_map: &HashMap<String, String>) -> Option<TypeDef> {
    let list = value.as_list()?;
    if list.len() < 2 || list[0].as_str() != Some("Pattern") {
        return None;
    }
    // Composite attribute types list more than one type record after
    // `"Pattern"`; `TypeDef` cannot express a union, so keep it as `Any`
    // instead of silently keeping only the first alternative as the type.
    if list.len() > 2 {
        return Some(TypeDef::Any);
    }
    Some(parse_type_spec(&list[1], type_map))
}

/// Finds the value-type `{Pattern, {...}}` record inside a constant metadata
/// file (constants have no attributes collection; the type is stored directly
/// in the object header, e.g. class 16 `{16, {27, {2, desc, {Pattern, ...}},...}}`).
fn constant_value_type(
    value: &V8Value,
    type_map: &HashMap<String, String>,
) -> Option<TypeDef> {
    fn walk(v: &V8Value, type_map: &HashMap<String, String>, out: &mut Option<TypeDef>) {
        if out.is_some() {
            return;
        }
        if let V8Value::List(items) = v {
            if items.len() >= 2 && items[0].as_str() == Some("Pattern") {
                *out = parse_pattern_type(v, type_map);
                return;
            }
            for item in items {
                walk(item, type_map, out);
                if out.is_some() {
                    break;
                }
            }
        }
    }
    let mut out = None;
    walk(value, type_map, &mut out);
    out
}

fn parse_attr_descriptor(
    value: &V8Value,
    type_map: &HashMap<String, String>,
    role: AttributeRole,
) -> Option<Attribute> {
    let list = value.as_list()?;
    if list.len() < 3 || list[0].as_f64() != Some(2.0) {
        return None;
    }
    let desc = named_desc(&list[1])?;
    let ty = parse_pattern_type(&list[2], type_map)?;
    Some(Attribute {
        name: desc.name,
        synonym: desc.synonym,
        ty,
        required: false,
        role,
    })
}

fn collect_attr_descriptors(
    value: &V8Value,
    type_map: &HashMap<String, String>,
    out: &mut Vec<Attribute>,
) {
    collect_attr_descriptors_with_role(value, type_map, AttributeRole::Attribute, out);
}

fn collect_attr_descriptors_with_role(
    value: &V8Value,
    type_map: &HashMap<String, String>,
    role: AttributeRole,
    out: &mut Vec<Attribute>,
) {
    if let Some(attr) = parse_attr_descriptor(value, type_map, role.clone()) {
        out.push(attr);
        return;
    }
    if let V8Value::List(items) = value {
        for item in items {
            collect_attr_descriptors_with_role(item, type_map, role.clone(), out);
        }
    }
}

/// Metadata CONFIG collection GUIDs that store register dimensions, resources
/// and attributes per register kind. Verified against real ZUP 3.1 and UPP
/// 1.3 configurations: every register kind uses its own three collection GUIDs
/// (the generic `3daea016-...` attribute collection stays empty on registers).
fn register_collection_role(guid: &str) -> Option<AttributeRole> {
    let plain = guid.trim_start_matches('{').trim_end_matches('}').to_ascii_lowercase();
    match plain.as_str() {
        // AccumulationRegister
        "b64d9a43-1642-11d6-a3c7-0050bae0a776" => Some(AttributeRole::Dimension),
        "b64d9a41-1642-11d6-a3c7-0050bae0a776" => Some(AttributeRole::Resource),
        "b64d9a42-1642-11d6-a3c7-0050bae0a776" => Some(AttributeRole::Attribute),
        // CalculationRegister
        "b12fc850-8210-43c8-ae05-89567e698fbb" => Some(AttributeRole::Dimension),
        "702b33ad-843e-41aa-8064-112cd38cc92c" => Some(AttributeRole::Resource),
        "1b304502-2216-440b-960f-60decd04bb5d" => Some(AttributeRole::Attribute),
        // InformationRegister
        "13134203-f60b-11d5-a3c7-0050bae0a776" => Some(AttributeRole::Dimension),
        "13134202-f60b-11d5-a3c7-0050bae0a776" => Some(AttributeRole::Resource),
        "a2207540-1400-11d6-a3c7-0050bae0a776" => Some(AttributeRole::Attribute),
        // AccountingRegister
        "35b63b9d-0adf-4625-a047-10ae874c19a3" => Some(AttributeRole::Dimension),
        "63405499-7491-4ce3-ac72-43433cbe4112" => Some(AttributeRole::Resource),
        "9d28ee33-9c7e-4a1b-8f13-50aa9b36607b" => Some(AttributeRole::Attribute),
        _ => None,
    }
}

fn extract_object_contents(
    value: &V8Value,
    type_map: &HashMap<String, String>,
    forms_by_guid: &HashMap<String, FormMeta>,
) -> (Vec<Attribute>, Vec<TabularSection>, Vec<String>) {
    let mut attributes = Vec::new();
    let mut tabular_sections = Vec::new();
    if let Some(top) = value.as_list() {
        // Top-level metadata object layout: [1, header, collection_count, collection...].
        if top.len() > 3 {
            for collection in &top[3..] {
                let Some(coll) = collection.as_list() else {
                    continue;
                };
                if coll.len() < 2 {
                    continue;
                }
                let collection_role = coll
                    .first()
                    .and_then(|v| v.as_atom())
                    .and_then(register_collection_role)
                    .unwrap_or(AttributeRole::Attribute);
                let mut has_ts = false;
                for item in &coll[2..] {
                    if let Some(desc) = find_ts_desc(item) {
                        has_ts = true;
                        let mut ts_attrs = Vec::new();
                        collect_attr_descriptors(item, type_map, &mut ts_attrs);
                        tabular_sections.push(TabularSection {
                            name: desc.name,
                            synonym: desc.synonym,
                            attributes: ts_attrs,
                        });
                    }
                }
                if !has_ts {
                    for item in &coll[2..] {
                        if item.as_list().is_none() {
                            continue;
                        }
                        collect_attr_descriptors_with_role(
                            item,
                            type_map,
                            collection_role.clone(),
                            &mut attributes,
                        );
                    }
                }
            }
        }
    }
    let mut forms = Vec::new();
    let mut seen = Vec::new();
    collect_form_refs(value, forms_by_guid, &mut forms, &mut seen);
    (attributes, tabular_sections, forms)
}

/// Attaches the referenced forms to `object` by moving them out of
/// `forms_by_guid` (only forms referenced by several objects are cloned; the
/// reference count map is decremented as each owner takes its forms).
fn attach_moved_forms(
    object: &mut MetadataObject,
    form_keys: Vec<String>,
    forms_by_guid: &mut HashMap<String, FormMeta>,
    remaining_refs: &mut HashMap<String, usize>,
) {
    for key in form_keys {
        let left = remaining_refs
            .get_mut(&key)
            .map(|count| {
                *count = count.saturating_sub(1);
                *count
            })
            .unwrap_or(0);
        let form = if left == 0 {
            forms_by_guid.remove(&key)
        } else {
            forms_by_guid.get(&key).cloned()
        };
        if let Some(form) = form {
            object.forms.push(form);
        }
    }
}

fn infer_form_kind(name: &str) -> FormKind {
    let lower = name.to_lowercase();
    if lower.contains("списк") || lower.contains("list") {
        FormKind::List
    } else if lower.contains("выбор") || lower.contains("choice") {
        FormKind::Choice
    } else {
        FormKind::Item
    }
}

pub(crate) fn kind_from_header_code(code: Option<i64>) -> Option<ObjectKind> {
    // Unambiguous metadata class codes seen on real 8.3 configurations
    // (both the 3.0.111 accounting/BP boxes and UATPro 2.2): 16 Const,
    // 20 Enum, 28 AccumRg, 33 InfoRg/Task, 40/38 Document, 56/54/57 Catalog,
    // 19 Report, 17 DataProcessor, 32 ChartOfAccounts,
    // 34 ChartOfCharacteristicTypes, 36 ExchangePlan, 11 ExternalDataSource.
    // Ambiguous codes (14 Constant/FilterCriterion/old Sequence, 26
    // DocumentJournal/old AccumRg, 30 BusinessProcess/old InfoRg, 6 Role/Sequence,
    // 21 Subsystem/CalculationRegister, 22 Subsystem/AccountingRegister,
    // 35 ExchangePlan/ChartOfCalculationTypes) are resolved by header shape in
    // `object_kind_from_header`.
    match code {
        Some(16) | Some(15) | Some(14) => Some(ObjectKind::Constant),
        Some(20) => Some(ObjectKind::Enumeration),
        Some(25) => Some(ObjectKind::DocumentJournal),
        Some(27) | Some(29) => Some(ObjectKind::InformationRegister),
        Some(28) => Some(ObjectKind::AccumulationRegister),
        Some(26) => Some(ObjectKind::AccumulationRegister),
        Some(30) => Some(ObjectKind::InformationRegister),
        Some(33) => Some(ObjectKind::InformationRegister),
        Some(38) | Some(39) | Some(40) => Some(ObjectKind::Document),
        Some(47) | Some(51) | Some(52) | Some(53) | Some(54) | Some(55) | Some(56)
        | Some(57) => Some(ObjectKind::Catalog),
        Some(19) => Some(ObjectKind::Report),
        Some(17) => Some(ObjectKind::DataProcessor),
        Some(32) => Some(ObjectKind::ChartOfAccounts),
        Some(34) => Some(ObjectKind::ChartOfCharacteristicTypes),
        Some(36) => Some(ObjectKind::ExchangePlan),
        Some(11) => Some(ObjectKind::ExternalDataSource),
        _ => None,
    }
}

fn header_fields(value: &V8Value) -> Option<&[V8Value]> {
    let top = value.as_list()?;
    if top.first()?.as_f64() != Some(1.0) {
        return None;
    }
    top.get(1)?.as_list()
}

/// New-style FilterCriterion headers reuse class 14: `h[1]` is a GUID atom
/// and `h[5]` is a `{2, descriptor, {Pattern, ...}}` container, while an old
/// class-14 Constant has its descriptor directly in `h[1]` (not a GUID atom).
/// Class-14 sequences also have GUID atoms in `h[1]` and a descriptor at
/// `h[5][1]`, but their pattern list is boolean (`{Pattern,{B}}`), whereas a
/// FilterCriterion either wraps the descriptor in a container (`{2,{0,desc},..}`)
/// or carries a reference-typed pattern list (`{Pattern,{"#",guid},...}`).
fn is_filter_criterion_header(value: &V8Value) -> bool {
    let Some(header) = header_fields(value) else {
        return false;
    };
    if header.first().and_then(|v| v.as_f64()) != Some(14.0) {
        return false;
    }
    let h1_is_guid = header
        .get(1)
        .and_then(value_token)
        .map(is_guid_token)
        .unwrap_or(false);
    if !h1_is_guid {
        return false;
    }
    let Some(tail) = header.get(5).and_then(V8Value::as_list) else {
        return false;
    };
    if tail.first().and_then(|v| v.as_f64()) != Some(2.0) {
        return false;
    }
    if tail.get(1).and_then(V8Value::as_list).is_none() {
        return false;
    }
    if named_desc(tail.get(1).unwrap()).is_none() {
        // Wrapped descriptor container: `{2,{0,desc},{Pattern,{B}}}`.
        return true;
    }
    // Direct descriptor: a FilterCriterion lists reference types
    // (`{Pattern,{"#",guid},...}`), a legacy sequence has a boolean pattern.
    tail.get(2)
        .and_then(V8Value::as_list)
        .filter(|pattern| pattern.first().and_then(value_token) == Some("Pattern"))
        .and_then(|pattern| pattern.get(1))
        .and_then(V8Value::as_list)
        .and_then(|types| types.first())
        .and_then(value_token)
        == Some("#")
}

fn is_task_header(value: &V8Value) -> bool {
    let Some(header) = header_fields(value) else {
        return false;
    };
    header.first().and_then(|v| v.as_f64()) == Some(33.0)
        && header.get(2).and_then(|v| v.as_f64()) == Some(0.0)
}

fn is_business_process_header(value: &V8Value) -> bool {
    let Some(header) = header_fields(value) else {
        return false;
    };
    header.first().and_then(|v| v.as_f64()) == Some(30.0)
        && header.get(1).and_then(V8Value::as_list).is_some()
}

fn is_accumulation_register_code26_header(value: &V8Value) -> bool {
    let Some(header) = header_fields(value) else {
        return false;
    };
    header.first().and_then(|v| v.as_f64()) == Some(26.0) && header.len() >= 22
}

/// Class 35 is shared by ExchangePlan (BP 3.0.111) and
/// ChartOfCalculationTypes (BP and UAT). ExchangePlan headers carry a GUID
/// atom in `h[1]` and the exchange content collection; ChartOfCalculationTypes
/// wraps its descriptor in a list at `h[1]`.
fn is_exchange_plan_header(value: &V8Value) -> bool {
    if object_collection(value, COLLECTION_EXCHANGE_CONTENT).is_some() {
        return true;
    }
    let Some(header) = header_fields(value) else {
        return false;
    };
    header.first().and_then(|v| v.as_f64()) == Some(35.0)
        && header.get(1).and_then(V8Value::as_list).is_none()
        && header
            .get(1)
            .and_then(value_token)
            .map(is_guid_token)
            .unwrap_or(false)
}

/// Resolve an object kind from the CONFIG header code using the header shape
/// to disambiguate class codes shared by two kinds (6, 14, 21, 22, 26, 30, 33,
/// 35).
/// Periodicity flag of an information register metadata record: header slot 18
/// stores the register periodicity (0 = nonperiodic, 1.. = period kind).
fn info_register_periodic_from_header(value: &V8Value) -> Option<bool> {
    let header = value
        .as_list()?
        .get(1)?
        .as_list()?;
    if header.len() < 36 {
        return None;
    }
    let code = header.get(18)?.as_f64()?;
    Some(code != 0.0)
}

fn header_shape(value: &V8Value) -> (usize, usize) {
    let top_len = value.as_list().map(|t| t.len()).unwrap_or(0);
    let hlen = value
        .as_list()
        .and_then(|t| t.get(1))
        .and_then(V8Value::as_list)
        .map(|h| h.len())
        .unwrap_or(0);
    (top_len, hlen)
}

fn header_h1_is_guid(value: &V8Value) -> bool {
    value
        .as_list()
        .and_then(|t| t.get(1))
        .and_then(V8Value::as_list)
        .and_then(|h| h.get(1))
        .and_then(value_token)
        .map(is_guid_token)
        .unwrap_or(false)
}

fn header_h1_is_list(value: &V8Value) -> bool {
    value
        .as_list()
        .and_then(|t| t.get(1))
        .and_then(V8Value::as_list)
        .and_then(|h| h.get(1))
        .and_then(V8Value::as_list)
        .is_some()
}

/// Class 19 is shared between Enumeration (old numbering: 7-element top list,
/// 20 header fields, observed on HRM 3.1 / UPP 1.3 `.cf`) and Report
/// (8-element top list, 18 header fields on BP/UAT/HRM/UPP). Shape decides;
/// small synthetic headers keep the new-numbering Report meaning.
fn is_old_enumeration_code19(value: &V8Value) -> bool {
    let (top_len, hlen) = header_shape(value);
    (top_len == 7 && hlen >= 19) || hlen == 20
}

/// Old-numbering class 16 is shared by Constant (3-element top list),
/// Enumeration (7-element top list) and DataProcessor (8-element top list,
/// 12 header fields) on HRM 3.1 / UPP 1.3 `.cf`.
fn kind_for_code16(value: &V8Value) -> ObjectKind {
    let (top_len, hlen) = header_shape(value);
    if top_len == 8 && hlen >= 10 && hlen <= 14 {
        ObjectKind::DataProcessor
    } else if top_len == 7 {
        ObjectKind::Enumeration
    } else {
        ObjectKind::Constant
    }
}

/// Old-numbering class 20 is shared by Enumeration (7-element top list),
/// AccountingRegister (9-element top list, 29 header fields on UPP),
/// Report (8-element top list, 19 header fields on HRM 3.1) and non-object
/// subsystem/common-command metadata (4-element top list). `None` means the
/// file is not a configuration object.
fn kind_for_code20(value: &V8Value) -> Option<ObjectKind> {
    let (top_len, hlen) = header_shape(value);
    match top_len {
        4 => None,
        9 if hlen >= 27 => Some(ObjectKind::AccountingRegister),
        8 if hlen >= 17 => Some(ObjectKind::Report),
        7 => Some(ObjectKind::Enumeration),
        _ => Some(ObjectKind::Enumeration),
    }
}

/// Old-numbering class 21 shares Subsystem (4-element top list, descriptor at
/// header[1], handled by `is_subsystem_metadata`), AccountingRegister
/// (9-element top list, 30 header fields on UPP) and CalculationRegister
/// (10-element top list, 33 header fields).
fn kind_for_code21(value: &V8Value) -> Option<ObjectKind> {
    if is_subsystem_metadata(value) {
        return None;
    }
    let (top_len, hlen) = header_shape(value);
    if top_len == 9 && hlen <= 32 {
        Some(ObjectKind::AccountingRegister)
    } else {
        Some(ObjectKind::CalculationRegister)
    }
}

/// Old-numbering classes 24/25 carry DocumentJournal (7-element top list),
/// BusinessProcess (8-element top list, 41/42 header fields on UPP) and
/// ChartOfAccounts (10-element top list, 48/49 header fields).
fn kind_for_code24_25(value: &V8Value) -> ObjectKind {
    let (top_len, _) = header_shape(value);
    if top_len == 10 {
        ObjectKind::ChartOfAccounts
    } else if top_len == 8 {
        ObjectKind::BusinessProcess
    } else {
        ObjectKind::DocumentJournal
    }
}

/// Old-numbering class 26 carries AccumulationRegister (9-element top list,
/// 26 header fields), DocumentJournal (7-element top list), ExchangePlan
/// (8-element top list, 40 fields) and ChartOfCharacteristicTypes (8-element
/// top list, 50 fields on UPP).
fn kind_for_code26(value: &V8Value) -> ObjectKind {
    let (top_len, hlen) = header_shape(value);
    if top_len == 8 {
        if hlen >= 50 {
            ObjectKind::ChartOfCharacteristicTypes
        } else {
            ObjectKind::ExchangePlan
        }
    } else if top_len == 7 {
        ObjectKind::DocumentJournal
    } else if top_len == 9 {
        ObjectKind::AccumulationRegister
    } else if hlen >= 22 {
        ObjectKind::AccumulationRegister
    } else {
        ObjectKind::DocumentJournal
    }
}

/// Old-numbering class 27: InformationRegister (9-element top list) or
/// ChartOfCharacteristicTypes (8-element top list, 51 fields on UPP).
fn kind_for_code27(value: &V8Value) -> ObjectKind {
    let (top_len, _) = header_shape(value);
    if top_len == 9 {
        ObjectKind::InformationRegister
    } else {
        ObjectKind::ChartOfCharacteristicTypes
    }
}

/// Old-numbering class 28: AccumulationRegister (9-element top list, 26
/// fields), ExchangePlan (8-element top list, 41 fields) or Task (9-element
/// top list, 45 fields on UPP).
fn kind_for_code28(value: &V8Value) -> ObjectKind {
    let (top_len, hlen) = header_shape(value);
    if top_len == 8 {
        ObjectKind::ExchangePlan
    } else if top_len == 9 && hlen >= 45 {
        ObjectKind::Task
    } else {
        ObjectKind::AccumulationRegister
    }
}

/// Class 32 is shared by InformationRegister (old numbering: 9-element top
/// list, 37 header fields on HRM/UPP `.cf`), Task (9-element top list, 50
/// fields, descriptor at header[1] on UPP), ChartOfAccounts (new numbering:
/// 10-element top list, ~57 header fields on UAT/UPP) and
/// ChartOfCharacteristicTypes (old HRM entry with 8-element top list, 56
/// header fields). Unknown shapes default to ChartOfAccounts.
fn kind_for_code32(value: &V8Value) -> ObjectKind {
    let (top_len, hlen) = header_shape(value);
    if top_len == 9 {
        if hlen >= 45 && header_h1_is_list(value) {
            ObjectKind::Task
        } else {
            ObjectKind::InformationRegister
        }
    } else if top_len <= 8 && hlen >= 50 {
        ObjectKind::ChartOfCharacteristicTypes
    } else {
        ObjectKind::ChartOfAccounts
    }
}

/// Old-numbering class 33 (UPP 1.3 `.cf`) mixes InformationRegister
/// (9-element top list, 39 fields), Document (8-element top list, 45 fields),
/// ExchangePlan (46 fields), ChartOfCharacteristicTypes (57 fields) and
/// ChartOfCalculationTypes (60 fields), plus the new-numbering Task shape.
/// Small synthetic headers keep the new-numbering InformationRegister meaning.
fn kind_for_code33(value: &V8Value) -> Option<ObjectKind> {
    if is_task_header(value) {
        return Some(ObjectKind::Task);
    }
    let (top_len, hlen) = header_shape(value);
    if top_len == 8 && hlen >= 40 && hlen != 39 {
        Some(if hlen >= 60 {
            ObjectKind::ChartOfCalculationTypes
        } else if hlen >= 55 {
            ObjectKind::ChartOfCharacteristicTypes
        } else if hlen == 46 {
            ObjectKind::ExchangePlan
        } else if hlen <= 45 {
            ObjectKind::Document
        } else {
            ObjectKind::InformationRegister
        })
    } else {
        Some(ObjectKind::InformationRegister)
    }
}

/// Old-numbering class 34 (UPP 1.3 `.cf`) mixes Document (8-element top list,
/// 46 header fields) and ChartOfCharacteristicTypes (8-element top list, 59
/// fields); HRM 3.1/UAT class-34 entries are ChartOfCharacteristicTypes.
fn kind_for_code34(value: &V8Value) -> ObjectKind {
    let (top_len, hlen) = header_shape(value);
    if top_len == 8 && hlen <= 50 {
        ObjectKind::Document
    } else {
        ObjectKind::ChartOfCharacteristicTypes
    }
}

/// Old-numbering classes 36/37 carry both Documents and ExchangePlans; the
/// exchange-content collection or the longer ExchangePlan header (50 vs 49
/// fields for class 36, 51 vs 50 for class 37) distinguishes them. Small
/// synthetic headers keep the new-numbering ExchangePlan meaning for 36.
fn kind_for_document_or_exchange_plan(value: &V8Value, code: i64) -> ObjectKind {
    if is_exchange_plan_header(value) {
        return ObjectKind::ExchangePlan;
    }
    let (top_len, hlen) = header_shape(value);
    if code == 36 && top_len <= 5 {
        return ObjectKind::ExchangePlan;
    }
    let threshold = match code {
        36 => 50,
        37 => 51,
        _ => usize::MAX,
    };
    if hlen >= threshold {
        ObjectKind::ExchangePlan
    } else {
        ObjectKind::Document
    }
}

/// Old-numbering constants (UPP 1.3 class 11/13, HRM 3.1 class 5) expose a
/// 3-slot top record whose `header[1]` is a nested value container
/// (`{25|27, {2, desc, {Pattern,...}}, ...}`), unlike new ExternalDataSource
/// (7-slot top record / flat descriptor) and object-form class 13 records
/// (`{13, {3,desc}, ...}` where `header[1]` is the descriptor itself).
fn is_legacy_nested_constant_header(value: &V8Value) -> bool {
    let (top_len, hlen) = header_shape(value);
    if top_len != 3 || hlen < 8 {
        return false;
    }
    let Some(h1_value) = value
        .as_list()
        .and_then(|top| top.get(1))
        .and_then(V8Value::as_list)
        .and_then(|header| header.get(1))
    else {
        return false;
    };
    let Some(h1) = h1_value.as_list() else {
        return false;
    };
    h1.len() > 2 && named_desc(h1_value).is_none()
}

fn object_kind_from_header(value: &V8Value, code: Option<i64>) -> Option<ObjectKind> {
    match code {
        Some(45) | Some(46) | Some(47) | Some(51) | Some(52) | Some(53) | Some(54)
        | Some(55) | Some(56) | Some(57) => Some(ObjectKind::Catalog),
        Some(38) | Some(39) | Some(40) => Some(ObjectKind::Document),
        Some(5) => {
            if is_legacy_nested_constant_header(value) {
                Some(ObjectKind::Constant)
            } else if header_shape(value).0 >= 4 {
                Some(ObjectKind::Sequence)
            } else {
                Some(ObjectKind::Constant)
            }
        }
        Some(13) => {
            if is_legacy_nested_constant_header(value) {
                Some(ObjectKind::Constant)
            } else {
                None
            }
        }
        Some(20) => kind_for_code20(value),
        Some(15) => Some(ObjectKind::Constant),
        Some(16) => Some(kind_for_code16(value)),
        Some(14) => {
            let old_filter_shape = value
                .as_list()
                .map(|t| t.len() >= 5)
                .unwrap_or(false)
                && header_h1_is_guid(value);
            if is_filter_criterion_header(value) || old_filter_shape {
                Some(ObjectKind::FilterCriterion)
            } else if SequenceHeader::decode(value).is_ok() {
                Some(ObjectKind::Sequence)
            } else {
                Some(ObjectKind::Constant)
            }
        }
        Some(6) => {
            if SequenceHeader::decode(value).is_ok() {
                Some(ObjectKind::Sequence)
            } else {
                None // Role shares class 6 with new-format sequences.
            }
        }
        Some(28) => Some(kind_for_code28(value)),
        Some(24) | Some(25) => Some(kind_for_code24_25(value)),
        Some(26) => Some(kind_for_code26(value)),
        Some(27) => Some(kind_for_code27(value)),
        Some(29) => Some(ObjectKind::InformationRegister),
        Some(18) => Some(ObjectKind::Enumeration),
        Some(30) => {
            if is_business_process_header(value) {
                Some(ObjectKind::BusinessProcess)
            } else {
                Some(ObjectKind::InformationRegister)
            }
        }
        Some(33) => kind_for_code33(value),
        Some(19) => {
            if is_old_enumeration_code19(value) {
                Some(ObjectKind::Enumeration)
            } else {
                Some(ObjectKind::Report)
            }
        }
        Some(17) => Some(ObjectKind::DataProcessor),
        Some(32) => Some(kind_for_code32(value)),
        Some(34) => Some(kind_for_code34(value)),
        Some(35) => {
            if is_exchange_plan_header(value) {
                Some(ObjectKind::ExchangePlan)
            } else {
                Some(ObjectKind::ChartOfCalculationTypes)
            }
        }
        Some(36) | Some(37) => {
            Some(kind_for_document_or_exchange_plan(value, code.unwrap_or(36)))
        }
        Some(22) => {
            if is_subsystem_metadata(value) {
                None
            } else {
                Some(ObjectKind::AccountingRegister)
            }
        }
        Some(21) => kind_for_code21(value),
        Some(11) => {
            if is_legacy_nested_constant_header(value) {
                Some(ObjectKind::Constant)
            } else {
                Some(ObjectKind::ExternalDataSource)
            }
        }
        _ => None,
    }
}

/// Whether a metadata file is a subsystem: class 22 in the new 8.3 numbering
/// (UATPro/BP), or class 21 with the old subsystem header shape (class 21 is
/// CalculationRegister in the new numbering, whose header[1] is a GUID atom).
fn is_subsystem_metadata(value: &V8Value) -> bool {
    let Some(code) = metadata_class_code(value) else {
        return false;
    };
    if code != 22 && code != 21 {
        return false;
    }
    let Some(top) = value.as_list() else {
        return false;
    };
    let Some(inner) = top.get(1).and_then(|v| v.as_list()) else {
        return false;
    };
    // Real subsystems at class 22 (new numbering) and class 21 (old
    // numbering) carry a named descriptor (directly or in a container) at
    // header[1]. Class 21 CalculationRegister and an accounting register that
    // happens to use code 22 have a GUID/number at header[1] instead.
    inner
        .get(1)
        .and_then(|v| {
            if v.as_list().is_some() {
                named_desc(v).or_else(|| find_named_desc(v))
            } else {
                None
            }
        })
        .is_some()
}

/// Role metadata shares class code 6 with new-format sequences.
fn is_role_metadata(value: &V8Value) -> bool {
    metadata_class_code(value) == Some(6) && SequenceHeader::decode(value).is_err()
}

fn extract_version_from_files(files: &[ConfigFile]) -> Option<String> {
    fn max_int(value: &V8Value) -> Option<i64> {
        match value {
            V8Value::Num(n)
                if n.is_finite()
                    && n.fract() == 0.0
                    && *n >= i64::MIN as f64
                    && *n <= i64::MAX as f64 =>
            {
                Some(*n as i64)
            }
            V8Value::List(items) => items
                .iter()
                .filter_map(max_int)
                .max(),
            _ => None,
        }
    }
    let file = files
        .iter()
        .find(|f| f.filename.eq_ignore_ascii_case("version"))?;
    max_int(&file.value)
        .filter(|n| *n > 0)
        .map(|n| n.to_string())
}

/// Raw metadata class code (`top[1][0]`) of a decoded metadata file.
fn metadata_class_code(value: &V8Value) -> Option<i64> {
    let top = value.as_list()?;
    if top.first()?.as_f64() != Some(1.0) {
        return None;
    }
    let inner = top.get(1)?.as_list()?;
    inner.first()?.as_f64().map(|n| n as i64)
}

/// Parse all subsystem metadata files (class 21) and resolve their content
/// and child references against the metadata name index of the configuration.
#[cfg(test)]
fn parse_subsystems(files: &[ConfigFile]) -> Vec<Subsystem> {
    parse_subsystems_impl(files).0
}

fn parse_subsystems_impl(files: &[ConfigFile]) -> (Vec<Subsystem>, Vec<MetadataRef>) {
    // Index every metadata file by its GUID: (class code, name, synonym).
    let mut names: HashMap<String, (i64, String, String)> = HashMap::new();
    for cf in files {
        if !is_guid_token(&cf.filename) {
            continue;
        }
        let Some(code) = metadata_ref_class_code(&cf.value) else {
            continue;
        };
        let desc = object_metadata_info(&cf.value)
            .map(|(d, _, _)| d)
            .or_else(|| form_metadata_desc(&cf.value))
            .or_else(|| find_named_desc(&cf.value));
        if let Some(desc) = desc {
            names.insert(
                desc.guid.to_ascii_lowercase(),
                (code, desc.name, desc.synonym),
            );
        }
    }

    struct RawSub {
        desc: NamedDesc,
        guid: String,
        comment: String,
        content_guids: Vec<String>,
        child_guids: Vec<String>,
    }
    let mut raw: Vec<RawSub> = Vec::new();
    for cf in files {
        if !is_subsystem_metadata(&cf.value) {
            continue;
        }
        let Some(top) = cf.value.as_list() else {
            continue;
        };
        let Some(inner) = top.get(1).and_then(|v| v.as_list()) else {
            continue;
        };
        // Subsystem header: {2,{1,0,guid},"Name",{1,"ru","Synonym"},...}
        let Some(desc) = inner
            .get(1)
            .and_then(named_desc)
            .or_else(|| inner.get(1).and_then(find_named_desc))
            .or_else(|| find_named_desc(&cf.value))
        else {
            continue;
        };
        let guid = desc.guid.to_ascii_lowercase();
        // Comment is the string directly following the synonym in the header
        // (`{3, desc, "Name", {"ru","Synonym"}, "Comment", ...}`).
        let comment = inner
            .get(1)
            .and_then(|v| v.as_list())
            .and_then(|header| header.get(4))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        // Content: `{0,N, {"#",type_guid,{1,target_guid}}, ... }` anywhere in
        // the subsystem body after the header.
        let mut content_guids = Vec::new();
        for item in inner.iter().skip(2) {
            let Some(list) = item.as_list() else {
                continue;
            };
            if list.len() < 2 || list.first().and_then(|v| v.as_f64()) != Some(0.0) {
                continue;
            }
            let n = list.get(1).and_then(|v| v.as_f64()).unwrap_or(-1.0);
            if n < 0.0 || list.len() != n as usize + 2 {
                continue;
            }
            for entry in list.iter().skip(2) {
                let mut tokens = Vec::new();
                collect_guid_tokens(entry, &mut tokens);
                // `tokens[0]` is the reference type GUID; keep the target.
                if let Some(target) = tokens
                    .iter()
                    .rev()
                    .find(|g| names.contains_key(g.as_str()))
                    .or_else(|| tokens.last())
                {
                    content_guids.push(target.clone());
                }
            }
            if n > 0.0 {
                break;
            }
        }
        // Child subsystems: `{37f2fa9a-..., N, guid, guid, ...}` at the end.
        let mut child_guids = Vec::new();
        for item in top.iter().skip(2) {
            let Some(list) = item.as_list() else {
                continue;
            };
            if list.len() < 2 {
                continue;
            }
            let Some(n) = list.get(1).and_then(|v| v.as_f64()) else {
                continue;
            };
            if n < 0.0 || list.len() != n as usize + 2 {
                continue;
            }
            if list.first().and_then(|v| match v {
                V8Value::Atom(s) | V8Value::Str(s) => Some(is_guid_token(s)),
                _ => None,
            }) != Some(true)
            {
                continue;
            }
            for entry in list.iter().skip(2) {
                let mut tokens = Vec::new();
                collect_guid_tokens(entry, &mut tokens);
                if let Some(g) = tokens.first() {
                    child_guids.push(g.clone());
                }
            }
            if n > 0.0 {
                break;
            }
        }
        raw.push(RawSub {
            desc,
            guid,
            comment,
            content_guids,
            child_guids,
        });
    }
    // Resolve child GUIDs to subsystem GUIDs (names may repeat across the
    // configuration, so parent/child links are tracked by GUID).
    let guid_to_name: HashMap<String, String> = raw
        .iter()
        .map(|sub| (sub.guid.clone(), sub.desc.name.clone()))
        .collect();
    let mut parent_guid: HashMap<String, String> = HashMap::new();
    let mut child_guids_of: HashMap<String, Vec<String>> = HashMap::new();
    for sub in &raw {
        let kids: Vec<String> = sub
            .child_guids
            .iter()
            .filter(|g| guid_to_name.contains_key(*g))
            .cloned()
            .collect();
        for kid in &kids {
            parent_guid.insert(kid.clone(), sub.guid.clone());
        }
        child_guids_of.insert(sub.guid.clone(), kids);
    }
    let mut metadata_refs: Vec<MetadataRef> = names
        .iter()
        .map(|(guid, (code, name, synonym))| MetadataRef {
            guid: guid.clone(),
            kind_code: *code,
            name: name.clone(),
            synonym: synonym.clone(),
        })
        .collect();
    metadata_refs.sort_by(|a, b| {
        a.kind_code
            .cmp(&b.kind_code)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.guid.cmp(&b.guid))
    });
    let subsystems = raw
        .into_iter()
        .map(|sub| {
            let content: Vec<MetadataRef> = sub
                .content_guids
                .iter()
                .filter_map(|g| {
                    let (code, name, synonym) = names.get(g)?;
                    Some(MetadataRef {
                        guid: g.clone(),
                        kind_code: *code,
                        name: name.clone(),
                        synonym: synonym.clone(),
                    })
                })
                .collect();
            let kids: Vec<String> = child_guids_of
                .get(&sub.guid)
                .cloned()
                .unwrap_or_default();
            let children = kids
                .iter()
                .filter_map(|g| guid_to_name.get(g).cloned())
                .collect();
            let parent = parent_guid
                .get(&sub.guid)
                .and_then(|g| guid_to_name.get(g).cloned());
            Subsystem {
                guid: sub.guid,
                name: sub.desc.name.clone(),
                synonym: sub.desc.synonym,
                comment: sub.comment,
                parent,
                children,
                child_guids: kids,
                content,
                in_panel: false,
                panel_order: usize::MAX,
            }
        })
        .collect();
    (subsystems, metadata_refs)
}

/// Descriptor of the root configuration object: only the root CONFIG file is
/// the V8 value `{2,{config_guid},7,...}`; its first named descriptor is the
/// configuration itself (name and synonym).
fn root_configuration_desc(cf: &ConfigFile) -> Option<NamedDesc> {
    let top = cf.value.as_list()?;
    if top.first()?.as_f64() != Some(2.0) || top.len() < 3 {
        return None;
    }
    let id = top.get(1)?.as_list()?;
    if id.len() != 1 {
        return None;
    }
    let mut descs = Vec::new();
    collect_named_descs(&cf.value, &mut descs);
    descs.into_iter().find(|d| !d.name.is_empty())
}

/// Extract the ordered section-panel subsystem GUIDs from the root
/// configuration `.a` interface resource (`{7,0,0,0,1,N,guid...}`).
pub(crate) fn interface_panel_guids(value: &V8Value) -> Vec<String> {
    let Some(top) = value.as_list() else {
        return Vec::new();
    };
    if top.first().and_then(|v| v.as_f64()) != Some(7.0) || top.len() < 7 {
        return Vec::new();
    }
    let n = top.get(5).and_then(|v| v.as_f64()).unwrap_or(0.0) as usize;
    let mut out = Vec::new();
    for item in top.iter().skip(6).take(n) {
        match item {
            V8Value::Atom(s) | V8Value::Str(s) if is_guid_token(s) => {
                out.push(s.to_ascii_lowercase())
            }
            _ => return Vec::new(),
        }
    }
    out
}

/// Applies the root configuration `.a` command-interface section panel to a
/// loaded configuration when the resource is present in the CONFIG file store.
fn apply_interface_panel_from_entries(
    config: &mut Configuration,
    files: &[ConfigFile],
    config_entries: &[crate::storage::dt::DtEntry],
) {
    let interface_value: Option<V8Value> = files.iter().find_map(|cf| {
        let desc = root_configuration_desc(cf)?;
        let obj_guid = desc.guid.to_ascii_lowercase();
        let res_name = format!("{}.a", obj_guid);
        let entry = config_entries
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(&res_name))?;
        let decoded = inflate_raw(&entry.data).ok()?;
        let text = std::str::from_utf8(&decoded).ok()?;
        parse_v8_json(text).ok()
    });
    if let Some(iface) = interface_value {
        let panel_guids = interface_panel_guids(&iface);
        apply_interface_panel(config, &panel_guids);
    }
}

/// Mark subsystems listed in the section-panel order and fill
/// [`Configuration::subsystems`] with the visible (non-legacy) sections in
/// interface order. Legacy `Интерфейс77*` subsystems belong to the old
/// ordinary interface and are hidden in the modern (Такси) section panel.
pub(crate) fn apply_interface_panel(config: &mut Configuration, guids: &[String]) {
    if guids.is_empty() || config.subsystem_defs.is_empty() {
        return;
    }
    for (pos, guid) in guids.iter().enumerate() {
        if let Some(sub) = config
            .subsystem_defs
            .iter_mut()
            .find(|s| s.guid.eq_ignore_ascii_case(guid))
        {
            sub.in_panel = true;
            sub.panel_order = pos;
        }
    }
    let mut panel: Vec<(usize, String)> = config
        .subsystem_defs
        .iter()
        .filter(|s| s.in_panel && !s.name.starts_with("Интерфейс77"))
        .map(|s| (s.panel_order, s.name.clone()))
        .collect();
    panel.sort_by_key(|(order, _)| *order);
    if !panel.is_empty() {
        config.subsystems = panel.into_iter().map(|(_, name)| name).collect();
    }
}

/// Decoded resources attached to a form's metadata descriptor: the standalone
/// module source (if the `.0` resource itself is BSL) and the parsed form
/// layout (whose `module` field may also carry the form module source).
#[derive(Debug, Clone, Default)]
struct FormResource {
    standalone_module: Option<String>,
    layout: Option<crate::meta::form_layout::FormLayout>,
}

/// Moves the module and parsed layout out of a decoded form resource without
/// cloning either. When a standalone module exists it wins and an identical
/// layout module copy is cleared (consumers fall back to `FormMeta::module`
/// / `CommonFormDef::module`); otherwise the layout's module is moved into
/// the form's module field and left empty in the layout.
fn take_resource_form(resource: &mut FormResource) -> (String, Option<crate::meta::form_layout::FormLayout>) {
    let standalone = resource.standalone_module.take();
    let mut layout = resource.layout.take();
    let module = match standalone {
        Some(module) => {
            if let Some(layout) = layout.as_mut() {
                if layout.module == module {
                    layout.module = String::new();
                    layout.module.shrink_to_fit();
                }
            }
            module
        }
        None => layout
            .as_mut()
            .map(|layout| std::mem::take(&mut layout.module))
            .unwrap_or_default(),
    };
    (module, layout)
}

/// Parses a class-12 (common module) metadata file: the named descriptor and
/// the context flags stored after it in the header. Returns `None` for other
/// metadata classes.
fn decode_common_module_metadata(value: &V8Value) -> Option<(NamedDesc, CommonModule)> {
    let top = value.as_list()?;
    if top.first()?.as_f64() != Some(1.0) {
        return None;
    }
    let header = top.get(1)?.as_list()?;
    if header.first()?.as_f64() != Some(12.0) {
        return None;
    }
    let desc = header
        .get(1)
        .and_then(named_desc)
        .or_else(|| find_named_desc(value))?;
    let flag = |index: usize| -> bool {
        header
            .get(2 + index)
            .and_then(|v| v.as_f64())
            .map(|n| n != 0.0)
            .unwrap_or(false)
    };
    let reuse = header
        .get(2 + 6)
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0)
        .clamp(0.0, 2.0) as u8;
    Some((
        desc.clone(),
        CommonModule {
            name: desc.name,
            synonym: desc.synonym,
            module: String::new(),
            server: flag(1),
            server_call: flag(7),
            external_connection: flag(2),
            privileged: flag(3),
            global: flag(4),
            client: flag(5),
            return_values_reuse: reuse,
        },
    ))
}

/// Extracts every common module (CONFIG metadata class 12) with the BSL source
/// decoded from its `<guid>.0` resource.
fn extract_common_modules(
    files: &[ConfigFile],
    object_modules: Option<&HashMap<String, String>>,
) -> Vec<CommonModule> {
    let mut out: Vec<(String, CommonModule)> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for cf in files {
        let Some((desc, mut module)) = decode_common_module_metadata(&cf.value) else {
            continue;
        };
        let guid = desc.guid.to_ascii_lowercase();
        let name_key = desc.name.to_ascii_lowercase();
        if !seen.insert(guid.clone()) {
            continue;
        }
        let mut keys = vec![guid.clone(), cf.filename.to_ascii_lowercase(), name_key.clone()];
        keys.sort();
        keys.dedup();
        let source = object_modules
            .and_then(|modules| keys.iter().find_map(|key| modules.get(key)))
            .cloned();
        if let Some(source) = source {
            module.module = source;
        }
        out.push((name_key, module));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)));
    out.into_iter().map(|(_, module)| module).collect()
}

/// Extracts common forms (CONFIG metadata class 4) with their decoded module
/// and managed-form layout from the `<guid>.0` CONFIG resources.
///
/// The layout/module are decoded through the same tolerant form-resource path
/// as object forms (`decode_form_resource`): a V8 form stream is parsed into
/// [`crate::meta::form_layout::FormLayout`]; a standalone BSL module is kept
/// verbatim; binary/MOXCEL resources are skipped without failing the load.
/// The form kind is modeled (inferred from the name) because class 4 headers
/// carry no explicit kind field.
fn extract_common_forms(
    files: &[ConfigFile],
    mut resources: Option<&mut DecodedConfigResources>,
) -> Vec<CommonFormDef> {
    let mut out: Vec<(String, String, CommonFormDef)> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for cf in files {
        let Ok(header) = CommonFormHeader::decode(&cf.value) else {
            continue;
        };
        if header.kind() != CommonFormKind::Form {
            continue;
        }
        let desc = header.descriptor();
        let guid = desc.guid.to_ascii_lowercase();
        if !seen.insert(guid.clone()) {
            continue;
        }
        let kind = infer_form_kind(&desc.name);
        let mut module = String::new();
        let mut layout = None;
        if let Some(resource) = resources
            .as_deref_mut()
            .and_then(|r| r.form_resources.get_mut(&guid))
        {
            let (taken_module, taken_layout) = take_resource_form(resource);
            module = taken_module;
            layout = taken_layout;
        }
        out.push((
            desc.name.to_lowercase(),
            guid.clone(),
            CommonFormDef {
                guid,
                name: desc.name.clone(),
                synonym: desc.synonym.clone(),
                kind,
                module,
                layout,
            },
        ));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    out.into_iter().map(|(_, _, form)| form).collect()
}

/// Common templates (общие макеты): CONFIG class 4 records with the template
/// header shape. Object templates live in class 2 records, so class 4
/// template descriptors form the configuration-level «ОбщиеМакеты» collection.
fn extract_common_templates(files: &[ConfigFile]) -> Vec<PrintTemplateDef> {
    let mut out: Vec<(String, String, PrintTemplateDef)> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for cf in files {
        let Ok(header) = CommonFormHeader::decode(&cf.value) else {
            continue;
        };
        if header.kind() != CommonFormKind::Template {
            continue;
        }
        let desc = header.descriptor();
        let guid = desc.guid.to_ascii_lowercase();
        if !seen.insert(guid.clone()) {
            continue;
        }
        out.push((
            desc.name.to_lowercase(),
            guid.clone(),
            PrintTemplateDef {
                guid,
                name: desc.name.clone(),
                synonym: desc.synonym.clone(),
                template: None,
            },
        ));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    out.into_iter().map(|(_, _, t)| t).collect()
}

fn build_configuration_from_files(
    files: &[ConfigFile],
    mappings: &[MetaObjectMapping],
    schema: Option<&DbSchema>,
) -> Result<Configuration, String> {
    build_configuration_with_resources(files, mappings, schema, None)
}

/// CONFIG resource suffix carrying each BSL module of an object kind:
/// `(object module, manager module, record set module)`.
///
/// Verified against real UATPro 2.2 and BP 3.0 CONFIG stores:
/// * catalog: `.0` object module, `.3` manager module;
/// * document/report/data processor: `.0` object, `.2` manager;
/// * information/accumulation/accounting/calculation register: `.0` object
///   (normally absent/help), `.1` record set, `.2` manager;
/// * chart of characteristic types: `.15` object, `.16` manager;
/// * chart of calculation types: `.0` object, `.2` manager;
/// * chart of accounts: `.14` manager;
/// * exchange plan: `.2` object, `.3` manager;
/// * constant and enumeration: `.0` is the value/manager module (no separate
///   object module in CONFIG).
fn object_module_suffixes(kind: &ObjectKind) -> (Option<u32>, Option<u32>, Option<u32>) {
    match kind {
        ObjectKind::Catalog => (Some(0), Some(3), None),
        ObjectKind::Document | ObjectKind::Report | ObjectKind::DataProcessor => {
            (Some(0), Some(2), None)
        }
        ObjectKind::InformationRegister
        | ObjectKind::AccumulationRegister
        | ObjectKind::AccountingRegister
        | ObjectKind::CalculationRegister => (Some(0), Some(2), Some(1)),
        ObjectKind::ChartOfCharacteristicTypes => (Some(15), Some(16), None),
        ObjectKind::ChartOfCalculationTypes => (Some(0), Some(3), None),
        ObjectKind::ChartOfAccounts => (None, Some(14), None),
        ObjectKind::BusinessProcess | ObjectKind::Task => (Some(6), Some(8), None),
        ObjectKind::ExchangePlan => (Some(2), Some(3), None),
        ObjectKind::Constant | ObjectKind::Enumeration => (Some(0), Some(0), None),
        _ => (Some(0), None, None),
    }
}

fn build_configuration_with_resources(
    files: &[ConfigFile],
    mappings: &[MetaObjectMapping],
    schema: Option<&DbSchema>,
    mut resources: Option<&mut DecodedConfigResources>,
) -> Result<Configuration, String> {
    // Scan each metadata file once for its form and object headers. Both
    // header recognisers walk the decoded V8 tree, so do it in parallel for
    // large configurations and keep the original file order.
    let scan_file = |cf: &ConfigFile| {
        let form = form_metadata_desc(&cf.value).map(|desc| {
            // Modeled/inferred: FormMeta has no explicit kind in the decoded
            // 1C form metadata header, so derive it from the form name.
            let kind = infer_form_kind(&desc.name);
            let guid_key = desc.guid.to_ascii_lowercase();
            (
                guid_key.clone(),
                FormMeta {
                    name: desc.name,
                    kind,
                    // Temporarily carries the form GUID; `load_dt_plans`
                    // replaces it with the form module source or clears it.
                    module: guid_key,
                    layout: None,
                },
            )
        });
        let object = object_metadata_info(&cf.value);
        (form, object)
    };
    let scan_workers = configured_workers(files.len());
    let scans: Vec<(usize, (Option<(String, FormMeta)>, Option<(NamedDesc, Option<String>, Option<i64>)>))> =
        if scan_workers <= 1 || files.len() < 128 {
            files
                .iter()
                .enumerate()
                .map(|(index, cf)| (index, scan_file(cf)))
                .collect()
        } else {
            let mut buckets: Vec<Vec<(usize, &ConfigFile)>> =
                (0..scan_workers).map(|_| Vec::new()).collect();
            for (index, cf) in files.iter().enumerate() {
                buckets[index % scan_workers].push((index, cf));
            }
            let scan_ref = &scan_file;
            let mut indexed = Vec::new();
            std::thread::scope(|scope| {
                let handles: Vec<_> = buckets
                    .into_iter()
                    .map(|bucket| {
                        scope.spawn(move || {
                            bucket
                                .into_iter()
                                .map(|(index, cf)| (index, scan_ref(cf)))
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                for handle in handles {
                    if let Ok(items) = handle.join() {
                        indexed.extend(items);
                    }
                }
            });
            indexed.sort_by_key(|(index, _)| *index);
            indexed
        };
    let mut forms_by_guid: HashMap<String, FormMeta> = HashMap::new();
    struct ObjectDraft<'a> {
        desc: NamedDesc,
        type_guid: Option<String>,
        header_code: Option<i64>,
        value: &'a V8Value,
    }
    let mut drafts = Vec::new();
    for (index, (form, object)) in scans {
        if let Some((guid_key, meta)) = form {
            forms_by_guid.insert(guid_key, meta);
        }
        if let Some((desc, type_guid, header_code)) = object {
            drafts.push(ObjectDraft {
                desc,
                type_guid,
                header_code,
                value: &files[index].value,
            });
        }
    }
    if let Some(form_resources) = resources.as_deref_mut().map(|r| &mut r.form_resources) {
        for (guid_key, form) in forms_by_guid.iter_mut() {
            match form_resources.get_mut(guid_key) {
                Some(resource) => {
                    // Move the parsed layout/module out of the resource map
                    // instead of cloning it: the resource copy has no further
                    // use for owned forms after this point.
                    let (module, layout) = take_resource_form(resource);
                    form.module = module;
                    form.layout = layout;
                }
                None => form.module.clear(),
            }
        }
    }

    // A module resource can belong to a metadata descriptor that is not the
    // one modeled as the Configuration object (real bases contain auxiliary
    // descriptors with the same object name). Keep a name-indexed fallback in
    // addition to the exact descriptor/type GUID lookup.
    let mut mapping_by_guid: HashMap<String, &MetaObjectMapping> = HashMap::new();
    for mapping in mappings {
        mapping_by_guid
            .entry(mapping.object_guid.to_ascii_lowercase())
            .or_insert(mapping);
    }
    let draft_kind = |draft: &ObjectDraft| -> Option<ObjectKind> {
        let key = draft.desc.guid.to_ascii_lowercase();
        match mapping_by_guid.get(&key).copied() {
            Some(m) => m.object_kind(),
            None => object_kind_from_header(draft.value, draft.header_code),
        }
    };
    let module_name_by_key: HashMap<String, (String, String)> = {
        let mut map = HashMap::new();
        for draft in &drafts {
            // Auxiliary descriptors without a recognized object kind still
            // carry modules that belong to an object of the same name; record
            // them under an empty kind key for a last-resort plain-name
            // fallback.
            let kind_key = draft_kind(draft)
                .map(|kind| format!("{:?}", kind))
                .unwrap_or_default();
            if let Some(type_guid) = &draft.type_guid {
                map.entry(type_guid.to_ascii_lowercase())
                    .or_insert_with(|| (draft.desc.name.clone(), kind_key.clone()));
            }
            map.entry(draft.desc.guid.to_ascii_lowercase())
                .or_insert_with(|| (draft.desc.name.clone(), kind_key));
        }
        map
    };
    // Iterate keys in sorted order: several metadata descriptors can share the
    // same object name (auxiliary descriptors, forms, reports), and an
    // unsorted HashMap iteration made the name fallback pick a random module.
    // Names are keyed together with the metadata kind: `ПланВидовРасчета.X`
    // and `РегистрРасчета.X` may share a name but have different modules.
    let name_fallback_map = |modules: Option<&HashMap<String, String>>| -> HashMap<(String, String), String> {
        let Some(modules) = modules else {
            return HashMap::new();
        };
        let mut keys: Vec<&String> = modules.keys().collect();
        keys.sort();
        let mut map: HashMap<(String, String), String> = HashMap::new();
        for key in keys {
            if let Some((name, kind_key)) = module_name_by_key.get(key) {
                map.entry((name.clone(), kind_key.clone()))
                    .or_insert_with(|| modules[key].clone());
            }
        }
        map
    };
    let object_modules = resources.as_deref().map(|r| &r.object_modules);
    let suffix_modules = resources.as_deref().map(|r| &r.suffix_modules);
    let modules_by_name = name_fallback_map(object_modules);
    let plain_modules_by_name: HashMap<String, String> = match object_modules {
        Some(modules) => {
            let mut keys: Vec<&String> = modules.keys().collect();
            keys.sort();
            let mut map: HashMap<String, String> = HashMap::new();
            for key in keys {
                if let Some((name, kind_key)) = module_name_by_key.get(key) {
                    if kind_key.is_empty() {
                        map.entry(name.clone())
                            .or_insert_with(|| modules[key].clone());
                    }
                }
            }
            map
        }
        None => HashMap::new(),
    };
    let suffix_by_name: HashMap<u32, HashMap<(String, String), String>> = suffix_modules
        .map(|by_suffix| {
            by_suffix
                .iter()
                .map(|(suffix, map)| (*suffix, name_fallback_map(Some(map))))
                .collect()
        })
        .unwrap_or_default();

    let mut config_name = "Конфигурация".to_string();
    let mut config_synonym = None;
    let root_desc = files.iter().find_map(root_configuration_desc);
    if let Some(desc) = root_desc {
        config_name = desc.name;
        config_synonym = Some(desc.synonym);
    }
    let config_synonym = config_synonym
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| config_name.clone());
    // Modeled: version file is `{{216,0,{80327,0}}}`; use its largest integer.
    let version = extract_version_from_files(files).unwrap_or_else(|| "1.0".to_string());

    let mut type_map: HashMap<String, String> = HashMap::new();
    for mapping in mappings {
        if !mapping.type_guid.is_empty() {
            type_map.insert(
                mapping.type_guid.to_ascii_lowercase(),
                mapping.name.clone(),
            );
        }
    }
    for draft in &drafts {
        if let Some(type_guid) = &draft.type_guid {
            type_map
                .entry(type_guid.to_ascii_lowercase())
                .or_insert_with(|| draft.desc.name.clone());
        }
    }
    // Secondary type-GUID slots as aliases; authoritative header[3] entries
    // and Params mappings win over aliases.
    for draft in &drafts {
        for alias in header_type_guid_aliases(draft.value) {
            type_map
                .entry(alias)
                .or_insert_with(|| draft.desc.name.clone());
        }
    }

    let schema_tables: HashMap<&str, &SchemaTable> = {
        let mut map = HashMap::new();
        if let Some(s) = schema {
            for table in &s.tables {
                map.entry(table.name.as_str()).or_insert(table);
            }
        }
        map
    };
    let build_object = |draft: &ObjectDraft| -> Option<(String, MetadataObject, String, String, Vec<String>)> {
        let key = draft.desc.guid.to_ascii_lowercase();
        let mapping = mapping_by_guid.get(&key).copied();
        // If a Params `.si` mapping exists, trust it: an unmodeled mapping
        // kind (DocumentJournal, BusinessProcess, Task, ...) must be skipped
        // rather than falling back to a header code that collides with a
        // modeled kind (which used to create bogus registers/constants).
        let kind = match mapping {
            Some(m) => m.object_kind(),
            None => object_kind_from_header(draft.value, draft.header_code),
        }?;
        let (mut attributes, mut tabular_sections, form_keys) =
            extract_object_contents(&draft.value, &type_map, &forms_by_guid);
        if kind == ObjectKind::ChartOfCalculationTypes {
            // The platform implicitly defines three standard tabular sections
            // on every chart of calculation types; they are not listed in the
            // CONFIG object metadata but exist in queries and in item data
            // (`BaseCK`, `LeadingCK`, `DisplacedCK` schema sub-tables).
            for std_name in [
                "ВедущиеВидыРасчета",
                "ВытесняющиеВидыРасчета",
                "БазовыеВидыРасчета",
            ] {
                if !tabular_sections
                    .iter()
                    .any(|t| t.name.eq_ignore_ascii_case(std_name))
                {
                    tabular_sections.push(TabularSection {
                        name: std_name.to_string(),
                        synonym: std_name.to_string(),
                        attributes: vec![Attribute {
                            name: "ВидРасчета".to_string(),
                            synonym: "ВидРасчета".to_string(),
                            ty: TypeDef::Ref {
                                object: draft.desc.name.clone(),
                            },
                            required: false,
                            role: AttributeRole::Attribute,
                        }],
                    });
                }
            }
        }
        if kind == ObjectKind::Enumeration && attributes.is_empty() {
            // Enum values are named descriptors in the object's collections;
            // reuse `attributes` to carry their names and synonyms in file
            // (EnumOrder) order.
            let mut descs = Vec::new();
            collect_named_descs(&draft.value, &mut descs);
            let mut seen_guids = Vec::new();
            seen_guids.push(key.clone());
            for desc in descs {
                let desc_key = desc.guid.to_ascii_lowercase();
                if seen_guids.contains(&desc_key) {
                    continue;
                }
                seen_guids.push(desc_key);
                attributes.push(Attribute {
                    name: desc.name,
                    synonym: desc.synonym,
                    ty: TypeDef::String { length: 0 },
                    required: false,
                    role: AttributeRole::Attribute,
                });
            }
        }
        let number_length = if kind == ObjectKind::Document {
            mapping
                .and_then(|m| schema_tables.get(m.table_name.as_str()).copied())
                .and_then(|t| {
                    t.fields
                        .iter()
                        .find(|f| f.name.eq_ignore_ascii_case("Number"))
                })
                .and_then(|f| f.types.first())
                .map(|ty| ty.length)
                .unwrap_or(0)
        } else {
            0
        };
        let mut module_keys = vec![key.clone()];
        if let Some(type_guid) = &draft.type_guid {
            module_keys.push(type_guid.to_ascii_lowercase());
        }
        if let Some(mapping) = mapping {
            module_keys.push(mapping.object_guid.to_ascii_lowercase());
            if !mapping.type_guid.is_empty() {
                module_keys.push(mapping.type_guid.to_ascii_lowercase());
            }
        }
        let lookup_module = |modules: Option<&HashMap<String, String>>,
                             by_name: &HashMap<(String, String), String>|
         -> Option<String> {
            modules
                .and_then(|modules| {
                    module_keys
                        .iter()
                        .find_map(|candidate| modules.get(candidate))
                })
                .cloned()
                .or_else(|| {
                    by_name
                        .get(&(draft.desc.name.clone(), format!("{:?}", kind)))
                        .cloned()
                })
                .or_else(|| plain_modules_by_name.get(&draft.desc.name).cloned())
        };
        let lookup_suffix = |suffix: u32| -> Option<String> {
            if suffix == 0 {
                return lookup_module(object_modules, &modules_by_name);
            }
            let maps = suffix_modules?;
            let map = maps.get(&suffix)?;
            module_keys
                .iter()
                .find_map(|candidate| map.get(candidate))
                .cloned()
                .or_else(|| {
                    suffix_by_name
                        .get(&suffix)
                        .and_then(|by_name| {
                            by_name.get(&(draft.desc.name.clone(), format!("{:?}", kind)))
                        })
                        .cloned()
                })
        };
        let (object_suffix, manager_suffix, record_set_suffix) =
            object_module_suffixes(&kind);
        let module = object_suffix
            .and_then(&lookup_suffix)
            .unwrap_or_default();
        let manager_module = manager_suffix
            .and_then(&lookup_suffix)
            .unwrap_or_default();
        let record_set_module = record_set_suffix
            .and_then(&lookup_suffix)
            .unwrap_or_default();
        let periodic = if kind == ObjectKind::InformationRegister {
            info_register_periodic_from_header(&draft.value).unwrap_or_else(|| {
                mapping
                    .and_then(|m| schema_tables.get(m.table_name.as_str()).copied())
                    .map(|table| {
                        table
                            .fields
                            .iter()
                            .any(|f| f.name.eq_ignore_ascii_case("Period"))
                    })
                    .unwrap_or(false)
            })
        } else {
            false
        };
        // Document posting/autonumbering flags are decoded from the object's
        // metadata header (`DocumentHeader` h[19]/h[15], verified against 1C
        // configurator XML dumps on InfoBaseClone; see `config_headers.rs`).
        // Other kinds keep the documented defaults false.
        let (posting, number_auto) = if kind == ObjectKind::Document {
            match DocumentHeader::decode(&draft.value) {
                Ok(header) => (
                    header.posting().unwrap_or(false),
                    header.number_auto().unwrap_or(false),
                ),
                Err(_) => (false, false),
            }
        } else {
            (false, false)
        };
        let object = MetadataObject {
            name: draft.desc.name.clone(),
            synonym: draft.desc.synonym.clone(),
            kind,
            attributes,
            tabular_sections,
            forms: Vec::new(),
            module,
            posting,
            number_length,          // from DBSCHEMA Number field when available
            number_auto,
            periodic,
        };
        Some((key, object, manager_module, record_set_module, form_keys))
    };

    type BuiltObject = (String, MetadataObject, String, String, Vec<String>);
    let extract_workers = configured_workers(drafts.len());
    let extracted: Vec<Option<BuiltObject>> = if extract_workers <= 1 || drafts.len() < 64 {
        drafts.iter().map(|draft| build_object(draft)).collect()
    } else {
        let mut buckets: Vec<Vec<(usize, &ObjectDraft)>> =
            (0..extract_workers).map(|_| Vec::new()).collect();
        for (index, draft) in drafts.iter().enumerate() {
            buckets[index % extract_workers].push((index, draft));
        }
        let build_ref = &build_object;
        let mut indexed = Vec::new();
        std::thread::scope(|scope| {
            let handles: Vec<_> = buckets
                .into_iter()
                .map(|bucket| {
                    scope.spawn(move || {
                        bucket
                            .into_iter()
                            .map(|(index, draft)| (index, build_ref(draft)))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            for handle in handles {
                if let Ok(items) = handle.join() {
                    indexed.extend(items);
                }
            }
        });
        indexed.sort_by_key(|(index, _)| *index);
        indexed.into_iter().map(|(_, item)| item).collect()
    };
    let _ = build_object;
    drop(modules_by_name);
    drop(suffix_by_name);
    let mut form_ref_counts: HashMap<String, usize> = HashMap::new();
    for item in extracted.iter().flatten() {
        for key in &item.4 {
            *form_ref_counts.entry(key.clone()).or_default() += 1;
        }
    }
    let mut forms_by_guid = forms_by_guid;
    let mut objects_by_guid: HashMap<String, (MetadataObject, String, String)> =
        HashMap::new();
    for item in extracted {
        if let Some((key, mut object, manager_module, record_set_module, form_keys)) = item {
            attach_moved_forms(
                &mut object,
                form_keys,
                &mut forms_by_guid,
                &mut form_ref_counts,
            );
            objects_by_guid.insert(
                key,
                (object, manager_module, record_set_module),
            );
        }
    }
    drop(forms_by_guid);

    // Lightweight metadata maps for the extras/module passes keep only names,
    // kinds and the auxiliary module strings, so the full MetadataObjects
    // (including all form layouts) can be moved into `objects` without cloning.
    let mut object_meta: HashMap<String, (String, ObjectKind)> =
        HashMap::with_capacity(objects_by_guid.len());
    let mut object_module_map: HashMap<String, (String, String)> = HashMap::new();
    for (key, (obj, manager_module, record_set_module)) in &objects_by_guid {
        object_meta.insert(key.clone(), (obj.name.clone(), obj.kind.clone()));
        if !manager_module.is_empty() || !record_set_module.is_empty() {
            object_module_map.insert(
                key.clone(),
                (manager_module.clone(), record_set_module.clone()),
            );
        }
    }

    let mut objects = Vec::new();
    let mut used = std::collections::HashSet::new();
    for mapping in mappings {
        let key = mapping.object_guid.to_ascii_lowercase();
        if objects_by_guid.contains_key(&key) && used.insert(key.clone()) {
            if let Some((obj, _, _)) = objects_by_guid.remove(&key) {
                objects.push(obj);
            }
        }
    }
    for draft in &drafts {
        let key = draft.desc.guid.to_ascii_lowercase();
        if objects_by_guid.contains_key(&key) && used.insert(key.clone()) {
            if let Some((obj, _, _)) = objects_by_guid.remove(&key) {
                objects.push(obj);
            }
        }
    }
    // Objects not referenced by any mapping/draft are not part of the
    // configuration; release them before building the extras.
    drop(objects_by_guid);

    // Object-specific extras: embedded commands, referenced templates and the
    // functional options whose content includes each loaded object.
    let guid_to_name: HashMap<String, String> = drafts
        .iter()
        .filter_map(|draft| {
            let key = draft.desc.guid.to_ascii_lowercase();
            if !used.contains(&key) {
                return None;
            }
            let (name, _) = object_meta.get(&key)?;
            Some((key, name.clone()))
        })
        .collect();
    let extras_source: Vec<(String, ObjectKind, &V8Value)> = drafts
        .iter()
        .filter_map(|draft| {
            let key = draft.desc.guid.to_ascii_lowercase();
            if !used.contains(&key) {
                return None;
            }
            let (_, kind) = object_meta.get(&key)?;
            Some((key, kind.clone(), draft.value))
        })
        .collect();
    let extras_objects: Vec<ExtrasObject> = extras_source
        .iter()
        .map(|(guid, kind, value)| ExtrasObject {
            guid: guid.as_str(),
            kind: kind.clone(),
            value,
        })
        .collect();
    let mut object_extras = collect_object_extras(files, &extras_objects, &guid_to_name, mappings);
    for draft in &drafts {
        let key = draft.desc.guid.to_ascii_lowercase();
        if !used.contains(&key) {
            continue;
        }
        let Some((obj_name, kind)) = object_meta.get(&key) else {
            continue;
        };
        if *kind == ObjectKind::Constant {
            if let Some(ty) = constant_value_type(&draft.value, &type_map) {
                object_extras
                    .entry(obj_name.clone())
                    .or_default()
                    .constant_type = Some(ty);
            }
        }
    }
    if let Some(resources) = resources.as_deref() {
        for draft in &drafts {
            let key = draft.desc.guid.to_ascii_lowercase();
            if !used.contains(&key) {
                continue;
            }
            let Some((obj_name, kind)) = object_meta.get(&key) else {
                continue;
            };
            if *kind != ObjectKind::Catalog {
                continue;
            }
            let mut keys = vec![key.clone()];
            if let Some(type_guid) = &draft.type_guid {
                keys.push(type_guid.to_ascii_lowercase());
            }
            if let Some(mapping) = mapping_by_guid.get(key.as_str()) {
                keys.push(mapping.object_guid.to_ascii_lowercase());
                if !mapping.type_guid.is_empty() {
                    keys.push(mapping.type_guid.to_ascii_lowercase());
                }
            }
            if let Some(items) = keys
                .iter()
                .find_map(|k| resources.predefined_catalog_items.get(k))
            {
                object_extras
                    .entry(obj_name.clone())
                    .or_default()
                    .predefined_catalog_items = items.clone();
            }
        }
        attach_dcs_templates(
            &mut object_extras,
            &extras_objects,
            &guid_to_name,
            &resources.dcs_templates,
        );
    }
    for draft in &drafts {
        let key = draft.desc.guid.to_ascii_lowercase();
        if !used.contains(&key) {
            continue;
        }
        let Some((obj_name, kind)) = object_meta.get(&key) else {
            continue;
        };
        let Some((manager_module, record_set_module)) = object_module_map.get(&key) else {
            continue;
        };
        if manager_module.is_empty() && record_set_module.is_empty() {
            continue;
        }
        let kind_key = kind_extras_key(obj_name, kind);
        for entry_key in [obj_name.clone(), kind_key] {
            let extras = object_extras.entry(entry_key).or_default();
            if !manager_module.is_empty() {
                extras.manager_module = manager_module.clone();
            }
            if !record_set_module.is_empty() {
                extras.record_set_module = record_set_module.clone();
            }
        }
    }

    // Subsystem metadata (class 21): names, synonyms, content and child tree,
    // plus the full GUID-indexed metadata descriptor list for «Общие».
    let (subsystem_defs, metadata_refs) = parse_subsystems_impl(files);
    let common_modules = extract_common_modules(files, object_modules);
    let common_forms = extract_common_forms(files, resources.as_deref_mut());
    if !common_forms.is_empty() {
        let extras = object_extras
            .entry(COMMON_FORMS_EXTRAS_KEY.to_string())
            .or_default();
        extras.common_forms = common_forms;
    }
    let common_templates = extract_common_templates(files);
    if !common_templates.is_empty() {
        let extras = object_extras
            .entry(COMMON_TEMPLATES_EXTRAS_KEY.to_string())
            .or_default();
        extras.common_templates = common_templates;
    }
    // Expose the metadata reference-type GUID map built for attribute type
    // parsing so form layouts can resolve `#<guid>` hints to the same objects.
    if !type_map.is_empty() {
        let extras = object_extras
            .entry(FORM_TYPE_GUIDS_EXTRAS_KEY.to_string())
            .or_default();
        extras.form_type_guids = type_map;
    }
    // Attach compiled common modules parsed from the same CONFIG resource
    // payloads during loading (malformed images are recorded on the entry,
    // never failing the load).
    if let Some(resources) = resources.as_deref_mut() {
        if !resources.compiled_common_modules.is_empty()
            || !resources.compiled_common_module_errors.is_empty()
        {
            let extras = object_extras
                .entry(COMPILED_COMMON_MODULES_EXTRAS_KEY.to_string())
                .or_default();
            extras.compiled_common_modules =
                std::mem::take(&mut resources.compiled_common_modules);
            extras.compiled_common_module_errors =
                std::mem::take(&mut resources.compiled_common_module_errors);
        }
    }
    let mut top_subsystems: Vec<String> = subsystem_defs
        .iter()
        .filter(|s| s.parent.is_none())
        .map(|s| s.name.clone())
        .collect();
    // When a base has no parsed subsystems fall back to the old empty list.
    if subsystem_defs.is_empty() {
        top_subsystems.clear();
    }
    // Release resource maps that are no longer needed (their layouts/modules
    // were moved or copied into the configuration); keep only `templates`,
    // which is moved out below.
    if let Some(res) = resources.as_deref_mut() {
        res.form_resources.clear();
        res.object_modules.clear();
        res.suffix_modules.clear();
    }
    Ok(Configuration {
        name: config_name,
        synonym: config_synonym,
        version,
        objects,
        object_tables: Vec::new(),
        subsystems: top_subsystems,
        subsystem_defs,
        metadata_refs,
        object_extras,
        common_modules,
        templates: resources
            .map(|r| std::mem::take(&mut r.templates))
            .unwrap_or_default(),
    })
}

/// Load the real configuration from `CONFIG` metadata files, using raw DEFLATE
/// inflation and the PARAMS `.si` object-name mapping discovered by content.
fn config_file_base_lower(name: &str) -> String {
    name.split('.')
        .next()
        .unwrap_or(name)
        .to_ascii_lowercase()
}

/// Metadata-file base name and descriptor GUID -> descriptor GUID maps used to
/// associate `<name>.0` resources with their metadata files.
fn config_resource_guid_maps(
    files: &[ConfigFile],
) -> (HashMap<String, String>, HashMap<String, String>) {
    let mut file_to_guid: HashMap<String, String> = HashMap::new();
    let mut form_file_to_guid: HashMap<String, String> = HashMap::new();
    for cf in files {
        let key = cf.filename.to_ascii_lowercase();
        if let Some((desc, _, _)) = object_metadata_info(&cf.value) {
            let guid = desc.guid.to_ascii_lowercase();
            file_to_guid.insert(key.clone(), guid.clone());
            file_to_guid.insert(guid.clone(), guid);
        }
        if let Some(desc) = form_metadata_desc(&cf.value) {
            let guid = desc.guid.to_ascii_lowercase();
            file_to_guid.insert(key.clone(), guid.clone());
            file_to_guid.insert(guid.clone(), guid.clone());
            form_file_to_guid.insert(key.clone(), guid.clone());
            form_file_to_guid.insert(guid.clone(), guid);
        }
        if let Ok(header) = CommonFormHeader::decode(&cf.value) {
            if header.kind() == CommonFormKind::Form {
                let guid = header.guid().to_ascii_lowercase();
                file_to_guid.insert(key.clone(), guid.clone());
                file_to_guid.insert(guid.clone(), guid.clone());
                form_file_to_guid.insert(key.clone(), guid.clone());
                form_file_to_guid.insert(guid.clone(), guid);
            }
        }
    }
    (file_to_guid, form_file_to_guid)
}

/// Append decoded role-rights resources (`<role_guid>.0`, class 6 metadata
/// V8 data, not BSL) to the metadata files list.
fn role_metadata_guids(files: &[ConfigFile]) -> std::collections::HashSet<String> {
    files
        .iter()
        .filter(|cf| is_role_metadata(&cf.value))
        .filter_map(|cf| {
            object_metadata_info(&cf.value)
                .map(|(d, _, _)| d.guid.to_ascii_lowercase())
                .or_else(|| Some(cf.filename.to_ascii_lowercase()))
        })
        .collect()
}

fn append_role_rights_files(
    files: &mut Vec<ConfigFile>,
    config_entries: &[crate::storage::dt::DtEntry],
) {
    let role_guids = role_metadata_guids(files);
    for entry in config_entries {
        let Some(base) = entry.name.strip_suffix(".0") else {
            continue;
        };
        if !role_guids.contains(&base.to_ascii_lowercase()) {
            continue;
        }
        if let Some(cf) = decode_config_file(entry.name.clone(), &entry.data) {
            files.push(cf);
        }
    }
}

/// Streaming variant of [`append_role_rights_files`] for the paged 1CD
/// reader: only matching `.0` role payloads are resolved.
fn append_role_rights_files_cd1(
    file: &Cd1File,
    table: &Cd1Table,
    entries: &[ConfigEntryRef],
    files: &mut Vec<ConfigFile>,
) -> Result<(), String> {
    let role_guids = role_metadata_guids(files);
    if role_guids.is_empty() {
        return Ok(());
    }
    for entry in entries {
        let Some(base) = entry.name.strip_suffix(".0") else {
            continue;
        };
        if !role_guids.contains(&base.to_ascii_lowercase()) {
            continue;
        }
        let data = resolve_config_entry(file, table, entry)?;
        if let Some(cf) = decode_config_file(entry.name.clone(), &data) {
            files.push(cf);
        }
    }
    Ok(())
}

fn record_module_resource(
    (base, source): (String, String),
    file_to_guid: &HashMap<String, String>,
    form_file_to_guid: &HashMap<String, String>,
    object_modules: &mut HashMap<String, String>,
    form_resources: &mut HashMap<String, FormResource>,
) {
    for key in std::iter::once(&base).chain(file_to_guid.get(&base)) {
        let Some(form_guid) = form_file_to_guid.get(key) else {
            continue;
        };
        form_resources
            .entry(form_guid.clone())
            .or_default()
            .standalone_module = Some(source.clone());
        return;
    }
    if let Some(guid) = file_to_guid.get(&base) {
        object_modules.insert(guid.clone(), source.clone());
    }
    object_modules.insert(base, source);
}

/// Numeric suffix of a CONFIG resource (`<guid>.N`). `.0` is the main
/// resource handled separately; `.1`.. hold help, record set modules
/// (registers), manager/object modules and other resources whose meaning
/// depends on the metadata class. `.a`/`.1c` are not numeric and skipped.
fn auxiliary_resource_suffix(name: &str) -> Option<u32> {
    let dot = name.rfind('.')?;
    if dot == 0 {
        return None;
    }
    let suffix = &name[dot + 1..];
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let number = suffix.parse::<u32>().ok()?;
    if number == 0 {
        return None;
    }
    Some(number)
}

/// Decode BSL modules from `<guid>.N` (N >= 1) resources into per-suffix
/// maps keyed by descriptor GUID / metadata file base. Non-module payloads
/// (help HTML/V8 JSON, templates, value tables) are rejected by
/// [`module_from_entry`].
fn decode_suffix_module_resources(
    config_entries: &[crate::storage::dt::DtEntry],
    file_to_guid: &HashMap<String, String>,
    form_file_to_guid: &HashMap<String, String>,
) -> BTreeMap<u32, HashMap<String, String>> {
    let mut candidates: Vec<(u32, usize, &crate::storage::dt::DtEntry)> = config_entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let number = auxiliary_resource_suffix(&entry.name)?;
            let base = config_file_base_lower(&entry.name);
            if form_file_to_guid.contains_key(&base) {
                return None;
            }
            Some((number, index, entry))
        })
        .collect();
    candidates.sort_by_key(|(number, index, _)| (*number, *index));
    let mut modules: BTreeMap<u32, HashMap<String, String>> = BTreeMap::new();
    for (number, _, entry) in candidates {
        let Some((base, source)) = module_from_entry(entry) else {
            continue;
        };
        let map = modules.entry(number).or_default();
        if let Some(guid) = file_to_guid.get(&base) {
            map.entry(guid.clone()).or_insert_with(|| source.clone());
        }
        map.entry(base).or_insert(source);
    }
    modules
}

#[derive(Debug, Default)]
struct DecodedConfigResources {
    /// Standalone/object modules from the primary `.0` resources.
    object_modules: HashMap<String, String>,
    /// BSL modules from numeric resources `.1`, `.2`, `.3`, ... keyed by
    /// suffix (record set `.1`, manager modules `.2`/`.3`/`.14`/`.16`, ...).
    suffix_modules: BTreeMap<u32, HashMap<String, String>>,
    /// Form resources keyed by form descriptor GUID.
    form_resources: HashMap<String, FormResource>,
    /// Templates (макеты) with decoded MXL payloads.
    templates: Vec<PrintTemplateDef>,
    /// Data composition schema (СКД) templates with raw XML documents.
    dcs_templates: Vec<DcsTemplateDef>,
    /// Parsed compiled common modules (metadata class 12 `image` containers)
    /// keyed by metadata module name.
    compiled_common_modules: BTreeMap<String, Arc<CompiledModule>>,
    /// Malformed compiled common module images recorded during loading.
    compiled_common_module_errors: Vec<String>,
    /// Catalog predefined item name -> item code from `<guid>.1c` resources.
    predefined_catalog_items: HashMap<String, BTreeMap<String, String>>,
}

/// Decodes template metadata (CONFIG class 2 `Template`) and wraps the
/// matching `<template_guid>.0` resources into lazy [`PrintTemplateDef`]s
/// (W27-13): the raw compressed bytes are moved out of `config_entries` into
/// the template source and the V8 payload is inflated/parsed only on first
/// use (`MxlTemplate::decoded`). Callers must decode DCS templates first,
/// because DCS resources share the same `.0` entry list.
///
/// The payload starts with `MOXCEL` for real spreadsheet templates; other
/// payloads (or malformed ones) leave `template = None` without failing the
/// whole configuration load.
fn decode_templates(
    files: &[ConfigFile],
    config_entries: &mut [crate::storage::dt::DtEntry],
) -> Vec<PrintTemplateDef> {
    let mut defs: Vec<PrintTemplateDef> = Vec::new();
    let mut by_guid: HashMap<String, usize> = HashMap::new();
    let push_def = |desc: NamedDesc, defs: &mut Vec<PrintTemplateDef>, by_guid: &mut HashMap<String, usize>| {
        let guid = desc.guid.to_ascii_lowercase();
        if by_guid.contains_key(&guid) {
            return;
        }
        by_guid.insert(guid.clone(), defs.len());
        defs.push(PrintTemplateDef {
            guid,
            name: desc.name,
            synonym: desc.synonym,
            template: None,
        });
    };
    for cf in files {
        match Class2Header::decode(&cf.value) {
            // MXL templates (kind 0) and other numeric template kinds are
            // modelled as configuration templates; DCS templates have their
            // own `DcsTemplateDef` collection and are decoded separately.
            Some(Class2Header::Template(desc)) | Some(Class2Header::OtherTemplate(desc, _)) => {
                push_def(desc, &mut defs, &mut by_guid);
            }
            _ => {
                if let Ok(header) = CommonFormHeader::decode(&cf.value) {
                    if header.kind() == CommonFormKind::Template {
                        push_def(header.descriptor().clone(), &mut defs, &mut by_guid);
                    }
                }
            }
        }
    }
    if defs.is_empty() {
        return defs;
    }
    for entry in config_entries.iter_mut() {
        if !entry.name.ends_with(".0") {
            continue;
        }
        let base = config_file_base_lower(&entry.name);
        let Some(&index) = by_guid.get(&base) else {
            continue;
        };
        if defs[index].template.is_some() {
            continue;
        }
        let data = std::mem::take(&mut entry.data);
        let raw = data.clone();
        if let Some(mxl) = crate::meta::mxl::parse_mxl_lazy_owned(data) {
            defs[index].template = Some(mxl);
        } else if let Some(text) = decode_plain_template_text(&raw) {
            // Text templates (e.g. `СписокВоенкоматов`,
            // `ПредопределенныеЗначения`) are not MXL; expose their text
            // through the same layout marker API (`ПолучитьТекст`).
            let mut template = crate::meta::mxl::MxlTemplate::default();
            template.rows.push(crate::meta::mxl::MxlRow {
                index: 0,
                cells: vec![crate::meta::mxl::MxlCell {
                    col: 0,
                    text: crate::meta::mxl::MxlString::from(text),
                    kind: crate::meta::mxl::MxlCellKind::Text,
                    format: 0,
                    parameter: None,
                    number: None,
                }],
            });
            defs[index].template = Some(template);
        }
    }
    defs
}

/// Decodes a text template resource: raw UTF-8/UTF-16 text or a DEFLATE
/// stream whose payload is readable text.
fn decode_plain_template_text(raw: &[u8]) -> Option<String> {
    fn bytes_to_text(bytes: &[u8]) -> Option<String> {
        if bytes.starts_with(&[0xFF, 0xFE]) {
            let units: Vec<u16> = bytes[2..]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            return String::from_utf16(&units).ok();
        }
        if bytes.starts_with(&[0xFE, 0xFF]) {
            let units: Vec<u16> = bytes[2..]
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            return String::from_utf16(&units).ok();
        }
        let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        if bytes.contains(&0) {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?;
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        // Reject arbitrary binary data decoded as UTF-8 control characters.
        if trimmed
            .chars()
            .any(|c| c.is_control() && c != '\r' && c != '\n' && c != '\t')
        {
            return None;
        }
        Some(text.to_string())
    }
    if let Some(text) = bytes_to_text(raw) {
        return Some(text);
    }
    if let Ok((inflated, _)) = inflate_raw_prefix(raw, 32 * 1024 * 1024) {
        if let Some(text) = bytes_to_text(&inflated) {
            return Some(text);
        }
    }
    None
}

/// Normalizes one XML document extracted from a DCS template resource: strips
/// a leading UTF-8 BOM and rejects empty payloads.
fn dcs_xml_document(bytes: &[u8]) -> Option<String> {
    let bytes = bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).ok()?;
    let text = text.trim_start_matches('\u{feff}');
    if text.trim().is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// Extracts raw XML documents from an inflated `<template_guid>.0` resource.
///
/// Real CONFIG class 2 `[2,6,desc]` resources use a binary container:
/// `u32 0`, `u32 N`, then `N + 1` little-endian `u64` lengths (the
/// `<SchemaFile><dataCompositionSchema>` document and `N` `<Settings>` variant
/// documents, each length counting the leading UTF-8 BOM), followed by a
/// trailing 260-byte empty `<SchemaFile>` placeholder that is not in the
/// length table. Payloads in other shapes fall back to BOM-separated XML
/// documents or a single XML document; malformed payloads yield no documents
/// and never panic.
fn extract_dcs_xml_documents(decoded: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    if decoded.len() >= 16 {
        let count_settings = u32::from_le_bytes([decoded[4], decoded[5], decoded[6], decoded[7]]);
        let count = count_settings as usize;
        // Real sheets have a handful of variants; the sanity cap keeps a
        // corrupt header from allocating a huge vector or looping.
        if count <= 4096 {
            let lengths_count = count.saturating_add(1);
            if let Some(prefix_len) = lengths_count.checked_mul(8).and_then(|n| n.checked_add(8)) {
                if prefix_len <= decoded.len()
                    && decoded.get(prefix_len..prefix_len + 3) == Some(UTF8_BOM)
                {
                    let mut lengths = Vec::with_capacity(lengths_count);
                    let mut total = 0usize;
                    let mut valid = true;
                    for index in 0..lengths_count {
                        let offset = 8 + index * 8;
                        let len = u64::from_le_bytes(
                            decoded[offset..offset + 8]
                                .try_into()
                                .expect("8 bytes available"),
                        );
                        let Ok(len) = usize::try_from(len) else {
                            valid = false;
                            break;
                        };
                        if len == 0 || len > decoded.len() {
                            valid = false;
                            break;
                        }
                        match total.checked_add(len) {
                            Some(sum) => total = sum,
                            None => {
                                valid = false;
                                break;
                            }
                        }
                        lengths.push(len);
                    }
                    if valid && prefix_len.checked_add(total).map_or(false, |end| end <= decoded.len())
                    {
                        let mut pos = prefix_len;
                        for len in lengths {
                            let end = pos + len;
                            if let Some(doc) = dcs_xml_document(&decoded[pos..end]) {
                                out.push(doc);
                            }
                            pos = end;
                        }
                        // Everything after the length table (the empty
                        // placeholder document, or an extra document in other
                        // platform versions) is kept when it is valid XML text.
                        if let Some(doc) = dcs_xml_document(&decoded[pos..]) {
                            out.push(doc);
                        }
                        return out;
                    }
                }
            }
        }
    }
    // Fallback 1: plain XML text or documents separated by UTF-8 BOMs.
    if let Ok(text) = std::str::from_utf8(decoded) {
        let text = text.trim_start_matches('\u{feff}');
        for part in text.split('\u{feff}') {
            let part = part.trim();
            if !part.is_empty() && part.starts_with('<') {
                out.push(part.to_string());
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    // Fallback 2: a binary prefix followed by BOM-separated XML documents.
    if let Some(start) = decoded.windows(3).position(|window| window == UTF8_BOM) {
        if let Ok(text) = std::str::from_utf8(&decoded[start..]) {
            for part in text.split('\u{feff}') {
                let part = part.trim();
                if !part.is_empty() && part.starts_with('<') {
                    out.push(part.to_string());
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
    }
    // Fallback 3: the whole inflated payload is a single XML text.
    if let Ok(text) = std::str::from_utf8(decoded) {
        let text = text.trim_start_matches('\u{feff}').trim();
        if text.starts_with('<') {
            out.push(text.to_string());
        }
    }
    out
}

/// Local name of the root element of an XML document, skipping the XML
/// declaration and leading whitespace/BOM.
fn xml_root_local_name(doc: &str) -> Option<&str> {
    let mut rest = doc.trim_start_matches('\u{feff}').trim_start();
    while rest.starts_with("<?") {
        let end = rest.find("?>")?;
        rest = rest[end + 2..].trim_start();
    }
    let body = rest.strip_prefix('<')?;
    if body.starts_with('!') || body.starts_with('/') {
        return None;
    }
    let end = body
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .unwrap_or(body.len());
    let name = &body[..end];
    if name.is_empty() {
        return None;
    }
    Some(name.rsplit(':').next().unwrap_or(name))
}

/// Decodes data composition schema (СКД) metadata (CONFIG class 2
/// `[2, 6, desc]`) and the matching `<template_guid>.0` resources into
/// [`DcsTemplateDef`]s with raw schema and settings XML documents.
fn decode_dcs_templates(
    files: &[ConfigFile],
    config_entries: &[crate::storage::dt::DtEntry],
) -> Vec<DcsTemplateDef> {
    let mut defs: Vec<DcsTemplateDef> = Vec::new();
    let mut by_guid: HashMap<String, usize> = HashMap::new();
    for cf in files {
        let Some(Class2Header::DcsTemplate(desc)) = Class2Header::decode(&cf.value) else {
            continue;
        };
        let guid = desc.guid.to_ascii_lowercase();
        if by_guid.contains_key(&guid) {
            continue;
        }
        by_guid.insert(guid.clone(), defs.len());
        defs.push(DcsTemplateDef {
            guid,
            name: desc.name,
            synonym: desc.synonym,
            schema_xml: None,
            settings_xml: Vec::new(),
        });
    }
    if defs.is_empty() {
        return defs;
    }
    for entry in config_entries {
        if !entry.name.ends_with(".0") {
            continue;
        }
        let base = config_file_base_lower(&entry.name);
        let Some(&index) = by_guid.get(&base) else {
            continue;
        };
        let decoded = decode_config_resource(&entry.data);
        let docs = extract_dcs_xml_documents(&decoded);
        let mut schema: Option<String> = None;
        let mut settings: Vec<String> = Vec::new();
        for doc in docs {
            let root = xml_root_local_name(&doc).map(|name| name.to_ascii_lowercase());
            match root.as_deref() {
                Some("settings") => settings.push(doc),
                Some("schemafile") | Some("datacompositionschema") => {
                    // Only accept complete, non-empty schemas; the trailing
                    // self-closing `<dataCompositionSchema/>` placeholder and
                    // secondary area-template schema documents are skipped.
                    if doc.contains("<dataCompositionSchema")
                        && doc.contains("</dataCompositionSchema>")
                    {
                        let has_dataset = doc.contains("<dataSet");
                        let replace = match &schema {
                            None => true,
                            Some(current) => has_dataset && !current.contains("<dataSet"),
                        };
                        if replace {
                            schema = Some(doc);
                        }
                    }
                }
                _ => {}
            }
        }
        defs[index].schema_xml = schema;
        defs[index].settings_xml = settings;
    }
    defs
}

/// Decode CONFIG resources: `.0` form layouts/modules and BSL object modules
/// (plain text or binary module container), then numeric-suffix module
/// resources (`.1` record set / help, `.2`/`.3` manager and object modules,
/// `.14`/`.15`/`.16` chart modules).
/// Decodes `<catalog guid>.1c` value-table resources holding catalog
/// predefined items. Each predefined item in the V8 tree is a `[2, index, 7,
/// ...type/guid descriptors..., {"S", name}, {"S", code}, {"S", description},
/// ...]` record; the map is `predefined name -> item code`.
fn decode_predefined_catalog_resources(
    config_entries: &[crate::storage::dt::DtEntry],
) -> HashMap<String, BTreeMap<String, String>> {
    let mut out = HashMap::new();
    for entry in config_entries {
        if !entry.name.ends_with(".1c") {
            continue;
        }
        let Some(cf) = decode_config_file(entry.name.clone(), &entry.data) else {
            continue;
        };
        let mut items = BTreeMap::new();
        collect_predefined_catalog_items(&cf.value, &mut items);
        if !items.is_empty() {
            out.insert(config_file_base_lower(&entry.name), items);
        }
    }
    out
}

fn collect_predefined_catalog_items(v: &V8Value, out: &mut BTreeMap<String, String>) {
    if let V8Value::List(items) = v {
        if items.len() >= 8
            && items[0].as_f64() == Some(2.0)
            && items[2].as_f64() == Some(7.0)
        {
            let str_pair = |i: usize| match items.get(i) {
                Some(V8Value::List(pair))
                    if pair.len() >= 2 && pair[0].as_str() == Some("S") =>
                {
                    pair[1].as_str().map(|s| s.to_string())
                }
                _ => None,
            };
            if let (Some(name), Some(code)) = (str_pair(6), str_pair(7)) {
                if !name.is_empty() {
                    out.insert(name, code);
                }
            }
        }
        for item in items {
            collect_predefined_catalog_items(item, out);
        }
    }
}

fn decode_config_resources(
    config_entries: &[crate::storage::dt::DtEntry],
    file_to_guid: &HashMap<String, String>,
    form_file_to_guid: &HashMap<String, String>,
    cache: Option<&crate::core::cache::Cache>,
    compiled_targets: Option<&CompiledModuleTargets>,
) -> DecodedConfigResources {
    let mut object_modules: HashMap<String, String> = HashMap::new();
    let mut form_resources: HashMap<String, FormResource> = HashMap::new();
    let mut compiled_captures: Vec<CompiledCapture> = Vec::new();
    for entry in config_entries {
        if !entry.name.ends_with(".0") {
            continue;
        }
        let base = config_file_base_lower(&entry.name);
        if let Some(form_guid) = form_file_to_guid.get(&base) {
            let (module, layout) = decode_form_resource_cached(entry, cache);
            let resource = form_resources.entry(form_guid.clone()).or_default();
            if let Some((_, source)) = module {
                resource.standalone_module = Some(source);
            }
            if let Some(layout) = layout {
                resource.layout = Some(layout);
            }
        } else {
            let (module, compiled) = decode_module_entry_with_compiled(entry, compiled_targets);
            if let Some(module) = module {
                record_module_resource(
                    module,
                    file_to_guid,
                    form_file_to_guid,
                    &mut object_modules,
                    &mut form_resources,
                );
            }
            if let Some(capture) = compiled {
                compiled_captures.push(capture);
            }
        }
    }
    let suffix_modules =
        decode_suffix_module_resources(config_entries, file_to_guid, form_file_to_guid);
    let (compiled_common_modules, compiled_common_module_errors) =
        finish_compiled_captures(compiled_captures);
    DecodedConfigResources {
        object_modules,
        suffix_modules,
        form_resources,
        templates: Vec::new(),
        dcs_templates: Vec::new(),
        compiled_common_modules,
        compiled_common_module_errors,
        predefined_catalog_items: decode_predefined_catalog_resources(config_entries),
    }
}

/// Load the real configuration from `CONFIG` metadata files, using raw DEFLATE
/// inflation and the PARAMS `.si` object-name mapping discovered by content.
pub fn load_configuration(file: &Cd1File) -> Result<Configuration, String> {
    let config_table = file.table("CONFIG");
    let entry_refs = load_config_entry_refs(file)?;
    let mut files: Vec<ConfigFile> = Vec::new();
    if let Some(table) = config_table {
        for entry in &entry_refs {
            if entry.name.contains('.') {
                continue;
            }
            let data = resolve_config_entry(file, table, entry)?;
            if let Some(cf) = decode_config_file(entry.name.clone(), &data) {
                files.push(cf);
            }
        }
    }
    if files.is_empty() {
        return Err("CONFIG table has no metadata files".to_string());
    }
    if let Some(table) = config_table {
        append_role_rights_files_cd1(file, table, &entry_refs, &mut files)?;
    }
    let (file_to_guid, form_file_to_guid) = config_resource_guid_maps(&files);
    // Template / DCS resources are handled separately below; excluding them
    // from the generic `.0` resource pass avoids reading/inflating their
    // payloads twice (they are the largest part of real CONFIG tables).
    let template_guids = template_and_dcs_resource_guids(&files);
    let mut resources = if let Some(table) = config_table {
        // Resources pass: `.0` layouts/modules + numeric-suffix modules.
        // Only the entries those decoders can consume are resolved, and the
        // raw payloads are released as soon as the pass finishes.
        let mut resource_entries: Vec<crate::storage::dt::DtEntry> = Vec::new();
        for entry in &entry_refs {
            if entry.name.ends_with(".0")
                || entry.name.ends_with(".1c")
                || auxiliary_resource_suffix(&entry.name).is_some()
            {
                if entry.name.ends_with(".0")
                    && template_guids.contains(&config_file_base_lower(&entry.name))
                {
                    continue;
                }
                let data = resolve_config_entry(file, table, entry)?;
                resource_entries.push(crate::storage::dt::DtEntry {
                    name: entry.name.clone(),
                    data,
                });
            }
        }
        let compiled_targets = compiled_module_targets(&files, &resource_entries);
        let layout_cache = form_layout_cache_for_base(None);
        let decoded = decode_config_resources(
            &resource_entries,
            &file_to_guid,
            &form_file_to_guid,
            layout_cache.as_ref(),
            Some(&compiled_targets),
        );
        drop(resource_entries);
        decoded
    } else {
        DecodedConfigResources::default()
    };
    // Templates / DCS resources are the largest payloads in real bases:
    // resolve only the matching `.0` entries instead of keeping every CONFIG
    // payload alive while MXL/DCS documents are parsed. MXL payloads are kept
    // lazy (raw compressed bytes moved into the template source) by
    // `decode_templates`, so DCS must run before its entry data is taken.
    let mut template_entries: Vec<crate::storage::dt::DtEntry> = Vec::new();
    if let Some(table) = config_table {
        for entry in &entry_refs {
            if !entry.name.ends_with(".0") {
                continue;
            }
            if !template_guids.contains(&config_file_base_lower(&entry.name)) {
                continue;
            }
            let data = resolve_config_entry(file, table, entry)?;
            template_entries.push(crate::storage::dt::DtEntry {
                name: entry.name.clone(),
                data,
            });
        }
    }
    resources.dcs_templates = decode_dcs_templates(&files, &template_entries);
    resources.templates = decode_templates(&files, &mut template_entries);
    drop(template_entries);
    drop(entry_refs);
    let params = load_params(file)?;
    let mappings = extract_name_mappings(&params);
    let schema = load_dbschema(file)
        .ok()
        .and_then(|text| parse_db_schema(&text).ok());
    let mut out = build_configuration_with_resources(&files, &mappings, schema.as_ref(), Some(&mut resources))?;
    out.compact_storage();
    Ok(out)
}

fn template_and_dcs_resource_guids(files: &[ConfigFile]) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    for cf in files {
        match Class2Header::decode(&cf.value) {
            Some(Class2Header::Template(desc)) | Some(Class2Header::OtherTemplate(desc, _)) => {
                out.insert(desc.guid.to_ascii_lowercase());
            }
            Some(Class2Header::DcsTemplate(desc)) => {
                out.insert(desc.guid.to_ascii_lowercase());
            }
            _ => {
                if let Ok(header) = CommonFormHeader::decode(&cf.value) {
                    if header.kind() == CommonFormKind::Template {
                        out.insert(header.descriptor().guid.to_ascii_lowercase());
                    }
                }
            }
        }
    }
    out
}

/// Loads the configuration from a `.dt` infobase dump (see
/// [`crate::storage::dt`]): streams the dump once, keeps the `Config` and
/// `Params` file stores and the `DBSchema`, decodes the V8 metadata payloads
/// and uses the `Params` `.si` name mappings plus the schema for object
/// classification and physical table names.
pub fn load_configuration_from_dt<R: std::io::Read>(src: R) -> Result<Configuration, String> {
    let sections = crate::storage::dt::DtReader::new(src)?
        .read_folders_with_schema(&["Config", "Params"])?;
    let mut folders = sections.folders;
    let params: Vec<DbParamInfo> = folders
        .remove("Params")
        .unwrap_or_default()
        .into_iter()
        .map(|entry| DbParamInfo {
            filename: entry.name,
            creation: None,
            modified: None,
            attributes: 0,
            data_size: entry.data.len() as u64,
            partno: 0,
            payload: classify_param_payload(&entry.data),
        })
        .collect();
    let mappings = extract_name_mappings(&params);
    let db_names = extract_db_names(&params).unwrap_or_default();
    let schema = sections
        .database_schema
        .as_ref()
        .map(db_schema_from_dt)
        .transpose()?;
    let mut config_entries = folders.remove("Config").unwrap_or_default();
    let mut files: Vec<ConfigFile> = config_entries
        .iter()
        .filter(|entry| !entry.name.contains('.'))
        .filter_map(|entry| decode_config_file(entry.name.clone(), &entry.data))
        .collect();
    if files.is_empty() {
        return Err("Config file store has no metadata files".to_string());
    }
    append_role_rights_files(&mut files, &config_entries);
    let (file_to_guid, form_file_to_guid) = config_resource_guid_maps(&files);
    let compiled_targets = compiled_module_targets(&files, &config_entries);
    let layout_cache = form_layout_cache_for_base(None);
    let mut resources = decode_config_resources(
        &config_entries,
        &file_to_guid,
        &form_file_to_guid,
        layout_cache.as_ref(),
        Some(&compiled_targets),
    );
    resources.dcs_templates = decode_dcs_templates(&files, &config_entries);
    resources.templates = decode_templates(&files, &mut config_entries);
    let mut config = build_configuration_with_resources(
        &files,
        &mappings,
        schema.as_ref(),
        Some(&mut resources),
    )?;
    drop(resources);
    apply_interface_panel_from_entries(&mut config, &files, &config_entries);
    drop(config_entries);
    if let Some(schema) = schema.as_ref() {
        let config_guids = config_object_guids(&files);
        drop(files);
        let object_tables = crate::core::dt_load::derive_object_table_mappings(
            &config,
            schema,
            &mappings,
            &db_names,
            &config_guids,
        );
        config.object_tables = object_tables;
    }
    config.compact_storage();
    Ok(config)
}

// ---------------------------------------------------------------------------
// `.cf` configuration files
// ---------------------------------------------------------------------------

/// Reads every entry of a `.cf` container as `(filename, raw_compressed_bytes)`.
///
/// The payloads are the stored raw DEFLATE streams, exactly the shape of the
/// `Config` file store rows in a `.dt` dump. For large files prefer the
/// streaming path inside [`load_configuration_from_cf`], which only reads the
/// entries needed for metadata decoding and keeps one payload at a time.
pub fn load_cf_entries(path: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut cf =
        CfFile::open(path).map_err(|e| format!("open .cf {}: {}", path.display(), e))?;
    cf.entries_raw()
        .map_err(|e| format!("read .cf {}: {}", path.display(), e))
}

/// Whether a `.cf` entry is consumed by the CONFIG metadata pipeline:
/// dot-less metadata files (`root`, `version`, `versions`, `<guid>`), main
/// `.0` resources (form layouts, modules, role rights), auxiliary numeric
/// module resources (`.2`, `.3`, ...) and the root `.a` interface resource.
/// Help (`.1`), value tables (`.1c`) and other non-metadata resources are
/// skipped, matching the entries the `.dt` pipeline actually looks at.
fn cf_entry_used_by_config(name: &str) -> bool {
    !name.contains('.')
        || name.ends_with(".0")
        || name.ends_with(".a")
        || name.ends_with(".1c")
        || auxiliary_resource_suffix(name).is_some()
}

/// Reads only the `.cf` entries needed to build a [`Configuration`] as
/// `DtEntry` rows (name + raw compressed bytes), the same representation the
/// `.dt` loader feeds into the shared CONFIG decoding pipeline.
fn read_cf_config_entries(
    cf: &mut CfFile,
) -> Result<Vec<crate::storage::dt::DtEntry>, String> {
    let needed: Vec<(usize, String)> = cf
        .entries()
        .iter()
        .enumerate()
        .filter(|(_, entry)| cf_entry_used_by_config(&entry.name))
        .map(|(index, entry)| (index, entry.name.clone()))
        .collect();
    let mut entries = Vec::with_capacity(needed.len());
    for (index, name) in needed {
        let data = cf
            .read_entry_at(index)
            .map_err(|e| format!("read .cf entry '{}': {}", name, e))?;
        entries.push(crate::storage::dt::DtEntry { name, data });
    }
    Ok(entries)
}

/// Builds the configuration from the `.cf` CONFIG entries using the same
/// decoding pipeline as the `.dt` loader: metadata V8 files, `.0` form
/// layouts/modules, object/auxiliary BSL modules, role rights resources,
/// subsystem metadata (class 21/22) and the root `.a` interface panel.
///
/// A `.cf` file carries no `Params` name mappings and no `DBSchema`, so the
/// object kind comes from the metadata class code + header shape and
/// schema-backed fields (`number_length`, register `periodic`) stay default.
fn build_configuration_from_cf_entries(
    mut config_entries: Vec<crate::storage::dt::DtEntry>,
    layout_cache: Option<&crate::core::cache::Cache>,
) -> Result<Configuration, String> {
    let workers = configured_workers(config_entries.len());
    let started = std::time::Instant::now();
    let metadata_entries: Vec<(usize, &crate::storage::dt::DtEntry)> = config_entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| !entry.name.contains('.'))
        .collect();
    let mut files: Vec<ConfigFile> = if workers <= 1 {
        metadata_entries
            .iter()
            .filter_map(|(_, entry)| process_config_entry(entry).0)
            .collect()
    } else {
        let mut buckets: Vec<Vec<(usize, &crate::storage::dt::DtEntry)>> =
            (0..workers).map(|_| Vec::new()).collect();
        for (slot, item) in metadata_entries.iter().enumerate() {
            buckets[slot % workers].push(*item);
        }
        let mut indexed_files = Vec::new();
        std::thread::scope(|scope| {
            let handles: Vec<_> = buckets
                .into_iter()
                .map(|bucket| {
                    scope.spawn(move || {
                        let mut files = Vec::new();
                        for (index, entry) in bucket {
                            if let Some(file) = process_config_entry(entry).0 {
                                files.push((index, file));
                            }
                        }
                        files
                    })
                })
                .collect();
            for handle in handles {
                if let Ok(files) = handle.join() {
                    indexed_files.extend(files);
                }
            }
        });
        indexed_files.sort_by_key(|(index, _)| *index);
        indexed_files.into_iter().map(|(_, file)| file).collect()
    };
    if files.is_empty() {
        return Err("CF container has no metadata files".to_string());
    }
    if !files.iter().any(|cf| is_guid_token(&cf.filename)) {
        return Err(
            "CF container has no configuration metadata: only bootstrap files (root/version/versions) found; the container format may be too old or incomplete"
                .to_string(),
        );
    }
    crate::core::dt_load::timing_log(&format!(
        "timing cf.decode_metadata: {:.2}s ({} files of {}, workers {})",
        started.elapsed().as_secs_f64(),
        files.len(),
        metadata_entries.len(),
        workers
    ));
    let started = std::time::Instant::now();
    // Role rights live in `<role_guid>.0` resources (V8 metadata, not BSL).
    append_role_rights_files(&mut files, &config_entries);
    crate::core::dt_load::timing_log(&format!(
        "timing cf.role_rights: {:.2}s ({} files)",
        started.elapsed().as_secs_f64(),
        files.len()
    ));
    let started = std::time::Instant::now();
    let (file_to_guid, form_file_to_guid) = config_resource_guid_maps(&files);
    let compiled_targets = compiled_module_targets(&files, &config_entries);
    let zero_entries: Vec<(usize, &crate::storage::dt::DtEntry)> = config_entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.name.ends_with(".0"))
        .collect();
    let (modules, form_layouts, compiled_captures): (
        Vec<(String, String)>,
        Vec<(String, crate::meta::form_layout::FormLayout)>,
        Vec<CompiledCapture>,
    ) = if workers <= 1 {
        let mut modules = Vec::new();
        let mut layouts = Vec::new();
        let mut compiled = Vec::new();
        for (_, entry) in &zero_entries {
            let base = entry.name[..entry.name.len() - 2].to_ascii_lowercase();
            if let Some(guid) = form_file_to_guid.get(&base) {
                let (module, layout) = decode_form_resource_cached(entry, layout_cache);
                if let Some(module) = module {
                    modules.push(module);
                }
                if let Some(layout) = layout {
                    layouts.push((guid.clone(), layout));
                }
            } else {
                let (module, capture) =
                    decode_module_entry_with_compiled(entry, Some(&compiled_targets));
                if let Some(module) = module {
                    modules.push(module);
                }
                if let Some(capture) = capture {
                    compiled.push(capture);
                }
            }
        }
        (modules, layouts, compiled)
    } else {
        let mut buckets: Vec<Vec<(usize, &crate::storage::dt::DtEntry)>> =
            (0..workers).map(|_| Vec::new()).collect();
        for (slot, item) in zero_entries.iter().enumerate() {
            buckets[slot % workers].push(*item);
        }
        let form_map = &form_file_to_guid;
        let worker_cache = layout_cache;
        let worker_targets = &compiled_targets;
        std::thread::scope(|scope| {
            let handles: Vec<_> = buckets
                .into_iter()
                .map(|bucket| {
                    scope.spawn(move || {
                        let mut modules: Vec<(usize, (String, String))> = Vec::new();
                        let mut layouts: Vec<(
                            usize,
                            (String, crate::meta::form_layout::FormLayout),
                        )> = Vec::new();
                        let mut compiled: Vec<CompiledCapture> = Vec::new();
                        for (index, entry) in bucket {
                            let base = entry.name[..entry.name.len() - 2].to_ascii_lowercase();
                            if let Some(guid) = form_map.get(&base) {
                                let (module, layout) =
                                    decode_form_resource_cached(entry, worker_cache);
                                if let Some(module) = module {
                                    modules.push((index, module));
                                }
                                if let Some(layout) = layout {
                                    layouts.push((index, (guid.clone(), layout)));
                                }
                            } else {
                                let (module, capture) = decode_module_entry_with_compiled(
                                    entry,
                                    Some(worker_targets),
                                );
                                if let Some(module) = module {
                                    modules.push((index, module));
                                }
                                if let Some(capture) = capture {
                                    compiled.push(capture);
                                }
                            }
                        }
                        (modules, layouts, compiled)
                    })
                })
                .collect();
            let mut modules = Vec::new();
            let mut layouts = Vec::new();
            let mut compiled = Vec::new();
            for handle in handles {
                if let Ok((mut m, mut l, mut c)) = handle.join() {
                    modules.append(&mut m);
                    layouts.append(&mut l);
                    compiled.append(&mut c);
                }
            }
            modules.sort_by_key(|(index, _)| *index);
            layouts.sort_by_key(|(index, _)| *index);
            (
                modules.into_iter().map(|(_, module)| module).collect(),
                layouts.into_iter().map(|(_, layout)| layout).collect(),
                compiled,
            )
        })
    };
    let mut form_resources: HashMap<String, FormResource> = HashMap::new();
    for (guid, layout) in form_layouts {
        form_resources.entry(guid).or_default().layout = Some(layout);
    }
    let mut object_modules: HashMap<String, String> = HashMap::new();
    for module in modules {
        record_module_resource(
            module,
            &file_to_guid,
            &form_file_to_guid,
            &mut object_modules,
            &mut form_resources,
        );
    }
    crate::core::dt_load::timing_log(&format!(
        "timing cf.form_layout_modules: {:.2}s ({} layouts from {}, {} modules)",
        started.elapsed().as_secs_f64(),
        form_resources
            .values()
            .filter(|r| r.layout.is_some())
            .count(),
        zero_entries.len(),
        object_modules.len()
    ));
    let started = std::time::Instant::now();
    let suffix_modules =
        decode_suffix_module_resources(&config_entries, &file_to_guid, &form_file_to_guid);
    let aux_count: usize = suffix_modules
        .iter()
        .filter(|(suffix, _)| **suffix >= 2)
        .map(|(_, map)| map.len())
        .sum();
    crate::core::dt_load::timing_log(&format!(
        "timing cf.auxiliary_modules: {:.2}s ({} modules)",
        started.elapsed().as_secs_f64(),
        aux_count
    ));
    let started = std::time::Instant::now();
    let compiled_started = std::time::Instant::now();
    let (compiled_modules, compiled_errors) = finish_compiled_captures(compiled_captures);
    crate::core::dt_load::timing_log(&format!(
        "timing cf.compiled_modules: {:.2}s ({} compiled, {} errors; parsed during form_layout_modules)",
        compiled_started.elapsed().as_secs_f64(),
        compiled_modules.len(),
        compiled_errors.len()
    ));
    let dcs_templates = decode_dcs_templates(&files, &config_entries);
    let templates = decode_templates(&files, &mut config_entries);
    let decoded_templates = templates
        .iter()
        .filter(|t| t.template.is_some())
        .count();
    let dcs_with_schema = dcs_templates
        .iter()
        .filter(|t| t.schema_xml.is_some())
        .count();
    crate::core::dt_load::timing_log(&format!(
        "timing cf.templates: {:.2}s ({} decoded of {}, {} DCS templates, {} with schema)",
        started.elapsed().as_secs_f64(),
        decoded_templates,
        templates.len(),
        dcs_templates.len(),
        dcs_with_schema
    ));
    let mut resources = DecodedConfigResources {
        object_modules,
        suffix_modules,
        form_resources,
        templates,
        dcs_templates,
        compiled_common_modules: compiled_modules,
        compiled_common_module_errors: compiled_errors,
        predefined_catalog_items: decode_predefined_catalog_resources(&config_entries),
    };
    let mut config = build_configuration_with_resources(
        &files,
        &[],
        None,
        Some(&mut resources),
    )?;
    drop(resources);
    crate::core::dt_load::timing_log(&format!(
        "timing cf.build_configuration: {:.2}s",
        started.elapsed().as_secs_f64()
    ));
    // Root configuration `.a` resource holds the command interface section
    // panel order (visible subsystems for the modern interface).
    apply_interface_panel_from_entries(&mut config, &files, &config_entries);
    drop(config_entries);
    drop(files);
    config.compact_storage();
    Ok(config)
}

/// Loads the configuration metadata from a `.cf` file (legacy 32-bit
/// container, 64-bit container, or legacy + 64-bit layout; see
/// [`crate::storage::cf`]).
///
/// Only metadata entries are read from the container; there is no database
/// schema or table data in a `.cf` file.
pub fn load_configuration_from_cf(path: &Path) -> Result<Configuration, String> {
    let started = std::time::Instant::now();
    let mut cf =
        CfFile::open(path).map_err(|e| format!("open .cf {}: {}", path.display(), e))?;
    let opened = std::time::Instant::now();
    let entries = read_cf_config_entries(&mut cf)?;
    crate::core::dt_load::timing_log(&format!(
        "timing cf.open: {:.2}s, cf.read_entries: {:.2}s ({} of {} entries)",
        (opened - started).as_secs_f64(),
        opened.elapsed().as_secs_f64(),
        entries.len(),
        cf.len()
    ));
    let layout_cache = form_layout_cache_for_base(Some(path));
    build_configuration_from_cf_entries(entries, layout_cache.as_ref())
}

/// Metadata of a `.cf` file, mirroring [`DtPlanSet`]'s `config` field for
/// callers that treat `.cf` and `.dt` uniformly. A `.cf` carries no
/// `DBSchema`, `DBNames` or table plans, so only the configuration is returned.
pub fn load_cf_plans(path: &Path) -> Result<Configuration, String> {
    load_configuration_from_cf(path)
}

/// Loads a whole `.dt` dump into a [`crate::core::Db`]: the configuration (as
/// in [`load_configuration_from_dt`]) plus catalog items and documents.
///
/// The source is streamed twice (metadata first, then table rows), so it must
/// be seekable. Returns the configuration, the database and the derived
/// object/table plans.
pub fn load_dt_database<R: std::io::Read + std::io::Seek>(
    src: &mut R,
) -> Result<(Configuration, crate::core::Db, Vec<crate::core::dt_load::DtObjectTable>), String>
{
    let plans = load_dt_plans(&mut *src)?;
    src.seek(std::io::SeekFrom::Start(0))
        .map_err(|e| format!("rewind DT source: {}", e))?;
    let db = crate::core::dt_load::load_dt_db(
        &mut *src,
        &plans.config,
        &plans.schema,
        &plans.tables,
    )?;
    Ok((plans.config, db, plans.tables))
}

/// Worker count for the parallel CONFIG/PARAMS decoding stages
/// (`DT_WORKERS` overrides; defaults to up to 8 logical CPUs).
fn configured_workers(max_items: usize) -> usize {
    std::env::var("DT_WORKERS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(8)
        })
        .min(max_items.max(1))
}

/// Drops a large collection across worker threads: freeing hundreds of
/// thousands of small V8 allocations or 700+ MB of entry payloads is a
/// measurable part of `load_dt_plans` on a real base.
fn drop_parallel<T: Send>(items: Vec<T>, workers: usize) {
    if items.is_empty() {
        return;
    }
    if workers <= 1 || items.len() < 256 {
        drop(items);
        return;
    }
    let workers = workers.min(items.len());
    let per = items.len().div_ceil(workers);
    let mut remaining = items;
    let mut chunks = Vec::with_capacity(workers);
    while remaining.len() > per {
        chunks.push(remaining.split_off(remaining.len() - per));
    }
    chunks.push(remaining);
    std::thread::scope(|scope| {
        for chunk in chunks {
            scope.spawn(move || drop(chunk));
        }
    });
}

/// Metadata read from a dump plus the inputs used to derive table plans.
pub struct DtPlanSet {
    pub config: Configuration,
    pub schema: DbSchema,
    pub tables: Vec<crate::core::dt_load::DtObjectTable>,
    pub mappings: Vec<MetaObjectMapping>,
    pub db_names: Vec<DbNameEntry>,
    pub config_guids: Vec<ConfigObjectGuid>,
}

/// Reads only the metadata of a dump: the configuration, its `DBSchema`, the
/// derived catalog/document plans and the raw mapping inputs (no table rows).
pub fn load_dt_plans<R: std::io::Read + std::io::Seek>(
    src: &mut R,
) -> Result<DtPlanSet, String> {
    let started = std::time::Instant::now();
    let sections = crate::storage::dt::DtReader::new(&mut *src)?
        .read_folders_with_schema(&["Config", "Params"])?;
    crate::core::dt_load::timing_log(&format!(
        "timing plans.read_sections: {:.2}s",
        started.elapsed().as_secs_f64()
    ));
    let started = std::time::Instant::now();
    let mut folders = sections.folders;
    let param_entries = folders.remove("Params").unwrap_or_default();
    let param_workers = configured_workers(param_entries.len());
    let params: Vec<DbParamInfo> = if param_workers <= 1 {
        param_entries
            .into_iter()
            .map(|entry| DbParamInfo {
                filename: entry.name,
                creation: None,
                modified: None,
                attributes: 0,
                data_size: entry.data.len() as u64,
                partno: 0,
                payload: classify_param_payload(&entry.data),
            })
            .collect()
    } else {
        let mut buckets: Vec<Vec<(usize, crate::storage::dt::DtEntry)>> =
            (0..param_workers).map(|_| Vec::new()).collect();
        for (index, entry) in param_entries.into_iter().enumerate() {
            buckets[index % param_workers].push((index, entry));
        }
        let mut indexed = Vec::new();
        std::thread::scope(|scope| {
            let handles: Vec<_> = buckets
                .into_iter()
                .map(|bucket| {
                    scope.spawn(move || {
                        bucket
                            .into_iter()
                            .map(|(index, entry)| {
                                let payload = classify_param_payload(&entry.data);
                                (
                                    index,
                                    DbParamInfo {
                                        filename: entry.name,
                                        creation: None,
                                        modified: None,
                                        attributes: 0,
                                        data_size: entry.data.len() as u64,
                                        partno: 0,
                                        payload,
                                    },
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            for handle in handles {
                if let Ok(items) = handle.join() {
                    indexed.extend(items);
                }
            }
        });
        indexed.sort_by_key(|(index, _)| *index);
        indexed.into_iter().map(|(_, p)| p).collect()
    };
    crate::core::dt_load::timing_log(&format!(
        "timing plans.params_classify: {:.2}s ({} params)",
        started.elapsed().as_secs_f64(),
        params.len()
    ));
    let started = std::time::Instant::now();
    let mappings = extract_name_mappings(&params);
    let db_names = extract_db_names(&params).unwrap_or_default();
    crate::core::dt_load::timing_log(&format!(
        "timing plans.mappings+dbnames: {:.2}s ({} mappings, {} db names)",
        started.elapsed().as_secs_f64(),
        mappings.len(),
        db_names.len()
    ));
    let started = std::time::Instant::now();
    let schema = sections
        .database_schema
        .as_ref()
        .map(db_schema_from_dt)
        .transpose()?
        .ok_or_else(|| "DataBase section has no DBSchema".to_string())?;
    crate::core::dt_load::timing_log(&format!(
        "timing plans.schema: {:.2}s ({} tables)",
        started.elapsed().as_secs_f64(),
        schema.tables.len()
    ));
    let started = std::time::Instant::now();
    // Plain `<guid>`, `root`, `version`... files are metadata; `.0` payloads
    // are main resources and may hold BSL module source (the text starts with
    // `Процедура`/`Функция`/`//`). `.1`/`.1c` resources are not read.
    let mut config_entries: Vec<crate::storage::dt::DtEntry> =
        folders.remove("Config").unwrap_or_default();
    let total_entries = config_entries.len();
    let workers = configured_workers(total_entries);
    // Metadata files are the plain (dot-less) CONFIG entries. `.0` resources
    // are handled once the form table is known, so form layouts are inflated
    // and parsed exactly once.
    let metadata_entries: Vec<(usize, &crate::storage::dt::DtEntry)> = config_entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| !entry.name.contains('.'))
        .collect();
    let mut files: Vec<ConfigFile> = if workers <= 1 {
        metadata_entries
            .iter()
            .filter_map(|(_, entry)| process_config_entry(entry).0)
            .collect()
    } else {
        let mut buckets: Vec<Vec<(usize, &crate::storage::dt::DtEntry)>> =
            (0..workers).map(|_| Vec::new()).collect();
        for (slot, item) in metadata_entries.iter().enumerate() {
            buckets[slot % workers].push(*item);
        }
        let mut indexed_files = Vec::new();
        std::thread::scope(|scope| {
            let handles: Vec<_> = buckets
                .into_iter()
                .map(|bucket| {
                    scope.spawn(move || {
                        let mut files = Vec::new();
                        for (index, entry) in bucket {
                            if let Some(file) = process_config_entry(entry).0 {
                                files.push((index, file));
                            }
                        }
                        files
                    })
                })
                .collect();
            for handle in handles {
                if let Ok(files) = handle.join() {
                    indexed_files.extend(files);
                }
            }
        });
        indexed_files.sort_by_key(|(index, _)| *index);
        indexed_files.into_iter().map(|(_, file)| file).collect()
    };
    if files.is_empty() {
        return Err("Config file store has no metadata files".to_string());
    }
    // Role rights live in `<role_guid>.0` resources (V8 metadata, not BSL
    // modules); decode them so object-editor «Права» tabs have real grants.
    append_role_rights_files(&mut files, &config_entries);
    crate::core::dt_load::timing_log(&format!(
        "timing plans.decode_config_files: {:.2}s ({} files of {}, workers {})",
        started.elapsed().as_secs_f64(),
        files.len(),
        metadata_entries.len(),
        workers
    ));
    // A resource `<file>.0` belongs to the metadata file with its base name;
    // translate file names to the descriptor GUIDs stored in Configuration.
    let (file_to_guid, form_file_to_guid) = config_resource_guid_maps(&files);
    let layout_cache = form_layout_cache_for_base(None);
    // Decode every `.0` resource once: form layouts (full parse) and BSL
    // module sources (prefix check for other binary resources).
    let layout_started = std::time::Instant::now();
    let compiled_targets = compiled_module_targets(&files, &config_entries);
    let zero_entries: Vec<(usize, &crate::storage::dt::DtEntry)> = config_entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.name.ends_with(".0"))
        .collect();
    let mut form_layout_entries = 0usize;
    let (modules, form_modules, compiled_captures): (
        Vec<(String, String)>,
        Vec<(String, crate::meta::form_layout::FormLayout)>,
        Vec<CompiledCapture>,
    ) = if workers <= 1 {
        let mut modules = Vec::new();
        let mut layouts = Vec::new();
        let mut compiled = Vec::new();
        for (_, entry) in &zero_entries {
            let base = entry.name[..entry.name.len() - 2].to_ascii_lowercase();
            if let Some(guid) = form_file_to_guid.get(&base) {
                form_layout_entries += 1;
                let (module, layout) = decode_form_resource_cached(entry, layout_cache.as_ref());
                if let Some(module) = module {
                    modules.push(module);
                }
                if let Some(layout) = layout {
                    layouts.push((guid.clone(), layout));
                }
            } else {
                let (module, capture) =
                    decode_module_entry_with_compiled(entry, Some(&compiled_targets));
                if let Some(module) = module {
                    modules.push(module);
                }
                if let Some(capture) = capture {
                    compiled.push(capture);
                }
            }
        }
        (modules, layouts, compiled)
    } else {
        let mut buckets: Vec<Vec<(usize, &crate::storage::dt::DtEntry)>> =
            (0..workers).map(|_| Vec::new()).collect();
        for (slot, item) in zero_entries.iter().enumerate() {
            buckets[slot % workers].push(*item);
        }
        let form_map = &form_file_to_guid;
        let worker_cache = layout_cache.as_ref();
        let worker_targets = &compiled_targets;
        std::thread::scope(|scope| {
            let handles: Vec<_> = buckets
                .into_iter()
                .map(|bucket| {
                    scope.spawn(move || {
                        let mut modules: Vec<(usize, (String, String))> = Vec::new();
                        let mut layouts: Vec<(usize, (String, crate::meta::form_layout::FormLayout))> =
                            Vec::new();
                        let mut compiled: Vec<CompiledCapture> = Vec::new();
                        let mut layout_count = 0usize;
                        for (index, entry) in bucket {
                            let base = entry.name[..entry.name.len() - 2].to_ascii_lowercase();
                            if let Some(guid) = form_map.get(&base) {
                                layout_count += 1;
                                let (module, layout) =
                                    decode_form_resource_cached(entry, worker_cache);
                                if let Some(module) = module {
                                    modules.push((index, module));
                                }
                                if let Some(layout) = layout {
                                    layouts.push((index, (guid.clone(), layout)));
                                }
                            } else {
                                let (module, capture) = decode_module_entry_with_compiled(
                                    entry,
                                    Some(worker_targets),
                                );
                                if let Some(module) = module {
                                    modules.push((index, module));
                                }
                                if let Some(capture) = capture {
                                    compiled.push(capture);
                                }
                            }
                        }
                        (modules, layouts, layout_count, compiled)
                    })
                })
                .collect();
            let mut modules = Vec::new();
            let mut layouts = Vec::new();
            let mut compiled = Vec::new();
            for handle in handles {
                if let Ok((mut m, mut l, count, mut c)) = handle.join() {
                    modules.append(&mut m);
                    layouts.append(&mut l);
                    compiled.append(&mut c);
                    // Only used for the timing log; exact count is stable.
                    form_layout_entries += count;
                }
            }
            modules.sort_by_key(|(index, _)| *index);
            layouts.sort_by_key(|(index, _)| *index);
            (
                modules.into_iter().map(|(_, module)| module).collect(),
                layouts.into_iter().map(|(_, layout)| layout).collect(),
                compiled,
            )
        })
    };
    crate::core::dt_load::timing_log(&format!(
        "timing plans.form_layout_modules: {:.2}s ({} layouts from {}, {} modules, {} with module)",
        layout_started.elapsed().as_secs_f64(),
        form_modules.len(),
        form_layout_entries,
        modules.len(),
        form_modules
            .iter()
            .filter(|(_, layout)| !layout.module.is_empty())
            .count()
    ));
    let mut form_resources: HashMap<String, FormResource> = HashMap::new();
    for (guid, layout) in form_modules {
        form_resources.entry(guid).or_default().layout = Some(layout);
    }
    let mut object_modules: HashMap<String, String> = HashMap::new();
    for module in modules {
        record_module_resource(
            module,
            &file_to_guid,
            &form_file_to_guid,
            &mut object_modules,
            &mut form_resources,
        );
    }
    let auxiliary_started = std::time::Instant::now();
    let suffix_modules =
        decode_suffix_module_resources(&config_entries, &file_to_guid, &form_file_to_guid);
    let aux_count: usize = suffix_modules
        .iter()
        .filter(|(suffix, _)| **suffix >= 2)
        .map(|(_, map)| map.len())
        .sum();
    crate::core::dt_load::timing_log(&format!(
        "timing plans.auxiliary_modules: {:.2}s ({} modules)",
        auxiliary_started.elapsed().as_secs_f64(),
        aux_count
    ));
    let started = std::time::Instant::now();
    drop(metadata_entries);
    drop(zero_entries);
    let (compiled_modules, compiled_errors) = finish_compiled_captures(compiled_captures);
    let dcs_templates = decode_dcs_templates(&files, &config_entries);
    let templates = decode_templates(&files, &mut config_entries);
    let mut resources = DecodedConfigResources {
        object_modules,
        suffix_modules,
        form_resources,
        templates,
        dcs_templates,
        compiled_common_modules: compiled_modules,
        compiled_common_module_errors: compiled_errors,
        predefined_catalog_items: decode_predefined_catalog_resources(&config_entries),
    };
    let mut config = build_configuration_with_resources(
        &files,
        &mappings,
        Some(&schema),
        Some(&mut resources),
    )?;
    drop(resources);
    // Root configuration `.a` resource holds the command interface section
    // panel order (visible subsystems for the modern interface).
    apply_interface_panel_from_entries(&mut config, &files, &config_entries);
    drop_parallel(config_entries, workers);
    let build_seconds = started.elapsed().as_secs_f64();
    let started = std::time::Instant::now();
    let config_guids = config_object_guids(&files);
    drop_parallel(files, workers);
    // `header_code` fallback is ambiguous without a Params `.si` mapping and
    // can turn metadata files of unmodeled kinds (DocumentJournal, ...) into
    // bogus AccumulationRegister/Constant objects. Keep a table-backed object
    // only when DBNames actually has a table of the expected prefix bound to
    // one of its GUIDs (descriptor, type or metadata file).
    if !db_names.is_empty() {
        let db_keys: std::collections::HashSet<(String, String)> = db_names
            .iter()
            .map(|e| {
                (
                    e.name.to_ascii_lowercase(),
                    e.guid.to_ascii_lowercase(),
                )
            })
            .collect();
        let mut guids_by_name: HashMap<&str, Vec<&str>> = HashMap::new();
        for g in &config_guids {
            let entry = guids_by_name.entry(g.object_name.as_str()).or_default();
            entry.push(g.object_guid.as_str());
            if !g.type_guid.is_empty() {
                entry.push(g.type_guid.as_str());
            }
            if !g.file_guid.is_empty() {
                entry.push(g.file_guid.as_str());
            }
        }
        let has_table = |prefix: &str, guids: &[&str]| -> bool {
            let prefix = prefix.to_ascii_lowercase();
            guids
                .iter()
                .any(|g| db_keys.contains(&(prefix.clone(), g.to_ascii_lowercase())))
        };
        let mut kept = Vec::with_capacity(config.objects.len());
        for mut object in config.objects.drain(..) {
            let guids = guids_by_name
                .get(object.name.as_str())
                .cloned()
                .unwrap_or_default();
            let expected = match object.kind {
                ObjectKind::Catalog => Some("Reference"),
                ObjectKind::Document => Some("Document"),
                ObjectKind::Enumeration => Some("Enum"),
                ObjectKind::AccumulationRegister => Some("AccumRg"),
                ObjectKind::InformationRegister => Some("InfoRg"),
                ObjectKind::Constant => Some("Const"),
                ObjectKind::DocumentJournal => Some("DocumentJournal"),
                ObjectKind::BusinessProcess => Some("BPr"),
                ObjectKind::Task => Some("Task"),
                ObjectKind::Report
                | ObjectKind::DataProcessor
                | ObjectKind::ChartOfAccounts
                | ObjectKind::ChartOfCharacteristicTypes
                | ObjectKind::ChartOfCalculationTypes
                | ObjectKind::AccountingRegister
                | ObjectKind::CalculationRegister
                | ObjectKind::ExchangePlan
                | ObjectKind::FilterCriterion
                | ObjectKind::Sequence
                | ObjectKind::ExternalDataSource => None,
            };
            if let Some(prefix) = expected {
                if has_table(prefix, &guids) {
                    kept.push(object);
                    continue;
                }
            } else {
                kept.push(object);
                continue;
            }
            // `header_code` fallback is ambiguous without a Params `.si`
            // mapping and can turn DocumentJournal metadata into bogus
            // AccumulationRegister/Constant objects. Reclassify using the
            // DBNames table bound to the object's GUID, otherwise drop.
            let reclassified = if has_table("DocumentJournal", &guids) {
                Some(ObjectKind::DocumentJournal)
            } else if has_table("BPr", &guids) || has_table("BPrPoints", &guids) {
                Some(ObjectKind::BusinessProcess)
            } else if has_table("Task", &guids) {
                Some(ObjectKind::Task)
            } else {
                None
            };
            if let Some(kind) = reclassified {
                object.kind = kind;
                kept.push(object);
            }
        }
        config.objects = kept;
    }
    let modules_attached = config
        .objects
        .iter()
        .filter(|object| !object.module.is_empty())
        .count();
    let form_modules_attached = config
        .objects
        .iter()
        .flat_map(|object| object.forms.iter())
        .filter(|form| !form.module.is_empty())
        .count();
    crate::core::dt_load::timing_log(&format!(
        "timing plans.build_configuration: {:.2}s ({} object modules, {} form modules attached)",
        build_seconds, modules_attached, form_modules_attached
    ));
    crate::core::dt_load::timing_log(&format!(
        "timing plans.config_guids: {:.2}s ({} objects)",
        started.elapsed().as_secs_f64(),
        config_guids.len()
    ));
    let started = std::time::Instant::now();
    let tables = crate::core::dt_load::derive_dt_tables(
        &config,
        &schema,
        &mappings,
        &db_names,
        &config_guids,
    );
    crate::core::dt_load::timing_log(&format!(
        "timing plans.derive_tables: {:.2}s ({} tables)",
        started.elapsed().as_secs_f64(),
        tables.len()
    ));
    // Object -> raw table/field mapping for every kind with a data table.
    let object_tables = crate::core::dt_load::derive_object_table_mappings(
        &config,
        &schema,
        &mappings,
        &db_names,
        &config_guids,
    );
    config.object_tables = object_tables;
    config.compact_storage();
    let cleanup_started = std::time::Instant::now();
    drop(folders);
    drop(sections.database_schema);
    crate::core::dt_load::timing_log(&format!(
        "timing plans.cleanup: {:.2}s",
        cleanup_started.elapsed().as_secs_f64()
    ));
    Ok(DtPlanSet {
        config,
        schema,
        tables,
        mappings,
        db_names,
        config_guids,
    })
}

// ---------------------------------------------------------------------------
// Data-driven physical mapping (CONFIG GUIDs + DBNames + DBSCHEMA)
// ---------------------------------------------------------------------------

/// Named metadata element with its GUID from a CONFIG metadata file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigNamedGuid {
    pub name: String,
    pub guid: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigTabularGuid {
    pub name: String,
    pub guid: String,
    pub attributes: Vec<ConfigNamedGuid>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigObjectGuid {
    pub object_name: String,
    pub object_guid: String,
    /// GUID of the object's type (the one `DBNames` uses for its tables).
    pub type_guid: String,
    /// Base name of the CONFIG metadata file; DBNames keys constant (and
    /// some other) tables by this GUID rather than by the descriptor GUID.
    pub file_guid: String,
    pub attributes: Vec<ConfigNamedGuid>,
    pub tabular_sections: Vec<ConfigTabularGuid>,
}

fn attr_descriptor_guid(value: &V8Value) -> Option<NamedDesc> {
    let list = value.as_list()?;
    if list.len() < 3 || list[0].as_f64() != Some(2.0) {
        return None;
    }
    let desc = named_desc(&list[1])?;
    let pattern = list[2].as_list()?;
    if pattern.len() < 2 || pattern[0].as_str() != Some("Pattern") {
        return None;
    }
    Some(desc)
}

fn collect_attr_guids(value: &V8Value, out: &mut Vec<ConfigNamedGuid>) {
    if let Some(desc) = attr_descriptor_guid(value) {
        out.push(ConfigNamedGuid {
            name: desc.name,
            guid: desc.guid,
        });
        return;
    }
    if let V8Value::List(items) = value {
        for item in items {
            collect_attr_guids(item, out);
        }
    }
}

/// Extract object/tabular-section/attribute GUIDs from CONFIG metadata files.
/// These GUIDs match `DBNames` entries (`VT`/`LineNo`/`Fld`), which gives a
/// confirmed metadata <-> physical column mapping.
pub fn load_config_object_guids(file: &Cd1File) -> Result<Vec<ConfigObjectGuid>, String> {
    // Stream metadata files only (names without a `.` suffix): the old path
    // decoded every CONFIG resource entry (form layouts, templates, modules)
    // into V8 trees just to throw them away, which dominated both load time
    // and peak memory on real bases.
    let config_table = file.table("CONFIG");
    let entry_refs = load_config_entry_refs(file)?;
    let mut out = Vec::new();
    if let Some(table) = config_table {
        for entry in &entry_refs {
            if entry.name.contains('.') {
                continue;
            }
            let data = resolve_config_entry(file, table, entry)?;
            let Some(cf) = decode_config_file(entry.name.clone(), &data) else {
                continue;
            };
            if let Some(guid) = config_object_guid_entry(&cf.filename, &cf.value) {
                out.push(guid);
            }
        }
    }
    Ok(out)
}

fn config_object_guid_entry(filename: &str, value: &V8Value) -> Option<ConfigObjectGuid> {
    let (desc, type_guid, _code) = object_metadata_info(value)?;
    let mut attributes = Vec::new();
    let mut tabular_sections = Vec::new();
    if let Some(top) = value.as_list() {
        if top.len() > 3 {
            for collection in &top[3..] {
                let Some(coll) = collection.as_list() else {
                    continue;
                };
                if coll.len() < 2 {
                    continue;
                }
                let has_ts = coll[2..].iter().any(|item| find_ts_desc(item).is_some());
                if has_ts {
                    for item in &coll[2..] {
                        if let Some(ts) = find_ts_desc(item) {
                            let mut ts_attrs = Vec::new();
                            collect_attr_guids(item, &mut ts_attrs);
                            tabular_sections.push(ConfigTabularGuid {
                                name: ts.name,
                                guid: ts.guid,
                                attributes: ts_attrs,
                            });
                        }
                    }
                } else {
                    for item in &coll[2..] {
                        if item.as_list().is_some() {
                            collect_attr_guids(item, &mut attributes);
                        }
                    }
                }
            }
        }
    }
    let file_guid = filename
        .split('.')
        .next()
        .unwrap_or(filename)
        .to_ascii_lowercase();
    Some(ConfigObjectGuid {
        object_name: desc.name,
        object_guid: desc.guid,
        type_guid: type_guid.unwrap_or_default(),
        file_guid,
        attributes,
        tabular_sections,
    })
}

/// [`load_config_object_guids`] over already decoded CONFIG files.
pub(crate) fn config_object_guids(files: &[ConfigFile]) -> Vec<ConfigObjectGuid> {
    files
        .iter()
        .filter_map(|cf| config_object_guid_entry(&cf.filename, &cf.value))
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttributeColumnMapping {
    pub attribute_name: String,
    pub attribute_guid: Option<String>,
    /// Numeric id from `DBNames` (Fld59 -> 59), if known.
    pub db_name_id: Option<u32>,
    /// Field name from `DBSCHEMA` (`Fld59`, `LineNo58`, ...).
    pub schema_field: String,
    /// Actual column name in the physical `1CD` table (`_FLD59RREF`, `_LINE...`).
    pub physical_column: String,
    /// True when the mapping came from matching CONFIG attribute GUID to DBNames.
    pub confirmed_by_guid: bool,
    pub ty: TypeDef,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TabularSectionMapping {
    pub name: String,
    pub guid: Option<String>,
    pub schema_table: String,
    pub physical_table: String,
    pub document_id_column: String,
    pub line_no_schema_field: String,
    pub line_no_column: String,
    pub columns: Vec<AttributeColumnMapping>,
    /// True when the document subtable (`VT<id>`) was selected via the TS GUID
    /// in `DBNames`; false for positional fallback.
    pub confirmed_by_guid: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CatalogMapping {
    pub object_name: String,
    pub object_guid: String,
    pub schema_table: String,
    pub physical_table: String,
    pub id_column: String,
    pub code_column: String,
    pub description_column: String,
    pub marked_column: String,
    /// Custom catalog attributes mapped to extra physical `Fld*` columns.
    pub columns: Vec<AttributeColumnMapping>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DocumentMapping {
    pub object_name: String,
    pub object_guid: String,
    pub schema_table: String,
    pub physical_table: String,
    pub id_column: String,
    pub number_column: String,
    pub date_column: String,
    pub posted_column: String,
    pub marked_column: String,
    /// Custom document header attributes mapped to extra physical columns.
    pub columns: Vec<AttributeColumnMapping>,
    pub tabular_sections: Vec<TabularSectionMapping>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PhysicalMapping {
    pub catalogs: Vec<CatalogMapping>,
    pub documents: Vec<DocumentMapping>,
}

impl PhysicalMapping {
    pub fn catalog(&self, name: &str) -> Option<&CatalogMapping> {
        self.catalogs.iter().find(|m| m.object_name == name)
    }

    pub fn document(&self, name: &str) -> Option<&DocumentMapping> {
        self.documents.iter().find(|m| m.object_name == name)
    }
}

pub(crate) fn resolve_physical_column(
    file_table: &Cd1Table,
    schema_field: &SchemaField,
) -> Option<String> {
    let upper = schema_field.name.to_ascii_uppercase();
    let mut candidates = Vec::new();
    if upper == "ID" {
        candidates.push("_IDRREF".to_string());
        candidates.push("_ID".to_string());
    }
    if schema_field
        .types
        .iter()
        .any(|t| t.code.eq_ignore_ascii_case("R"))
    {
        candidates.push(format!("_{}RREF", upper));
    }
    candidates.push(format!("_{}", upper));
    // Composite/generated 1CD columns: a field such as `Fld88` may exist only
    // as `_FLD88_TYPE`, `_FLD88_RTREF`, `_FLD88_RRREF`; the RRREF column holds
    // the target id (enumeration or reference value).
    candidates.push(format!("_{}_RRREF", upper));
    candidates.push(format!("_{}_RREF", upper));
    for candidate in candidates {
        if let Some(field) = file_table.field(&candidate) {
            return Some(field.name.clone());
        }
    }
    None
}

fn column_for_schema_field(
    file_table: &Cd1Table,
    schema_table: &SchemaTable,
    logical: &str,
) -> Result<(String, String), String> {
    let schema_field = schema_table
        .fields
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(logical))
        .ok_or_else(|| {
            format!(
                "DBSCHEMA table {} has no field {}",
                schema_table.name, logical
            )
        })?;
    let column = resolve_physical_column(file_table, schema_field).ok_or_else(|| {
        format!(
            "physical table {} has no column for {}.{}",
            file_table.name, schema_table.name, schema_field.name
        )
    })?;
    Ok((schema_field.name.clone(), column))
}

fn map_custom_columns(
    config_attrs: &[Attribute],
    config_guids: &[ConfigNamedGuid],
    schema_table: &SchemaTable,
    file_table: &Cd1Table,
    db_names: &[DbNameEntry],
    exclude_fields: &[&str],
) -> Result<Vec<AttributeColumnMapping>, String> {
    let mut used: Vec<String> = exclude_fields.iter().map(|s| s.to_string()).collect();
    let available: Vec<&SchemaField> = schema_table
        .fields
        .iter()
        .filter(|f| {
            !used.iter().any(|u| u.eq_ignore_ascii_case(&f.name))
                && !f.name.to_ascii_lowercase().starts_with("lineno")
        })
        .collect();
    let mut out = Vec::new();
    for (i, attr) in config_attrs.iter().enumerate() {
        let guid = config_guids
            .iter()
            .find(|g| g.name == attr.name)
            .or_else(|| config_guids.get(i))
            .map(|g| g.guid.clone());
        let mut chosen: Option<(&SchemaField, Option<u32>, bool)> = None;
        if let Some(guid) = &guid {
            if let Some(entry) = db_names.iter().find(|e| {
                e.name.eq_ignore_ascii_case("Fld") && e.guid.eq_ignore_ascii_case(guid)
            }) {
                let field_name = format!("Fld{}", entry.id);
                if let Some(field) = schema_table.fields.iter().find(|f| {
                    f.name.eq_ignore_ascii_case(&field_name)
                        && !used.iter().any(|u| u.eq_ignore_ascii_case(&f.name))
                }) {
                    chosen = Some((field, Some(entry.id), true));
                }
            }
        }
        if chosen.is_none() {
            if let Some(field) = available.get(i) {
                let id = field
                    .name
                    .strip_prefix("Fld")
                    .or_else(|| field.name.strip_prefix("FLD"))
                    .and_then(|s| s.parse::<u32>().ok());
                chosen = Some((*field, id, false));
            }
        }
        let Some((schema_field, db_name_id, confirmed)) = chosen else {
            // Modeled metadata (e.g. demo_configuration()) may declare attributes
            // that have no physical column in DBSCHEMA; skip those conservatively.
            continue;
        };
        let physical_column =
            resolve_physical_column(file_table, schema_field).ok_or_else(|| {
                format!(
                    "physical table {} has no column for {}.{}",
                    file_table.name, schema_table.name, schema_field.name
                )
            })?;
        used.push(schema_field.name.clone());
        out.push(AttributeColumnMapping {
            attribute_name: attr.name.clone(),
            attribute_guid: guid,
            db_name_id,
            schema_field: schema_field.name.clone(),
            physical_column,
            confirmed_by_guid: confirmed,
            ty: attr.ty.clone(),
        });
    }
    Ok(out)
}

fn require_column(
    file_table: &Cd1Table,
    schema_table: &SchemaTable,
    logical: &str,
) -> Result<String, String> {
    Ok(column_for_schema_field(file_table, schema_table, logical)?.1)
}

fn schema_table<'a>(schema: &'a DbSchema, name: &str) -> Option<&'a SchemaTable> {
    schema
        .tables
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case(name))
}

/// Derive the physical table/column mapping for all catalog and document
/// metadata objects from CONFIG metadata + `PARAMS` name mappings/`DBNames` +
/// `DBSCHEMA`. Tabular section and attribute columns are matched by GUIDs
/// (CONFIG descriptor GUID <-> DBNames entry GUID); positions are only used
/// as a documented fallback.
pub fn derive_physical_mapping(
    file: &Cd1File,
    config: &Configuration,
) -> Result<PhysicalMapping, String> {
    let schema_text = load_dbschema(file)?;
    let schema = parse_db_schema(&schema_text)?;
    if schema.tables.is_empty() {
        return Err("DBSCHEMA contains no tables".to_string());
    }
    let params = load_params(file)?;
    let db_names = extract_db_names(&params)?;
    let name_mappings = extract_name_mappings(&params);
    let config_guids = load_config_object_guids(file)?;

    let mut result = PhysicalMapping::default();
    for object in &config.objects {
        let prefix = match object.kind {
            ObjectKind::Catalog => "Catalog",
            ObjectKind::Document => "Document",
            _ => continue,
        };
        // Auxiliary metadata descriptors can share an object's name; keep all
        // candidates and prefer the GUID matching the `.si` mapping.
        let guid_candidates: Vec<&ConfigObjectGuid> = config_guids
            .iter()
            .filter(|g| g.object_name == object.name)
            .collect();
        let mapping = name_mappings
            .iter()
            .find(|m| {
                m.kind == prefix
                    && m.name == object.name
                    && (guid_candidates.is_empty()
                        || guid_candidates
                            .iter()
                            .any(|g| m.object_guid.eq_ignore_ascii_case(&g.object_guid)))
            })
            .or_else(|| {
                name_mappings
                    .iter()
                    .find(|m| m.kind == prefix && m.name == object.name)
            })
            .ok_or_else(|| {
                format!(
                    "no PARAMS .si name mapping found for {} object {}",
                    prefix, object.name
                )
            })?;
        let st = schema_table(&schema, &mapping.table_name).ok_or_else(|| {
            format!(
                "DBSCHEMA has no table {} for {} {}",
                mapping.table_name, prefix, object.name
            )
        })?;
        if st.id != mapping.table_id && st.id != 0 {
            return Err(format!(
                "table id mismatch for {} {}: .si mapping id {}, DBSCHEMA id {}",
                prefix, object.name, mapping.table_id, st.id
            ));
        }
        let physical_expected = st.physical_name();
        let file_table = file.table(&physical_expected).ok_or_else(|| {
            format!(
                "physical table {} not found in 1CD for {} {}",
                physical_expected, prefix, object.name
            )
        })?;
        let guid_info = guid_candidates
            .iter()
            .copied()
            .find(|g| g.object_guid.eq_ignore_ascii_case(&mapping.object_guid))
            .or_else(|| guid_candidates.iter().copied().find(|g| !g.attributes.is_empty()))
            .or_else(|| guid_candidates.first().copied());

        match object.kind {
            ObjectKind::Catalog => {
                let id_column = require_column(file_table, st, "ID")?;
                let code_column = require_column(file_table, st, "Code")?;
                let description_column = require_column(file_table, st, "Description")?;
                let marked_column = require_column(file_table, st, "Marked")?;
                let attr_guids = guid_info
                    .map(|g| g.attributes.as_slice())
                    .unwrap_or(&[]);
                let columns = map_custom_columns(
                    &object.attributes,
                    attr_guids,
                    st,
                    file_table,
                    &db_names,
                    &["ID", "Version", "Marked", "PredefinedID", "Code", "Description"],
                )?;
                result.catalogs.push(CatalogMapping {
                    object_name: object.name.clone(),
                    object_guid: mapping.object_guid.clone(),
                    schema_table: st.name.clone(),
                    physical_table: file_table.name.clone(),
                    id_column,
                    code_column,
                    description_column,
                    marked_column,
                    columns,
                });
            }
            ObjectKind::Document => {
                let id_column = require_column(file_table, st, "ID")?;
                let number_column = require_column(file_table, st, "Number")?;
                let date_column = require_column(file_table, st, "Date_Time")?;
                let posted_column = require_column(file_table, st, "Posted")?;
                let marked_column = require_column(file_table, st, "Marked")?;
                let attr_guids = guid_info
                    .map(|g| g.attributes.as_slice())
                    .unwrap_or(&[]);
                let columns = map_custom_columns(
                    &object.attributes,
                    attr_guids,
                    st,
                    file_table,
                    &db_names,
                    &["ID", "Version", "Marked", "Date_Time", "Number", "Posted"],
                )?;

                let mut tabular_sections = Vec::new();
                let ts_guids = guid_info.map(|g| g.tabular_sections.as_slice()).unwrap_or(&[]);
                for (ts_index, ts) in object.tabular_sections.iter().enumerate() {
                    let ts_info = ts_guids
                        .iter()
                        .find(|g| g.name == ts.name)
                        .or_else(|| ts_guids.get(ts_index));
                    let ts_guid = ts_info.map(|g| g.guid.clone());
                    let mut sub: Option<(&SchemaTable, bool)> = None;
                    if let Some(guid) = &ts_guid {
                        if let Some(vt) = db_names.iter().find(|e| {
                            e.name.eq_ignore_ascii_case("VT")
                                && e.guid.eq_ignore_ascii_case(guid)
                        }) {
                            let sub_name = format!("VT{}", vt.id);
                            if let Some(found) = st
                                .sub_tables
                                .iter()
                                .find(|s| s.name.eq_ignore_ascii_case(&sub_name))
                            {
                                sub = Some((found, true));
                            }
                        }
                    }
                    if sub.is_none() {
                        if let Some(found) = st.sub_tables.get(ts_index) {
                            sub = Some((found, false));
                        }
                    }
                    let Some((sub_table, ts_confirmed)) = sub else {
                        return Err(format!(
                            "no DBSCHEMA subtable found for document {} tabular section {}",
                            object.name, ts.name
                        ));
                    };
                    let sub_physical = sub_table.physical_name();
                    let sub_file_table = file.table(&sub_physical).ok_or_else(|| {
                        format!(
                            "physical table {} not found for document {} tabular section {}",
                            sub_physical, object.name, ts.name
                        )
                    })?;
                    let owner_name = if sub_table.owner.is_empty() {
                        st.name.as_str()
                    } else {
                        sub_table.owner.as_str()
                    };
                    let owner_candidate = format!("_{}_IDRREF", owner_name.to_ascii_uppercase());
                    let document_id_column = sub_file_table
                        .field(&owner_candidate)
                        .map(|f| f.name.clone())
                        .ok_or_else(|| {
                            format!(
                                "physical table {} has no owner column {}",
                                sub_file_table.name, owner_candidate
                            )
                        })?;
                    let line_field_name = if let Some(guid) = &ts_guid {
                        db_names
                            .iter()
                            .find(|e| {
                                e.name.eq_ignore_ascii_case("LineNo")
                                    && e.guid.eq_ignore_ascii_case(guid)
                            })
                            .map(|e| format!("LineNo{}", e.id))
                            .filter(|name| {
                                sub_table
                                    .fields
                                    .iter()
                                    .any(|f| f.name.eq_ignore_ascii_case(name))
                            })
                    } else {
                        None
                    };
                    let line_field = match line_field_name {
                        Some(name) => name,
                        None => sub_table
                            .fields
                            .iter()
                            .find(|f| f.name.to_ascii_lowercase().starts_with("lineno"))
                            .map(|f| f.name.clone())
                            .ok_or_else(|| {
                                format!(
                                    "DBSCHEMA subtable {} has no LineNo field",
                                    sub_table.name
                                )
                            })?,
                    };
                    let (line_no_schema_field, line_no_column) =
                        column_for_schema_field(sub_file_table, sub_table, &line_field)?;
                    let ts_attr_guids = ts_info.map(|g| g.attributes.as_slice()).unwrap_or(&[]);
                    let ts_columns = map_custom_columns(
                        &ts.attributes,
                        ts_attr_guids,
                        sub_table,
                        sub_file_table,
                        &db_names,
                        &[line_field.as_str()],
                    )?;
                    tabular_sections.push(TabularSectionMapping {
                        name: ts.name.clone(),
                        guid: ts_guid,
                        schema_table: sub_table.name.clone(),
                        physical_table: sub_file_table.name.clone(),
                        document_id_column,
                        line_no_schema_field,
                        line_no_column,
                        columns: ts_columns,
                        confirmed_by_guid: ts_confirmed,
                    });
                }

                result.documents.push(DocumentMapping {
                    object_name: object.name.clone(),
                    object_guid: mapping.object_guid.clone(),
                    schema_table: st.name.clone(),
                    physical_table: file_table.name.clone(),
                    id_column,
                    number_column,
                    date_column,
                    posted_column,
                    marked_column,
                    columns,
                    tabular_sections,
                });
            }
            _ => {}
        }
    }

    if result.catalogs.is_empty() && result.documents.is_empty() {
        return Err(
            "no recognized Catalog/Document metadata mapping in this infobase".to_string(),
        );
    }
    Ok(result)
}

/// Convenience entry point: load real configuration and data from a 1CD file.
/// The implementation lives in `core::persist`; this re-export keeps the
/// metadata layer entry point available too.
pub fn load_database(file: &Cd1File) -> Result<(Configuration, crate::core::Db), String> {
    crate::core::persist::load_database(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::InputFieldDef;

    #[test]
    fn parses_subsystem_metadata_content_children_and_panel_order() {
        let sub_bank = parse_v8_json(
            r##"{1,
{21,
{2,
{1,0,11111111-1111-1111-1111-111111111111},"Банк",
{1,"ru","Банк"},"",0,1,7f676314-716a-4d54-8335-a71a3857b21c,3,00000000-0000-0000-0000-000000000000},1,
{0,0},1,
{4,0,{0},"",-1,-1,1,0,""},
{0},
{0,1,{"#",157fa490-4ce9-11d4-9415-008048da11f9,{1,22222222-2222-2222-2222-222222222222}}}
},1,
{37f2fa9a-b276-11d4-9435-004095e12fc7,1,33333333-3333-3333-3333-333333333333}
}"##,
        )
        .unwrap();
        let sub_cash = parse_v8_json(
            r#"{1,
{21,
{2,
{1,0,33333333-3333-3333-3333-333333333333},"Касса",
{1,"ru","Касса"},"",0,1,7f676314-716a-4d54-8335-a71a3857b21c,3,00000000-0000-0000-0000-000000000000},1,
{0,0},1,
{4,0,{0},"",-1,-1,1,0,""},
{0},
{0,0}
},1,
{37f2fa9a-b276-11d4-9435-004095e12fc7,0}
}"#,
        )
        .unwrap();
        let report = parse_v8_json(
            r#"{1,{19,{2,{1,0,22222222-2222-2222-2222-222222222222},"ОтчетПоБанку",{1,"ru","Отчет по банку"},"",0,0}},0}"#,
        )
        .unwrap();
        let files = vec![
            ConfigFile {
                filename: "11111111-1111-1111-1111-111111111111".into(),
                value: sub_bank,
                has_config_name: false,
            },
            ConfigFile {
                filename: "33333333-3333-3333-3333-333333333333".into(),
                value: sub_cash,
                has_config_name: false,
            },
            ConfigFile {
                filename: "22222222-2222-2222-2222-222222222222".into(),
                value: report,
                has_config_name: false,
            },
        ];
        let defs = parse_subsystems(&files);
        assert_eq!(defs.len(), 2);
        let bank = defs.iter().find(|s| s.name == "Банк").unwrap();
        assert_eq!(bank.synonym, "Банк");
        assert!(bank.parent.is_none());
        assert_eq!(bank.children, vec!["Касса".to_string()]);
        assert_eq!(bank.child_guids, vec!["33333333-3333-3333-3333-333333333333".to_string()]);
        assert_eq!(bank.content.len(), 1);
        assert_eq!(bank.content[0].name, "ОтчетПоБанку");
        assert_eq!(bank.content[0].kind_code, 19);
        let cash = defs.iter().find(|s| s.name == "Касса").unwrap();
        assert_eq!(cash.parent.as_deref(), Some("Банк"));
        assert!(cash.children.is_empty());

        let iface = parse_v8_json(
            r#"{7,0,0,0,1,3,33333333-3333-3333-3333-333333333333,11111111-1111-1111-1111-111111111111,eeeeeeee-eeee-eeee-eeee-eeeeeeeeeeee,0}"#,
        )
        .unwrap();
        let guids = interface_panel_guids(&iface);
        assert_eq!(guids.len(), 3);
        let mut config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            object_tables: Vec::new(),
            objects: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: defs,
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        apply_interface_panel(&mut config, &guids);
        assert_eq!(config.subsystems, vec!["Касса".to_string(), "Банк".to_string()]);
        let cash = config.subsystem_defs.iter().find(|s| s.name == "Касса").unwrap();
        assert!(cash.in_panel);
        assert_eq!(cash.panel_order, 0);
        let bank = config.subsystem_defs.iter().find(|s| s.name == "Банк").unwrap();
        assert_eq!(bank.panel_order, 1);
    }

    #[test]
    fn parse_subsystems_collects_metadata_refs_by_class() {
        let mk = |guid: &str, code: i64, name: &str, syn: &str| {
            parse_v8_json(&format!(
                r#"{{1,{{{code},{{2,{{1,0,{guid}}},"{name}",{{1,"ru","{syn}"}},"",0,0}}}},0}}"#
            ))
            .unwrap()
        };
        let files = vec![
            ConfigFile {
                filename: "11111111-1111-1111-1111-111111111111".into(),
                value: mk(
                    "11111111-1111-1111-1111-111111111111",
                    12,
                    "ОбщийМодульА",
                    "Общий модуль А",
                ),
                has_config_name: false,
            },
            ConfigFile {
                filename: "22222222-2222-2222-2222-222222222222".into(),
                value: mk(
                    "22222222-2222-2222-2222-222222222222",
                    6,
                    "РольА",
                    "Роль А",
                ),
                has_config_name: false,
            },
            ConfigFile {
                filename: "33333333-3333-3333-3333-333333333333".into(),
                value: mk(
                    "33333333-3333-3333-3333-333333333333",
                    16,
                    "ОпцияА",
                    "Опция А",
                ),
                has_config_name: false,
            },
        ];
        let (defs, refs) = parse_subsystems_impl(&files);
        assert!(defs.is_empty());
        let summary: Vec<(i64, &str, &str)> = refs
            .iter()
            .map(|r| (r.kind_code, r.name.as_str(), r.synonym.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (6, "РольА", "Роль А"),
                (12, "ОбщийМодульА", "Общий модуль А"),
                (16, "ОпцияА", "Опция А"),
            ]
        );
        assert_eq!(refs[0].guid, "22222222-2222-2222-2222-222222222222");
    }

    #[test]
    fn root_configuration_desc_detects_accounting_root_file_only() {
        let root = parse_v8_json(
            r#"{2,{e0666db2-45d6-49b4-a200-061c6ba7d569},7,
{9cd510cd-abfc-11d4-9434-004095e12fc7,{1,{62,{0,{3,{1,0,f0ba0954-a66b-4085-9df1-b8a4283bdbd3},"БухгалтерияПредприятияУчебная",{1,"ru","Бухгалтерия предприятия (учебная), редакция 3.0"},"",0,0,00000000-0000-0000-0000-000000000000,0}},"",1}}}}"#,
        )
        .unwrap();
        let cf = ConfigFile {
            filename: "e0666db2-45d6-49b4-a200-061c6ba7d569".into(),
            value: root,
            has_config_name: false,
        };
        let desc = root_configuration_desc(&cf).expect("config descriptor");
        assert_eq!(desc.name, "БухгалтерияПредприятияУчебная");
        assert_eq!(desc.synonym, "Бухгалтерия предприятия (учебная), редакция 3.0");
        assert_eq!(desc.guid, "f0ba0954-a66b-4085-9df1-b8a4283bdbd3");
        let not_root = ConfigFile {
            filename: "version".into(),
            value: parse_v8_json("{1,{62}}").unwrap(),
            has_config_name: false,
        };
        assert!(root_configuration_desc(&not_root).is_none());
    }


    #[test]
    fn extracts_module_source_from_form_layout() {
        let layout = parse_v8_json(
            r#"{4,{"ru","Форма"},"  #Область Переменные Перем А; Процедура Тест() КонецПроцедуры"}"#,
        )
        .unwrap();
        let module = crate::meta::form_layout::parse_form_layout(&layout).module;
        assert!(module.contains("Процедура Тест()"));
    }

    #[test]
    fn extracts_bsl_module_from_config_zero_resource() {
        let entry = crate::storage::dt::DtEntry {
            name: "abcdef01-2345-6789-abcd-ef0123456789.0".into(),
            data: "// Модуль объекта\nПроцедура ПриЗаписи(Отказ)\nКонецПроцедуры".as_bytes().to_vec(),
        };
        let (file, module) = process_config_entry(&entry);
        assert!(file.is_none());
        let (base, source) = module.expect("module source");
        assert_eq!(base, "abcdef01-2345-6789-abcd-ef0123456789");
        assert!(source.starts_with("// Модуль объекта"));
        let later_part = crate::storage::dt::DtEntry {
            name: "abcdef01-2345-6789-abcd-ef0123456789.1".into(),
            data: entry.data.clone(),
        };
        assert!(process_config_entry(&later_part).1.is_none());
    }

    #[test]
    fn detects_compressed_zero_resource_modules_and_form_layouts() {
        let module_text = "Процедура Тест()\nКонецПроцедуры";
        let module_entry = crate::storage::dt::DtEntry {
            name: "abcdef01-2345-6789-abcd-ef0123456789.0".into(),
            data: crate::storage::deflate::encode(module_text.as_bytes()),
        };
        let (file, module) = process_config_entry(&module_entry);
        assert!(file.is_none());
        let (base, source) = module.expect("compressed module source");
        assert_eq!(base, "abcdef01-2345-6789-abcd-ef0123456789");
        assert_eq!(source, module_text);

        let mut binary = b"MOXCEL".to_vec();
        binary.resize(4096, 0x7b);
        let binary_entry = crate::storage::dt::DtEntry {
            name: "11111111-2222-3333-4444-555555555555.0".into(),
            data: crate::storage::deflate::encode(&binary),
        };
        assert!(process_config_entry(&binary_entry).1.is_none());

        let layout_entry = crate::storage::dt::DtEntry {
            name: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.0".into(),
            data: crate::storage::deflate::encode(b"{1,2}"),
        };
        let (module, layout) = decode_form_resource(&layout_entry);
        assert!(module.is_none());
        assert!(layout.is_some());
    }

    fn build_module_container_fixture(chunks: &[&[u8]]) -> Vec<u8> {
        let mut out = vec![
            0xFF, 0xFF, 0xFF, 0x7F, 0x00, 0x02, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00,
        ];
        for chunk in chunks {
            let header = format!("{:08x} {:08x} {:08x} ", chunk.len(), chunk.len(), 0x7fff_ffff);
            out.extend_from_slice(b"\r\n");
            out.extend_from_slice(header.as_bytes());
            out.extend_from_slice(b"\r\n");
            out.extend_from_slice(chunk);
        }
        out
    }

    #[test]
    fn extracts_zero_resource_modules_starting_with_preprocessor_directives() {
        let source = "#Если Сервер Или ТолстыйКлиентОбычноеПриложение Тогда\r\n\r\n#Область ОбработчикиСобытий\r\n\r\nПроцедура ПриЗаписи(Отказ)\r\nКонецПроцедуры\r\n\r\n#КонецОбласти\r\n\r\n#КонецЕсли";
        let with_bom = format!("\u{feff}{source}");
        for (data, expected) in [
            (source.as_bytes().to_vec(), source),
            (with_bom.as_bytes().to_vec(), source),
            (
                crate::storage::deflate::encode(with_bom.as_bytes()),
                source,
            ),
        ] {
            let entry = crate::storage::dt::DtEntry {
                name: "abcdef01-2345-6789-abcd-ef0123456789.0".into(),
                data,
            };
            let (file, module) = process_config_entry(&entry);
            assert!(file.is_none());
            let (base, parsed) = module.expect("preprocessor module source");
            assert_eq!(base, "abcdef01-2345-6789-abcd-ef0123456789");
            assert_eq!(parsed, expected);
        }

        let directive_source = "&НаКлиенте\r\nПроцедура Тест()\r\nКонецПроцедуры";
        let directive_entry = crate::storage::dt::DtEntry {
            name: "abcdef01-2345-6789-abcd-ef0123456789.0".into(),
            data: crate::storage::deflate::encode(directive_source.as_bytes()),
        };
        assert_eq!(
            process_config_entry(&directive_entry).1.unwrap().1,
            directive_source
        );

        // A module in a non-main resource is not treated as the object module.
        let later_part = crate::storage::dt::DtEntry {
            name: "abcdef01-2345-6789-abcd-ef0123456789.2".into(),
            data: crate::storage::deflate::encode(source.as_bytes()),
        };
        assert!(process_config_entry(&later_part).1.is_none());
    }

    #[test]
    fn extracts_module_from_binary_module_container_resource() {
        let module_text = "#Если Сервер Тогда\r\n#Область ПрограммныйИнтерфейс\r\nФункция Тест() Экспорт\r\n\tВозврат 1;\r\nКонецФункции\r\n#КонецОбласти\r\n#КонецЕсли";
        let bom_text = format!("\u{feff}{module_text}");
        // A binary metadata chunk before the full module text (real resources
        // also carry an invalid-UTF-8 512-byte fragment).
        let binary_chunk = [0u8, 1, 2, 0xFF, 0x80, 0x00];
        let fragment = format!("\u{feff}{{3,1,0,\"\",0}}\u{0086}енкаВалютныхОстатков");
        let container = build_module_container_fixture(&[
            &binary_chunk,
            fragment.as_bytes(),
            bom_text.as_bytes(),
        ]);
        let expected = module_text;
        for (name, data, expected) in [
            (
                "11111111-2222-3333-4444-555555555555.0",
                crate::storage::deflate::encode(&container),
                expected,
            ),
            (
                "11111111-2222-3333-4444-555555555556.0",
                container.clone(),
                expected,
            ),
        ] {
            let entry = crate::storage::dt::DtEntry {
                name: name.into(),
                data,
            };
            let (file, module) = process_config_entry(&entry);
            assert!(file.is_none());
            let (base, parsed) = module.expect("module in binary container");
            assert_eq!(base, name.trim_end_matches(".0"));
            assert_eq!(parsed, expected);
        }

        // Truncated/malformed containers must be rejected, not panic.
        let mut broken = container.clone();
        broken.truncate(container.len() - 10);
        let broken_entry = crate::storage::dt::DtEntry {
            name: "11111111-2222-3333-4444-555555555557.0".into(),
            data: crate::storage::deflate::encode(&broken),
        };
        assert!(process_config_entry(&broken_entry).1.is_none());
    }

    /// Minimal legacy 1C block container matching real module resources:
    /// 16-byte header, a TOC block at offset 0x10, `info`/`text` header
    /// blocks and data block chains. Data blocks are padded to 512-byte
    /// physical pages; bytes past the logical stream length are filled with
    /// `padding` (stale buffer data in real files).
    fn build_legacy_module_container(
        info: &[u8],
        text: &[u8],
        text_chunks: usize,
        padding: &[u8],
    ) -> Vec<u8> {
        fn block_header(logical: usize, physical: usize, next: u32) -> Vec<u8> {
            format!("\r\n{:08x} {:08x} {:08x} \r\n", logical, physical, next).into_bytes()
        }
        fn header_block(name: &str) -> Vec<u8> {
            let mut data = vec![0u8; 20];
            for unit in name.encode_utf16() {
                data.extend_from_slice(&unit.to_le_bytes());
            }
            data.extend_from_slice(&[0, 0]);
            while data.len() % 4 != 0 {
                data.push(0);
            }
            data
        }
        fn padded(payload: &[u8], physical: usize, padding: &[u8]) -> Vec<u8> {
            let mut out = payload.to_vec();
            let mut i = 0;
            while out.len() < physical {
                out.push(padding[i % padding.len()]);
                i += 1;
            }
            out
        }
        let page = 512usize;
        let info_header = header_block("info");
        let text_header = header_block("text");
        let info_phys = page.max(info.len());
        let chunks = text_chunks.max(1);
        let chunk_size = ((text.len() + chunks - 1) / chunks).max(1);
        let mut ranges = Vec::new();
        for ci in 0..chunks {
            let start = (ci * chunk_size).min(text.len());
            let end = ((ci + 1) * chunk_size).min(text.len()).max(start);
            ranges.push((start, end));
        }
        // Non-final chain blocks contribute their whole physical payload; the
        // last block is padded to a 512-byte page.
        let block_phys = |ci: usize| -> usize {
            let len = ranges[ci].1 - ranges[ci].0;
            if ci + 1 < chunks {
                len
            } else {
                page.max(len)
            }
        };

        let mut out = Vec::new();
        out.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0x7F]);
        out.extend_from_slice(&(page as u32).to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(out.len(), 16);

        // TOC block (24-byte payload: two 12-byte records).
        out.extend_from_slice(&block_header(24, 24, 0x7fff_ffff));
        let toc_payload_pos = out.len();
        out.extend_from_slice(&[0u8; 24]);

        let info_header_off = out.len();
        out.extend_from_slice(&block_header(
            info_header.len(),
            info_header.len(),
            0x7fff_ffff,
        ));
        out.extend_from_slice(&info_header);

        let info_data_off = out.len();
        out.extend_from_slice(&block_header(info.len(), info_phys, 0x7fff_ffff));
        out.extend_from_slice(&padded(info, info_phys, padding));

        let text_header_off = out.len();
        out.extend_from_slice(&block_header(
            text_header.len(),
            text_header.len(),
            0x7fff_ffff,
        ));
        out.extend_from_slice(&text_header);

        let text_data_off = out.len();
        let mut offsets = Vec::new();
        let mut cursor = out.len();
        for ci in 0..chunks {
            offsets.push(cursor);
            cursor += 31 + block_phys(ci);
        }
        for ci in 0..chunks {
            let (start, end) = ranges[ci];
            let physical = block_phys(ci);
            let next = if ci + 1 < chunks {
                offsets[ci + 1] as u32
            } else {
                0x7fff_ffff
            };
            let logical = if ci == 0 { text.len() } else { 0 };
            out.extend_from_slice(&block_header(logical, physical, next));
            out.extend_from_slice(&padded(&text[start..end], physical, padding));
        }

        let mut toc = Vec::new();
        toc.extend_from_slice(&(info_header_off as u32).to_le_bytes());
        toc.extend_from_slice(&(info_data_off as u32).to_le_bytes());
        toc.extend_from_slice(&0x7fff_ffffu32.to_le_bytes());
        toc.extend_from_slice(&(text_header_off as u32).to_le_bytes());
        toc.extend_from_slice(&(text_data_off as u32).to_le_bytes());
        toc.extend_from_slice(&0x7fff_ffffu32.to_le_bytes());
        out[toc_payload_pos..toc_payload_pos + 24].copy_from_slice(&toc);
        out
    }

    #[test]
    fn module_container_truncates_payload_to_logical_size() {
        let module_text = "#Область ПрограммныйИнтерфейс\r\n\r\nПроцедура Тест() Экспорт\r\n\tВозврат;\r\nКонецПроцедуры\r\n\r\n#КонецОбласти\r\n";
        // Stale bytes left in the 512-byte physical page after the real
        // module text. Including them produces a trailing syntax error.
        let stale = b"\r\n10},\r\n{4,0,\r\n{0},\"\",-1,-1,0,0,\"\"}";
        let info = b"\xEF\xBB\xBF{3,1,0,\"\",0}";
        let mut text = b"\xEF\xBB\xBF".to_vec();
        text.extend_from_slice(module_text.as_bytes());
        for chunks in [1usize, 2, 3] {
            let container = build_legacy_module_container(info, &text, chunks, stale);
            for (name, data) in [
                (
                    "11111111-2222-3333-4444-555555555558.0",
                    crate::storage::deflate::encode(&container),
                ),
                (
                    "11111111-2222-3333-4444-555555555559.0",
                    container.clone(),
                ),
            ] {
                let entry = crate::storage::dt::DtEntry {
                    name: name.into(),
                    data,
                };
                let (file, module) = process_config_entry(&entry);
                assert!(file.is_none());
                let (base, parsed) = module.expect("module from padded container");
                assert_eq!(base, name.trim_end_matches(".0"));
                assert_eq!(parsed, module_text);
                assert!(!parsed.contains("10},"));
                assert!(crate::lang::parse_module(&parsed).is_ok());
            }
        }
    }

    #[test]
    fn module_container_empty_text_is_not_fabricated_from_stale_padding() {
        let info = b"\xEF\xBB\xBF{3,1,0,\"\",0}";
        // The `text` stream is BOM only, so the module is empty. The physical
        // page still holds a truncated fragment of some other module; it must
        // not be reported as this module's source.
        let text = b"\xEF\xBB\xBF";
        let stale = "Процедура Обрезанная(Отказ)\r\n\tЕсли ОбменДанными.Загрузка Тогда\r\n\t\tВозврат;\r\n\tКонецЕсли;\r\n".as_bytes();
        let container = build_legacy_module_container(info, text, 1, stale);
        let entry = crate::storage::dt::DtEntry {
            name: "11111111-2222-3333-4444-55555555555a.0".into(),
            data: crate::storage::deflate::encode(&container),
        };
        let (file, module) = process_config_entry(&entry);
        assert!(file.is_none());
        assert!(
            module.is_none(),
            "empty module must not be fabricated from stale page bytes"
        );
    }

    /// Legacy 1C block container with arbitrary named streams, matching the
    /// real `.0` module resources (`info`/`text`, compiled `info`/`image`,
    /// common-module `form`/`module`). Each stream is a single padded block.
    fn build_legacy_named_streams_container(
        streams: &[(&str, &[u8])],
        padding: &[u8],
    ) -> Vec<u8> {
        fn block_header(logical: usize, physical: usize, next: u32) -> Vec<u8> {
            format!("\r\n{:08x} {:08x} {:08x} \r\n", logical, physical, next).into_bytes()
        }
        fn header_block(name: &str) -> Vec<u8> {
            let mut data = vec![0u8; 20];
            for unit in name.encode_utf16() {
                data.extend_from_slice(&unit.to_le_bytes());
            }
            data.extend_from_slice(&[0, 0]);
            while data.len() % 4 != 0 {
                data.push(0);
            }
            data
        }
        fn padded(payload: &[u8], physical: usize, padding: &[u8]) -> Vec<u8> {
            let mut out = payload.to_vec();
            let mut i = 0;
            while out.len() < physical {
                out.push(padding[i % padding.len().max(1)]);
                i += 1;
            }
            out
        }
        let page = 512usize;
        let mut out = Vec::new();
        out.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0x7F]);
        out.extend_from_slice(&(page as u32).to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(out.len(), 16);

        let toc_len = 12 * streams.len();
        out.extend_from_slice(&block_header(toc_len, toc_len, 0x7fff_ffff));
        let toc_pos = out.len();
        out.extend_from_slice(&vec![0u8; toc_len]);

        let mut toc = Vec::new();
        for (name, payload) in streams {
            let header = header_block(name);
            let header_off = out.len();
            out.extend_from_slice(&block_header(header.len(), header.len(), 0x7fff_ffff));
            out.extend_from_slice(&header);
            let data_off = out.len();
            let physical = page.max(payload.len());
            out.extend_from_slice(&block_header(payload.len(), physical, 0x7fff_ffff));
            out.extend_from_slice(&padded(payload, physical, padding));
            toc.extend_from_slice(&(header_off as u32).to_le_bytes());
            toc.extend_from_slice(&(data_off as u32).to_le_bytes());
            toc.extend_from_slice(&0x7fff_ffffu32.to_le_bytes());
        }
        out[toc_pos..toc_pos + toc_len].copy_from_slice(&toc);
        out
    }

    #[test]
    fn module_container_compiled_image_without_source_stays_empty() {
        // Real UAT protected common modules store only the compiled module
        // image and its info marker; there is no BSL `text` stream at all.
        let image = format!(
            "\u{feff}{{1,\r\n{{\"Cmd\",578,4294967295,\r\n{{1,12}},\r\n{{3,1}},\r\n{{\"Const\",1,{{\"S\",\"Массив\"}}}},\r\n{{\"Proc\",1,{{\"Тест\",17,0,0}}}}}}"
        );
        let info = "\u{feff}{3,2,0,\"\",0}";
        let stale = "\r\n{4,0,\r\nПроцедура Обрезанная()\r\nКонецПроцедуры".as_bytes();
        let container = build_legacy_named_streams_container(
            &[("image", image.as_bytes()), ("info", info.as_bytes())],
            stale,
        );
        for data in [
            crate::storage::deflate::encode(&container),
            container.clone(),
        ] {
            let entry = crate::storage::dt::DtEntry {
                name: "11111111-2222-3333-4444-55555555555b.0".into(),
                data,
            };
            let (file, module) = process_config_entry(&entry);
            assert!(file.is_none());
            assert!(
                module.is_none(),
                "compiled module image is not BSL source and must not be fabricated"
            );
        }
        assert!(module_container_payloads(&container).is_some());
    }

    #[test]
    fn module_container_with_image_and_text_uses_text_source() {
        let image = "\u{feff}{1,{\"Cmd\",1,4294967295,{1,1}}}";
        let info = "\u{feff}{3,1,0,\"\",0}";
        let source = "Функция Тест() Экспорт\r\n\tВозврат 1;\r\nКонецФункции";
        let text = format!("\u{feff}{source}");
        let container = build_legacy_named_streams_container(
            &[
                ("image", image.as_bytes()),
                ("info", info.as_bytes()),
                ("text", text.as_bytes()),
            ],
            b"\r\n{0}",
        );
        let entry = crate::storage::dt::DtEntry {
            name: "11111111-2222-3333-4444-55555555555c.0".into(),
            data: crate::storage::deflate::encode(&container),
        };
        let (_, module) = process_config_entry(&entry);
        let (_, parsed) = module.expect("text source wins over compiled image");
        assert_eq!(parsed, source);
    }

    #[test]
    fn extracts_english_spelling_module_sources() {
        let sources = [
            "Procedure Test()\r\nEndProcedure",
            "Function Test() Export\r\n\tReturn 1;\r\nEndFunction",
            "Var A;\r\nProcedure Test()\r\nEndProcedure",
            "#Region Public\r\nProcedure Test()\r\nEndProcedure\r\n#EndRegion",
            "#If Server Then\r\nProcedure Test()\r\nEndProcedure\r\n#EndIf",
            "#Use \"CommonModule\"\r\nProcedure Test()\r\nEndProcedure",
            "&AtClient\r\nProcedure Test()\r\nEndProcedure",
            "&AtServerNoContext\r\nFunction Test()\r\nEndFunction",
        ];
        for source in sources {
            for data in [
                source.as_bytes().to_vec(),
                format!("\u{feff}{source}").into_bytes(),
                crate::storage::deflate::encode(source.as_bytes()),
            ] {
                let entry = crate::storage::dt::DtEntry {
                    name: "11111111-2222-3333-4444-55555555555d.0".into(),
                    data,
                };
                let (_, module) = process_config_entry(&entry);
                let (_, parsed) = module.unwrap_or_else(|| panic!("english module: {}", source));
                assert_eq!(parsed, source);
            }
        }
        // Compiled image plus an English-keyword `text` stream inside a real
        // container is also decoded.
        let source = "Procedure Test()\r\nEndProcedure";
        let container = build_legacy_named_streams_container(
            &[
                ("image", b"\xEF\xBB\xBF{1,{\"Cmd\",1}}"),
                ("info", b"\xEF\xBB\xBF{3,1,0,\"\",0}"),
                ("text", format!("\u{feff}{source}").as_bytes()),
            ],
            b"\r\n{0}",
        );
        let entry = crate::storage::dt::DtEntry {
            name: "11111111-2222-3333-4444-55555555555e.0".into(),
            data: crate::storage::deflate::encode(&container),
        };
        assert_eq!(process_config_entry(&entry).1.unwrap().1, source);
    }

    #[test]
    fn module_container_compiled_resource_from_common_module_stays_empty() {
        // End-to-end: a class-12 common module whose `.0` resource is the
        // compiled `image`/`info` container loads with empty source rather
        // than a bogus module, matching the real protected modules.
        let guid = "10000000-0000-0000-0000-000000000012";
        let desc = desc_v8(guid, "ЗащищенныйМодуль", "Защищенный");
        let text = format!(r#"{{1,{{12,{},{}}},0}}"#, desc, "1,1,0,0,1,0,0,0");
        let files = vec![ConfigFile {
            filename: guid.into(),
            value: parse_v8_json(&text).unwrap(),
            has_config_name: false,
        }];
        let container = build_legacy_named_streams_container(
            &[
                ("image", b"\xEF\xBB\xBF{1,{\"Cmd\",1,4294967295}}"),
                ("info", b"\xEF\xBB\xBF{3,2,0,\"\",0}"),
            ],
            b"\r\n{0}",
        );
        let entries = vec![crate::storage::dt::DtEntry {
            name: format!("{guid}.0"),
            data: crate::storage::deflate::encode(&container),
        }];
        let file_to_guid: HashMap<String, String> = [(guid.to_string(), guid.to_string())].into();
        let empty = HashMap::new();
        let mut resources = decode_config_resources(&entries, &file_to_guid, &empty, None, None);
        let config =
            build_configuration_with_resources(&files, &[], None, Some(&mut resources)).unwrap();
        assert_eq!(config.common_modules.len(), 1);
        assert_eq!(config.common_modules[0].name, "ЗащищенныйМодуль");
        assert!(config.common_modules[0].module.is_empty());
    }

    fn w28_4_compiled_image() -> String {
        concat!(
            "\u{feff}{1,\r\n",
            "{\"Cmd\",3,4294967295,\r\n",
            "{1,1},\r\n",
            "{4,0},\r\n",
            "{45,0}},\r\n",
            "{\"Const\",1,\r\n",
            "{\"S\",\"x\"}},\r\n",
            "{\"Var\",1,\r\n",
            "{\"V\",2,-1}},\r\n",
            "{\"Proc\",1,\r\n",
            "{\"P\",17,0,0}}\r\n",
            "}"
        )
        .to_string()
    }

    #[test]
    fn w28_4_compiled_module_resource_parses_image_and_info() {
        let image = w28_4_compiled_image();
        let info = "\u{feff}{3,2,0,\"\",0}";
        let container = build_legacy_named_streams_container(
            &[("image", image.as_bytes()), ("info", info.as_bytes())],
            b"\r\n{0}",
        );
        for stored in [
            container.clone(),
            crate::storage::deflate::encode(&container),
        ] {
            let parsed = compiled_module_from_resource(&stored)
                .expect("container with image stream is a compiled module")
                .expect("synthetic image is valid");
            assert_eq!(parsed.version, 1);
            assert_eq!(parsed.entry_point, None);
            assert_eq!(parsed.commands.len(), 3);
            assert_eq!(parsed.commands[0], CompiledCommand { opcode: 1, arg: 1 });
            assert_eq!(parsed.consts.len(), 1);
            assert_eq!(parsed.consts[0].as_str(), Some("x"));
            assert_eq!(parsed.vars.len(), 1);
            assert_eq!(parsed.vars[0].name, "V");
            assert_eq!(parsed.procs.len(), 1);
            assert_eq!(parsed.procs[0].name, "P");
            assert_eq!(parsed.procs[0].signature(), "Функция P() Экспорт");
            let info = parsed.info.as_ref().expect("info stream parsed");
            assert_eq!(info.text, "{3,2,0,\"\",0}");
            assert_eq!(info.format_version(), Some(3));
            assert_eq!(info.module_kind(), Some(2));
        }
    }

    #[test]
    fn w28_4_compiled_module_resource_ignores_source_and_reports_malformed() {
        // Ordinary BSL source container (no image stream) is not a compiled
        // module and must not be detected as one.
        let bsl = build_legacy_named_streams_container(
            &[
                ("info", b"\xEF\xBB\xBF{3,2,0,\"\",0}"),
                ("text", "Процедура Тест()\r\nКонецПроцедуры".as_bytes()),
            ],
            b"\r\n{0}",
        );
        assert!(compiled_module_from_resource(&bsl).is_none());
        assert!(compiled_module_from_resource(b"").is_none());

        // An image stream that is malformed returns an explicit error, not a
        // fabricated/empty module.
        let bad_image = "\u{feff}{1,{\"Cmd\",2,4294967295,{1,1}}}";
        let bad = build_legacy_named_streams_container(
            &[("image", bad_image.as_bytes()), ("info", b"\xEF\xBB\xBF{3,2,0,\"\",0}")],
            b"\r\n{0}",
        );
        let err = compiled_module_from_resource(&bad)
            .expect("image stream present")
            .expect_err("malformed image must fail");
        assert!(err.contains("Cmd count mismatch"), "{}", err);
    }

    #[test]
    fn w28_4_compiled_common_modules_from_entries() {
        let guid = "10000000-0000-0000-0000-000000000012";
        let desc = desc_v8(guid, "ЗащищенныйМодуль", "Защищенный");
        let meta = format!(
            "\u{feff}{{1,{{12,{},{}}},0}}",
            desc, "1,1,0,0,1,0,0,0"
        );
        let image = w28_4_compiled_image();
        let container = build_legacy_named_streams_container(
            &[
                ("image", image.as_bytes()),
                ("info", b"\xEF\xBB\xBF{3,2,0,\"\",0}"),
            ],
            b"\r\n{0}",
        );
        let entries = vec![
            crate::storage::dt::DtEntry {
                name: guid.to_string(),
                data: crate::storage::deflate::encode(meta.as_bytes()),
            },
            crate::storage::dt::DtEntry {
                name: format!("{guid}.0"),
                data: crate::storage::deflate::encode(&container),
            },
        ];
        let modules = compiled_common_modules_from_entries(&entries).unwrap();
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].guid, guid);
        assert_eq!(modules[0].name, "ЗащищенныйМодуль");
        assert_eq!(modules[0].module.commands.len(), 3);
        assert_eq!(
            modules[0]
                .module
                .info
                .as_ref()
                .map(|i| i.text.as_str()),
            Some("{3,2,0,\"\",0}")
        );
    }

    #[test]
    fn w28_4_real_config_compiled_modules_guarded() {
        if std::env::var("REMOVE1C_REAL_BASE_TEST").ok().as_deref() != Some("1") {
            return;
        }
        fn find_file(dir: &Path, name: &str) -> Option<std::path::PathBuf> {
            for entry in std::fs::read_dir(dir).ok()?.flatten() {
                let path = entry.path();
                if path.is_file() {
                    if entry.file_name().to_string_lossy().eq_ignore_ascii_case(name) {
                        return Some(path);
                    }
                } else if path.is_dir() {
                    if let Some(found) = find_file(&path, name) {
                        return Some(found);
                    }
                }
            }
            None
        }
        let config_dir = std::env::var("REMOVE1C_REAL_CONFIG_DIR").unwrap_or_else(|_| {
            r"C:\Users\victor\Desktop\Projects\1c\configs".to_string()
        });
        for (label, file_name, expect_compiled) in [
            ("UAT", "UATProf_2.2.31.1.cf", true),
            ("UPP", "Enterprise_1_3_290_1_cf.cf", true),
            ("ZUP", "HRM_3_1_40_24_cf.cf", false),
        ] {
            let Some(path) = find_file(Path::new(&config_dir), file_name) else {
                println!("W28-4 REAL {}: skipped ({} not found)", label, file_name);
                continue;
            };
            let started = std::time::Instant::now();
            let modules = load_compiled_common_modules_from_cf(&path).expect("load compiled modules");
            let commands: usize = modules
                .iter()
                .map(|m| m.module.commands.len())
                .sum();
            let procs: usize = modules
                .iter()
                .map(|m| m.module.counts().compiled_procs)
                .sum();
            println!(
                "W28-4 REAL {}: compiled_modules={} commands={} compiled_procs={} elapsed={:.1}s",
                label,
                modules.len(),
                commands,
                procs,
                started.elapsed().as_secs_f64()
            );
            for m in modules.iter().take(3) {
                println!("  {}: {}", m.name, m.module.summary_line());
            }
            if expect_compiled {
                assert!(!modules.is_empty(), "{}: expected compiled modules", label);
            }
        }
    }

    fn w28_10_compiled_container(image: &str) -> Vec<u8> {
        build_legacy_named_streams_container(
            &[
                ("image", image.as_bytes()),
                ("info", b"\xEF\xBB\xBF{3,2,0,\"\",0}"),
            ],
            b"\r\n{0}",
        )
    }

    fn w28_10_common_module_meta(guid: &str, name: &str) -> String {
        format!(
            "\u{feff}{{1,{{12,{},{}}},0}}",
            desc_v8(guid, name, &format!("{name} synonym")),
            "1,1,0,0,1,0,0,0"
        )
    }

    fn w28_10_root() -> String {
        let cfg_guid = "11111111-1111-1111-1111-111111111111";
        let desc_guid = "22222222-2222-2222-2222-222222222222";
        format!(
            r#"{{2,{{{cfg_guid}}},7,{{3,{{1,0,{desc_guid}}},"ТестW2810",{{1,"ru","Тест W28-10"}},"",0,0,00000000-0000-0000-0000-000000000000,0}}}}"#
        )
    }

    #[test]
    fn w28_10_cf_loader_attaches_compiled_common_modules() {
        let compiled_guid = "50000000-0000-0000-0000-0000000000c1";
        let text_guid = "50000000-0000-0000-0000-0000000000c2";
        let compiled_meta = w28_10_common_module_meta(compiled_guid, "ЗащищенныйМодуль");
        let text_meta = w28_10_common_module_meta(text_guid, "ОбычныйМодуль");
        let container = w28_10_compiled_container(&w28_4_compiled_image());
        let source = "Функция Тест() Экспорт\r\n\tВозврат 1;\r\nКонецФункции";
        let text_payload = format!("\u{feff}{source}");
        let compiled_res = format!("{compiled_guid}.0");
        let text_res = format!("{text_guid}.0");
        let root = w28_10_root();
        let version = "{{216,0,{80327,0}}}";
        let versions = "{1,0}";
        let items: Vec<(&str, &[u8])> = vec![
            ("root", root.as_bytes()),
            ("version", version.as_bytes()),
            ("versions", versions.as_bytes()),
            (compiled_guid, compiled_meta.as_bytes()),
            (&compiled_res, &container),
            (text_guid, text_meta.as_bytes()),
            (&text_res, text_payload.as_bytes()),
        ];
        let bytes = build_test_cf(&items);
        let path = test_temp_cf_path("w28_10_compiled");
        std::fs::write(&path, &bytes).expect("write synthetic .cf");
        let config =
            load_configuration_from_cf(&path).expect("load synthetic .cf with compiled module");
        let _ = std::fs::remove_file(&path);
        assert_eq!(config.name, "ТестW2810");
        assert_eq!(config.common_modules.len(), 2);
        assert!(config.compiled_module_errors().is_empty());
        assert_eq!(config.compiled_common_modules().count(), 1);
        let compiled = config
            .compiled_module("ЗащищенныйМодуль")
            .expect("compiled module attached to Configuration");
        assert_eq!(compiled.version, 1);
        assert_eq!(compiled.commands.len(), 3);
        assert_eq!(compiled.counts().compiled_procs, 1);
        assert_eq!(
            compiled.info.as_ref().map(|i| i.text.as_str()),
            Some("{3,2,0,\"\",0}")
        );
        assert!(config.has_compiled_module("защищенныймодуль"));
        assert_eq!(
            config
                .compiled_module("  ЗАЩИЩЕННЫЙМОДУЛЬ ")
                .map(|m| m.version),
            Some(1)
        );
        assert!(config.compiled_module("ОбычныйМодуль").is_none());
        assert!(!config.has_compiled_module("ОбычныйМодуль"));
        // Compiled image must not fabricate BSL source; text module keeps its source.
        assert!(config
            .common_module("ЗащищенныйМодуль")
            .unwrap()
            .module
            .is_empty());
        assert_eq!(config.common_module("ОбычныйМодуль").unwrap().module, source);

        let mut replaced = config.clone();
        let modules: BTreeMap<String, Arc<CompiledModule>> = config
            .compiled_common_modules()
            .map(|(name, module)| (name.to_string(), Arc::new(module.clone())))
            .collect();
        replaced.set_compiled_common_modules(modules, vec!["synthetic error".into()]);
        assert_eq!(replaced.compiled_module_errors().len(), 1);
        assert!(replaced.has_compiled_module("ЗащищенныйМодуль"));
        replaced.set_compiled_common_modules(BTreeMap::new(), Vec::new());
        assert!(!replaced.has_compiled_module("ЗащищенныйМодуль"));
        assert!(!replaced
            .object_extras
            .contains_key(COMPILED_COMMON_MODULES_EXTRAS_KEY));
    }

    #[test]
    fn w28_10_dt_loader_attaches_compiled_and_records_malformed() {
        let compiled_guid = "50000000-0000-0000-0000-0000000000c3";
        let text_guid = "50000000-0000-0000-0000-0000000000c4";
        let bad_guid = "50000000-0000-0000-0000-0000000000c5";
        let compiled_name = "ЗащищенныйМодульDT";
        let text_name = "ОбычныйМодульDT";
        let bad_name = "БитыйМодульDT";
        let source = "Функция ТестDT() Экспорт\r\n\tВозврат 2;\r\nКонецФункции";
        let text_payload = format!("\u{feff}{source}");
        let bad_image = "\u{feff}{1,{\"Cmd\",2,4294967295,{1,1}}}";
        let entries = vec![
            crate::storage::dt::DtEntry {
                name: "root".into(),
                data: crate::storage::deflate::encode(w28_10_root().as_bytes()),
            },
            crate::storage::dt::DtEntry {
                name: "version".into(),
                data: crate::storage::deflate::encode(b"{{216,0,{80327,0}}}"),
            },
            crate::storage::dt::DtEntry {
                name: "versions".into(),
                data: crate::storage::deflate::encode(b"{1,0}"),
            },
            crate::storage::dt::DtEntry {
                name: compiled_guid.into(),
                data: crate::storage::deflate::encode(
                    w28_10_common_module_meta(compiled_guid, compiled_name).as_bytes(),
                ),
            },
            crate::storage::dt::DtEntry {
                name: format!("{compiled_guid}.0"),
                data: crate::storage::deflate::encode(&w28_10_compiled_container(
                    &w28_4_compiled_image(),
                )),
            },
            crate::storage::dt::DtEntry {
                name: text_guid.into(),
                data: crate::storage::deflate::encode(
                    w28_10_common_module_meta(text_guid, text_name).as_bytes(),
                ),
            },
            crate::storage::dt::DtEntry {
                name: format!("{text_guid}.0"),
                data: crate::storage::deflate::encode(text_payload.as_bytes()),
            },
            crate::storage::dt::DtEntry {
                name: bad_guid.into(),
                data: crate::storage::deflate::encode(
                    w28_10_common_module_meta(bad_guid, bad_name).as_bytes(),
                ),
            },
            crate::storage::dt::DtEntry {
                name: format!("{bad_guid}.0"),
                data: crate::storage::deflate::encode(&w28_10_compiled_container(bad_image)),
            },
        ];
        let mut document = crate::storage::dt::DtDocument::new();
        document.set_folder("Config", entries);
        let bytes = document.to_bytes();
        let config = load_configuration_from_dt(bytes.as_slice()).expect("load synthetic .dt");
        assert_eq!(config.common_modules.len(), 3);
        assert_eq!(config.compiled_common_modules().count(), 1);
        assert!(config.has_compiled_module(compiled_name));
        assert!(config.compiled_module(bad_name).is_none());
        assert_eq!(config.compiled_module_errors().len(), 1);
        assert!(config.compiled_module_errors()[0].contains(bad_name));
        assert!(config.compiled_module_errors()[0].contains("Cmd count mismatch"));
        assert!(config
            .common_module(compiled_name)
            .unwrap()
            .module
            .is_empty());
        assert_eq!(config.common_module(text_name).unwrap().module, source);
        assert!(config.common_module(bad_name).unwrap().module.is_empty());
    }

    #[test]
    fn w28_10_1cd_style_entries_attach_compiled_modules() {
        let guid = "50000000-0000-0000-0000-0000000000c6";
        let name = "ЗащищенныйМодуль1CD";
        let meta = w28_10_common_module_meta(guid, name);
        let files = vec![ConfigFile {
            filename: guid.into(),
            value: parse_v8_json(&meta).unwrap(),
            has_config_name: false,
        }];
        // The 1CD loader keeps metadata files decoded separately and resolves
        // only `.0`/suffix resources into entries; mirror that entry shape.
        let entries = vec![crate::storage::dt::DtEntry {
            name: format!("{guid}.0"),
            data: crate::storage::deflate::encode(&w28_10_compiled_container(
                &w28_4_compiled_image(),
            )),
        }];
        let (modules, errors) = compiled_common_modules_from_files_and_entries(&files, &entries);
        assert!(errors.is_empty());
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].name, name);
        let file_to_guid: HashMap<String, String> = [(guid.to_string(), guid.to_string())].into();
        // Mirror the 1CD/main loader: decoded metadata files plus `.0` resource
        // entries feed one shared decode pass that captures compiled modules.
        let compiled_targets = compiled_module_targets(&files, &entries);
        let mut resources = decode_config_resources(
            &entries,
            &file_to_guid,
            &HashMap::new(),
            None,
            Some(&compiled_targets),
        );
        assert_eq!(resources.compiled_common_modules.len(), 1);
        assert!(resources.compiled_common_module_errors.is_empty());
        let config =
            build_configuration_with_resources(&files, &[], None, Some(&mut resources)).unwrap();
        assert!(config.has_compiled_module(name));
        assert!(config.has_compiled_module(&name.to_lowercase()));
        assert!(config.common_module(name).unwrap().module.is_empty());
        assert!(config.compiled_module_errors().is_empty());
    }

    #[test]
    fn w28_10_real_configuration_compiled_modules_guarded() {
        if std::env::var("REMOVE1C_REAL_BASE_TEST").ok().as_deref() != Some("1") {
            return;
        }
        fn find_file(dir: &Path, name: &str) -> Option<std::path::PathBuf> {
            for entry in std::fs::read_dir(dir).ok()?.flatten() {
                let path = entry.path();
                if path.is_file() {
                    if entry.file_name().to_string_lossy().eq_ignore_ascii_case(name) {
                        return Some(path);
                    }
                } else if path.is_dir() {
                    if let Some(found) = find_file(&path, name) {
                        return Some(found);
                    }
                }
            }
            None
        }
        let config_dir = std::env::var("REMOVE1C_REAL_CONFIG_DIR").unwrap_or_else(|_| {
            r"C:\Users\victor\Desktop\Projects\1c\configs".to_string()
        });
        for (label, file_name, expect_count, expect_name) in [
            (
                "UAT",
                "UATProf_2.2.31.1.cf",
                23usize,
                "уатЗащищенныеФункцииСервер",
            ),
            (
                "UPP",
                "Enterprise_1_3_290_1_cf.cf",
                1usize,
                "СверкаДанныхУчетаНДС",
            ),
        ] {
            let Some(path) = find_file(Path::new(&config_dir), file_name) else {
                println!("W28-10 REAL {}: skipped ({} not found)", label, file_name);
                continue;
            };
            let started = std::time::Instant::now();
            let config = load_configuration_from_cf(&path).expect("load real .cf");
            let elapsed = started.elapsed().as_secs_f64();
            assert_eq!(
                config.compiled_common_modules().count(),
                expect_count,
                "{}: compiled modules attached to Configuration",
                label
            );
            assert!(
                config.compiled_module_errors().is_empty(),
                "{}: unexpected compiled module errors: {:?}",
                label,
                config.compiled_module_errors()
            );
            let module = config.compiled_module(expect_name).unwrap_or_else(|| {
                let mut names: Vec<&str> = config
                    .compiled_common_modules()
                    .map(|(name, _)| name)
                    .collect();
                names.sort_unstable();
                panic!(
                    "{}: compiled module {} not attached; got {:?}",
                    label, expect_name, names
                );
            });
            let counts = module.counts();
            println!(
                "W28-10 REAL {}: compiled_modules={} commands={} procs={} compiled_procs={} external_procs={} consts={} vars={} configured_module={} elapsed={:.2}s",
                label,
                config.compiled_common_modules().count(),
                counts.commands,
                counts.procs,
                counts.compiled_procs,
                counts.external_procs,
                counts.consts,
                counts.vars,
                expect_name,
                elapsed,
            );
            assert!(counts.procs > 0 && counts.commands > 0, "{}", label);
            if label == "UAT" {
                assert_eq!(counts.commands, 7233, "UAT configured module commands");
                assert_eq!(counts.procs, 74, "UAT configured module procs");
                assert_eq!(counts.compiled_procs, 64, "UAT compiled procs");
                assert_eq!(counts.external_procs, 10, "UAT external procs");
                assert_eq!(counts.consts, 349, "UAT configured module consts");
                assert_eq!(counts.vars, 28, "UAT configured module vars");
            } else if label == "UPP" {
                assert_eq!(counts.commands, 2272, "UPP configured module commands");
                assert_eq!(counts.procs, 24, "UPP configured module procs");
                assert_eq!(counts.compiled_procs, 13, "UPP compiled procs");
                assert_eq!(counts.external_procs, 11, "UPP external procs");
            }
            let common = config
                .common_module(expect_name)
                .unwrap_or_else(|| panic!("{}: CommonModule {} missing", label, expect_name));
            assert!(
                common.module.is_empty(),
                "{}: compiled module {} must not fabricate BSL source",
                label,
                expect_name
            );
            assert!(
                config.common_modules.iter().any(|m| !m.module.is_empty()),
                "{}: ordinary text common modules keep their source",
                label
            );
        }
    }

    #[test]
    fn build_configuration_attaches_object_and_form_modules_from_resources() {
        let files = sample_config_files();
        let mappings = parse_name_mapping("mapping.si", &files[4].value);
        let catalog_guid = "11111111-1111-1111-1111-111111111111";
        let document_guid = "22222222-2222-2222-2222-222222222222";
        let form_guid = "cccccccc-cccc-cccc-cccc-cccccccccccc";
        let catalog_module = "#Если Сервер Тогда\r\nПроцедура ПриЗаписи(Отказ)\r\nКонецПроцедуры\r\n#КонецЕсли";
        let catalog_manager = "// Модуль менеджера справочника\r\nФункция ТестМенеджера() Экспорт\r\nКонецФункции";
        let document_module = "// Модуль документа\r\nПроцедура ОбработкаПроведения(Отказ, РежимПроведения)\r\nКонецПроцедуры";
        let document_manager = "// Модуль менеджера документа\r\nФункция ТестДокумента() Экспорт\r\nКонецФункции";
        let form_layout = r##"{4,{"ru","ФормаСписка"},"#Область Переменные Перем А; Процедура Тест() КонецПроцедуры"}"##;
        let entries = vec![
            crate::storage::dt::DtEntry {
                name: format!("{catalog_guid}.0"),
                data: crate::storage::deflate::encode(format!("\u{feff}{catalog_module}").as_bytes()),
            },
            crate::storage::dt::DtEntry {
                name: format!("{catalog_guid}.3"),
                data: crate::storage::deflate::encode(catalog_manager.as_bytes()),
            },
            crate::storage::dt::DtEntry {
                name: format!("{document_guid}.0"),
                data: crate::storage::deflate::encode(document_module.as_bytes()),
            },
            crate::storage::dt::DtEntry {
                name: format!("{document_guid}.2"),
                data: crate::storage::deflate::encode(document_manager.as_bytes()),
            },
            crate::storage::dt::DtEntry {
                name: format!("{form_guid}.0"),
                data: crate::storage::deflate::encode(form_layout.as_bytes()),
            },
        ];
        let (file_to_guid, form_file_to_guid) = config_resource_guid_maps(&files);
        assert_eq!(
            file_to_guid.get(catalog_guid),
            Some(&catalog_guid.to_string())
        );
        assert_eq!(
            form_file_to_guid.get(form_guid),
            Some(&form_guid.to_string())
        );
        let mut resources = decode_config_resources(&entries, &file_to_guid, &form_file_to_guid, None, None);
        assert!(resources
            .suffix_modules
            .get(&3)
            .map(|m| m.contains_key(catalog_guid))
            .unwrap_or(false));
        assert!(resources
            .suffix_modules
            .get(&2)
            .map(|m| m.contains_key(document_guid))
            .unwrap_or(false));
        let config = build_configuration_with_resources(
            &files,
            &mappings,
            None,
            Some(&mut resources),
        )
        .unwrap();
        let catalog = config.object("ТоварыТест").unwrap();
        assert_eq!(catalog.module, catalog_module);
        assert_eq!(catalog_manager, config.manager_module("ТоварыТест"));
        let document = config.object("ДокументТест").unwrap();
        assert_eq!(document.module, document_module);
        assert_eq!(document_manager, config.manager_module("ДокументТест"));
        assert_eq!(catalog.forms.len(), 1);
        assert!(catalog.forms[0].module.contains("Процедура Тест()"));
        assert!(catalog.forms[0].layout.is_some());

        // Without resources the standalone builder keeps the old behavior.
        let plain = build_configuration_from_files(&files, &mappings, None).unwrap();
        assert_eq!(plain.object("ТоварыТест").unwrap().module, "");
    }

    #[test]
    fn extracts_manager_and_record_set_modules_from_register_resources() {
        let reg_guid = "44444444-4444-4444-4444-444444444444";
        let type_guid = "eeeeeeee-eeee-eeee-eeee-eeeeeeeeeeee";
        let reg_text = r#"{1,{33,TYPE_GUID,TYPE_GUID,TYPE_GUID,{0,{1,{0,0,REG_GUID},"РегистрТест",{1,"ru","Регистр тест"},"",0,0,00000000-0000-0000-0000-000000000000,0}},0,0,0,0,0},0,0}"#
            .replace("TYPE_GUID", type_guid)
            .replace("REG_GUID", reg_guid);
        let files = vec![ConfigFile {
            filename: reg_guid.into(),
            value: parse_v8_json(&reg_text).unwrap(),
            has_config_name: false,
        }];
        let record_set = "Процедура ПередЗаписью(Отказ, Замещение)\r\nКонецПроцедуры";
        let manager = "Функция НеобходимоОбновление() Экспорт\r\n\tВозврат Ложь;\r\nКонецФункции";
        let entries = vec![
            crate::storage::dt::DtEntry {
                name: format!("{reg_guid}.1"),
                data: crate::storage::deflate::encode(
                    format!("\u{feff}{record_set}").as_bytes(),
                ),
            },
            crate::storage::dt::DtEntry {
                name: format!("{reg_guid}.2"),
                data: crate::storage::deflate::encode(
                    format!("\u{feff}{manager}").as_bytes(),
                ),
            },
        ];
        let (file_to_guid, form_file_to_guid) = config_resource_guid_maps(&files);
        let mut resources = decode_config_resources(&entries, &file_to_guid, &form_file_to_guid, None, None);
        let config = build_configuration_with_resources(
            &files,
            &[],
            None,
            Some(&mut resources),
        )
        .unwrap();
        let object = config.object("РегистрТест").expect("register loaded");
        assert_eq!(object.kind, ObjectKind::InformationRegister);
        assert_eq!(object.module, "");
        let extras = config
            .object_extras_for("РегистрТест")
            .expect("register extras");
        assert_eq!(extras.manager_module, manager);
        assert_eq!(extras.record_set_module, record_set);
        assert_eq!(config.manager_module("регистртест"), manager);
        assert_eq!(config.record_set_module("РегистрТест"), record_set);
    }

    #[test]
    fn build_configuration_falls_back_to_object_name_for_auxiliary_module_descriptor() {
        // Real bases can contain an auxiliary descriptor with the same object
        // name carrying the module resource, while the modeled object uses
        // another descriptor GUID (e.g. register + `.Changes` table mapping).
        let object_guid = "11111111-1111-1111-1111-111111111111";
        let type_guid = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let aux_guid = "99999999-9999-9999-9999-999999999999";
        let mapping_text = r#"{0,{1,"Catalog.ТоварыТест","Справочник.ТоварыТест",OBJECT_GUID,1,0,"Reference53",53,TYPE_GUID}}"#
            .replace("OBJECT_GUID", object_guid)
            .replace("TYPE_GUID", type_guid);
        let object_text = r#"{1,{57,TYPE_GUID,TYPE_GUID,TYPE_GUID,{0,{1,{0,0,OBJECT_GUID},"ТоварыТест",{1,"ru","Товары тест"},"",0,0,00000000-0000-0000-0000-000000000000,0}},0,0,0,0,0},0,0,0,0,0}"#
            .replace("TYPE_GUID", type_guid)
            .replace("OBJECT_GUID", object_guid);
        let aux_text = r#"{1,{12,{2,{1,0,AUX_GUID},"ТоварыТест",{1,"ru","Товары тест"},"",0,0,00000000-0000-0000-0000-000000000000},1,1,1,0,0,0,0,0},0}"#
            .replace("AUX_GUID", aux_guid);
        let files = vec![
            ConfigFile {
                filename: object_guid.into(),
                value: parse_v8_json(&object_text).unwrap(),
                has_config_name: false,
            },
            ConfigFile {
                filename: aux_guid.into(),
                value: parse_v8_json(&aux_text).unwrap(),
                has_config_name: false,
            },
        ];
        let mappings = parse_name_mapping("mapping.si", &parse_v8_json(&mapping_text).unwrap());
        let module_source = "#Область ПрограммныйИнтерфейс\r\nФункция Тест() Экспорт\r\nКонецФункции\r\n#КонецОбласти";
        let entries = vec![crate::storage::dt::DtEntry {
            name: format!("{aux_guid}.0"),
            data: crate::storage::deflate::encode(module_source.as_bytes()),
        }];
        let (file_to_guid, form_file_to_guid) = config_resource_guid_maps(&files);
        let mut resources = decode_config_resources(&entries, &file_to_guid, &form_file_to_guid, None, None);
        assert!(resources.object_modules.contains_key(aux_guid));
        let config = build_configuration_with_resources(
            &files,
            &mappings,
            None,
            Some(&mut resources),
        )
        .unwrap();
        let object = config.object("ТоварыТест").unwrap();
        assert_eq!(object.module, module_source);
    }

    #[test]
    fn parses_accounting_form_metadata_descriptor() {
        let text = r#"{1,{0,{12,{1,{0,0,000c05d9-cbd7-4ce7-9afc-b4e4378acf16},"ФормаРасширенныйПоиск",{1,"ru","Расширенный поиск"},"",0,1,32e087ab-1491-49b6-aba7-43571b41ac2b,3},0,1,{2,{1},0}}},0}"#;
        let desc = form_metadata_desc(&parse_v8_json(text).unwrap()).unwrap();
        assert_eq!(desc.guid, "000c05d9-cbd7-4ce7-9afc-b4e4378acf16");
        assert_eq!(desc.name, "ФормаРасширенныйПоиск");
        assert_eq!(desc.synonym, "Расширенный поиск");
    }

    #[test]
    fn links_accounting_form_with_tag12_descriptor() {
        let form_guid = "cccccccc-cccc-cccc-cccc-cccccccccccc";
        let object_guid = "11111111-1111-1111-1111-111111111111";
        let type_guid = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let form_text = r#"{1,{0,{12,{1,{0,0,FORM_GUID},"ФормаЭлемента",{1,"ru","Форма элемента"},"",0,1,00000000-0000-0000-0000-000000000000,3},0,1,{0}}},0}"#
            .replace("FORM_GUID", form_guid);
        let object_text = r#"{1,{54,TYPE_GUID,TYPE_GUID,TYPE_GUID,{0,{1,{0,0,OBJECT_GUID},"ТоварыТест",{1,"ru","Товары тест"},"",0,0,00000000-0000-0000-0000-000000000000,0}},0,0,0,0,0},0,0,0,0,0,1,{TYPE_GUID,0,{FORM_GUID}}}"#
            .replace("TYPE_GUID", type_guid)
            .replace("OBJECT_GUID", object_guid)
            .replace("FORM_GUID", form_guid);
        let mapping_text = r#"{0,{1,"Catalog.ТоварыТест","Справочник.ТоварыТест",OBJECT_GUID,1,0,"Reference53",53,TYPE_GUID}}"#
            .replace("OBJECT_GUID", object_guid)
            .replace("TYPE_GUID", type_guid);
        let files = vec![
            ConfigFile {
                filename: "object".into(),
                value: parse_v8_json(&object_text).unwrap(),
    has_config_name: true,
            },
            ConfigFile {
                filename: "form".into(),
                value: parse_v8_json(&form_text).unwrap(),
    has_config_name: true,
            },
            ConfigFile {
                filename: "mapping.si".into(),
                value: parse_v8_json(&mapping_text).unwrap(),
    has_config_name: true,
            },
        ];
        let mappings = parse_name_mapping("mapping.si", &files[2].value);
        let config = build_configuration_from_files(&files, &mappings, None).unwrap();
        let object = config.object("ТоварыТест").unwrap();
        assert_eq!(object.kind, ObjectKind::Catalog);
        assert_eq!(object.forms.len(), 1);
        assert_eq!(object.forms[0].name, "ФормаЭлемента");
        assert_eq!(object.forms[0].kind, FormKind::Item);
    }

    #[test]
    fn parses_nested_and_direct_form_metadata_descriptors() {
        let form_guid = "cccccccc-cccc-cccc-cccc-cccccccccccc";
        let nested_tag12 = r##"{1,{1,{0,{12,{1,{0,0,FORM_GUID},"ФормаОтчета",{1,"ru","Форма отчета"},"",0,1,32e087ab-1491-49b6-aba7-43571b41ac2b,3},0,1,{2,{"#",1708fdaa-cbce-4289-b373-07a5a74bee91,1}}},{0}}},0}"##.replace("FORM_GUID", form_guid);
        let nested_tag14 = r##"{1,{1,{0,{14,{3,{1,0,FORM_GUID},"ФормаОтчета",{1,"ru","Форма отчета"},"",0,0,00000000-0000-0000-0000-000000000000,0},0,1,{2,{"#",1708fdaa-cbce-4289-b373-07a5a74bee91,1}},0},{0}}},0}"##.replace("FORM_GUID", form_guid);
        let direct_13 = r##"{1,{13,{3,{1,0,FORM_GUID},"ФормаВыбора",{1,"ru","Форма выбора"},"",0,0,00000000-0000-0000-0000-000000000000,0},0,1,{2,{"#",1708fdaa-cbce-4289-b373-07a5a74bee91,1}}},0}"##.replace("FORM_GUID", form_guid);
        for (text, name, synonym) in [
            (nested_tag12.as_str(), "ФормаОтчета", "Форма отчета"),
            (nested_tag14.as_str(), "ФормаОтчета", "Форма отчета"),
            (direct_13.as_str(), "ФормаВыбора", "Форма выбора"),
        ] {
            let desc = form_metadata_desc(&parse_v8_json(text).unwrap())
                .expect("form descriptor");
            assert_eq!(desc.guid, form_guid);
            assert_eq!(desc.name, name);
            assert_eq!(desc.synonym, synonym);
        }
        // A nested event-handler descriptor (inner tag 0) is not a form.
        let handler = r#"{1,{1,{0,{0,0,FORM_GUID},"Обработчик",{1,"ru","Обработчик"},"",{"Pattern",{"B"}},"BeforeWrite",00000000-0000-0000-0000-000000000000,"ОбработчикПередЗаписью",0}}}"#.replace("FORM_GUID", form_guid);
        assert!(form_metadata_desc(&parse_v8_json(&handler).unwrap()).is_none());
        // Direct class 12 (common module) and class 14 (constant/filter) are not forms.
        let common_module = r#"{1,{12,{1,"ru","Модуль"},"",0,0},0}"#;
        assert!(form_metadata_desc(&parse_v8_json(common_module).unwrap()).is_none());
        let constant = r#"{1,{14,{26,{2,{0,{0,0,FORM_GUID},"Константа",{1,"ru","Константа"},""},{"Pattern",{"B"}}},0},{0}},0}"#.replace("FORM_GUID", form_guid);
        assert!(form_metadata_desc(&parse_v8_json(&constant).unwrap()).is_none());
    }

    #[test]
    fn links_report_and_data_processor_with_nested_and_direct_forms() {
        let report_guid = "11111111-1111-1111-1111-111111111111";
        let dp_guid = "22222222-2222-2222-2222-222222222222";
        let report_form_guid = "cccccccc-cccc-cccc-cccc-ccccccccccc1";
        let report_form14_guid = "cccccccc-cccc-cccc-cccc-ccccccccccc2";
        let dp_form_guid = "cccccccc-cccc-cccc-cccc-ccccccccccc3";
        let handler_guid = "cccccccc-cccc-cccc-cccc-ccccccccccc4";
        let report_text = r#"{1,{19,11111111-1111-1111-1111-111111111111,22222222-2222-2222-2222-222222222222,{0,{1,{0,0,REPORT_GUID},"ОтчетТест",{1,"ru","Отчет тест"},"",0,0,00000000-0000-0000-0000-000000000000,0}},0,0,0,0,0,0},0,{a3b368c0-29e2-11d6-a3c7-0050bae0a776,2,FORM12_GUID,FORM14_GUID}}"#
            .replace("REPORT_GUID", report_guid)
            .replace("FORM12_GUID", report_form_guid)
            .replace("FORM14_GUID", report_form14_guid);
        let dp_text = r#"{1,{17,11111111-1111-1111-1111-111111111111,22222222-2222-2222-2222-222222222222,{0,{1,{0,0,DP_GUID},"ОбработкаТест",{1,"ru","Обработка тест"},"",0,0,00000000-0000-0000-0000-000000000000,0}},0,0},0,{a3b368c0-29e2-11d6-a3c7-0050bae0a776,1,FORM13_GUID}}"#
            .replace("DP_GUID", dp_guid)
            .replace("FORM13_GUID", dp_form_guid);
        let report_form_text = r##"{1,{1,{0,{12,{1,{0,0,FORM_GUID},"ФормаОтчета",{1,"ru","Форма отчета"},"",0,1,32e087ab-1491-49b6-aba7-43571b41ac2b,3},0,1,{2,{"#",1708fdaa-cbce-4289-b373-07a5a74bee91,1}}},{0}}},0}"##.replace("FORM_GUID", report_form_guid);
        let report_form14_text = r##"{1,{1,{0,{14,{3,{1,0,FORM_GUID},"ФормаСписка",{1,"ru","Форма списка"},"",0,0,00000000-0000-0000-0000-000000000000,0},0,1,{2,{"#",1708fdaa-cbce-4289-b373-07a5a74bee91,1}},0},{0}}},0}"##.replace("FORM_GUID", report_form14_guid);
        let dp_form_text = r##"{1,{13,{3,{1,0,FORM_GUID},"ФормаВыбора",{1,"ru","Форма выбора"},"",0,0,00000000-0000-0000-0000-000000000000,0},0,1,{2,{"#",1708fdaa-cbce-4289-b373-07a5a74bee91,1}}},0}"##.replace("FORM_GUID", dp_form_guid);
        let handler_text = r#"{1,{1,{0,{0,0,FORM_GUID},"Обработчик",{1,"ru","Обработчик"},"",{"Pattern",{"B"}},"BeforeWrite",00000000-0000-0000-0000-000000000000,"ОбработчикПередЗаписью",0}}}"#.replace("FORM_GUID", handler_guid);
        let files = vec![
            ConfigFile { filename: report_guid.into(), value: parse_v8_json(&report_text).unwrap(), has_config_name: false },
            ConfigFile { filename: dp_guid.into(), value: parse_v8_json(&dp_text).unwrap(), has_config_name: false },
            ConfigFile { filename: report_form_guid.into(), value: parse_v8_json(&report_form_text).unwrap(), has_config_name: false },
            ConfigFile { filename: report_form14_guid.into(), value: parse_v8_json(&report_form14_text).unwrap(), has_config_name: false },
            ConfigFile { filename: dp_form_guid.into(), value: parse_v8_json(&dp_form_text).unwrap(), has_config_name: false },
            ConfigFile { filename: handler_guid.into(), value: parse_v8_json(&handler_text).unwrap(), has_config_name: false },
        ];
        let layouts = [
            (report_form_guid, r#"{4,{"ru","ФормаОтчета"},"// модуль формы"}"#),
            (report_form14_guid, r#"{4,{"ru","ФормаСписка"},""}"#),
            (dp_form_guid, r#"{4,{"ru","ФормаВыбора"},""}"#),
        ];
        let entries: Vec<crate::storage::dt::DtEntry> = layouts
            .iter()
            .map(|(guid, layout)| crate::storage::dt::DtEntry {
                name: format!("{guid}.0"),
                data: crate::storage::deflate::encode(format!("\u{feff}{layout}").as_bytes()),
            })
            .collect();
        let (file_to_guid, form_file_to_guid) = config_resource_guid_maps(&files);
        assert!(form_file_to_guid.contains_key(report_form_guid));
        assert!(form_file_to_guid.contains_key(report_form14_guid));
        assert!(form_file_to_guid.contains_key(dp_form_guid));
        let mut resources = decode_config_resources(&entries, &file_to_guid, &form_file_to_guid, None, None);
        let config = build_configuration_with_resources(&files, &[], None, Some(&mut resources)).unwrap();
        let report = config.object("ОтчетТест").expect("report loaded");
        assert_eq!(report.kind, ObjectKind::Report);
        assert_eq!(report.forms.len(), 2);
        assert_eq!(
            report.forms.iter().map(|f| (f.name.as_str(), f.kind)).collect::<Vec<_>>(),
            vec![("ФормаОтчета", FormKind::Item), ("ФормаСписка", FormKind::List)]
        );
        assert!(report.forms.iter().all(|f| f.layout.is_some()));
        let dp = config.object("ОбработкаТест").expect("data processor loaded");
        assert_eq!(dp.kind, ObjectKind::DataProcessor);
        assert_eq!(dp.forms.len(), 1);
        assert_eq!(dp.forms[0].name, "ФормаВыбора");
        assert_eq!(dp.forms[0].kind, FormKind::Choice);
        assert!(dp.forms[0].layout.is_some());
        assert!(config.objects.iter().all(|o| !o.forms.iter().any(|f| f.name == "Обработчик")));
    }

    #[test]
    fn unmodeled_mapping_does_not_fall_back_to_header_code() {
        let object_guid = "11111111-1111-1111-1111-111111111111";
        let type_guid = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let object_text = r#"{1,{30,TYPE_GUID,TYPE_GUID,TYPE_GUID,{0,{1,{0,0,OBJECT_GUID},"Процесс",{1,"ru","Процесс"},"",0,0,00000000-0000-0000-0000-000000000000,0}},0,0,0,0,0},0,0,0}"#
            .replace("TYPE_GUID", type_guid)
            .replace("OBJECT_GUID", object_guid);
        let mapping_text =
            r#"{0,{1,"BusinessProcess.Процесс","Бизнес-процесс",OBJECT_GUID,1,0,"BPr7",7,TYPE_GUID}}"#
                .replace("OBJECT_GUID", object_guid)
                .replace("TYPE_GUID", type_guid);
        let files = vec![ConfigFile {
            filename: "object".into(),
            value: parse_v8_json(&object_text).unwrap(),
            has_config_name: false,
        }];
        let mappings = parse_name_mapping("m.si", &parse_v8_json(&mapping_text).unwrap());
        assert_eq!(mappings.len(), 1);
        let config = build_configuration_from_files(&files, &mappings, None).unwrap();
        // Header code 30 alone would mean InformationRegister, but the
        // BusinessProcess mapping wins and yields the real kind.
        assert_eq!(config.objects.len(), 1);
        assert_eq!(config.objects[0].kind, ObjectKind::BusinessProcess);

        // Without a mapping the same file still uses the header-code fallback.
        let fallback = build_configuration_from_files(&files, &[], None).unwrap();
        assert_eq!(fallback.objects.len(), 1);
        assert_eq!(fallback.objects[0].kind, ObjectKind::InformationRegister);
    }

    #[test]
    fn reports_unmodeled_kinds_and_db_name_prefixes() {
        let mapping_text = r#"{0,{4,"ChartOfAccounts.ПланСчетов","План счетов",11111111-1111-1111-1111-111111111111,1,0,"Acc110",110,aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa,"ChartOfAccounts.Виды","Виды субконто",22222222-2222-2222-2222-222222222222,1,0,"CKinds3",3,bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb,"Sequence.Нумерация","Последовательность",33333333-3333-3333-3333-333333333333,1,0,"Seq4",4,cccccccc-cccc-cccc-cccc-cccccccccccc,"WebService.Сервис","Веб-сервис",44444444-4444-4444-4444-444444444444,1,0,"WS5",5,dddddddd-dddd-dddd-dddd-dddddddddddd}}"#;
        let mappings = parse_name_mapping("test.si", &parse_v8_json(mapping_text).unwrap());
        assert_eq!(
            mappings
                .iter()
                .map(|m| (m.kind.as_str(), m.object_kind()))
                .collect::<Vec<_>>(),
            vec![
                ("ChartOfAccounts", Some(ObjectKind::ChartOfAccounts)),
                ("ChartOfAccounts", Some(ObjectKind::ChartOfAccounts)),
                ("Sequence", Some(ObjectKind::Sequence)),
                ("WebService", None),
            ]
        );
        let unmodeled = unmodeled_object_kinds(&mappings);
        assert_eq!(
            unmodeled,
            vec![UnmodeledKind {
                kind: "WebService".into(),
                count: 1
            }]
        );

        let zero = "00000000-0000-0000-0000-000000000000".to_string();
        let db_names = vec![
            DbNameEntry {
                guid: zero,
                name: "STTSettings".into(),
                id: 1,
            },
            DbNameEntry {
                guid: "g1".into(),
                name: "Reference".into(),
                id: 53,
            },
            DbNameEntry {
                guid: "g2".into(),
                name: "Reference".into(),
                id: 54,
            },
            DbNameEntry {
                guid: "g3".into(),
                name: "Document".into(),
                id: 56,
            },
            DbNameEntry {
                guid: "g4".into(),
                name: "DocumentJournal".into(),
                id: 13626,
            },
            DbNameEntry {
                guid: "g5".into(),
                name: "Fld".into(),
                id: 59,
            },
        ];
        assert_eq!(
            db_name_prefixes(&db_names),
            vec![
                ("Reference".to_string(), 2),
                ("Document".to_string(), 1),
                ("DocumentJournal".to_string(), 1),
                ("Fld".to_string(), 1),
            ]
        );
    }

    fn real_base_enabled() -> bool {
        std::env::var("REMOVE1C_REAL_BASE_TEST").map(|v| v == "1").unwrap_or(false)
    }

    #[test]
    #[ignore]
    fn perf_load_dt_plans_cli() {
        let path = std::env::var("REMOVE1C_DT").unwrap_or_else(|_| {
            r"C:\Users\victor\AppData\Local\Temp\opencode\efd_out\1c\AccountingEduc\3_0_111_25\1Cv8.dt"
                .to_string()
        });
        let mut file = std::fs::File::open(&path).unwrap();
        let started = std::time::Instant::now();
        let plans = load_dt_plans(&mut file).unwrap();
        let secs = started.elapsed().as_secs_f64();
        eprintln!(
            "TOTAL load_dt_plans: {:.2}s objects={} tables={}",
            secs,
            plans.config.objects.len(),
            plans.tables.len()
        );
        assert!(plans.config.objects.len() > 1000);
    }

    #[test]
    fn loads_real_accounting_configuration_when_available() {
        // The 1.1 GB real base takes ~10 minutes to load, so it only runs on
        // request: set REMOVE1C_REAL_BASE_TEST=1.
        if std::env::var("REMOVE1C_REAL_BASE_TEST").is_err() {
            return;
        }
        let path = std::path::Path::new(r"C:\Users\victor\Documents\AccBase\1Cv8.1CD");
        if !real_base_enabled() || !path.exists() {
            return;
        }
        let file = Cd1File::open(path).unwrap();
        // All 6098 table descriptions of the real base parse, including the
        // VB field of BINARYDATA (u16 length prefix + data).
        assert!(file.tables.len() > 6000);
        let binary = file.table("BINARYDATA").expect("BINARYDATA table");
        let key = binary.field("F_KEY").expect("F_KEY field");
        assert!(key.is_variable_binary());
        assert_eq!(key.data_length, 18);

        let config = load_configuration(&file).unwrap();
        assert!(config.objects.len() > 1000, "objects={}", config.objects.len());
        assert!(config
            .objects
            .iter()
            .any(|o| o.kind == ObjectKind::Catalog));
        assert!(config
            .objects
            .iter()
            .any(|o| o.kind == ObjectKind::Document));
        assert!(config
            .objects
            .iter()
            .any(|o| o.kind == ObjectKind::InformationRegister));

        // Forms are linked through CONFIG form metadata (tag 12 descriptor).
        let with_forms = config
            .objects
            .iter()
            .filter(|o| !o.forms.is_empty())
            .count();
        let total_forms: usize = config.objects.iter().map(|o| o.forms.len()).sum();
        assert!(with_forms > 500, "objects with forms={}", with_forms);
        assert!(total_forms > 1000, "total forms={}", total_forms);

        let params = load_params(&file).unwrap();
        let mappings = extract_name_mappings(&params);
        let unmodeled = unmodeled_object_kinds(&mappings);
        // ChartOfAccounts and Sequence are modeled now; only truly unknown
        // mapping prefixes remain unmodeled.
        assert!(!unmodeled.iter().any(|k| k.kind == "ChartOfAccounts"));
        assert!(!unmodeled.iter().any(|k| k.kind == "Sequence"));
        let db_names = extract_db_names(&params).unwrap();
        let prefixes = db_name_prefixes(&db_names);
        assert!(prefixes
            .iter()
            .any(|(prefix, count)| prefix == "DocumentJournal" && *count > 0));
    }

    const SAMPLE_SCHEMA: &str = "{0,\r\n{2,\r\n{\"Reference53\",\"N\",53,\"\",\r\n{2,\r\n{\"ID\",0,\r\n{1,\r\n{\"R\",0,0,\"Reference53\",2}\r\n},\"\",0},\r\n{\"Code\",0,\r\n{1,\r\n{\"S\",2147483657,0,\"\",0}\r\n},\"\",0}\r\n},\r\n{0},\r\n{1,\r\n{\"Code\",1,\r\n{1,\"Code\"},0,0,0,\r\n{0},0,0}\r\n},1,\"R\",\r\n{0},\r\n{0},\"\",0,0},\r\n{\"Document56\",\"N\",56,\"\",\r\n{1,\r\n{\"Fld59\",1,\r\n{1,\r\n{\"R\",0,0,\"Reference53\",3}\r\n},\"\",0}\r\n},\r\n{1,\r\n{\"VT57\",\"I\",0,\"Document56\",\r\n{1,\r\n{\"Qty\",0,\r\n{1,\r\n{\"N\",10,1,\"\",0}\r\n},\"\",0}\r\n},\r\n{0},\r\n{0},1,\"S\",\r\n{0},\r\n{0},\"\",0,0}\r\n},\r\n{1,\r\n{\"ByDocNum\",1,\r\n{2,\"Fld59\",\"ID\"},0,0,0,\r\n{0},0,0}\r\n},1,\"R\",\r\n{0},\r\n{0},\"\",0,0}\r\n}\r\n}";

    #[test]
    fn parses_dt_database_schema_with_numeric_codes() {
        // Same shape as the DT `DataBase` schema: ASCII codes as numbers,
        // `0` instead of "" for the owner, field default and reference table.
        let field = DtValue::List(vec![
            DtValue::Str("ID".into()),
            DtValue::Num(0),
            DtValue::List(vec![
                DtValue::Num(1),
                DtValue::List(vec![
                    DtValue::Num(82), // 'R'
                    DtValue::Num(0),
                    DtValue::Num(0),
                    DtValue::Str("Reference53".into()),
                    DtValue::Num(2),
                ]),
            ]),
            DtValue::Num(0),
            DtValue::Num(0),
        ]);
        let table = DtValue::List(vec![
            DtValue::Str("Reference53".into()),
            DtValue::Num(78), // 'N'
            DtValue::Num(53),
            DtValue::Num(0), // absent owner
            DtValue::List(vec![DtValue::Num(1), field]),
            DtValue::List(vec![DtValue::Num(0)]),
            DtValue::List(vec![DtValue::Num(0)]),
            DtValue::Num(1),
            DtValue::Num(83), // 'S'
            DtValue::List(vec![DtValue::Num(0)]),
            DtValue::List(vec![DtValue::Num(0)]),
            DtValue::Num(0),
            DtValue::Num(0),
        ]);
        let value = DtValue::List(vec![
            DtValue::Num(0),
            DtValue::List(vec![DtValue::Num(1), table]),
        ]);

        let schema = db_schema_from_dt(&value).unwrap();
        assert_eq!(schema.tables.len(), 1);
        let parsed = schema.table("Reference53").unwrap();
        assert_eq!(parsed.kind, "N");
        assert_eq!(parsed.category, "S");
        assert_eq!(parsed.owner, "");
        assert_eq!(parsed.id, 53);
        assert_eq!(parsed.fields.len(), 1);
        assert_eq!(parsed.fields[0].name, "ID");
        assert_eq!(parsed.fields[0].default_value, "");
        assert_eq!(parsed.fields[0].types[0].code, "R");
        assert_eq!(parsed.fields[0].types[0].ref_table, "Reference53");
    }

    #[test]
    fn parses_v8_values_and_atoms() {
        let text = "\u{feff}{0,\r\n{2,\"a,b\",-12.5,true,081b7b44-5efd-6a47-ad42-ac022400c550,}\r\n}";
        let value = parse_v8_json(text).unwrap();
        let top = value.as_list().unwrap();
        assert_eq!(top.len(), 2);
        assert_eq!(top[0], V8Value::Num(0.0));
        let items = top[1].as_list().unwrap();
        assert_eq!(items[0], V8Value::Num(2.0));
        assert_eq!(items[1], V8Value::Str("a,b".to_string()));
        assert_eq!(items[2], V8Value::Num(-12.5));
        assert_eq!(items[3], V8Value::Bool(true));
        assert_eq!(
            items[4],
            V8Value::Atom("081b7b44-5efd-6a47-ad42-ac022400c550".to_string())
        );
    }

    #[test]
    fn parses_doubled_quote_and_base64_atom() {
        let value =
            parse_v8_json("{\"say \"\"hi\"\"\",\r\n{#base64:QUJD\r\nREVG=}\r\n}").unwrap();
        let items = value.as_list().unwrap();
        assert_eq!(items[0], V8Value::Str("say \"hi\"".to_string()));
        let inner = items[1].as_list().unwrap();
        assert_eq!(inner[0], V8Value::Atom("#base64:QUJDREVG=".to_string()));
    }

    #[test]
    fn rejects_malformed_v8_text() {
        assert!(parse_v8_json("{1,2").is_err());
        assert!(parse_v8_json("{\"abc}").is_err());
        assert!(parse_v8_json("{1} extra").is_err());
        assert!(parse_v8_json("").is_err());
    }

    #[test]
    fn parses_synthetic_db_schema() {
        let schema = parse_db_schema(SAMPLE_SCHEMA).unwrap();
        assert_eq!(schema.version, 0);
        assert_eq!(schema.tables.len(), 2);

        let reference = &schema.tables[0];
        assert_eq!(reference.name, "Reference53");
        assert_eq!(reference.physical_name(), "_Reference53");
        assert_eq!(reference.id, 53);
        assert_eq!(reference.fields.len(), 2);
        assert_eq!(reference.fields[1].name, "Code");
        let ty = &reference.fields[1].types[0];
        assert_eq!(ty.code, "S");
        assert_eq!(ty.size_raw, 2147483657);
        assert_eq!(ty.length, 9);
        assert_eq!(reference.indexes[0].fields, vec!["Code".to_string()]);

        let doc = &schema.tables[1];
        assert_eq!(doc.fields[0].name, "Fld59");
        assert!(doc.fields[0].nullable);
        assert_eq!(doc.fields[0].types[0].ref_table, "Reference53");
        assert_eq!(doc.fields[0].types[0].ref_kind, 3);
        assert_eq!(doc.sub_tables.len(), 1);
        let vt = &doc.sub_tables[0];
        assert_eq!(vt.physical_name(), "_Document56_VT57");
        assert_eq!(vt.fields[0].types[0].precision, 1);
        assert_eq!(doc.indexes[0].fields, vec!["Fld59", "ID"]);
    }

    #[test]
    fn classifies_plain_v8_text_and_binary_payloads() {
        let mut plain = UTF8_BOM.to_vec();
        plain.extend_from_slice(b"{1}");
        match classify_param_payload(&plain) {
            ParamPayload::V8(V8Value::List(v)) => assert_eq!(v, vec![V8Value::Num(1.0)]),
            other => panic!("unexpected {:?}", other),
        }

        let mut ui = UTF8_BOM.to_vec();
        ui.extend_from_slice(b"MaK0Evr1rDnMyt0LjPKq4");
        match classify_param_payload(&ui) {
            ParamPayload::Text(s) => assert_eq!(s, "MaK0Evr1rDnMyt0LjPKq4"),
            other => panic!("unexpected {:?}", other),
        }

        // Truncated raw DEFLATE bytes are neither UTF-8 nor inflatable -> Binary.
        match classify_param_payload(&[0x7b, 0xbf, 0x7b, 0x7f, 0xb5, 0x81]) {
            ParamPayload::Binary { bytes } => assert_eq!(bytes, 6),
            other => panic!("unexpected {:?}", other),
        }
    }

    #[test]
    fn parses_synthetic_db_names() {
        let text = "{63,{3,{00000000-0000-0000-0000-000000000000,\"STTSettings\",1},{fae10f3e-6e4f-448e-86ae-d499d7566553,\"Reference\",53},{6bad75fb-0878-4413-99e4-1bf5ccbac765,\"Document\",56}}}";
        let entries = parse_db_names(&parse_v8_json(text).unwrap()).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[1].name, "Reference");
        assert_eq!(entries[1].id, 53);
        assert_eq!(entries[1].guid, "fae10f3e-6e4f-448e-86ae-d499d7566553");
        assert_eq!(entries[2].name, "Document");
        assert_eq!(entries[2].id, 56);
    }

    #[test]
    fn parses_synthetic_name_mapping() {
        let text = "{0,{2,\"Catalog.Номенклатура\",\"Справочник.Номенклатура\",fae10f3e-6e4f-448e-86ae-d499d7566553,1,0,\"Reference53\",53,f95681ce-698c-4d6d-8d9b-2b229d3b1375,\"Document.Заказы\",\"Документ.Заказы\",6bad75fb-0878-4413-99e4-1bf5ccbac765,1,0,\"Document56\",56,033099f3-8716-48cb-a70d-bc1cbffe963f}}";
        let mappings = parse_name_mapping("test.si", &parse_v8_json(text).unwrap());
        assert_eq!(mappings.len(), 2);
        assert_eq!(mappings[0].kind, "Catalog");
        assert_eq!(mappings[0].name, "Номенклатура");
        assert_eq!(mappings[0].display_name, "Справочник.Номенклатура");
        assert_eq!(mappings[0].table_name, "Reference53");
        assert_eq!(mappings[0].table_id, 53);
        assert_eq!(mappings[0].object_kind(), Some(ObjectKind::Catalog));
        assert_eq!(mappings[1].kind, "Document");
        assert_eq!(mappings[1].table_name, "Document56");
        assert_eq!(mappings[1].object_kind(), Some(ObjectKind::Document));
    }

    #[test]
    fn parses_flat_mapping_block_with_subrecords_and_ignores_change_list() {
        let cat_guid = "11111111-1111-1111-1111-111111111111";
        let const_guid = "22222222-2222-2222-2222-222222222222";
        let filter_guid = "33333333-3333-3333-3333-333333333333";
        let type_guid = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let zero = "00000000-0000-0000-0000-000000000000";
        let text = format!(
            r#"{{0,
            {{6,
              "Catalog.Товары","Справочник.Товары",{cat_guid},1,0,"Reference53",53,{type_guid},
              "Catalog.Товары.Changes","Справочник.Товары.Изменения",{cat_guid},2,1,
              "Catalog.Товары.Points","Справочник.Товары.Точки",{cat_guid},2,0,"ReferencePoints1",54,{type_guid},
              "Constant.Константа","Константа.Константа",{const_guid},1,0,"Const7",7,{zero},
              "Catalog.Товары.SliceLast","Справочник.Товары.СрезПоследних",{cat_guid},3,1,
              "FilterCriterion.Критерий","КритерийОтбора.Критерий",{filter_guid},1,1
            }},
            {{1,
              "Catalog.Товары.Changes","Справочник.Товары.Изменения",{cat_guid},2,0,"ReferenceChngR53",153,{zero}
            }}}}"#
        );
        let mappings = parse_name_mapping("mapping.si", &parse_v8_json(&text).unwrap());
        assert_eq!(mappings.len(), 3);
        assert_eq!(
            mappings
                .iter()
                .map(|m| m.canonical_name.as_str())
                .collect::<Vec<_>>(),
            vec![
                "Catalog.Товары",
                "Constant.Константа",
                "FilterCriterion.Критерий"
            ]
        );
        assert_eq!(mappings[0].table_name, "Reference53");
        assert_eq!(mappings[0].table_id, 53);
        assert_eq!(mappings[0].object_kind(), Some(ObjectKind::Catalog));
        assert_eq!(mappings[1].table_name, "Const7");
        assert_eq!(mappings[1].table_id, 7);
        assert_eq!(mappings[1].object_kind(), Some(ObjectKind::Constant));
        assert_eq!(mappings[2].table_name, "");
        assert_eq!(mappings[2].object_kind(), Some(ObjectKind::FilterCriterion));
        assert!(mappings
            .iter()
            .all(|m| !m.table_name.contains("ChngR")));
        assert!(unmodeled_object_kinds(&mappings).is_empty());
    }

    #[test]
    fn classifies_new_and_old_header_codes_by_header_shape() {
        let mk = |guid: &str, code: i64, name: &str, header_tail: &str| {
            let desc = desc_v8(guid, name, name);
            parse_v8_json(&format!(
                "{{1,{{{code},{desc}{header_tail}}},0}}"
            ))
            .unwrap()
        };
        let files = vec![
            ConfigFile {
                filename: "catalog".into(),
                value: mk(
                    "10000000-0000-0000-0000-000000000001",
                    56,
                    "СправочникНовый",
                    "",
                ),
                has_config_name: false,
            },
            ConfigFile {
                filename: "document".into(),
                value: mk(
                    "10000000-0000-0000-0000-000000000002",
                    40,
                    "ДокументНовый",
                    "",
                ),
                has_config_name: false,
            },
            ConfigFile {
                filename: "constant".into(),
                value: mk(
                    "10000000-0000-0000-0000-000000000003",
                    16,
                    "КонстантаНовая",
                    "",
                ),
                has_config_name: false,
            },
            ConfigFile {
                filename: "inforeg".into(),
                value: parse_v8_json(&format!(
                    r#"{{1,{{33,00000000-0000-0000-0000-000000000011,00000000-0000-0000-0000-000000000012,{}}},0}}"#,
                    desc_v8(
                        "10000000-0000-0000-0000-000000000004",
                        "РегистрНовый",
                        "Регистр новый"
                    )
                ))
                .unwrap(),
                has_config_name: false,
            },
            ConfigFile {
                filename: "task".into(),
                value: parse_v8_json(&format!(
                    r#"{{1,{{33,{},0,0}},0}}"#,
                    desc_v8(
                        "10000000-0000-0000-0000-000000000005",
                        "ЗадачаНовая",
                        "Задача новая"
                    )
                ))
                .unwrap(),
                has_config_name: false,
            },
            ConfigFile {
                filename: "accumreg".into(),
                value: mk(
                    "10000000-0000-0000-0000-000000000006",
                    28,
                    "РегистрНакопления",
                    "",
                ),
                has_config_name: false,
            },
            ConfigFile {
                filename: "journal".into(),
                value: parse_v8_json(&format!(
                    r#"{{1,{{26,00000000-0000-0000-0000-000000000013,{}}},0}}"#,
                    desc_v8(
                        "10000000-0000-0000-0000-000000000007",
                        "ЖурналНовый",
                        "Журнал новый"
                    )
                ))
                .unwrap(),
                has_config_name: false,
            },
            ConfigFile {
                filename: "bpr".into(),
                value: parse_v8_json(&format!(
                    r#"{{1,{{30,{},1,0}},0}}"#,
                    desc_v8(
                        "10000000-0000-0000-0000-000000000008",
                        "ПроцессНовый",
                        "Процесс новый"
                    )
                ))
                .unwrap(),
                has_config_name: false,
            },
            ConfigFile {
                filename: "report".into(),
                value: mk(
                    "10000000-0000-0000-0000-000000000009",
                    19,
                    "ОтчетНовый",
                    "",
                ),
                has_config_name: false,
            },
            ConfigFile {
                filename: "processor".into(),
                value: mk(
                    "10000000-0000-0000-0000-00000000000a",
                    17,
                    "ОбработкаНовая",
                    "",
                ),
                has_config_name: false,
            },
            ConfigFile {
                filename: "filter".into(),
                value: parse_v8_json(&format!(
                    r#"{{1,{{14,40000000-0000-0000-0000-000000000001,0,0,0,{{2,{{0,{}}},{{Pattern,{{B}}}}}}}},0,0,0}}"#,
                    desc_v8(
                        "10000000-0000-0000-0000-00000000000b",
                        "КритерийНовый",
                        "Критерий новый"
                    )
                ))
                .unwrap(),
                has_config_name: false,
            },
            // Old and new codes both resolve to a constant/document/catalog.
            ConfigFile {
                filename: "old_catalog".into(),
                value: mk(
                    "10000000-0000-0000-0000-00000000000c",
                    54,
                    "СправочникСтарый",
                    "",
                ),
                has_config_name: false,
            },
            ConfigFile {
                filename: "old_document".into(),
                value: mk(
                    "10000000-0000-0000-0000-00000000000d",
                    38,
                    "ДокументСтарый",
                    "",
                ),
                has_config_name: false,
            },
        ];
        let config = build_configuration_from_files(&files, &[], None).unwrap();
        let kind_of = |name: &str| config.object(name).map(|o| o.kind.clone());
        assert_eq!(kind_of("СправочникНовый"), Some(ObjectKind::Catalog));
        assert_eq!(kind_of("ДокументНовый"), Some(ObjectKind::Document));
        assert_eq!(kind_of("КонстантаНовая"), Some(ObjectKind::Constant));
        assert_eq!(
            kind_of("РегистрНовый"),
            Some(ObjectKind::InformationRegister)
        );
        assert_eq!(kind_of("ЗадачаНовая"), Some(ObjectKind::Task));
        assert_eq!(
            kind_of("РегистрНакопления"),
            Some(ObjectKind::AccumulationRegister)
        );
        assert_eq!(kind_of("ЖурналНовый"), Some(ObjectKind::DocumentJournal));
        assert_eq!(kind_of("ПроцессНовый"), Some(ObjectKind::BusinessProcess));
        assert_eq!(kind_of("ОтчетНовый"), Some(ObjectKind::Report));
        assert_eq!(kind_of("ОбработкаНовая"), Some(ObjectKind::DataProcessor));
        assert_eq!(kind_of("СправочникСтарый"), Some(ObjectKind::Catalog));
        assert_eq!(kind_of("ДокументСтарый"), Some(ObjectKind::Document));
        // FilterCriterion is not forced into Constant.
        assert_eq!(kind_of("КритерийНовый"), Some(ObjectKind::FilterCriterion));
    }

    #[test]
    fn classifies_all_new_object_kinds_in_both_numberings() {
        let guid = |n: u32| format!("10000000-0000-0000-0000-{:012}", n);
        let desc = |n: u32, name: &str| desc_v8(&guid(n), name, name);
        let mk = |n: u32, _name: &str, header: String| ConfigFile {
            filename: guid(n),
            value: parse_v8_json(&header).unwrap(),
            has_config_name: false,
        };
        let group = "40000000-0000-0000-0000-000000000001";
        let ref_target = "11111111-1111-1111-1111-111111111111";
        let files = vec![
            // ChartOfAccounts: class 32.
            mk(
                1,
                "ПланСчетовТест",
                format!(r#"{{1,{{32,{},{},0,0,0,0,0,0,0,0,0,0,0}},0,0}}"#, group, desc(1, "ПланСчетовТест")),
            ),
            // ChartOfCharacteristicTypes: class 34.
            mk(
                2,
                "ПланХарактеристикТест",
                format!(r#"{{1,{{34,{},{},0,0,0,0,0,0,0,0,0,0}},0,0}}"#, group, desc(2, "ПланХарактеристикТест")),
            ),
            // ChartOfCalculationTypes: class 35 with a list descriptor at h[1].
            mk(
                3,
                "ПланРасчетаТест",
                format!(r#"{{1,{{35,{{0,{}}},{},0,0,0,0,0}},0,0}}"#, desc(3, "ПланРасчетаТест"), group),
            ),
            // ExchangePlan: class 36 (UAT numbering).
            mk(
                4,
                "ПланОбмена36",
                format!(r#"{{1,{{36,{},{},{},0}},0,0}}"#, group, desc(4, "ПланОбмена36"), group),
            ),
            // ExchangePlan: class 35 (BP numbering) with a GUID atom at h[1].
            mk(
                5,
                "ПланОбмена35",
                format!(r#"{{1,{{35,{},{},{},0}},0,0}}"#, group, desc(5, "ПланОбмена35"), group),
            ),
            // AccountingRegister: class 22 with a number at h[1] (not a subsystem).
            mk(
                6,
                "РегистрБухгалтерииТест",
                format!(r#"{{1,{{22,22,{},{},0}},0,0}}"#, desc(6, "РегистрБухгалтерииТест"), group),
            ),
            // CalculationRegister: class 21 with a GUID atom at h[1].
            mk(
                7,
                "РегистрРасчетаТест",
                format!(r#"{{1,{{21,{},{},{},0}},0,0}}"#, group, desc(7, "РегистрРасчетаТест"), group),
            ),
            // ExternalDataSource: class 11 wraps the descriptor `{0, desc}`.
            mk(
                8,
                "ВнешнийИсточникТест",
                format!(r#"{{1,{{11,{{0,{}}},{},0}},0,0}}"#, desc(8, "ВнешнийИсточникТест"), group),
            ),
            // Sequence: new class 6 shape (h[7] descriptor container, h[8] content).
            mk(
                9,
                "Последовательность6",
                format!(
                    "{{1,{{6,{g},{g},{g},{g},{g},{g},{{0,{d}}},{{0,1,{r}}},0,1}},0}}",
                    g = group,
                    d = desc(9, "Последовательность6"),
                    r = ref_payload_guid(ref_target),
                ),
            ),
            // Old class 14 sequence shape (boolean pattern).
            mk(
                10,
                "Последовательность14",
                format!(
                    "{{1,{{14,{g},{g},{g},{g},{{2,{d},{{Pattern,{{B}}}}}},{{0,1,{r}}},0}},0}}",
                    g = group,
                    d = desc(10, "Последовательность14"),
                    r = ref_payload_guid(ref_target),
                ),
            ),
            // FilterCriterion: class 14 with reference-typed pattern list.
            mk(
                11,
                "КритерийОтбораТест",
                format!(
                    "{{1,{{14,{g},{g},{g},{g},{{2,{d},{{Pattern,{{\"#\",{r}}}}}}},{{0,0}}}},0,0,0}}",
                    g = group,
                    d = desc(11, "КритерийОтбораТест"),
                    r = ref_target,
                ),
            ),
            // Old class 14 Constant keeps the descriptor directly at h[1].
            mk(
                12,
                "КонстантаСтарая",
                format!(r#"{{1,{{14,{},0,0,0,0}},0,0}}"#, desc(12, "КонстантаСтарая")),
            ),
            // Role class 6 (not a sequence) must not become an object.
            mk(
                13,
                "РольТест",
                format!(r#"{{1,{{6,{}}},0}}"#, desc(13, "РольТест")),
            ),
            // Subsystem class 22 (descriptor in h[1]) is not an AccountingRegister.
            mk(
                14,
                "ПодсистемаТест",
                format!(r#"{{1,{{22,{},0}},0}}"#, desc(14, "ПодсистемаТест")),
            ),
            // Old subsystem class 21 is not a CalculationRegister.
            mk(
                15,
                "ПодсистемаСтарая",
                format!(r#"{{1,{{21,{},0}},0}}"#, desc(15, "ПодсистемаСтарая")),
            ),
        ];
        let config = build_configuration_from_files(&files, &[], None).unwrap();
        let kind_of = |name: &str| config.object(name).map(|o| o.kind.clone());
        assert_eq!(kind_of("ПланСчетовТест"), Some(ObjectKind::ChartOfAccounts));
        assert_eq!(
            kind_of("ПланХарактеристикТест"),
            Some(ObjectKind::ChartOfCharacteristicTypes)
        );
        assert_eq!(
            kind_of("ПланРасчетаТест"),
            Some(ObjectKind::ChartOfCalculationTypes)
        );
        assert_eq!(kind_of("ПланОбмена36"), Some(ObjectKind::ExchangePlan));
        assert_eq!(kind_of("ПланОбмена35"), Some(ObjectKind::ExchangePlan));
        assert_eq!(
            kind_of("РегистрБухгалтерииТест"),
            Some(ObjectKind::AccountingRegister)
        );
        assert_eq!(
            kind_of("РегистрРасчетаТест"),
            Some(ObjectKind::CalculationRegister)
        );
        assert_eq!(
            kind_of("ВнешнийИсточникТест"),
            Some(ObjectKind::ExternalDataSource)
        );
        assert_eq!(
            kind_of("Последовательность6"),
            Some(ObjectKind::Sequence)
        );
        assert_eq!(
            kind_of("Последовательность14"),
            Some(ObjectKind::Sequence)
        );
        assert_eq!(
            kind_of("КритерийОтбораТест"),
            Some(ObjectKind::FilterCriterion)
        );
        assert_eq!(
            kind_of("КонстантаСтарая"),
            Some(ObjectKind::Constant)
        );
        assert_eq!(kind_of("РольТест"), None);
        assert_eq!(kind_of("ПодсистемаТест"), None);
        assert_eq!(kind_of("ПодсистемаСтарая"), None);
        // Every synthetic kind resolved to its own object; no Role/Subsystem leaked in.
        assert_eq!(config.objects.len(), 12);
        // All new mapping prefixes resolve to modeled kinds.
        for prefix in [
            "Catalog",
            "Document",
            "DocumentJournal",
            "BusinessProcess",
            "Task",
            "Enum",
            "AccumulationRegister",
            "InformationRegister",
            "Report",
            "DataProcessor",
            "Constant",
            "ChartOfAccounts",
            "ChartOfCharacteristicTypes",
            "ChartOfCalculationTypes",
            "AccountingRegister",
            "CalculationRegister",
            "ExchangePlan",
            "FilterCriterion",
            "Sequence",
            "ExternalDataSource",
        ] {
            assert!(
                object_kind_from_prefix(prefix).is_some(),
                "prefix {} should be modeled",
                prefix
            );
        }
        assert!(object_kind_from_prefix("__unknown__").is_none());
    }

    #[test]
    fn parses_class22_subsystems_and_ignores_class21_calculation_register() {
        let sub_parent_guid = "21111111-1111-1111-1111-111111111111";
        let sub_child_guid = "22222222-2222-2222-2222-222222222222";
        let target_guid = "23333333-3333-3333-3333-333333333333";
        let calc_guid = "24444444-4444-4444-4444-444444444444";
        let target = desc_v8(target_guid, "СправочникЦель", "Справочник цель");
        let parent_desc = desc_v8(sub_parent_guid, "ПодсистемаРодитель", "Родитель");
        let child_desc = desc_v8(sub_child_guid, "ПодсистемаРебенок", "Ребенок");
        let parent_content = format!(
            r##"{{0,1,{{"#",157fa490-4ce9-11d4-9415-008048da11f9,{{1,{target_guid}}}}}}}"##
        );
        let parent_header = format!(
            r#"{{22,{parent_desc},1,{{0,0}},1,{{4,0,{{0}},"",-1,-1,0,0}},{{1,"ru","Родитель"}},{parent_content},0}}"#
        );
        let parent = parse_v8_json(&format!(
            "{{1,{parent_header},1,{{37f2fa9a-b276-11d4-9435-004095e12fc7,1,{sub_child_guid}}}}}"
        ))
        .unwrap();
        let child_header = format!(
            r#"{{22,{child_desc},1,{{0,0}},1,{{4,0,{{0}},"",-1,-1,0,0}},{{1,"ru","Ребенок"}},{{0,0}},0}}"#
        );
        let child = parse_v8_json(&format!(
            "{{1,{child_header},1,{{37f2fa9a-b276-11d4-9435-004095e12fc7,0}}}}"
        ))
        .unwrap();
        // Class 21 CalculationRegister: header[1] is a GUID atom, not a
        // subsystem descriptor; it must not become a subsystem.
        let calc = parse_v8_json(&format!(
            r#"{{1,{{21,30000000-0000-0000-0000-000000000001,{calc_desc},0,0,0,0,0}},0}}"#,
            calc_desc = desc_v8(calc_guid, "РегистрРасчета", "Регистр расчета")
        ))
        .unwrap();
        let target_file = parse_v8_json(&format!(
            r#"{{1,{{56,{target}}},0}}"#
        ))
        .unwrap();
        let files = vec![
            ConfigFile {
                filename: sub_parent_guid.into(),
                value: parent,
                has_config_name: false,
            },
            ConfigFile {
                filename: sub_child_guid.into(),
                value: child,
                has_config_name: false,
            },
            ConfigFile {
                filename: calc_guid.into(),
                value: calc,
                has_config_name: false,
            },
            ConfigFile {
                filename: target_guid.into(),
                value: target_file,
                has_config_name: false,
            },
        ];
        let (defs, refs) = parse_subsystems_impl(&files);
        assert_eq!(defs.len(), 2);
        let parent = defs
            .iter()
            .find(|s| s.name == "ПодсистемаРодитель")
            .expect("parent subsystem");
        assert!(parent.parent.is_none());
        assert_eq!(parent.children, vec!["ПодсистемаРебенок".to_string()]);
        assert_eq!(parent.content.len(), 1);
        assert_eq!(parent.content[0].name, "СправочникЦель");
        assert_eq!(parent.content[0].kind_code, 56);
        let child = defs
            .iter()
            .find(|s| s.name == "ПодсистемаРебенок")
            .expect("child subsystem");
        assert_eq!(child.parent.as_deref(), Some("ПодсистемаРодитель"));
        assert!(refs.iter().any(|r| r.guid == calc_guid && r.kind_code == 21));
        assert!(refs
            .iter()
            .any(|r| r.guid == sub_parent_guid && r.kind_code == 22));
    }

    fn sample_config_files() -> Vec<ConfigFile> {
        let mapping_text = r#"{0,{2,"Catalog.ТоварыТест","Справочник.ТоварыТест",11111111-1111-1111-1111-111111111111,1,0,"Reference53",53,aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa,"Document.ДокументТест","Документ.ДокументТест",22222222-2222-2222-2222-222222222222,1,0,"Document56",56,bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb}}"#;
        let catalog_text = r#"{1,
            {57,6d01f5a2-074f-4c04-87c2-8289206c3bb6,aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa,aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa,
             {0,{3,{1,0,11111111-1111-1111-1111-111111111111},"ТоварыТест",{1,"ru","Товары тест"},"",0,0,00000000-0000-0000-0000-000000000000,0}},
             0,0,0,0,0},
            5,
            {3daea016-69b7-4ed4-9453-127911372fe6,0},
            {4fe87c89-9ad4-43f6-9fdb-9dc83b3879c6,0},
            {932159f9-95b2-4e76-a8dd-8849fe5c5ded,0},
            {cf4abea7-37b2-11d4-940f-008048da11f9,0},
            {fdf816d2-1ead-11d5-b975-0050bae0a95d,1,cccccccc-cccc-cccc-cccc-cccccccccccc}}"#;
        let document_text = r##"{1,
            {40,bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb,bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb,bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb,
             {0,{3,{1,0,22222222-2222-2222-2222-222222222222},"ДокументТест",{1,"ru","Документ тест"},"",0,0,00000000-0000-0000-0000-000000000000,0}},
             0,0,0,0,0},
            5,
            {21c53e09-8950-4b5e-a6a0-1054f1bbc274,1,
             {
               {2,
                {11,a,b,c,d,
                 {0,{3,{1,0,33333333-3333-3333-3333-333333333333},"Строки",{1,"ru","Строки"},"",0,0,00000000-0000-0000-0000-000000000000,0}},
                 0,{0},{0}},
                9},
               1,
               {888744e1-b616-11d4-9436-004095e12fc7,2,
                {
                 {2,
                  {3,{1,0,44444444-4444-4444-4444-444444444444},"Ссылка",{1,"ru","Ссылка"},"",0,0,00000000-0000-0000-0000-000000000000,0},
                  {"Pattern",{"#",aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa}}
                 },0
                },
                {
                 {2,
                  {3,{1,0,55555555-5555-5555-5555-555555555555},"Сумма",{1,"ru","Сумма"},"",0,0,00000000-0000-0000-0000-000000000000,0},
                  {"Pattern",{"N",10,1,0}}
                 },0
                }
               }
             }
            },
            {3daea016-69b7-4ed4-9453-127911372fe6,0},
            {4fe87c89-9ad4-43f6-9fdb-9dc83b3879c6,0},
            {fb880e93-47d7-4127-9357-a20e69c17545,1,cccccccc-cccc-cccc-cccc-cccccccccccc}}"##;
        let form_text = r#"{1,{0,{13,{3,{1,0,cccccccc-cccc-cccc-cccc-cccccccccccc},"ФормаСписка",{1,"ru","Форма списка"},"",0,0,00000000-0000-0000-0000-000000000000,0},0,1,{0}}},0}"#;
        let version_text = "{{216,0,{80327,0}}}";
        vec![
            ConfigFile {
                filename: "catalog".into(),
                value: parse_v8_json(catalog_text).unwrap(),
    has_config_name: true,
            },
            ConfigFile {
                filename: "document".into(),
                value: parse_v8_json(document_text).unwrap(),
    has_config_name: true,
            },
            ConfigFile {
                filename: "form".into(),
                value: parse_v8_json(form_text).unwrap(),
    has_config_name: true,
            },
            ConfigFile {
                filename: "version".into(),
                value: parse_v8_json(version_text).unwrap(),
    has_config_name: true,
            },
            ConfigFile {
                filename: "mapping.si".into(),
                value: parse_v8_json(mapping_text).unwrap(),
    has_config_name: true,
            },
        ]
    }

    #[test]
    fn builds_synthetic_configuration_from_metadata_files() {
        let files = sample_config_files();
        let mappings = parse_name_mapping("mapping.si", &files[4].value);
        let config = build_configuration_from_files(&files, &mappings, None).unwrap();
        // Catalog name comes from the metadata file; kind from the .si mapping.
        assert_eq!(config.name, "Конфигурация");
        assert_eq!(config.version, "80327");
        assert_eq!(config.objects.len(), 2);

        let catalog = config.object("ТоварыТест").unwrap();
        assert_eq!(catalog.kind, ObjectKind::Catalog);
        assert_eq!(catalog.synonym, "Товары тест");
        assert!(catalog.attributes.is_empty());
        assert_eq!(catalog.forms.len(), 1);
        assert_eq!(catalog.forms[0].name, "ФормаСписка");
        assert_eq!(catalog.forms[0].kind, FormKind::List);

        let document = config.object("ДокументТест").unwrap();
        assert_eq!(document.kind, ObjectKind::Document);
        assert_eq!(document.synonym, "Документ тест");
        assert_eq!(document.tabular_sections.len(), 1);
        let ts = &document.tabular_sections[0];
        assert_eq!(ts.name, "Строки");
        assert_eq!(ts.attributes.len(), 2);
        assert_eq!(
            ts.attribute("Ссылка").unwrap().ty,
            TypeDef::Ref {
                object: "ТоварыТест".into()
            }
        );
        assert_eq!(
            ts.attribute("Сумма").unwrap().ty,
            TypeDef::Number {
                length: 10,
                precision: 1
            }
        );
        assert_eq!(document.forms.len(), 1);
        assert_eq!(document.forms[0].name, "ФормаСписка");
    }

    #[test]
    fn register_collection_guids_assign_dimension_resource_and_attribute_roles() {
        // AccumulationRegister: collection GUIDs from real ZUP 3.1 CONFIG.
        let text = r##"{1,{40,bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb},5,
            {3daea016-69b7-4ed4-9453-127911372fe6,0},
            {99f328af-a77f-4572-a2d8-80ed20c81890,0},
            {b64d9a41-1642-11d6-a3c7-0050bae0a776,1,{2,{3,{1,0,11111111-1111-1111-1111-111111111111},"Сумма",{1,"ru","Сумма"},"",0,0,00000000-0000-0000-0000-000000000000,0},{"Pattern",{"N",15,2,0}}}},
            {b64d9a42-1642-11d6-a3c7-0050bae0a776,1,{2,{3,{1,0,22222222-2222-2222-2222-222222222222},"Сторно",{1,"ru","Сторно"},"",0,0,00000000-0000-0000-0000-000000000000,0},{"Pattern",{"B"}}}},
            {b64d9a43-1642-11d6-a3c7-0050bae0a776,1,{2,{3,{1,0,33333333-3333-3333-3333-333333333333},"Сотрудник",{1,"ru","Сотрудник"},"",0,0,00000000-0000-0000-0000-000000000000,0},{"Pattern",{"#",aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa}}}}}"##;
        let value = parse_v8_json(text).unwrap();
        let type_map: HashMap<String, String> = HashMap::new();
        let forms: HashMap<String, FormMeta> = HashMap::new();
        let (attrs, ts, _) = extract_object_contents(&value, &type_map, &forms);
        assert!(ts.is_empty());
        let by_name = |name: &str| attrs.iter().find(|a| a.name == name).unwrap();
        assert_eq!(by_name("Сумма").role, AttributeRole::Resource);
        assert_eq!(by_name("Сторно").role, AttributeRole::Attribute);
        assert_eq!(by_name("Сотрудник").role, AttributeRole::Dimension);
        // Information / calculation / accounting register GUID maps.
        assert_eq!(
            register_collection_role("13134202-f60b-11d5-a3c7-0050bae0a776"),
            Some(AttributeRole::Resource)
        );
        assert_eq!(
            register_collection_role("13134203-f60b-11d5-a3c7-0050bae0a776"),
            Some(AttributeRole::Dimension)
        );
        assert_eq!(
            register_collection_role("1b304502-2216-440b-960f-60decd04bb5d"),
            Some(AttributeRole::Attribute)
        );
        assert_eq!(
            register_collection_role("702b33ad-843e-41aa-8064-112cd38cc92c"),
            Some(AttributeRole::Resource)
        );
        assert_eq!(
            register_collection_role("b12fc850-8210-43c8-ae05-89567e698fbb"),
            Some(AttributeRole::Dimension)
        );
        assert_eq!(
            register_collection_role("35b63b9d-0adf-4625-a047-10ae874c19a3"),
            Some(AttributeRole::Dimension)
        );
        assert_eq!(
            register_collection_role("63405499-7491-4ce3-ac72-43433cbe4112"),
            Some(AttributeRole::Resource)
        );
        assert_eq!(
            register_collection_role("9d28ee33-9c7e-4a1b-8f13-50aa9b36607b"),
            Some(AttributeRole::Attribute)
        );
    }

    #[test]
    fn predefined_catalog_items_decode_names_and_masked_codes() {
        let text = r##"{2,106,7,
            {"#",ae135932-4f94-44df-92c1-c91f15a92848,{1,f150dc5c-585b-4005-ae4c-6af7b086877b}},
            {"B",0},
            {"#",ae135932-4f94-44df-92c1-c91f15a92848,{1,00000000-0000-0000-0000-000000000000}},
            {"S","Код2530"},
            {"S","ХХХ3"},
            {"S","Оплата труда в натуральной форме"},
            {"N",0},0}"##;
        let value = parse_v8_json(text).unwrap();
        let mut items = BTreeMap::new();
        collect_predefined_catalog_items(&value, &mut items);
        assert_eq!(items.get("Код2530").map(String::as_str), Some("ХХХ3"));
    }

    #[test]
    fn inflates_real_infobase_payloads_when_available() {
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = Cd1File::open(path).unwrap();

        let params_table = file.table("PARAMS").unwrap();
        let mut compressed_params = 0usize;
        for row in file
            .table_rows(params_table)
            .unwrap()
            .iter()
            .filter(|r| !r.is_empty())
        {
            let blob = file.value(params_table, row, "BINARYDATA").unwrap();
            let bytes = file.resolve_blob(params_table, &blob).unwrap().unwrap();
            if !bytes.starts_with(UTF8_BOM) {
                inflate_raw(&bytes).unwrap_or_else(|e| {
                    panic!("PARAMS blob did not inflate: {}", e);
                });
                compressed_params += 1;
            }
        }
        assert_eq!(compressed_params, 17, "expected 17 compressed PARAMS blobs");

        let config_table = file.table("CONFIG").unwrap();
        let mut config_blobs = 0usize;
        for row in file
            .table_rows(config_table)
            .unwrap()
            .iter()
            .filter(|r| !r.is_empty())
        {
            let blob = file.value(config_table, row, "BINARYDATA").unwrap();
            let bytes = file.resolve_blob(config_table, &blob).unwrap().unwrap();
            let inflated = inflate_raw(&bytes).unwrap_or_else(|e| {
                panic!("CONFIG blob did not inflate: {}", e);
            });
            let text = String::from_utf8(inflated).unwrap();
            parse_v8_json(&text).unwrap();
            config_blobs += 1;
        }
        assert_eq!(config_blobs, 16, "expected 16 CONFIG blobs");

        let info = inspect_database(&file).unwrap();
        assert!(info
            .db_names
            .iter()
            .any(|e| e.name == "Reference" && e.id == 53));
        assert!(info.name_mappings.iter().any(|m| {
            m.canonical_name == "Catalog.Номенклатура"
                && m.table_name == "Reference53"
                && m.table_id == 53
        }));
        assert!(info.name_mappings.iter().any(|m| {
            m.canonical_name == "Document.Заказы"
                && m.table_name == "Document56"
                && m.table_id == 56
        }));

        let config = load_configuration(&file).unwrap();
        let catalog = config.object("Номенклатура").unwrap();
        assert_eq!(catalog.kind, ObjectKind::Catalog);
        assert_eq!(catalog.forms.len(), 2);
        let document = config.object("Заказы").unwrap();
        assert_eq!(document.kind, ObjectKind::Document);
        let ts = document.tabular_section("Товары").unwrap();
        assert_eq!(ts.attributes.len(), 5);
        assert_eq!(
            ts.attribute("Номенклатура").unwrap().ty,
            TypeDef::Ref {
                object: "Номенклатура".into()
            }
        );
        assert_eq!(
            ts.attribute("Цена").unwrap().ty,
            TypeDef::Number {
                length: 10,
                precision: 1
            }
        );
    }

    fn sample_schema_field(name: &str, code: &str) -> SchemaField {
        SchemaField {
            name: name.into(),
            nullable: false,
            types: vec![SchemaType {
                code: code.into(),
                size_raw: 0,
                length: 0,
                precision: 0,
                ref_table: String::new(),
                ref_kind: 0,
            }],
            default_value: String::new(),
            extra: 0,
        }
    }

    fn sample_physical_table(name: &str, fields: &[&str]) -> Cd1Table {
        use crate::storage::cd1::{Cd1Field, FieldType};
        Cd1Table {
            name: name.into(),
            fields: fields
                .iter()
                .enumerate()
                .map(|(i, field)| Cd1Field {
                    name: (*field).into(),
                    ftype: FieldType::Binary,
                    null_exists: false,
                    length: 16,
                    precision: 0,
                    case_sensitive: true,
                    data_offset: i * 16,
                    data_length: 16,
                })
                .collect(),
            data_page: 0,
            blob_page: 0,
            index_page: 0,
            row_length: 0,
        }
    }

    #[test]
    fn resolves_synthetic_physical_columns_and_fld_mapping() {
        let table = sample_physical_table(
            "_Document56_VT57",
            &["_DOCUMENT56_IDRREF", "_LINENO58", "_FLD59RREF", "_FLD60"],
        );
        assert_eq!(
            resolve_physical_column(&table, &sample_schema_field("ID", "R")),
            None
        );
        assert_eq!(
            resolve_physical_column(&table, &sample_schema_field("Fld59", "R")),
            Some("_FLD59RREF".to_string())
        );
        assert_eq!(
            resolve_physical_column(&table, &sample_schema_field("Fld60", "N")),
            Some("_FLD60".to_string())
        );
        let schema_tbl = SchemaTable {
            name: "VT57".into(),
            kind: "I".into(),
            id: 0,
            owner: "Document56".into(),
            fields: vec![
                sample_schema_field("LineNo58", "N"),
                sample_schema_field("Fld59", "R"),
                sample_schema_field("Fld60", "N"),
            ],
            sub_tables: vec![],
            indexes: vec![],
            category: "S".into(),
            flags: 1,
        };
        let attrs = vec![
            Attribute {
                name: "Ссылка".into(),
                synonym: "Ссылка".into(),
                ty: TypeDef::Ref {
                    object: "Номенклатура".into(),
                },
                required: false,
                role: AttributeRole::Attribute,
            },
            Attribute {
                name: "Число".into(),
                synonym: "Число".into(),
                ty: TypeDef::Number {
                    length: 10,
                    precision: 1,
                },
                required: false,
                role: AttributeRole::Attribute,
            },
        ];
        let guids = vec![
            ConfigNamedGuid {
                name: "Ссылка".into(),
                guid: "guid-59".into(),
            },
            ConfigNamedGuid {
                name: "Число".into(),
                guid: "guid-60".into(),
            },
        ];
        let db_names = vec![
            DbNameEntry {
                guid: "guid-59".into(),
                name: "Fld".into(),
                id: 59,
            },
            DbNameEntry {
                guid: "guid-60".into(),
                name: "Fld".into(),
                id: 60,
            },
        ];
        let columns = map_custom_columns(
            &attrs,
            &guids,
            &schema_tbl,
            &table,
            &db_names,
            &["LineNo58"],
        )
        .unwrap();
        assert_eq!(columns.len(), 2);
        assert_eq!(columns[0].schema_field, "Fld59");
        assert_eq!(columns[0].physical_column, "_FLD59RREF");
        assert_eq!(columns[0].db_name_id, Some(59));
        assert!(columns[0].confirmed_by_guid);
        assert_eq!(columns[1].schema_field, "Fld60");
        assert_eq!(columns[1].physical_column, "_FLD60");
        assert!(columns[1].confirmed_by_guid);

        // Without GUID/DBNames matches, the documented positional fallback still
        // aligns attributes with Fld fields in schema order.
        let fallback = map_custom_columns(
            &attrs,
            &[],
            &schema_tbl,
            &table,
            &[],
            &["LineNo58"],
        )
        .unwrap();
        assert_eq!(fallback[0].schema_field, "Fld59");
        assert_eq!(fallback[1].schema_field, "Fld60");
        assert!(!fallback[0].confirmed_by_guid);
        assert!(!fallback[1].confirmed_by_guid);
    }

    #[test]
    fn derives_real_physical_mapping_when_available() {
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = Cd1File::open(path).unwrap();
        let config = load_configuration(&file).unwrap();
        let mapping = derive_physical_mapping(&file, &config).unwrap();

        let catalog = mapping.catalog("Номенклатура").unwrap();
        assert_eq!(catalog.schema_table, "Reference53");
        assert_eq!(catalog.physical_table, "_Reference53");
        assert_eq!(catalog.id_column, "_IDRREF");
        assert_eq!(catalog.code_column, "_CODE");
        assert_eq!(catalog.description_column, "_DESCRIPTION");
        assert_eq!(catalog.marked_column, "_MARKED");
        assert!(catalog.columns.is_empty());

        let document = mapping.document("Заказы").unwrap();
        assert_eq!(document.schema_table, "Document56");
        assert_eq!(document.physical_table, "_Document56");
        assert_eq!(document.id_column, "_IDRREF");
        assert_eq!(document.number_column, "_NUMBER");
        assert_eq!(document.date_column, "_DATE_TIME");
        assert_eq!(document.posted_column, "_POSTED");
        assert_eq!(document.marked_column, "_MARKED");
        assert!(document.columns.is_empty());

        assert_eq!(document.tabular_sections.len(), 1);
        let ts = &document.tabular_sections[0];
        assert_eq!(ts.name, "Товары");
        assert_eq!(ts.schema_table, "VT57");
        assert_eq!(ts.physical_table, "_Document56_VT57");
        assert_eq!(ts.document_id_column, "_DOCUMENT56_IDRREF");
        assert_eq!(ts.line_no_schema_field, "LineNo58");
        assert_eq!(ts.line_no_column, "_LINENO58");
        assert!(ts.confirmed_by_guid);
        let expected = [
            ("Номенклатура", "Fld59", "_FLD59RREF", 59),
            ("Цена", "Fld60", "_FLD60", 60),
            ("Количество", "Fld61", "_FLD61", 61),
            ("Скидка", "Fld62", "_FLD62", 62),
            ("Сумма", "Fld63", "_FLD63", 63),
        ];
        assert_eq!(ts.columns.len(), expected.len());
        for (i, (name, schema_field, physical, id)) in expected.iter().enumerate() {
            let col = &ts.columns[i];
            assert_eq!(col.attribute_name, *name);
            assert_eq!(col.schema_field, *schema_field);
            assert_eq!(col.physical_column, *physical);
            assert_eq!(col.db_name_id, Some(*id));
            assert!(col.confirmed_by_guid);
            assert!(col.attribute_guid.is_some());
        }
    }

    fn desc_v8(guid: &str, name: &str, syn: &str) -> String {
        format!(
            r#"{{2,{{1,0,{guid}}},"{name}",{{1,"ru","{syn}"}},"",0,0,00000000-0000-0000-0000-000000000000}}"#
        )
    }

    fn template_v8(guid: &str, name: &str, syn: &str) -> V8Value {
        parse_v8_json(&format!(r#"{{1,{{2,0,{}}},0}}"#, desc_v8(guid, name, syn))).unwrap()
    }

    fn functional_option_v8(guid: &str, name: &str, syn: &str, refs: &[&str]) -> V8Value {
        let refs_json = refs
            .iter()
            .map(|g| {
                format!(
                    r##"{{"#",3ea29ea5-66f6-4e3b-8595-d8940db766a2,{{0,{{"#",157fa490-4ce9-11d4-9415-008048da11f9,{{1,{g}}}}}}}}}"##
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        parse_v8_json(&format!(
            r#"{{1,{{2,{},"parent",{{0,{},{}}},1}},0}}"#,
            desc_v8(guid, name, syn),
            refs.len(),
            refs_json
        ))
        .unwrap()
    }

    #[test]
    fn metadata_refs_distinguish_functional_options_from_templates() {
        let template_guid = "bbbbbbbb-0000-0000-0000-000000000002";
        let option_guid = "cccccccc-0000-0000-0000-000000000003";
        let template = template_v8(
            template_guid,
            "ПФ_MXL_ПлатежноеТребование",
            "Платежное требование",
        );
        let option = functional_option_v8(
            option_guid,
            "ИспользоватьПлатежныеТребования",
            "Использовать платежные требования",
            &["aaaaaaaa-0000-0000-0000-000000000001"],
        );
        // Class 2 carries both templates and functional options: their header
        // shapes must not be confused in either direction.
        assert!(matches!(
            Class2Header::decode(&template),
            Some(Class2Header::Template(_))
        ));
        assert!(!matches!(
            Class2Header::decode(&template),
            Some(Class2Header::FunctionalOption(_))
        ));
        assert!(matches!(
            Class2Header::decode(&option),
            Some(Class2Header::FunctionalOption(_))
        ));
        assert!(!matches!(
            Class2Header::decode(&option),
            Some(Class2Header::Template(_))
        ));

        let files = vec![
            ConfigFile {
                filename: template_guid.into(),
                value: template,
                has_config_name: false,
            },
            ConfigFile {
                filename: option_guid.into(),
                value: option,
                has_config_name: false,
            },
        ];
        let (defs, refs) = parse_subsystems_impl(&files);
        assert!(defs.is_empty());
        let summary: Vec<(i64, &str, &str)> = refs
            .iter()
            .map(|r| (r.kind_code, r.name.as_str(), r.synonym.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    2,
                    "ИспользоватьПлатежныеТребования",
                    "Использовать платежные требования"
                ),
                (
                    METADATA_CLASS_TEMPLATE,
                    "ПФ_MXL_ПлатежноеТребование",
                    "Платежное требование"
                ),
            ]
        );
    }

    #[test]
    fn decodes_moxcel_template_resources_for_class2_templates() {
        let guid = "bbbbbbbb-0000-0000-0000-000000000002";
        let files = vec![ConfigFile {
            filename: guid.into(),
            value: template_v8(guid, "ПФ_MXL_Тест", "Тестовая печать"),
            has_config_name: false,
        }];
        let text = r#"{8,1,11,{0},0,1,2,1,0,0,1,0,{16,1,{1,1,{"ru","Заголовок [Дата]"}},0},0,{1,"Шапка",{1,{1,-1,0,-1,0,00000000-0000-0000-0000-000000000000},0}}}"#;
        let mut bytes = b"MOXCEL".to_vec();
        bytes.extend_from_slice(&[0, 8, 0, 1, 0, 11, 0]);
        bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        bytes.extend_from_slice(text.as_bytes());
        let mut entries = vec![crate::storage::dt::DtEntry {
            name: format!("{}.0", guid),
            data: crate::storage::deflate::encode(&bytes),
        }];
        let templates = decode_templates(&files, &mut entries);
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].name, "ПФ_MXL_Тест");
        let mxl = templates[0].template.as_ref().expect("decoded MXL");
        assert!(mxl.is_lazy());
        assert_eq!(mxl.decoded().rows.len(), 1);
        assert_eq!(mxl.area("Шапка").unwrap().row_start, 0);
        assert_eq!(mxl.parameters("Шапка"), vec!["Дата"]);
        // A non-MOXCEL plain-text payload is decoded as a text template.
        let mut entries = vec![crate::storage::dt::DtEntry {
            name: format!("{}.0", guid),
            data: crate::storage::deflate::encode(b"plain text resource"),
        }];
        let templates = decode_templates(&files, &mut entries);
        assert_eq!(templates.len(), 1);
        let text_template = templates[0].template.as_ref().expect("text template");
        assert_eq!(
            crate::meta::mxl::render_grid_text(
                &text_template.render_all(&crate::meta::mxl::MxlParams::new()),
                &crate::meta::mxl::MxlParams::new()
            ),
            "plain text resource"
        );
        // Arbitrary non-text binary payload still leaves template empty.
        let mut entries = vec![crate::storage::dt::DtEntry {
            name: format!("{}.0", guid),
            data: crate::storage::deflate::encode(&[0u8, 1, 2, 0xFF, 0xFE, 3]),
        }];
        let templates = decode_templates(&files, &mut entries);
        assert_eq!(templates.len(), 1);
        assert!(templates[0].template.is_none());
    }

    #[test]
    fn decodes_dcs_template_resources_prefix_documents_and_owner_link() {
        let template_guid = "eeeeeeee-0000-0000-0000-000000000002";
        let owner_guid = "aaaaaaaa-0000-0000-0000-00000000000e";
        let schema_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<SchemaFile xmlns="" xmlns:xs="http://www.w3.org/2001/XMLSchema">
  <dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema">
    <dataSet xsi:type="DataSetQuery" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
      <name>НаборДанных1</name>
      <query>ВЫБРАТЬ 1 КАК Поле</query>
    </dataSet>
    <settingsVariant><name>Основной</name><presentation>Основной</presentation></settingsVariant>
  </dataCompositionSchema>
</SchemaFile>"#;
        let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings">
  <selection><item xsi:type="SelectedItemField" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><field>Поле</field></item></selection>
</Settings>"#;
        let empty_placeholder = r#"<SchemaFile xmlns=""><dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema"/></SchemaFile>"#;

        // Real resource container: [u32 0][u32 N][N+1 u64 lengths][BOM docs]
        // plus the trailing empty placeholder document without a length.
        let mut container = Vec::new();
        container.extend_from_slice(&0u32.to_le_bytes());
        container.extend_from_slice(&1u32.to_le_bytes());
        for doc in [schema_xml, settings_xml] {
            container.extend_from_slice(&((3 + doc.len()) as u64).to_le_bytes());
        }
        for doc in [schema_xml, settings_xml, empty_placeholder] {
            container.extend_from_slice(UTF8_BOM);
            container.extend_from_slice(doc.as_bytes());
        }
        let files = vec![ConfigFile {
            filename: template_guid.into(),
            value: parse_v8_json(&format!(
                r#"{{1,{{2,6,{}}},0}}"#,
                desc_v8(
                    template_guid,
                    "ОсновнаяСхемаКомпоновкиДанных",
                    "Основная схема компоновки данных"
                )
            ))
            .unwrap(),
            has_config_name: false,
        }];
        let entries = vec![crate::storage::dt::DtEntry {
            name: format!("{}.0", template_guid),
            data: crate::storage::deflate::encode(&container),
        }];
        let templates = decode_dcs_templates(&files, &entries);
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].guid, template_guid);
        assert_eq!(templates[0].name, "ОсновнаяСхемаКомпоновкиДанных");
        assert_eq!(templates[0].schema_xml.as_deref(), Some(schema_xml));
        assert_eq!(templates[0].settings_xml, vec![settings_xml.to_string()]);

        // Ownership: the object's template collection references the DCS
        // template GUID; attach_dcs_templates links it to the object extras.
        let object = parse_v8_json(&format!(
            r#"{{1,{{16,{}}},0,{{3daea016-69b7-4ed4-9453-127911372fe6,1,{template_guid}}}}}"#,
            desc_v8(owner_guid, "ОтчетСКД", "Отчёт СКД")
        ))
        .unwrap();
        let objects = [ExtrasObject {
            guid: owner_guid,
            kind: ObjectKind::DataProcessor,
            value: &object,
        }];
        let guid_to_name =
            HashMap::from([(owner_guid.to_string(), "ОтчетСКД".to_string())]);
        let mut extras: HashMap<String, ObjectExtras> = HashMap::new();
        attach_dcs_templates(&mut extras, &objects, &guid_to_name, &templates);
        let owner = extras.get("ОтчетСКД").expect("owner extras");
        assert_eq!(owner.dcs_templates, templates);

        // Fallback payloads: BOM-separated XML documents and a single XML.
        let raw = [schema_xml, settings_xml].join("\u{feff}");
        assert_eq!(extract_dcs_xml_documents(raw.as_bytes()).len(), 2);
        let single = extract_dcs_xml_documents(schema_xml.as_bytes());
        assert_eq!(single, vec![schema_xml.to_string()]);
        assert!(extract_dcs_xml_documents(&[0u8, 1, 2, 3]).is_empty());
    }

    #[test]
    fn object_extras_decode_commands_templates_and_functional_options() {
        let cat_guid = "aaaaaaaa-0000-0000-0000-000000000001";
        let tmp_guid = "bbbbbbbb-0000-0000-0000-000000000002";
        let opt_guid = "cccccccc-0000-0000-0000-000000000003";
        let cmd_guid = "dddddddd-0000-0000-0000-000000000004";
        let command_section = format!(
            r#"{{4fe87c89-9ad4-43f6-9fdb-9dc83b3879c6,1,{{3,{{1,0,{cmd_guid}}},"КомандаОткрытияФормыСчетов",{{1,"ru","Правила определения счетов учета"}},"",0,0}}}}"#
        );
        let template_section = format!(
            r#"{{3daea016-69b7-4ed4-9453-127911372fe6,1,{tmp_guid}}}"#
        );
        let catalog = parse_v8_json(&format!(
            r#"{{1,{{56,{cat_guid}}},0,{command_section},{template_section}}}"#
        ))
        .unwrap();

        // Document command collection uses its own collection tag.
        let doc_guid = "aaaaaaaa-0000-0000-0000-000000000005";
        let doc_cmd_guid = "dddddddd-0000-0000-0000-000000000006";
        let doc_commands = format!(
            r#"{{1,{{40,{doc_guid}}},0,{{b544fc6a-2ba3-4885-8fb2-cb289fb6d65e,1,{{3,{{1,0,{doc_cmd_guid}}},"КомандаПечати",{{1,"ru","Печать документа"}},"",0,0}}}}}}"#
        );
        let document = parse_v8_json(&doc_commands).unwrap();
        assert_eq!(
            extract_object_commands(&document, &ObjectKind::Document),
            vec![MetaCommand {
                name: "КомандаПечати".into(),
                synonym: "Печать документа".into(),
            }]
        );

        let files = vec![
            ConfigFile {
                filename: tmp_guid.into(),
                value: template_v8(
                    tmp_guid,
                    "ПФ_MXL_ПлатежноеТребование",
                    "Платежное требование",
                ),
                has_config_name: false,
            },
            ConfigFile {
                filename: opt_guid.into(),
                value: functional_option_v8(
                    opt_guid,
                    "ИспользоватьПлатежныеТребования",
                    "Использовать платежные требования",
                    &[cat_guid],
                ),
                has_config_name: false,
            },
        ];
        let guid_to_name = HashMap::from([(cat_guid.to_string(), "ПлатежноеТребование".to_string())]);
        let objects = [ExtrasObject {
            guid: cat_guid,
            kind: ObjectKind::Catalog,
            value: &catalog,
        }];
        let extras = collect_object_extras(&files, &objects, &guid_to_name, &[]);
        let e = extras.get("ПлатежноеТребование").expect("catalog extras");
        assert_eq!(
            e.commands,
            vec![MetaCommand {
                name: "КомандаОткрытияФормыСчетов".into(),
                synonym: "Правила определения счетов учета".into(),
            }]
        );
        assert_eq!(
            e.templates,
            vec![MetaTemplate {
                guid: "bbbbbbbb-0000-0000-0000-000000000002".into(),
                name: "ПФ_MXL_ПлатежноеТребование".into(),
                synonym: "Платежное требование".into(),
            }]
        );
        assert_eq!(e.functional_options.len(), 1);
        assert_eq!(e.functional_options[0].guid, opt_guid);
        assert_eq!(e.functional_options[0].kind_code, 2);
        assert_eq!(
            e.functional_options[0].name,
            "ИспользоватьПлатежныеТребования"
        );
        assert_eq!(
            e.functional_options[0].synonym,
            "Использовать платежные требования"
        );
        // Objects absent from guid_to_name get no extras (unmodeled kinds).
        let empty = collect_object_extras(&files, &objects, &HashMap::new(), &[]);
        assert!(empty.is_empty());
    }


    fn ref_payload_guid(guid: &str) -> String {
        format!(
            r##"{{"#",157fa490-4ce9-11d4-9415-008048da11f9,{{1,{guid}}}}}"##
        )
    }

    #[test]
    fn object_extras_decode_catalog_document_register_links() {
        let cat_guid = "10000000-0000-0000-0000-000000000001";
        let owner_guid = "10000000-0000-0000-0000-000000000002";
        let base_guid = "10000000-0000-0000-0000-000000000003";
        let doc_guid = "10000000-0000-0000-0000-000000000004";
        let reg_guid = "10000000-0000-0000-0000-000000000005";
        let journal_guid = "10000000-0000-0000-0000-000000000006";
        let plan_guid = "10000000-0000-0000-0000-000000000007";
        let attr_guid = "10000000-0000-0000-0000-000000000008";
        let seq_guid = "10000000-0000-0000-0000-000000000009";
        let role_guid = "10000000-0000-0000-0000-00000000000a";
        let right_read = "20000000-0000-0000-0000-000000000001";
        let right_denied = "20000000-0000-0000-0000-000000000002";
        let right_update = "20000000-0000-0000-0000-000000000003";
        let rights_group = "30000000-0000-0000-0000-000000000001";
        let group_atom = "40000000-0000-0000-0000-000000000001";

        // A minimal class-56 file: header[9..] is unused here, header[0] is
        // the class code and header[1] the named descriptor.
        let simple_object_file = |code: i64, guid: &str, name: &str, syn: &str| -> V8Value {
            parse_v8_json(&format!(
                r#"{{1,{{{code},{}}},0}}"#,
                desc_v8(guid, name, syn)
            ))
            .unwrap()
        };
        let owner_file = ConfigFile {
            filename: owner_guid.into(),
            value: simple_object_file(56, owner_guid, "ВладелецТест", "Владелец тест"),
            has_config_name: false,
        };
        let base_file = ConfigFile {
            filename: base_guid.into(),
            value: simple_object_file(56, base_guid, "ОснованиеТест", "Основание тест"),
            has_config_name: false,
        };
        let reg_file = ConfigFile {
            filename: reg_guid.into(),
            value: simple_object_file(28, reg_guid, "РегистрТест", "Регистр тест"),
            has_config_name: false,
        };

        // Catalog: owners (12), based-on (32), hierarchy flag (37) and
        // input fields (42: -3, -2 and an attribute reference).
        let attr_desc = desc_v8(attr_guid, "Артикул", "Артикул товара");
        let mut cat_header = vec!["0".to_string(); 43];
        cat_header[0] = "56".into();
        cat_header[1] = desc_v8(cat_guid, "СправочникТест", "Справочник тест");
        cat_header[12] = format!(r#"{{0,1,{}}}"#, ref_payload_guid(owner_guid));
        cat_header[32] = format!(r#"{{0,1,{}}}"#, ref_payload_guid(base_guid));
        cat_header[37] = "1".into();
        cat_header[42] = format!(
            r##"{{1,{{0,3,{{"#",60ea359f-3a6e-48bb-8e71-d2a457572918,{{-3}}}},{{"#",60ea359f-3a6e-48bb-8e71-d2a457572918,{{-2}}}},{{"#",60ea359f-3a6e-48bb-8e71-d2a457572918,{{0,{attr_guid}}}}}}}}}"##
        );
        let cat_value = parse_v8_json(&format!(
            r#"{{1,{{{}}},0,{attr_desc}}}"#,
            cat_header.join(",")
        ))
        .unwrap();

        // Document: based-on (22), registers (24), input fields (29).
        let mut doc_header = vec!["0".to_string(); 30];
        doc_header[0] = "40".into();
        doc_header[1] = desc_v8(doc_guid, "ДокументТест", "Документ тест");
        doc_header[22] = format!(r#"{{0,1,{}}}"#, ref_payload_guid(base_guid));
        doc_header[24] = format!(r#"{{0,1,{}}}"#, ref_payload_guid(reg_guid));
        doc_header[29] = format!(
            r##"{{1,{{0,1,{{"#",60ea359f-3a6e-48bb-8e71-d2a457572918,{{-2}}}}}}}}"##
        );
        let doc_value = parse_v8_json(&format!(
            r#"{{1,{{{}}},0}}"#,
            doc_header.join(",")
        ))
        .unwrap();

        let cat_cfg = ConfigFile {
            filename: cat_guid.into(),
            value: cat_value,
            has_config_name: false,
        };
        let doc_cfg = ConfigFile {
            filename: doc_guid.into(),
            value: doc_value,
            has_config_name: false,
        };

        // Document journal (class 26): field 6 lists its documents.
        let journal_header = format!(
            r#"{{26,{},0,0,0,0,{{0,1,{}}}}}"#,
            desc_v8(journal_guid, "ЖурналТест", "Журнал тест"),
            ref_payload_guid(doc_guid)
        );
        let journal_value =
            parse_v8_json(&format!(r#"{{1,{journal_header},0}}"#)).unwrap();
        // Exchange plan (class 35): content collection lists included objects.
        let plan_header = format!("{{35,{}}}", desc_v8(plan_guid, "ПланОбменаТест", "План обмена тест"));
        let plan_content = format!(
            r##"{{52293f4b-f98c-43ea-a80f-41047ae7ab58,1,{{0,{{2,{{1,0,{attr_guid}}},"СправочникТест",{{1,"ru","Справочник тест"}},"",0,0}}}}}}"##
        );
        let plan_value =
            parse_v8_json(&format!(r#"{{1,{plan_header},0,{plan_content}}}"#)).unwrap();

        // Sequence (class 14 with the sequence header shape): header field 6
        // lists the documents belonging to it.
        let seq_header = format!(
            r#"{{14,{group_atom},{group_atom},{group_atom},{group_atom},{{2,{},{{Pattern,{{B}}}}}},{{0,1,{}}},0}}"#,
            desc_v8(seq_guid, "ПоследовательностьТест", "Последовательность тест"),
            ref_payload_guid(doc_guid)
        );
        let seq_value = parse_v8_json(&format!(r#"{{1,{seq_header},0}}"#)).unwrap();
        // Role metadata (class 6) plus its rights file `<role_guid>.0`.
        let role_value = simple_object_file(6, role_guid, "РольТест", "Роль тест");
        let rights_value = parse_v8_json(&format!(
            r#"{{10,{{1,{{{{1,{doc_guid},0,0}},{{0,{rights_group},1,{right_read},1,{right_denied},-1,{right_update},1}}}}}},{{0}},4294967295,1,0,4294967295}}"#
        ))
        .unwrap();
        let files = vec![
            cat_cfg,
            doc_cfg,
            owner_file,
            base_file,
            reg_file,
            ConfigFile {
                filename: journal_guid.into(),
                value: journal_value,
                has_config_name: false,
            },
            ConfigFile {
                filename: plan_guid.into(),
                value: plan_value,
                has_config_name: false,
            },
            ConfigFile {
                filename: seq_guid.into(),
                value: seq_value,
                has_config_name: false,
            },
            ConfigFile {
                filename: role_guid.into(),
                value: role_value,
                has_config_name: false,
            },
            ConfigFile {
                filename: format!("{role_guid}.0"),
                value: rights_value,
                has_config_name: false,
            },
        ];
        let guid_to_name = HashMap::from([
            (cat_guid.to_string(), "СправочникТест".to_string()),
            (doc_guid.to_string(), "ДокументТест".to_string()),
            (reg_guid.to_string(), "РегистрТест".to_string()),
        ]);
        let objects = [
            ExtrasObject {
                guid: cat_guid,
                kind: ObjectKind::Catalog,
                value: &files[0].value,
            },
            ExtrasObject {
                guid: doc_guid,
                kind: ObjectKind::Document,
                value: &files[1].value,
            },
        ];
        let extras = collect_object_extras(&files, &objects, &guid_to_name, &[]);

        let cat = extras.get("СправочникТест").expect("catalog extras");
        assert_eq!(cat.hierarchical, Some(true));
        assert_eq!(
            cat.owners,
            vec![MetadataRef {
                guid: owner_guid.into(),
                kind_code: 56,
                name: "ВладелецТест".into(),
                synonym: "Владелец тест".into(),
            }]
        );
        assert_eq!(
            cat.based_on,
            vec![MetadataRef {
                guid: base_guid.into(),
                kind_code: 56,
                name: "ОснованиеТест".into(),
                synonym: "Основание тест".into(),
            }]
        );
        assert_eq!(
            cat.input_fields,
            vec![
                InputFieldDef {
                    name: "Наименование".into(),
                    synonym: "Наименование".into(),
                },
                InputFieldDef {
                    name: "Код".into(),
                    synonym: "Код".into(),
                },
                InputFieldDef {
                    name: "Артикул".into(),
                    synonym: "Артикул товара".into(),
                },
            ]
        );
        assert_eq!(cat.exchange_plans.len(), 1);
        assert_eq!(cat.exchange_plans[0].name, "ПланОбменаТест");
        assert_eq!(cat.exchange_plans[0].kind_code, 35);

        let doc = extras.get("ДокументТест").expect("document extras");
        assert_eq!(doc.hierarchical, None);
        assert_eq!(
            doc.based_on,
            vec![MetadataRef {
                guid: base_guid.into(),
                kind_code: 56,
                name: "ОснованиеТест".into(),
                synonym: "Основание тест".into(),
            }]
        );
        assert_eq!(
            doc.registers,
            vec![MetadataRef {
                guid: reg_guid.into(),
                kind_code: 28,
                name: "РегистрТест".into(),
                synonym: "Регистр тест".into(),
            }]
        );
        assert_eq!(
            doc.input_fields,
            vec![InputFieldDef {
                name: "Номер".into(),
                synonym: "Номер".into(),
            }]
        );
        assert_eq!(doc.journals.len(), 1);
        assert_eq!(doc.journals[0].name, "ЖурналТест");
        assert_eq!(doc.journals[0].kind_code, 26);
        assert_eq!(doc.sequences.len(), 1);
        assert_eq!(doc.sequences[0].name, "ПоследовательностьТест");
        assert_eq!(doc.sequences[0].kind_code, 14);
        assert_eq!(
            doc.rights,
            vec![RoleRights {
                role_guid: role_guid.into(),
                role_name: "РольТест".into(),
                granted_rights: vec![right_read.into(), right_update.into()],
            }]
        );

        let reg = extras.get("РегистрТест").expect("register extras");
        assert_eq!(
            reg.registrars,
            vec![MetadataRef {
                guid: doc_guid.into(),
                kind_code: 40,
                name: "ДокументТест".into(),
                synonym: "Документ тест".into(),
            }]
        );
    }

    #[test]
    fn loader_uses_structural_header_decoders_and_tolerates_truncated_headers() {
        let cat_guid = "50000000-0000-0000-0000-000000000001";
        let owner_guid = "50000000-0000-0000-0000-000000000002";
        let owner_file = ConfigFile {
            filename: owner_guid.into(),
            value: parse_v8_json(&format!(
                r#"{{1,{{56,{}}},0}}"#,
                desc_v8(owner_guid, "ВладелецТест", "Владелец тест")
            ))
            .unwrap(),
            has_config_name: false,
        };
        let mut cat_header = vec!["0".to_string(); CatalogHeader::MIN_FIELDS];
        cat_header[0] = "56".into();
        cat_header[1] = desc_v8(cat_guid, "СправочникТест", "Справочник тест");
        cat_header[CatalogHeader::OWNERS_INDEX] =
            format!(r#"{{0,1,{}}}"#, ref_payload_guid(owner_guid));
        let cat_value = parse_v8_json(&format!(r#"{{1,{{{}}},0}}"#, cat_header.join(","))).unwrap();

        // The typed decoder and the loader's object extras agree.
        let typed = CatalogHeader::decode(&cat_value).expect("catalog header");
        let meta = HashMap::from([(
            owner_guid.to_string(),
            (56, "ВладелецТест".to_string(), "Владелец тест".to_string()),
        )]);
        let typed_owners = typed.owners(&meta);
        assert_eq!(typed_owners.len(), 1);
        let files = vec![
            owner_file,
            ConfigFile {
                filename: cat_guid.into(),
                value: cat_value,
                has_config_name: false,
            },
        ];
        let guid_to_name =
            HashMap::from([(cat_guid.to_string(), "СправочникТест".to_string())]);
        let objects = [ExtrasObject {
            guid: cat_guid,
            kind: ObjectKind::Catalog,
            value: &files[1].value,
        }];
        let extras = collect_object_extras(&files, &objects, &guid_to_name, &[]);
        let cat = extras.get("СправочникТест").expect("catalog extras");
        assert_eq!(cat.owners, typed_owners);

        // Truncated headers are rejected by the typed decoders and skipped by
        // the loader without panicking or attaching partial extras.
        let short_cat = parse_v8_json(r#"{1,{56,0},0}"#).unwrap();
        assert!(matches!(
            CatalogHeader::decode(&short_cat),
            Err(crate::meta::config_headers::HeaderError::HeaderTooShort { .. })
        ));
        let short_doc = parse_v8_json(r#"{1,{40,0},0}"#).unwrap();
        assert!(matches!(
            DocumentHeader::decode(&short_doc),
            Err(crate::meta::config_headers::HeaderError::HeaderTooShort { .. })
        ));
        let short_seq = parse_v8_json(r#"{1,{14,0,0,0,0},0}"#).unwrap();
        assert!(matches!(
            SequenceHeader::decode(&short_seq),
            Err(crate::meta::config_headers::HeaderError::HeaderTooShort { .. })
        ));
        let short_files = vec![ConfigFile {
            filename: cat_guid.into(),
            value: short_cat,
            has_config_name: false,
        }];
        let short_objects = [ExtrasObject {
            guid: cat_guid,
            kind: ObjectKind::Catalog,
            value: &short_files[0].value,
        }];
        assert!(collect_object_extras(&short_files, &short_objects, &guid_to_name, &[]).is_empty());
    }

    #[test]
    fn role_rights_rls_is_mapped_to_object_extras_by_guid_and_role_name() {
        let doc_guid = "10000000-0000-0000-0000-000000000004";
        let role_guid = "10000000-0000-0000-0000-00000000000a";
        let rights_group = "30000000-0000-0000-0000-000000000001";
        let right_read = "20000000-0000-0000-0000-000000000001";
        let rls_read = "1c87578f-9e09-4ec0-a991-5629c87b1588";
        let expiration = "ГДЕ Автор = &ТекущийПользователь";

        let doc_value = parse_v8_json(&format!(
            r#"{{1,{{40,{}}},0}}"#,
            desc_v8(doc_guid, "ДокументТест", "Документ тест")
        ))
        .unwrap();
        let role_value = parse_v8_json(&format!(
            r#"{{1,{{6,{}}},0}}"#,
            desc_v8(role_guid, "РольТест", "Роль тест")
        ))
        .unwrap();
        let rights_value = parse_v8_json(&format!(
            r#"{{10,{{1,{{{{1,{doc_guid},0,0}},{{1,2,{rights_group},1,{right_read},1,2,{{ {rls_read},{{1,{{1,"{expiration}",0}}}} }},{{ {rls_read},{{1,{{1,"{expiration}",0}}}} }} }}}}}},{{0}},4294967295,1,0,4294967295}}"#
        ))
        .unwrap();
        // Another role whose RLS targets an object absent from the model.
        let other_role_guid = "10000000-0000-0000-0000-00000000000b";
        let other_role_value = parse_v8_json(&format!(
            r#"{{1,{{6,{}}},0}}"#,
            desc_v8(other_role_guid, "ДругаяРоль", "Другая роль")
        ))
        .unwrap();
        let unknown_guid = "99999999-9999-9999-9999-999999999999";
        let unknown_rights = parse_v8_json(&format!(
            r#"{{10,{{1,{{{{1,{unknown_guid},0,0}},{{1,2,{rights_group},1,{right_read},1,1,{{ {rls_read},{{1,{{1,"ГДЕ ЛОЖЬ",0}}}} }}}}}}}},{{0}},4294967295,1,0,4294967295}}"#
        ))
        .unwrap();

        let files = vec![
            ConfigFile {
                filename: doc_guid.into(),
                value: doc_value,
                has_config_name: false,
            },
            ConfigFile {
                filename: role_guid.into(),
                value: role_value,
                has_config_name: false,
            },
            ConfigFile {
                filename: format!("{role_guid}.0"),
                value: rights_value,
                has_config_name: false,
            },
            ConfigFile {
                filename: other_role_guid.into(),
                value: other_role_value,
                has_config_name: false,
            },
            ConfigFile {
                filename: format!("{other_role_guid}.0"),
                value: unknown_rights,
                has_config_name: false,
            },
        ];
        let guid_to_name = HashMap::from([(doc_guid.to_string(), "ДокументТест".to_string())]);
        let objects = [ExtrasObject {
            guid: doc_guid,
            kind: ObjectKind::Document,
            value: &files[0].value,
        }];
        let extras = collect_object_extras(&files, &objects, &guid_to_name, &[]);
        let doc = extras.get("ДокументТест").expect("document extras");
        assert_eq!(
            doc.rights
                .iter()
                .map(|r| (r.role_name.as_str(), r.granted_rights.len()))
                .collect::<Vec<_>>(),
            vec![("РольТест", 1)]
        );
        assert_eq!(
            doc.row_restrictions
                .get("РольТест")
                .cloned()
                .unwrap_or_default(),
            vec![expiration.to_string()]
        );
        // The unknown object is ignored and no synthetic extras entry appears.
        assert_eq!(extras.len(), 1);
        assert!(extras.values().all(|e| !e.row_restrictions.contains_key("ДругаяРоль")));
    }

    fn v8_quoted(text: &str) -> String {
        format!("\"{}\"", text.replace('"', "\"\""))
    }

    fn role_rights_value_with_templates(
        doc_guid: &str,
        rights_group: &str,
        right_read: &str,
        rls_read: &str,
        expression: &str,
        templates: &[(&str, &str)],
    ) -> V8Value {
        let templates_json = if templates.is_empty() {
            "{0}".to_string()
        } else {
            let items: Vec<String> = templates
                .iter()
                .map(|(signature, body)| {
                    format!("{{{},{}}}", v8_quoted(signature), v8_quoted(body))
                })
                .collect();
            format!("{{{},{}}}", templates.len(), items.join(","))
        };
        let text = format!(
            r#"{{10,{{1,{{{{1,{doc_guid},0,0}},{{1,2,{rights_group},1,{right_read},1,1,{{ {rls_read},{{1,{{1,{expr},0}}}} }} }}}}}},{tpls},4294967295,1,0,4294967295}}"#,
            doc_guid = doc_guid,
            rights_group = rights_group,
            right_read = right_read,
            rls_read = rls_read,
            expr = v8_quoted(expression),
            tpls = templates_json,
        );
        parse_v8_json(&text).unwrap_or_else(|e| panic!("bad fixture: {}\n{}", e, text))
    }

    fn role_metadata_file(guid: &str, name: &str, synonym: &str) -> ConfigFile {
        let value = parse_v8_json(&format!(
            r#"{{1,{{6,{}}},0}}"#,
            desc_v8(guid, name, synonym)
        ))
        .unwrap();
        ConfigFile {
            filename: guid.into(),
            value,
            has_config_name: false,
        }
    }

    #[test]
    fn w26_10_configuration_extracts_role_rls_templates_with_role_association_and_conflict_rule() {
        use crate::meta::rights::RlsTemplate;
        let doc_guid = "10000000-0000-0000-0000-000000000004";
        let role_a_guid = "10000000-0000-0000-0000-00000000000a";
        let role_b_guid = "10000000-0000-0000-0000-00000000000b";
        let rights_group = "30000000-0000-0000-0000-000000000001";
        let right_read = "20000000-0000-0000-0000-000000000001";
        let rls_read = "1c87578f-9e09-4ec0-a991-5629c87b1588";
        let doc_value =
            parse_v8_json(&format!(r#"{{1,{{40,{}}},0}}"#, desc_v8(doc_guid, "ДокументТест", "Документ тест")))
                .unwrap();
        let expression = "#ДляОбъекта(\"Наименование\")";
        let role_a_rights = role_rights_value_with_templates(
            doc_guid,
            rights_group,
            right_read,
            rls_read,
            expression,
            &[
                (
                    "ДляОбъекта(ПолеОбъекта)",
                    "ГДЕ #ПолеОбъекта = &ТекущийПользователь",
                ),
                ("ПоЗначениям", "ГДЕ Наименование = &Значение"),
            ],
        );
        // Same-named template with a DIFFERENT body: ambiguous across roles.
        // Same-named template with the SAME body: duplicate, not ambiguous.
        let role_b_rights = role_rights_value_with_templates(
            doc_guid,
            rights_group,
            right_read,
            rls_read,
            expression,
            &[
                ("ДляОбъекта(ПолеОбъекта)", "ГДЕ ЛОЖЬ"),
                ("ПоЗначениям", "ГДЕ Наименование = &Значение"),
                ("ОбщийШаблон", "ГДЕ Истина"),
            ],
        );
        let files = vec![
            ConfigFile {
                filename: "doc".into(),
                value: doc_value,
                has_config_name: false,
            },
            role_metadata_file(role_a_guid, "РольА", "Роль А"),
            role_metadata_file(role_b_guid, "РольБ", "Роль Б"),
            ConfigFile {
                filename: format!("{role_a_guid}.0"),
                value: role_a_rights,
                has_config_name: false,
            },
            ConfigFile {
                filename: format!("{role_b_guid}.0"),
                value: role_b_rights,
                has_config_name: false,
            },
        ];
        let config = build_configuration_from_files(&files, &[], None).unwrap();
        // Template declarations are preserved with the declaring role.
        let declarations = config.rls_templates();
        assert_eq!(declarations.len(), 5);
        let found: Vec<(&str, &str, &str)> = declarations
            .iter()
            .map(|t| (t.role_name.as_str(), t.name.as_str(), t.body.as_str()))
            .collect();
        assert!(found.contains(&("РольА", "ДляОбъекта", "ГДЕ #ПолеОбъекта = &ТекущийПользователь")));
        assert!(found.contains(&("РольА", "ПоЗначениям", "ГДЕ Наименование = &Значение")));
        assert!(found.contains(&("РольБ", "ДляОбъекта", "ГДЕ ЛОЖЬ")));
        assert!(found.contains(&("РольБ", "ПоЗначениям", "ГДЕ Наименование = &Значение")));
        assert!(found.contains(&("РольБ", "ОбщийШаблон", "ГДЕ Истина")));
        let a = declarations
            .iter()
            .find(|t| t.role_guid == role_a_guid && t.name == "ДляОбъекта")
            .unwrap();
        assert_eq!(a.signature, "ДляОбъекта(ПолеОбъекта)");
        assert_eq!(a.params, vec!["ПолеОбъекта".to_string()]);

        // Effective templates follow the W26-4 conflict rule: the ambiguous
        // `ДляОбъекта` is dropped (fail-closed), identical duplicates stay.
        let mut effective = config.effective_rls_templates();
        effective.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(
            effective,
            vec![
                RlsTemplate::new("ОбщийШаблон", Vec::new(), "ГДЕ Истина"),
                RlsTemplate::new(
                    "ПоЗначениям",
                    Vec::new(),
                    "ГДЕ Наименование = &Значение"
                ),
            ]
        );

        // Db::new/from_configuration copy the effective templates automatically.
        let db = crate::core::Db::new(config.clone());
        assert_eq!(db.rls_templates(), effective.as_slice());
        let plain = crate::core::Db::from_configuration(config);
        assert_eq!(plain.rls_templates(), effective.as_slice());
    }

    #[test]
    fn w26_10_loaded_configuration_templates_work_in_db_new_row_allowed_and_query() {
        use crate::meta::rights::User;
        use std::collections::BTreeMap;
        let catalog_guid = "11111111-1111-1111-1111-111111111111";
        let role_guid = "10000000-0000-0000-0000-00000000000a";
        let rights_group = "30000000-0000-0000-0000-000000000001";
        let right_read = "20000000-0000-0000-0000-000000000001";
        let rls_read = "1c87578f-9e09-4ec0-a991-5629c87b1588";
        let mut files = sample_config_files();
        let mappings = parse_name_mapping("mapping.si", &files[4].value);
        files.push(role_metadata_file(role_guid, "РольОграничений", "Роль ограничений"));
        files.push(ConfigFile {
            filename: format!("{role_guid}.0"),
            value: role_rights_value_with_templates(
                catalog_guid,
                rights_group,
                right_read,
                rls_read,
                "#ДляОбъекта(\"Наименование\")",
                &[(
                    "ДляОбъекта(ПолеОбъекта)",
                    "ГДЕ #ПолеОбъекта = &ТекущийПользователь",
                )],
            ),
            has_config_name: false,
        });
        let config = build_configuration_from_files(&files, &mappings, None).unwrap();
        assert_eq!(config.rls_templates().len(), 1);
        assert_eq!(config.rls_templates()[0].role_name, "РольОграничений");
        assert_eq!(config.rls_templates()[0].name, "ДляОбъекта");

        // No manual set_rls_templates: Db::new picks them up from Configuration.
        let mut db = crate::core::Db::new(config);
        assert_eq!(db.rls_templates().len(), 1);
        assert_eq!(db.rls_templates()[0].name, "ДляОбъекта");
        db.create_catalog_item("ТоварыТест", "001", "Иванов").unwrap();
        db.create_catalog_item("ТоварыТест", "002", "Петров").unwrap();
        db.rights_mut()
            .add_user(User::new("Иванов").with_role("РольОграничений"))
            .unwrap();
        db.authenticate("Иванов").unwrap();

        let mut row = BTreeMap::new();
        row.insert("наименование".to_string(), crate::core::Value::String("Иванов".into()));
        assert!(db.row_allowed("ТоварыТест", &row));
        row.insert("наименование".to_string(), crate::core::Value::String("Петров".into()));
        assert!(!db.row_allowed("ТоварыТест", &row));

        let result = crate::query::execute(
            &db,
            "ВЫБРАТЬ Наименование ИЗ Справочник.ТоварыТест",
            &BTreeMap::new(),
        )
        .unwrap();
        let names: Vec<String> = result
            .rows
            .iter()
            .map(|r| match r.first() {
                Some(crate::core::Value::String(s)) => s.clone(),
                other => panic!("unexpected name value: {:?}", other),
            })
            .collect();
        assert_eq!(names, vec!["Иванов".to_string()]);
    }

    fn w26_10_real_base_summary(path: &std::path::Path, tag: &str) {
        if !path.exists() {
            println!("w26-10 real base [{}]: {} not present, skipped", tag, path.display());
            return;
        }
        let started = std::time::Instant::now();
        let file = Cd1File::open(path).expect("open base");
        let config = load_configuration(&file).expect("load configuration");
        let load_seconds = started.elapsed().as_secs_f64();
        let declarations = config.rls_templates();
        let effective = config.effective_rls_templates();
        let db = crate::core::Db::new(config.clone());
        assert_eq!(
            db.rls_templates(),
            effective.as_slice(),
            "{}: Db::new must auto-register the configuration templates",
            tag
        );
        let mut rows: Vec<(&str, &str)> = Vec::new();
        let mut distinct_expressions: std::collections::BTreeSet<&str> =
            std::collections::BTreeSet::new();
        for (object, extras) in &config.object_extras {
            for expressions in extras.row_restrictions.values() {
                for expression in expressions {
                    rows.push((object.as_str(), expression.as_str()));
                    distinct_expressions.insert(expression.as_str());
                }
            }
        }
        let count_parseable = |params: &BTreeMap<String, crate::core::Value>,
                               templates: &[crate::meta::rights::RlsTemplate]|
         -> usize {
            rows.iter()
                .filter(|(object, expression)| {
                    let context =
                        crate::meta::rights::RlsExpansionContext::with_table_name(object);
                    crate::meta::rights::CompiledRestriction::parse_with_context_names(
                        expression, params, templates, &context,
                    )
                    .is_ok()
                })
                .count()
        };
        let empty = BTreeMap::new();
        let parseable_before = count_parseable(&empty, &[]);
        let parseable_after = count_parseable(&empty, &effective);
        let mut scenario = BTreeMap::new();
        scenario.insert(
            "ограничениедоступанауровнезаписейуниверсально".to_string(),
            crate::core::Value::Bool(false),
        );
        scenario.insert(
            "ограничениедоступанауровнезаписейвключено".to_string(),
            crate::core::Value::Bool(false),
        );
        let scenario_before = count_parseable(&scenario, &[]);
        let scenario_after = count_parseable(&scenario, &effective);
        let roles: std::collections::BTreeSet<&str> = declarations
            .iter()
            .map(|t| t.role_name.as_str())
            .collect();
        println!(
            "w26-10 real base [{}]: load={:.2}s templates_declared={} ({} distinct roles) effective_templates={} ({:?}) restriction_rows={} distinct_expressions={} empty_params_parseable_without_templates={} empty_params_parseable_with_templates={} scenario_params_parseable_without_templates={} scenario_params_parseable_with_templates={} db_templates={}",
            tag,
            load_seconds,
            declarations.len(),
            roles.len(),
            effective.len(),
            effective.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            rows.len(),
            distinct_expressions.len(),
            parseable_before,
            parseable_after,
            scenario_before,
            scenario_after,
            db.rls_templates().len()
        );
    }

    #[test]
    fn w26_10_real_base_role_rls_templates_guarded() {
        if std::env::var("REMOVE1C_REAL_BASE_TEST").ok().as_deref() != Some("1") {
            return;
        }
        // READ-ONLY real bases; AccBase is ~1.1 GB and takes minutes.
        w26_10_real_base_summary(
            std::path::Path::new(r"C:\Users\victor\Documents\AccBase\1Cv8.1CD"),
            "AccBase",
        );
        w26_10_real_base_summary(
            std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD"),
            "InfoBaseClone",
        );
    }

    #[test]
    fn w28_1_real_config_common_module_sources_guarded() {
        if std::env::var("REMOVE1C_REAL_BASE_TEST").ok().as_deref() != Some("1") {
            return;
        }
        fn find_file(dir: &Path, name: &str) -> Option<std::path::PathBuf> {
            let entries = std::fs::read_dir(dir).ok()?;
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    if entry.file_name().to_string_lossy().eq_ignore_ascii_case(name) {
                        return Some(path);
                    }
                } else if path.is_dir() {
                    if let Some(found) = find_file(&path, name) {
                        return Some(found);
                    }
                }
            }
            None
        }
        let config_dir = std::env::var("REMOVE1C_REAL_CONFIG_DIR").unwrap_or_else(|_| {
            r"C:\Users\victor\Desktop\Projects\1c\configs".to_string()
        });
        for (label, file_name) in [
            ("UAT", "UATProf_2.2.31.1.cf"),
            ("ZUP", "HRM_3_1_40_24_cf.cf"),
            ("UPP", "Enterprise_1_3_290_1_cf.cf"),
        ] {
            let Some(path) = find_file(Path::new(&config_dir), file_name) else {
                println!("W28-1 REAL {}: skipped ({} not found)", label, file_name);
                continue;
            };
            let started = std::time::Instant::now();
            let config = load_configuration_from_cf(&path).expect("load real cf");
            let total = config.common_modules.len();
            let empty: Vec<&CommonModule> = config
                .common_modules
                .iter()
                .filter(|m| m.module.trim().is_empty())
                .collect();
            let mut cf = CfFile::open(&path).expect("open real cf");
            let (mut compiled_image_only, mut empty_text_only, mut missing_resource, mut decodable_but_empty) =
                (0usize, 0usize, 0usize, 0usize);
            for module in &empty {
                let guid = config
                    .metadata_refs
                    .iter()
                    .find(|r| r.kind_code == 12 && r.name.eq_ignore_ascii_case(&module.name))
                    .map(|r| r.guid.to_ascii_lowercase());
                let Some(guid) = guid else {
                    missing_resource += 1;
                    continue;
                };
                let entry_name = format!("{guid}.0");
                let Some(index) = cf
                    .entries()
                    .iter()
                    .position(|e| e.name.eq_ignore_ascii_case(&entry_name))
                else {
                    missing_resource += 1;
                    continue;
                };
                let raw = cf.read_entry_at(index).expect("read module resource");
                let decoded = decode_config_resource(&raw);
                let mut has_source = false;
                let mut has_image = false;
                if decoded.starts_with(&MODULE_CONTAINER_MAGIC) {
                    for (name, chunk) in module_container_named_payloads(&decoded).unwrap_or_default() {
                        if name.eq_ignore_ascii_case("image") {
                            has_image = true;
                        }
                        if let Ok(text) = std::str::from_utf8(&chunk) {
                            let trimmed = text.trim_start_matches('\u{feff}').trim_start();
                            if !trimmed.is_empty() && is_module_start(trimmed) {
                                has_source = true;
                            }
                        }
                    }
                } else if module_text_from_decoded(&decoded).is_some() {
                    has_source = true;
                }
                if has_source {
                    decodable_but_empty += 1;
                } else if has_image {
                    compiled_image_only += 1;
                } else {
                    empty_text_only += 1;
                }
            }
            println!(
                "W28-1 REAL {}: total={} non_empty={} empty={} compiled_image_only={} empty_text_only={} missing_resource={} decodable_but_empty={} load={:.1}s",
                label,
                total,
                total - empty.len(),
                empty.len(),
                compiled_image_only,
                empty_text_only,
                missing_resource,
                decodable_but_empty,
                started.elapsed().as_secs_f64()
            );
            assert!(total > 0, "{}: no common modules loaded", label);
            assert_eq!(
                decodable_but_empty, 0,
                "{}: loader left decodable BSL module resources empty",
                label
            );
        }
    }

    fn print_config_summary(tag: &str, config: &Configuration) {
        use std::collections::BTreeMap;
        let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
        let mut forms = 0usize;
        let mut form_modules = 0usize;
        let mut with_module = 0usize;
        for object in &config.objects {
            let name = match object.kind {
                ObjectKind::Catalog => "Catalog",
                ObjectKind::Document => "Document",
                ObjectKind::DocumentJournal => "DocumentJournal",
                ObjectKind::BusinessProcess => "BusinessProcess",
                ObjectKind::Task => "Task",
                ObjectKind::Enumeration => "Enumeration",
                ObjectKind::AccumulationRegister => "AccumulationRegister",
                ObjectKind::InformationRegister => "InformationRegister",
                ObjectKind::Report => "Report",
                ObjectKind::DataProcessor => "DataProcessor",
                ObjectKind::Constant => "Constant",
                ObjectKind::ChartOfAccounts => "ChartOfAccounts",
                ObjectKind::ChartOfCharacteristicTypes => "ChartOfCharacteristicTypes",
                ObjectKind::ChartOfCalculationTypes => "ChartOfCalculationTypes",
                ObjectKind::AccountingRegister => "AccountingRegister",
                ObjectKind::CalculationRegister => "CalculationRegister",
                ObjectKind::ExchangePlan => "ExchangePlan",
                ObjectKind::FilterCriterion => "FilterCriterion",
                ObjectKind::Sequence => "Sequence",
                ObjectKind::ExternalDataSource => "ExternalDataSource",
            };
            *counts.entry(name).or_default() += 1;
            forms += object.forms.len();
            form_modules += object.forms.iter().filter(|f| !f.module.is_empty()).count();
            if !object.module.is_empty() {
                with_module += 1;
            }
        }
        let layouts = config
            .objects
            .iter()
            .flat_map(|o| o.forms.iter())
            .filter(|f| f.layout.is_some())
            .count();
        let seq_pairs: usize = config
            .object_extras
            .values()
            .map(|e| e.sequences.len())
            .sum();
        let rights_objs = config
            .object_extras
            .values()
            .filter(|e| !e.rights.is_empty())
            .count();
        let rights_pairs: usize = config
            .object_extras
            .values()
            .map(|e| e.rights.len())
            .sum();
        let rights_total: usize = config
            .object_extras
            .values()
            .flat_map(|e| e.rights.iter())
            .map(|r| r.granted_rights.len())
            .sum();
        let in_panel = config.subsystem_defs.iter().filter(|s| s.in_panel).count();
        let top_subs = config
            .subsystem_defs
            .iter()
            .filter(|s| s.parent.is_none())
            .count();
        println!(
            "{}: name={:?} syn={:?} ver={:?} objects={} kinds={:?} forms={} layouts={} form_mod={} obj_with_mod={} subs={} subs_list={} in_panel={} top_subs={} refs={} extras={} seq_pairs={} rights_objs={} rights_pairs={} rights_total={}",
            tag,
            config.name,
            config.synonym,
            config.version,
            config.objects.len(),
            counts,
            forms,
            layouts,
            form_modules,
            with_module,
            config.subsystem_defs.len(),
            config.subsystems.len(),
            in_panel,
            top_subs,
            config.metadata_refs.len(),
            config.object_extras.len(),
            seq_pairs,
            rights_objs,
            rights_pairs,
            rights_total
        );
    }

    fn cf_test_header_data(name: &str) -> Vec<u8> {
        let mut out = vec![0u8; 20];
        for unit in name.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&[0, 0, 0, 0]);
        out
    }

    fn cf_test_new_block(logical: u64, chunk: u64, next: u64) -> [u8; 55] {
        let text = format!("\r\n{:016X} {:016X} {:016X} \r\n", logical, chunk, next);
        assert_eq!(text.len(), 55);
        let mut out = [0u8; 55];
        out.copy_from_slice(text.as_bytes());
        out
    }

    /// Minimal 64-bit `.cf` container builder for synthetic loader tests.
    fn build_test_cf(items: &[(&str, &[u8])]) -> Vec<u8> {
        use crate::storage::cf::{NEW_CHAIN_END, NEW_MAGIC};
        let chunk_size = 0x10000usize;
        let page = 512usize;
        let mut out = Vec::new();
        out.extend_from_slice(&NEW_MAGIC.to_le_bytes());
        out.extend_from_slice(&(page as u32).to_le_bytes());
        out.extend_from_slice(&(items.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(out.len(), 20);
        let toc_len = items.len() * 24;
        let toc_blocks = if toc_len == 0 {
            1
        } else {
            (toc_len + chunk_size - 1) / chunk_size
        };
        let toc_first_rel = out.len() as u64;
        let toc_block_span = 55 + chunk_size;
        let toc_region_start = out.len();
        out.resize(out.len() + toc_blocks * toc_block_span, 0);
        let mut records = Vec::with_capacity(items.len());
        for (name, payload) in items {
            let header = cf_test_header_data(name);
            let hrel = out.len() as u64;
            out.extend_from_slice(&cf_test_new_block(
                header.len() as u64,
                header.len() as u64,
                NEW_CHAIN_END,
            ));
            out.extend_from_slice(&header);
            let compressed = crate::storage::deflate::encode(payload);
            assert!(compressed.len() <= chunk_size);
            let drel = out.len() as u64;
            let physical = compressed.len().max(page);
            out.extend_from_slice(&cf_test_new_block(
                compressed.len() as u64,
                physical as u64,
                NEW_CHAIN_END,
            ));
            out.extend_from_slice(&compressed);
            out.resize(out.len() + (physical - compressed.len()), 0);
            records.push((hrel, drel));
        }
        let mut toc = vec![0u8; toc_len];
        for (i, (hrel, drel)) in records.iter().enumerate() {
            toc[i * 24..i * 24 + 8].copy_from_slice(&hrel.to_le_bytes());
            toc[i * 24 + 8..i * 24 + 16].copy_from_slice(&drel.to_le_bytes());
            toc[i * 24 + 16..i * 24 + 24].copy_from_slice(&NEW_CHAIN_END.to_le_bytes());
        }
        for b in 0..toc_blocks {
            let next = if b + 1 < toc_blocks {
                toc_first_rel + ((b + 1) * toc_block_span) as u64
            } else {
                NEW_CHAIN_END
            };
            let logical = if b == 0 { toc_len as u64 } else { 0 };
            let hdr = cf_test_new_block(logical, chunk_size as u64, next);
            let start = toc_region_start + b * toc_block_span;
            out[start..start + 55].copy_from_slice(&hdr);
            let chunk_start = b * chunk_size;
            let chunk_end = (chunk_start + chunk_size).min(toc_len);
            if chunk_start < chunk_end {
                let len = chunk_end - chunk_start;
                out[start + 55..start + 55 + len]
                    .copy_from_slice(&toc[chunk_start..chunk_end]);
            }
        }
        out
    }

    fn test_temp_cf_path(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "remove1c_{}_{}_{}.cf",
            tag,
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn cf_loader_reads_synthetic_configuration() {
        let cfg_guid = "11111111-1111-1111-1111-111111111111";
        let desc_guid = "22222222-2222-2222-2222-222222222222";
        let type_guid = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let catalog_guid = "33333333-3333-3333-3333-333333333333";
        let root = format!(
            r#"{{2,{{{cfg_guid}}},7,{{3,{{1,0,{desc_guid}}},"ТестКонфигурация",{{1,"ru","Тест конфигурация"}},"",0,0,00000000-0000-0000-0000-000000000000,0}}}}"#
        );
        let version = "{{216,0,{80327,0}}}".to_string();
        let versions = "{1,0}".to_string();
        let catalog = r#"{1,{56,CODE_TYPE,CODE_TYPE,CODE_TYPE,{0,{1,{0,0,CAT_GUID},"ТестСправочник",{1,"ru","Тест справочник"},"",0,0,00000000-0000-0000-0000-000000000000,0}},0,0,0,0,0},0,0}"#
            .replace("CODE_TYPE", type_guid)
            .replace("CAT_GUID", catalog_guid);
        let module = format!(
            "\u{feff}Процедура Тест()\r\n\tВозврат;\r\nКонецПроцедуры"
        );
        let module_name = format!("{catalog_guid}.0");
        let help_name = format!("{catalog_guid}.1");
        let items: Vec<(&str, &[u8])> = vec![
            ("root", root.as_bytes()),
            ("version", version.as_bytes()),
            ("versions", versions.as_bytes()),
            (catalog_guid, catalog.as_bytes()),
            (&module_name, module.as_bytes()),
            (&help_name, b"ignored help payload"),
        ];
        let bytes = build_test_cf(&items);
        let path = test_temp_cf_path("synthetic");
        std::fs::write(&path, &bytes).expect("write synthetic .cf");
        let entries = load_cf_entries(&path).expect("load_cf_entries");
        assert_eq!(entries.len(), items.len());
        let names: Vec<&str> = entries.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, vec!["root", "version", "versions", catalog_guid, module_name.as_str(), help_name.as_str()]);
        let catalog_raw = &entries[3].1;
        assert_eq!(
            crate::storage::cf::inflate_entry(catalog_raw, 1 << 20).unwrap(),
            catalog.as_bytes()
        );
        let config = load_configuration_from_cf(&path).expect("load synthetic .cf");
        assert_eq!(config.name, "ТестКонфигурация");
        assert_eq!(config.synonym, "Тест конфигурация");
        assert_eq!(config.version, "80327");
        assert_eq!(config.objects.len(), 1);
        // The loader exposes metadata reference-type GUIDs on the Configuration.
        assert_eq!(
            config.resolve_form_type_guid(type_guid),
            Some("ТестСправочник")
        );
        assert_eq!(
            config.resolve_form_type_guid(&format!("#{}", type_guid.to_ascii_uppercase())),
            Some("ТестСправочник")
        );
        assert!(config
            .form_type_guids()
            .map(|m| m.get(type_guid).map(String::as_str))
            .unwrap_or(None)
            == Some("ТестСправочник"));
        let object = config.object("ТестСправочник").expect("catalog object");
        assert_eq!(object.kind, ObjectKind::Catalog);
        assert_eq!(object.synonym, "Тест справочник");
        assert_eq!(object.module, module.trim_start_matches('\u{feff}'));
        // The alias returns the same configuration metadata.
        let plans = load_cf_plans(&path).expect("load_cf_plans");
        assert_eq!(plans.version, "80327");
        assert_eq!(plans.objects.len(), 1);
        let _ = std::fs::remove_file(&path);

        // A bootstrap-only container (root/version/versions only) gives a clear
        // error instead of silently returning an empty configuration.
        let bootstrap_items: Vec<(&str, &[u8])> = vec![
            ("root", root.as_bytes()),
            ("version", version.as_bytes()),
            ("versions", versions.as_bytes()),
        ];
        let bootstrap = build_test_cf(&bootstrap_items);
        let bootstrap_path = test_temp_cf_path("bootstrap");
        std::fs::write(&bootstrap_path, &bootstrap).unwrap();
        let err = load_configuration_from_cf(&bootstrap_path).expect_err("bootstrap-only must fail");
        assert!(err.contains("bootstrap"), "unexpected error: {}", err);
        let _ = std::fs::remove_file(&bootstrap_path);
    }

    #[test]
    fn dt_loader_keeps_form_type_guid_map_for_layout_resolution() {
        let cfg_guid = "11111111-1111-1111-1111-111111111111";
        let desc_guid = "22222222-2222-2222-2222-222222222222";
        let type_guid = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let catalog_guid = "33333333-3333-3333-3333-333333333333";
        let root = format!(
            r#"{{2,{{{cfg_guid}}},7,{{3,{{1,0,{desc_guid}}},"ТестDT",{{1,"ru","Тест DT"}},"",0,0,00000000-0000-0000-0000-000000000000,0}}}}"#
        );
        let version = "{{216,0,{80327,0}}}".to_string();
        let versions = "{1,0}".to_string();
        let catalog = r#"{1,{56,CODE_TYPE,CODE_TYPE,CODE_TYPE,{0,{1,{0,0,CAT_GUID},"ТестСправочникDT",{1,"ru","Тест справочник DT"},"",0,0,00000000-0000-0000-0000-000000000000,0}},0,0,0,0,0},0,0}"#
            .replace("CODE_TYPE", type_guid)
            .replace("CAT_GUID", catalog_guid);
        let items: Vec<(&str, &[u8])> = vec![
            ("root", root.as_bytes()),
            ("version", version.as_bytes()),
            ("versions", versions.as_bytes()),
            (catalog_guid, catalog.as_bytes()),
        ];
        let entries: Vec<crate::storage::dt::DtEntry> = items
            .iter()
            .map(|(name, bytes)| crate::storage::dt::DtEntry {
                name: (*name).to_string(),
                data: crate::storage::deflate::encode(bytes),
            })
            .collect();
        let mut document = crate::storage::dt::DtDocument::new();
        document.set_folder("Config", entries);
        let bytes = document.to_bytes();
        let config = load_configuration_from_dt(bytes.as_slice()).expect("load synthetic .dt");
        assert_eq!(config.name, "ТестDT");
        assert_eq!(config.objects.len(), 1);
        assert_eq!(
            config
                .form_type_guids()
                .and_then(|map| map.get(type_guid))
                .map(String::as_str),
            Some("ТестСправочникDT")
        );
        assert_eq!(
            config.resolve_form_type_guid(&format!("#{}", type_guid.to_ascii_uppercase())),
            Some("ТестСправочникDT")
        );
    }

    /// Guarded real-base check: the `.dt` loader exposes the same metadata
    /// type-GUID resolution coverage as the `.cf` loader on UAT.
    #[test]
    fn guarded_uat_dt_cf_form_type_guid_coverage() {
        if std::env::var("REMOVE1C_REAL_BASE_TEST").ok().as_deref() != Some("1") {
            return;
        }
        fn find_file(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
            let entries = std::fs::read_dir(dir).ok()?;
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    if entry.file_name().to_string_lossy().eq_ignore_ascii_case(name) {
                        return Some(path);
                    }
                } else if path.is_dir() {
                    if let Some(found) = find_file(&path, name) {
                        return Some(found);
                    }
                }
            }
            None
        }
        let root = std::env::var("REMOVE1C_REAL_CONFIG_DIR").unwrap_or_else(|_| {
            r"C:\Users\victor\Desktop\Projects\1c\configs".to_string()
        });
        let Some(cf_path) = find_file(std::path::Path::new(&root), "UATProf_2.2.31.1.cf") else {
            return;
        };
        let dt_path = std::env::var("UATPRO_DT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| cf_path.with_file_name("UATProf_2.2.31.1_new_unlock.dt"));
        if !dt_path.exists() {
            return;
        }
        fn coverage(config: &Configuration) -> (usize, usize) {
            let mut total = 0usize;
            let mut resolved = 0usize;
            let mut check = |hint: &Option<String>| {
                let Some(hint) = hint else { return };
                if !hint
                    .split('|')
                    .any(|part| part.trim().starts_with('#'))
                {
                    return;
                }
                total += 1;
                let ty = crate::meta::FormType::from_hint_with_resolver(hint, |guid| {
                    config.resolve_form_type_guid(guid).map(str::to_string)
                });
                if ty.unresolved_guid().is_none() {
                    resolved += 1;
                }
            };
            for obj in &config.objects {
                for form in &obj.forms {
                    if let Some(layout) = form.layout.as_ref() {
                        for attr in &layout.attributes {
                            check(&attr.ty_hint);
                        }
                        for param in &layout.parameters {
                            check(&param.ty_hint);
                        }
                    }
                }
            }
            (total, resolved)
        }
        let cf = load_configuration_from_cf(&cf_path).expect("load UAT .cf");
        let cf_map_len = cf.form_type_guids().map(HashMap::len).unwrap_or(0);
        let (cf_total, cf_resolved) = coverage(&cf);
        let mut file = std::fs::File::open(&dt_path).expect("open UAT .dt");
        let plans = load_dt_plans(&mut file).expect("load UAT .dt");
        let dt = plans.config;
        let dt_map_len = dt.form_type_guids().map(HashMap::len).unwrap_or(0);
        let (dt_total, dt_resolved) = coverage(&dt);
        eprintln!(
            "REAL_TYPE_GUIDS cf_map={} dt_map={} cf_hints={} cf_resolved={} dt_hints={} dt_resolved={}",
            cf_map_len, dt_map_len, cf_total, cf_resolved, dt_total, dt_resolved
        );
        assert!(cf_map_len > 0 && dt_map_len > 0);
        assert_eq!(dt_map_len, cf_map_len);
        assert!(dt_total > 0 && cf_total > 0);
        assert!(dt_resolved * 10 >= dt_total * 9, "dt {}/{}", dt_resolved, dt_total);
        assert!(cf_resolved * 10 >= cf_total * 9, "cf {}/{}", cf_resolved, cf_total);
        assert!(dt_resolved + 5 >= cf_resolved);
    }

    #[test]
    fn cf_loader_reports_errors_for_empty_and_garbage_files() {
        let empty_path = test_temp_cf_path("empty");
        std::fs::write(&empty_path, b"").unwrap();
        let err = load_configuration_from_cf(&empty_path).expect_err("empty .cf must fail");
        assert!(err.contains("CF"), "unexpected error: {}", err);
        let err = load_cf_entries(&empty_path).expect_err("empty .cf entries must fail");
        assert!(err.contains("CF"), "unexpected error: {}", err);
        let _ = std::fs::remove_file(&empty_path);

        let garbage_path = test_temp_cf_path("garbage");
        std::fs::write(&garbage_path, b"not a cf file at all").unwrap();
        let err = load_configuration_from_cf(&garbage_path).expect_err("garbage .cf must fail");
        assert!(err.contains("CF"), "unexpected error: {}", err);
        let _ = std::fs::remove_file(&garbage_path);
        let missing = test_temp_cf_path("missing");
        let err = load_configuration_from_cf(&missing).expect_err("missing .cf must fail");
        assert!(err.contains("CF"), "unexpected error: {}", err);
    }

    #[test]
    fn class14_filter_criterion_uat_shape_is_not_a_constant() {
        let desc = desc_v8(
            "18bf6916-83cc-41e5-a35b-1489450ae632",
            "СвязанныеДокументы",
            "Связанные документы",
        );
        let g = "40000000-0000-0000-0000-000000000001";
        let r = "11111111-1111-1111-1111-111111111111";
        // Real UAT shape: h[1] is a GUID atom and h[5][1] is the descriptor
        // directly with a reference-typed pattern list.
        let filter_text = r##"{1,{14,G,G,G,G,{2,DESC,{Pattern,{"#",R},{"#",R}}},{0,0,0,0,0}},0,0,0}"##
            .replace("G", g)
            .replace("DESC", &desc)
            .replace("R", r);
        let filter = parse_v8_json(&filter_text).unwrap();
        assert!(is_filter_criterion_header(&filter));
        assert_eq!(
            object_kind_from_header(&filter, Some(14)),
            Some(ObjectKind::FilterCriterion)
        );
        // Legacy sequence shape (boolean pattern) is a Sequence, not a
        // Constant; old class-14 Constants keep a descriptor in h[1].
        let sequence_text = r##"{1,{14,G,G,G,G,{2,DESC,{Pattern,{B}}},{0,1,{"#",G}}},0,0}"##
            .replace("G", g)
            .replace("DESC", &desc);
        let sequence = parse_v8_json(&sequence_text).unwrap();
        assert!(!is_filter_criterion_header(&sequence));
        assert_eq!(
            object_kind_from_header(&sequence, Some(14)),
            Some(ObjectKind::Sequence)
        );
        let constant_text = r#"{1,{14,DESC,0,0,0,0},0,0}"#.replace("DESC", &desc);
        let constant = parse_v8_json(&constant_text).unwrap();
        assert_eq!(object_kind_from_header(&constant, Some(14)), Some(ObjectKind::Constant));
    }

    #[test]
    fn header_type_guid_aliases_resolve_enumeration_and_task_references() {
        // Enumeration reference type GUID lives in header[1], task in header[5].
        let enum_guid = "10000000-0000-0000-0000-000000000001";
        let enum_type = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
        let task_guid = "10000000-0000-0000-0000-000000000002";
        let task_type = "cccccccc-cccc-cccc-cccc-cccccccccccc";
        let catalog_guid = "10000000-0000-0000-0000-000000000003";
        let catalog_type = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let attr_guid = "10000000-0000-0000-0000-000000000004";
        let cat_attr_guid = "10000000-0000-0000-0000-000000000005";
        let enum_desc = desc_v8(enum_guid, "Статусы", "Статусы");
        let task_desc = desc_v8(task_guid, "ЗадачаТест", "Задача тест");
        let catalog_desc = desc_v8(catalog_guid, "Товары", "Товары");
        let enum_text = r#"{1,{20,ENUM_TYPE,0,DESC},0,0}"#.replace("ENUM_TYPE", enum_type).replace("DESC", &enum_desc);
        let enum_file = parse_v8_json(&enum_text).unwrap();
        let task_text = r#"{1,{33,0,0,0,0,TASK_TYPE,DESC},0,0}"#
            .replace("TASK_TYPE", task_type)
            .replace("DESC", &task_desc);
        let task_file = parse_v8_json(&task_text).unwrap();
        let catalog_text = r##"{1,{56,CAT_TYPE,CAT_TYPE,CAT_TYPE,CAT_DESC,0,0,0,0,0},5,{"c",2,{2,STATUS_DESC,{"Pattern",{"#",ENUM_TYPE}}},{2,TASK_DESC,{"Pattern",{"#",TASK_TYPE}}}}}"##
            .replace("CAT_TYPE", catalog_type)
            .replace("ENUM_TYPE", enum_type)
            .replace("TASK_TYPE", task_type)
            .replace("CAT_DESC", &catalog_desc)
            .replace("STATUS_DESC", &desc_v8(attr_guid, "Статус", "Статус"))
            .replace("TASK_DESC", &desc_v8(cat_attr_guid, "Задача", "Задача"));
        let catalog_file = parse_v8_json(&catalog_text).unwrap();
        let files = vec![
            ConfigFile { filename: enum_guid.into(), value: enum_file, has_config_name: false },
            ConfigFile { filename: task_guid.into(), value: task_file, has_config_name: false },
            ConfigFile { filename: catalog_guid.into(), value: catalog_file, has_config_name: false },
        ];
        let config = build_configuration_from_files(&files, &[], None).unwrap();
        let catalog = config.object("Товары").expect("catalog");
        assert_eq!(
            catalog.attribute("Статус").unwrap().ty,
            TypeDef::Ref { object: "Статусы".into() }
        );
        assert_eq!(
            catalog.attribute("Задача").unwrap().ty,
            TypeDef::Ref { object: "ЗадачаТест".into() }
        );
        // The same metadata type-GUID map is exposed for form layout hints.
        assert_eq!(config.resolve_form_type_guid(enum_type), Some("Статусы"));
        assert_eq!(config.resolve_form_type_guid(task_type), Some("ЗадачаТест"));
        assert_eq!(config.resolve_form_type_guid(catalog_type), Some("Товары"));
        assert_eq!(
            config.resolve_form_type_guid(&format!("#{}", enum_type.to_ascii_uppercase())),
            Some("Статусы")
        );
    }

    #[test]
    #[ignore = "loads the 263 MB UATProf .cf and prints summary/timing"]
    fn loads_real_uatprof_cf() {
        let path = std::env::var("UATPRO_CF").unwrap_or_else(|_| {
            r"C:\Users\victor\Desktop\Projects\1с\configs\Конфигурация 1СУправление автотранспортом Проф, редакция 2.2, версия 2.2.31.1 от 27.12.2024\UATProf_2.2.31.1.cf".to_string()
        });
        let started = std::time::Instant::now();
        let config = load_configuration_from_cf(std::path::Path::new(&path)).expect("load UAT .cf");
        println!("UAT cf load time: {:.2}s", started.elapsed().as_secs_f64());
        print_config_summary("UAT cf", &config);
        assert_eq!(config.name, "УправлениеАвтотранспортомПроф");
        assert_eq!(config.synonym, "Управление автотранспортом Проф, редакция 2.2");
        assert_eq!(config.version, "80317");
        // 2207 metadata objects + 5 ExternalDataSource (class 11, not in .si).
        assert_eq!(config.objects.len(), 2212);
        assert_eq!(config.objects_of_kind(&ObjectKind::Catalog).count(), 280);
        assert_eq!(config.objects_of_kind(&ObjectKind::Document).count(), 123);
        assert_eq!(config.objects_of_kind(&ObjectKind::Enumeration).count(), 434);
        assert_eq!(config.objects_of_kind(&ObjectKind::InformationRegister).count(), 463);
        assert_eq!(config.objects_of_kind(&ObjectKind::AccumulationRegister).count(), 51);
        assert_eq!(config.objects_of_kind(&ObjectKind::Constant).count(), 420);
        assert_eq!(config.objects_of_kind(&ObjectKind::DocumentJournal).count(), 7);
        assert_eq!(config.objects_of_kind(&ObjectKind::BusinessProcess).count(), 2);
        assert_eq!(config.objects_of_kind(&ObjectKind::Task).count(), 2);
        assert_eq!(config.objects_of_kind(&ObjectKind::Report).count(), 216);
        assert_eq!(config.objects_of_kind(&ObjectKind::DataProcessor).count(), 185);
        assert_eq!(config.objects_of_kind(&ObjectKind::ChartOfAccounts).count(), 1);
        assert_eq!(
            config
                .objects_of_kind(&ObjectKind::ChartOfCharacteristicTypes)
                .count(),
            9
        );
        assert_eq!(
            config
                .objects_of_kind(&ObjectKind::ChartOfCalculationTypes)
                .count(),
            2
        );
        assert_eq!(config.objects_of_kind(&ObjectKind::CalculationRegister).count(), 3);
        assert_eq!(config.objects_of_kind(&ObjectKind::ExchangePlan).count(), 5);
        assert_eq!(config.objects_of_kind(&ObjectKind::FilterCriterion).count(), 3);
        assert_eq!(config.objects_of_kind(&ObjectKind::Sequence).count(), 1);
        assert_eq!(config.objects_of_kind(&ObjectKind::ExternalDataSource).count(), 5);
        assert_eq!(config.objects_of_kind(&ObjectKind::AccountingRegister).count(), 0);
        assert_eq!(
            config.object("уатРегламентированный").unwrap().synonym,
            "Регламентированный план счетов"
        );
        assert_eq!(
            config
                .object("Терминалы")
                .map(|o| o.kind.clone()),
            Some(ObjectKind::ExternalDataSource)
        );
        let forms: usize = config.objects.iter().map(|o| o.forms.len()).sum();
        assert_eq!(forms, 2023);
        assert_eq!(
            config
                .objects
                .iter()
                .flat_map(|o| o.forms.iter())
                .filter(|f| f.layout.is_some())
                .count(),
            2023
        );
        assert_eq!(
            config
                .objects
                .iter()
                .flat_map(|o| o.forms.iter())
                .filter(|f| !f.module.is_empty())
                .count(),
            1819
        );
        assert_eq!(
            config.objects.iter().filter(|o| !o.module.is_empty()).count(),
            986
        );
        assert_eq!(config.subsystem_defs.len(), 274);
        assert_eq!(config.subsystems.len(), 18);
        assert_eq!(config.metadata_refs.len(), 10211);
        // Objects with any decoded extras, including role RLS-only extras
        // (the configuration-level role template entry is not an object).
        let object_extras_count = config
            .object_extras
            .keys()
            .filter(|key| !key.starts_with('$'))
            .count();
        assert_eq!(object_extras_count, 1756);
        let rights_objs = config.object_extras.values().filter(|e| !e.rights.is_empty()).count();
        let rights_pairs: usize = config.object_extras.values().map(|e| e.rights.len()).sum();
        let rights_total: usize = config
            .object_extras
            .values()
            .flat_map(|e| e.rights.iter())
            .map(|r| r.granted_rights.len())
            .sum();
        assert_eq!(rights_objs, 1557);
        assert_eq!(rights_pairs, 6213);
        assert_eq!(rights_total, 19944);
        // Row-level security decoded from the 160 role resources with RLS:
        // 266 objects, 160 roles, 1722 role/object restriction rows.
        let rls_objects = config
            .object_extras
            .values()
            .filter(|e| !e.row_restrictions.is_empty())
            .count();
        assert_eq!(rls_objects, 266);
        let mut rls_roles: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        let mut rls_rows = 0usize;
        for (role, expressions) in config
            .object_extras
            .values()
            .flat_map(|e| e.row_restrictions.iter())
        {
            rls_roles.insert(role.as_str());
            rls_rows += expressions.len();
        }
        assert_eq!(rls_roles.len(), 160);
        assert_eq!(rls_rows, 1722);
        let seq_pairs: usize = config.object_extras.values().map(|e| e.sequences.len()).sum();
        assert_eq!(seq_pairs, 4);
    }

    fn debug_hash<T: std::fmt::Debug>(value: &T) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        format!("{:?}", value).hash(&mut hasher);
        hasher.finish()
    }

    #[derive(Debug, PartialEq, Eq)]
    struct ObjFp {
        name: String,
        synonym: String,
        kind: String,
        attr_count: usize,
        attr_hash: u64,
        ts_count: usize,
        ts_hash: u64,
        forms_hash: u64,
        module_len: usize,
        module_hash: u64,
        posting: bool,
        number_length: u32,
        number_auto: bool,
        periodic: bool,
    }

    #[derive(Debug, PartialEq)]
    struct ConfigFp {
        name: String,
        synonym: String,
        version: String,
        objects: Vec<ObjFp>,
        subsystems: Vec<String>,
        subsystem_defs: Vec<Subsystem>,
        metadata_refs: Vec<MetadataRef>,
        object_extras: HashMap<String, ObjectExtras>,
        common_modules: Vec<CommonModule>,
    }

    fn fingerprint_config(config: Configuration) -> ConfigFp {
        let mut objects: Vec<ObjFp> = config
            .objects
            .into_iter()
            .map(|o| ObjFp {
                name: o.name,
                synonym: o.synonym,
                kind: format!("{:?}", o.kind),
                attr_count: o.attributes.len(),
                attr_hash: debug_hash(&o.attributes),
                ts_count: o.tabular_sections.len(),
                ts_hash: debug_hash(&o.tabular_sections),
                forms_hash: debug_hash(&o.forms),
                module_len: o.module.len(),
                module_hash: debug_hash(&o.module),
                posting: o.posting,
                number_length: o.number_length,
                number_auto: o.number_auto,
                periodic: o.periodic,
            })
            .collect();
        objects.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.kind.cmp(&b.kind)));
        ConfigFp {
            name: config.name,
            synonym: config.synonym,
            version: config.version,
            objects,
            subsystems: config.subsystems,
            subsystem_defs: config.subsystem_defs,
            metadata_refs: config.metadata_refs,
            object_extras: config.object_extras,
            common_modules: config.common_modules,
        }
    }

    #[test]
    #[ignore = "compares UATProf .cf against the .dt reference (heavy: loads .cf then .dt)"]
    fn compares_real_uatprof_cf_with_dt() {
        let cf_path = std::env::var("UATPRO_CF").unwrap_or_else(|_| {
            r"C:\Users\victor\Desktop\Projects\1с\configs\Конфигурация 1СУправление автотранспортом Проф, редакция 2.2, версия 2.2.31.1 от 27.12.2024\UATProf_2.2.31.1.cf".to_string()
        });
        let cf_path = std::path::Path::new(&cf_path);
        let dt_path = std::env::var("UATPRO_DT").map(std::path::PathBuf::from).unwrap_or_else(|_| {
            cf_path.with_file_name("UATProf_2.2.31.1_new_unlock.dt")
        });
        let started = std::time::Instant::now();
        let cf_cfg = load_configuration_from_cf(cf_path).expect("load UAT .cf");
        println!("cf load: {:.2}s", started.elapsed().as_secs_f64());
        let cf_fp = fingerprint_config(cf_cfg);
        let started = std::time::Instant::now();
        let mut file = std::fs::File::open(&dt_path).expect("open UAT .dt");
        let plans = load_dt_plans(&mut file).expect("load UAT .dt");
        println!("dt load: {:.2}s", started.elapsed().as_secs_f64());
        let dt_fp = fingerprint_config(plans.config);

        let mut diffs = 0usize;
        let mut schema_diffs = 0usize;
        if cf_fp.name != dt_fp.name {
            println!("name: cf={:?} dt={:?}", cf_fp.name, dt_fp.name);
            diffs += 1;
        }
        if cf_fp.synonym != dt_fp.synonym {
            println!("synonym: cf={:?} dt={:?}", cf_fp.synonym, dt_fp.synonym);
            diffs += 1;
        }
        if cf_fp.version != dt_fp.version {
            println!("version: cf={:?} dt={:?}", cf_fp.version, dt_fp.version);
            diffs += 1;
        }
        if cf_fp.objects.len() != dt_fp.objects.len() {
            println!("object count: cf={} dt={}", cf_fp.objects.len(), dt_fp.objects.len());
            diffs += 1;
        }
        let cf_by_key: HashMap<(&str, &str), &ObjFp> = cf_fp
            .objects
            .iter()
            .map(|o| ((o.name.as_str(), o.kind.as_str()), o))
            .collect();
        let dt_by_key: HashMap<(&str, &str), &ObjFp> = dt_fp
            .objects
            .iter()
            .map(|o| ((o.name.as_str(), o.kind.as_str()), o))
            .collect();
        for (key, o) in &cf_by_key {
            match dt_by_key.get(key) {
                None => {
                    println!("only in cf: {} ({})", o.name, o.kind);
                    diffs += 1;
                }
                Some(d) => {
                    let mut fields = Vec::new();
                    if o.synonym != d.synonym { fields.push("synonym"); }
                    if o.attr_count != d.attr_count || o.attr_hash != d.attr_hash { fields.push("attrs"); }
                    if o.ts_count != d.ts_count || o.ts_hash != d.ts_hash { fields.push("ts"); }
                    if o.forms_hash != d.forms_hash { fields.push("forms"); }
                    if o.module_hash != d.module_hash || o.module_len != d.module_len { fields.push("module"); }
                    if o.posting != d.posting { fields.push("posting"); }
                    if o.number_auto != d.number_auto { fields.push("number_auto"); }
                    if o.number_length != d.number_length { fields.push("number_length"); }
                    if o.periodic != d.periodic { fields.push("periodic"); }
                    if !fields.is_empty() {
                        let only_schema = fields.iter().all(|f| *f == "number_length" || *f == "periodic");
                        if only_schema {
                            schema_diffs += 1;
                        } else {
                            println!("object {} ({}): differs in {:?}", o.name, o.kind, fields);
                            diffs += 1;
                        }
                    }
                }
            }
        }
        for key in dt_by_key.keys() {
            if !cf_by_key.contains_key(key) {
                println!("only in dt: {} ({})", key.0, key.1);
                diffs += 1;
            }
        }
        if cf_fp.subsystems != dt_fp.subsystems {
            println!("subsystems list differs");
            diffs += 1;
        }
        if cf_fp.subsystem_defs != dt_fp.subsystem_defs {
            println!(
                "subsystem_defs differ: cf={} dt={}",
                cf_fp.subsystem_defs.len(),
                dt_fp.subsystem_defs.len()
            );
            diffs += 1;
        }
        if cf_fp.metadata_refs != dt_fp.metadata_refs {
            println!(
                "metadata_refs differ: cf={} dt={}",
                cf_fp.metadata_refs.len(),
                dt_fp.metadata_refs.len()
            );
            diffs += 1;
        }
        if cf_fp.common_modules != dt_fp.common_modules {
            println!(
                "common_modules differ: cf={} dt={}",
                cf_fp.common_modules.len(),
                dt_fp.common_modules.len()
            );
            diffs += 1;
        }
        if cf_fp.object_extras != dt_fp.object_extras {
            let mut names: Vec<&String> = cf_fp
                .object_extras
                .keys()
                .chain(dt_fp.object_extras.keys())
                .collect();
            names.sort();
            names.dedup();
            for name in names {
                let a = cf_fp.object_extras.get(name);
                let b = dt_fp.object_extras.get(name);
                if a != b {
                    println!("extras differ for {}", name);
                    diffs += 1;
                }
            }
        }
        println!(
            "UAT .cf vs .dt: non-schema diffs={}, schema-only object diffs={} (number_length/periodic need DBSchema)",
            diffs, schema_diffs
        );
        assert_eq!(diffs, 0, "UAT .cf and .dt differ outside schema-backed fields");
    }

    #[test]
    #[ignore = "loads small real .cf files (1C-tur, legacy Gitter) and prints summaries"]
    fn loads_real_small_cf_files() {
        let tur = std::path::Path::new(r"C:\Users\victor\Desktop\Projects\1с\configs\1C-tur\БД\1Cv8.cf");
        if tur.exists() {
            let config = load_configuration_from_cf(tur).expect("load 1C-tur .cf");
            print_config_summary("1C-tur", &config);
            assert_eq!(config.name, "Турфирма");
            assert_eq!(config.objects.len(), 22);
            assert_eq!(config.version, "80321");
        }
        let gitter = std::path::Path::new(r"C:\Users\victor\Desktop\Projects\1с\configs\1C-Gitter\cf\Gitter.cf");
        if gitter.exists() {
            let config = load_configuration_from_cf(gitter).expect("load legacy Gitter .cf");
            print_config_summary("Gitter legacy", &config);
            assert_eq!(config.name, "Gitter");
            assert_eq!(config.objects.len(), 54);
            assert_eq!(config.objects_of_kind(&ObjectKind::Constant).count(), 48);
            let forms: usize = config.objects.iter().map(|o| o.forms.len()).sum();
            assert_eq!(forms, 4);
            let rights_objs = config.object_extras.values().filter(|e| !e.rights.is_empty()).count();
            let rights_total: usize = config
                .object_extras
                .values()
                .flat_map(|e| e.rights.iter())
                .map(|r| r.granted_rights.len())
                .sum();
            assert_eq!(rights_objs, 47);
            assert_eq!(rights_total, 91);
        }
    }

    #[test]
    fn loads_common_module_metadata_and_source_resource() {
        let guid = "10000000-0000-0000-0000-000000000010";
        let desc = desc_v8(guid, "ОбщегоНазначения", "Общего назначения");
        // Header: class 12, descriptor, then flags
        // [ordinary-client, server, external, privileged, global, client,
        //  reuse=2, server-call].
        let text = format!(
            r#"{{1,{{12,{},1,1,0,1,0,0,2,1}},0}}"#,
            desc
        );
        let value = parse_v8_json(&text).unwrap();
        let files = vec![ConfigFile {
            filename: guid.into(),
            value,
            has_config_name: false,
        }];
        let mut modules = HashMap::new();
        modules.insert(
            guid.to_string(),
            "Функция Тест() Экспорт\nВозврат 1;\nКонецФункции".to_string(),
        );
        let mut resources = DecodedConfigResources {
            object_modules: modules,
            ..Default::default()
        };
        let config = build_configuration_with_resources(
            &files,
            &[],
            None,
            Some(&mut resources),
        )
        .unwrap();
        assert_eq!(config.common_modules.len(), 1);
        let module = &config.common_modules[0];
        assert_eq!(module.name, "ОбщегоНазначения");
        assert_eq!(module.synonym, "Общего назначения");
        assert_eq!(
            module.module,
            "Функция Тест() Экспорт\nВозврат 1;\nКонецФункции"
        );
        assert!(module.server && module.server_call && module.privileged);
        assert!(!module.client && !module.global && !module.external_connection);
        assert_eq!(module.return_values_reuse, 2);
        assert!(config.common_module("общегоназначения").is_some());
    }

    #[test]
    fn classifies_old_numbering_ambiguous_and_missing_class_codes() {
        let with_header = |code: i64, hlen: usize, top_len: usize| {
            let mut header = vec![
                code.to_string(),
                "0".to_string(),
                "11111111-1111-1111-1111-111111111111".to_string(),
            ];
            header.extend(std::iter::repeat("0".to_string()).take(hlen.saturating_sub(3)));
            let mut top = vec!["1".to_string(), format!("{{{}}}", header.join(","))];
            while top.len() < top_len {
                top.push("0".to_string());
            }
            parse_v8_json(&format!("{{{}}}", top.join(","))).unwrap()
        };
        let kind = |v: &V8Value, code: i64| object_kind_from_header(v, Some(code));

        // Class 19: old-numbering Enumeration (7/20) vs Report (8/18).
        assert_eq!(
            kind(&with_header(19, 20, 7), 19),
            Some(ObjectKind::Enumeration)
        );
        assert_eq!(kind(&with_header(19, 18, 8), 19), Some(ObjectKind::Report));
        // Class 32: old InformationRegister (9/37), ChartOfAccounts (10/57),
        // ChartOfCharacteristicTypes (8/56).
        assert_eq!(
            kind(&with_header(32, 37, 9), 32),
            Some(ObjectKind::InformationRegister)
        );
        assert_eq!(
            kind(&with_header(32, 57, 10), 32),
            Some(ObjectKind::ChartOfAccounts)
        );
        assert_eq!(
            kind(&with_header(32, 56, 8), 32),
            Some(ObjectKind::ChartOfCharacteristicTypes)
        );
        // Classes 36/37: Document vs ExchangePlan by header length.
        assert_eq!(kind(&with_header(36, 49, 8), 36), Some(ObjectKind::Document));
        assert_eq!(
            kind(&with_header(36, 50, 8), 36),
            Some(ObjectKind::ExchangePlan)
        );
        assert_eq!(kind(&with_header(37, 50, 8), 37), Some(ObjectKind::Document));
        assert_eq!(
            kind(&with_header(37, 51, 8), 37),
            Some(ObjectKind::ExchangePlan)
        );
        // Previously unmapped old-numbering classes (HRM 3.1 .cf / UPP).
        for (code, top_len, hlen, expected) in [
            (15, 3, 15, ObjectKind::Constant),
            (18, 7, 19, ObjectKind::Enumeration),
            (25, 7, 17, ObjectKind::DocumentJournal),
            (27, 9, 34, ObjectKind::InformationRegister),
            (29, 9, 37, ObjectKind::InformationRegister),
            (39, 8, 51, ObjectKind::Document),
            (45, 8, 52, ObjectKind::Catalog),
            (46, 8, 53, ObjectKind::Catalog),
            (47, 8, 53, ObjectKind::Catalog),
            (51, 8, 57, ObjectKind::Catalog),
            (52, 8, 58, ObjectKind::Catalog),
            (53, 8, 58, ObjectKind::Catalog),
            (55, 8, 59, ObjectKind::Catalog),
            (56, 8, 61, ObjectKind::Catalog),
            (57, 8, 61, ObjectKind::Catalog),
        ] {
            let v = with_header(code, hlen, top_len);
            assert_eq!(kind(&v, code), Some(expected), "code {}", code);
        }
        // UPP/HRM old-numbering shared classes with mixed shapes.
        assert_eq!(kind(&with_header(16, 12, 8), 16), Some(ObjectKind::DataProcessor));
        assert_eq!(kind(&with_header(16, 17, 3), 16), Some(ObjectKind::Constant));
        assert_eq!(kind(&with_header(20, 8, 4), 20), None);
        assert_eq!(
            kind(&with_header(20, 29, 9), 20),
            Some(ObjectKind::AccountingRegister)
        );
        assert_eq!(kind(&with_header(20, 19, 8), 20), Some(ObjectKind::Report));
        assert_eq!(
            kind(&with_header(21, 30, 9), 21),
            Some(ObjectKind::AccountingRegister)
        );
        assert_eq!(
            kind(&with_header(21, 33, 10), 21),
            Some(ObjectKind::CalculationRegister)
        );
        assert_eq!(
            kind(&with_header(24, 48, 10), 24),
            Some(ObjectKind::ChartOfAccounts)
        );
        assert_eq!(
            kind(&with_header(24, 41, 8), 24),
            Some(ObjectKind::BusinessProcess)
        );
        assert_eq!(
            kind(&with_header(24, 17, 7), 24),
            Some(ObjectKind::DocumentJournal)
        );
        assert_eq!(
            kind(&with_header(26, 50, 8), 26),
            Some(ObjectKind::ChartOfCharacteristicTypes)
        );
        assert_eq!(
            kind(&with_header(26, 40, 8), 26),
            Some(ObjectKind::ExchangePlan)
        );
        assert_eq!(
            kind(&with_header(26, 26, 9), 26),
            Some(ObjectKind::AccumulationRegister)
        );
        assert_eq!(
            kind(&with_header(27, 51, 8), 27),
            Some(ObjectKind::ChartOfCharacteristicTypes)
        );
        assert_eq!(kind(&with_header(28, 41, 8), 28), Some(ObjectKind::ExchangePlan));
        assert_eq!(kind(&with_header(28, 45, 9), 28), Some(ObjectKind::Task));
        assert_eq!(
            kind(&with_header(28, 26, 9), 28),
            Some(ObjectKind::AccumulationRegister)
        );
        let task32 = parse_v8_json(&format!(
            "{{1,{{32,{{0,0,0}},{}}},0,0,0,0,0,0,0}}",
            vec!["0"; 48].join(",")
        ))
        .unwrap();
        assert_eq!(kind(&task32, 32), Some(ObjectKind::Task));
        assert_eq!(
            kind(&with_header(33, 45, 8), 33),
            Some(ObjectKind::Document)
        );
        assert_eq!(
            kind(&with_header(33, 46, 8), 33),
            Some(ObjectKind::ExchangePlan)
        );
        assert_eq!(
            kind(&with_header(33, 57, 8), 33),
            Some(ObjectKind::ChartOfCharacteristicTypes)
        );
        assert_eq!(
            kind(&with_header(33, 60, 8), 33),
            Some(ObjectKind::ChartOfCalculationTypes)
        );
        assert_eq!(
            kind(&with_header(33, 39, 9), 33),
            Some(ObjectKind::InformationRegister)
        );
        assert_eq!(
            kind(&with_header(34, 46, 8), 34),
            Some(ObjectKind::Document)
        );
        assert_eq!(
            kind(&with_header(34, 59, 8), 34),
            Some(ObjectKind::ChartOfCharacteristicTypes)
        );
    }

    fn document_metadata_file(
        filename: &str,
        guid: &str,
        name: &str,
        posting_allow: bool,
        number_auto: bool,
    ) -> ConfigFile {
        let mut header = vec!["0".to_string(); DocumentHeader::MIN_FIELDS];
        header[0] = "40".into();
        header[1] = desc_v8(guid, name, name);
        header[DocumentHeader::NUMBER_TYPE_INDEX] = "1".into();
        header[DocumentHeader::NUMBER_LENGTH_INDEX] = "11".into();
        header[DocumentHeader::NUMBER_PERIODICITY_INDEX] = "1".into();
        header[DocumentHeader::CHECK_UNIQUE_INDEX] = "1".into();
        header[DocumentHeader::NUMBER_AUTO_INDEX] = if number_auto { "1" } else { "0" }.into();
        header[DocumentHeader::POSTING_INDEX] = if posting_allow { "0" } else { "1" }.into();
        ConfigFile {
            filename: filename.into(),
            value: parse_v8_json(&format!("{{1,{{{}}},0}}", header.join(","))).unwrap(),
            has_config_name: false,
        }
    }

    #[test]
    fn decodes_document_posting_and_number_auto_from_metadata_headers() {
        let posting_guid = "10000000-0000-0000-0000-000000000101";
        let denied_guid = "10000000-0000-0000-0000-000000000102";
        let mut files = vec![
            document_metadata_file(
                posting_guid,
                posting_guid,
                "ДокументПроводимый",
                true,
                true,
            ),
            document_metadata_file(
                denied_guid,
                denied_guid,
                "ДокументЗапрещенный",
                false,
                false,
            ),
        ];
        // A truncated document header (< DocumentHeader::MIN_FIELDS) still
        // loads with documented defaults false/false instead of failing.
        let short_guid = "10000000-0000-0000-0000-000000000103";
        files.push(ConfigFile {
            filename: short_guid.into(),
            value: parse_v8_json(&format!(
                r#"{{1,{{40,{}}},0}}"#,
                desc_v8(short_guid, "ДокументКороткий", "Документ короткий")
            ))
            .unwrap(),
            has_config_name: false,
        });
        let config = build_configuration_from_files(&files, &[], None).unwrap();
        let allowed = config.object("ДокументПроводимый").unwrap();
        assert_eq!(allowed.kind, ObjectKind::Document);
        assert!(allowed.posting);
        assert!(allowed.number_auto);
        let denied = config.object("ДокументЗапрещенный").unwrap();
        assert_eq!(denied.kind, ObjectKind::Document);
        assert!(!denied.posting);
        assert!(!denied.number_auto);
        let short = config.object("ДокументКороткий").unwrap();
        assert!(!short.posting);
        assert!(!short.number_auto);
        // Non-document kinds keep the defaults.
        let catalog_guid = "10000000-0000-0000-0000-000000000104";
        let catalog = ConfigFile {
            filename: catalog_guid.into(),
            value: parse_v8_json(&format!(
                r#"{{1,{{57,{}}},0}}"#,
                desc_v8(catalog_guid, "СправочникТест", "Справочник тест")
            ))
            .unwrap(),
            has_config_name: false,
        };
        let config = build_configuration_from_files(&[catalog], &[], None).unwrap();
        let cat = config.object("СправочникТест").unwrap();
        assert_eq!(cat.kind, ObjectKind::Catalog);
        assert!(!cat.posting);
        assert!(!cat.number_auto);
    }

    #[test]
    fn loads_common_forms_class4_with_layouts_and_rejects_web_services() {
        let wrapped_guid = "20000000-0000-0000-0000-000000000001";
        let template_guid = "20000000-0000-0000-0000-000000000002";
        let ws_guid = "20000000-0000-0000-0000-000000000003";
        let class13_guid = "20000000-0000-0000-0000-000000000004";
        let picture_guid = "20000000-0000-0000-0000-000000000005";
        let common_desc = |guid: &str, name: &str, syn: &str| {
            format!(r#"{{1,{{0,0,{guid}}},"{name}",{{1,"ru","{syn}"}},"",0,0}}"#)
        };
        let wrapped_value = parse_v8_json(
            &r##"{1,{4,{12,DESC,0,1,{2,{"#",1708fdaa-cbce-4289-b373-07a5a74bee91,1}}},{0},{0},1},0}"##
                .replace("DESC", &common_desc(wrapped_guid, "CommonForm1", "Common form one")),
        )
        .unwrap();
        let template_value = parse_v8_json(
            &r#"{1,{4,DESC,0},0}"#.replace(
                "DESC",
                &common_desc(template_guid, "CommonTemplate1", "Common template one"),
            ),
        )
        .unwrap();
        let picture_value = parse_v8_json(
            &r#"{1,{4,DESC,0,0},0}"#.replace(
                "DESC",
                &common_desc(picture_guid, "CommonPicture1", "Common picture one"),
            ),
        )
        .unwrap();
        let web_service_value = parse_v8_json(
            &r#"{1,{4,"http://www.1c.ru/SSL/Test",DESC,{0,0},"test.1cws",{0},0,20},1,{36186084-c23a-43bd-876c-a3a8ba1a9622,0}}"#
                .replace("DESC", &common_desc(ws_guid, "TestService", "Test service")),
        )
        .unwrap();
        let direct13_value = parse_v8_json(
            &r#"{1,{13,{3,{1,0,GUID},"ObjectForm",{1,"ru","Object form"},"",0,0},0,1},0}"#
                .replace("GUID", class13_guid),
        )
        .unwrap();
        let files = vec![
            ConfigFile {
                filename: wrapped_guid.into(),
                value: wrapped_value,
                has_config_name: false,
            },
            ConfigFile {
                filename: template_guid.into(),
                value: template_value,
                has_config_name: false,
            },
            ConfigFile {
                filename: picture_guid.into(),
                value: picture_value,
                has_config_name: false,
            },
            ConfigFile {
                filename: ws_guid.into(),
                value: web_service_value,
                has_config_name: false,
            },
            ConfigFile {
                filename: class13_guid.into(),
                value: direct13_value,
                has_config_name: false,
            },
        ];
        // Resource mapping must associate real class-4 common form GUIDs with
        // their `<guid>.0` resources; templates/pictures/webservices are not
        // form resources.
        let (_, form_file_to_guid) = config_resource_guid_maps(&files);
        assert_eq!(
            form_file_to_guid.get(wrapped_guid),
            Some(&wrapped_guid.to_string())
        );
        assert!(!form_file_to_guid.contains_key(template_guid));
        assert!(!form_file_to_guid.contains_key(picture_guid));
        assert!(!form_file_to_guid.contains_key(ws_guid));
        // Direct class 13 remains an object-form metadata stream.
        assert_eq!(
            form_file_to_guid.get(class13_guid),
            Some(&class13_guid.to_string())
        );

        let config = build_configuration_from_files(&files, &[], None).unwrap();
        // Common forms are not metadata objects.
        assert!(config.objects.is_empty());
        let forms = config.common_forms();
        assert_eq!(forms.len(), 1);
        assert_eq!(forms[0].name, "CommonForm1");
        assert_eq!(forms[0].guid, wrapped_guid);
        assert_eq!(forms[0].synonym, "Common form one");
        assert_eq!(forms[0].kind, FormKind::Item);
        assert!(forms[0].module.is_empty());
        assert!(forms[0].layout.is_none());
        assert_eq!(
            config.common_form("CommonForm1").map(|f| f.guid.as_str()),
            Some(wrapped_guid)
        );
        assert!(config.common_form("CommonTemplate1").is_none());
        assert!(config.common_form("CommonPicture1").is_none());
        assert!(config.common_form("TestService").is_none());
        // Class-4 direct descriptors are still exposed as templates metadata
        // (without a decoded MXL payload here), not as common forms.
        let template_defs = decode_templates(&files, &mut []);
        assert_eq!(template_defs.len(), 1);
        assert_eq!(template_defs[0].name, "CommonTemplate1");
        assert!(template_defs[0].template.is_none());
        // Common metadata records stay indexed in metadata_refs for subsystem
        // content / configuration tree references.
        for name in ["CommonForm1", "CommonTemplate1", "CommonPicture1"] {
            assert!(config
                .metadata_refs
                .iter()
                .any(|r| r.name == name && r.kind_code == 4));
        }

        // Attach decoded resources (standalone module + parsed layout) through
        // the shared form-resource path.
        let layout = crate::meta::form_layout::parse_form_layout(
            &parse_v8_json("{3,{}}").unwrap(),
        );
        let mut form_resources = HashMap::new();
        form_resources.insert(
            wrapped_guid.to_string(),
            FormResource {
                standalone_module: Some("Процедура Тест()\nКонецПроцедуры".into()),
                layout: Some(layout),
            },
        );
        let mut resources = DecodedConfigResources {
            form_resources,
            ..Default::default()
        };
        let config =
            build_configuration_with_resources(&files, &[], None, Some(&mut resources)).unwrap();
        let form = config.common_form("CommonForm1").unwrap();
        assert_eq!(form.module, "Процедура Тест()\nКонецПроцедуры");
        assert!(form.layout.is_some());
    }

    #[test]
    fn classifies_legacy_old_numbering_constants_and_sequences() {
        let g = "40000000-0000-0000-0000-000000000001";
        let nested_desc = |guid: &str, name: &str| {
            format!(r#"{{0,{{0,0,{guid}}},"{name}",{{1,"ru","{name}"}},""}}"#)
        };
        let legacy_constant_value = |code: i64, guid: &str, name: &str| {
            let desc = nested_desc(guid, name);
            // Old-numbering constant header: 3 top-level slots and a nested
            // `{25, {2, desc, {Pattern,...}}, ...}` container at h[1].
            let h1 = format!(
                r#"{{25,{{2,{desc},{{"Pattern",{{"B"}}}}}},0,{{0}},{{0}},0,"",0,{{"U"}},{{"U"}},0,0}}"#
            );
            parse_v8_json(&format!(
                "{{1,{{{code},{h1},{g},{g},{g},{g},0,0,{{0}},{{0}},0}},0}}"
            ))
            .unwrap()
        };
        // UPP 1.3 class 11/13 and HRM 3.1 class 5 constants.
        for (code, guid, name) in [
            (11, "10000000-0000-0000-0000-000000000071", "OldConst11"),
            (13, "10000000-0000-0000-0000-000000000072", "OldConst13"),
            (5, "10000000-0000-0000-0000-000000000073", "OldConst5"),
        ] {
            let value = legacy_constant_value(code, guid, name);
            assert_eq!(
                object_kind_from_header(&value, Some(code)),
                Some(ObjectKind::Constant),
                "code {code}"
            );
        }
        // UPP class 5 sequence: 4 top-level slots, descriptor/content at h[7]/h[8].
        let doc_guid = "10000000-0000-0000-0000-000000000074";
        let seq_guid = "10000000-0000-0000-0000-000000000075";
        let seq_desc = nested_desc(seq_guid, "OldSequence");
        let item = r##"{"#",157fa490-4ce9-11d4-9415-008048da11f9,{1,DOC}}"##.replace("DOC", doc_guid);
        let content = format!("{{0,1,{item}}}");
        let header = format!(
            "{{5,{g},{g},{g},{g},{g},{g},{{0,{seq_desc}}},{content},{{0,0}},1,0}}"
        );
        let seq_value = parse_v8_json(&format!("{{1,{header},1,0}}")).unwrap();
        assert_eq!(
            object_kind_from_header(&seq_value, Some(5)),
            Some(ObjectKind::Sequence)
        );
        // A real sequence attaches to its content documents through extras.
        let mut doc_header = vec!["0".to_string(); DocumentHeader::MIN_FIELDS];
        doc_header[0] = "40".into();
        doc_header[1] = desc_v8(doc_guid, "DocForSequence", "DocForSequence");
        let doc_value =
            parse_v8_json(&format!("{{1,{{{}}},0}}", doc_header.join(","))).unwrap();
        let files = vec![
            ConfigFile {
                filename: doc_guid.into(),
                value: doc_value,
                has_config_name: false,
            },
            ConfigFile {
                filename: seq_guid.into(),
                value: seq_value,
                has_config_name: false,
            },
        ];
        let config = build_configuration_from_files(&files, &[], None).unwrap();
        assert_eq!(
            config.object("OldSequence").map(|o| o.kind.clone()),
            Some(ObjectKind::Sequence)
        );
        let doc_extras = config.object_extras_for("DocForSequence").unwrap();
        assert_eq!(doc_extras.sequences.len(), 1);
        assert_eq!(doc_extras.sequences[0].name, "OldSequence");
        assert_eq!(doc_extras.sequences[0].kind_code, 5);
    }

    #[test]
    fn class2_common_commands_do_not_pollute_functional_option_extras() {
        let cat_guid = "10000000-0000-0000-0000-000000000081";
        let option_guid = "10000000-0000-0000-0000-000000000082";
        let command_guid = "10000000-0000-0000-0000-000000000083";
        let template_guid = "10000000-0000-0000-0000-000000000084";
        let catalog = parse_v8_json(&format!(
            r#"{{1,{{56,{}}},0}}"#,
            desc_v8(cat_guid, "CatalogForOptions", "CatalogForOptions")
        ))
        .unwrap();
        let option = parse_v8_json(
            &r##"{1,{2,DESC,"parent",{0,1,{"#",3ea29ea5-66f6-4e3b-8595-d8940db766a2,{0,{"#",157fa490-4ce9-11d4-9415-008048da11f9,{1,CAT}}}}},1},0}"##
                .replace("DESC", &desc_v8(option_guid, "OptionOne", "OptionOne"))
                .replace("CAT", cat_guid),
        )
        .unwrap();
        let command = parse_v8_json(&format!(
            r#"{{1,{{2,{},"","Command comment",0,0,7fcbaff8-835c-4502-9aeb-7c6cb26530d2,"Handler",3,15}},0}}"#,
            desc_v8(command_guid, "CommandOne", "CommandOne")
        ))
        .unwrap();
        let template = parse_v8_json(&format!(
            r#"{{1,{{2,3,{}}},0}}"#,
            desc_v8(template_guid, "OtherTemplateOne", "OtherTemplateOne")
        ))
        .unwrap();
        let files = vec![
            ConfigFile {
                filename: cat_guid.into(),
                value: catalog,
                has_config_name: false,
            },
            ConfigFile {
                filename: option_guid.into(),
                value: option,
                has_config_name: false,
            },
            ConfigFile {
                filename: command_guid.into(),
                value: command,
                has_config_name: false,
            },
            ConfigFile {
                filename: template_guid.into(),
                value: template,
                has_config_name: false,
            },
        ];
        let config = build_configuration_from_files(&files, &[], None).unwrap();
        let ref_kind = |name: &str| {
            config
                .metadata_refs
                .iter()
                .find(|r| r.name == name)
                .map(|r| r.kind_code)
        };
        assert_eq!(ref_kind("OptionOne"), Some(2));
        assert_eq!(ref_kind("CommandOne"), Some(METADATA_CLASS_COMMON_COMMAND));
        assert_eq!(ref_kind("OtherTemplateOne"), Some(METADATA_CLASS_TEMPLATE));
        let extras = config.object_extras_for("CatalogForOptions").unwrap();
        assert_eq!(
            extras
                .functional_options
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            vec!["OptionOne"]
        );
        assert!(extras.functional_options.iter().all(|r| r.name != "CommandOne"));
        // Non-MXL template metadata is preserved in `templates` with no MXL.
        let defs = decode_templates(&files, &mut []);
        assert!(defs
            .iter()
            .any(|t| t.name == "OtherTemplateOne" && t.template.is_none()));
    }

    #[test]
    fn decodes_common_template_resources_and_form_container_layouts() {
        let template_guid = "10000000-0000-0000-0000-000000000091";
        let template_desc = format!(
            r#"{{3,{{1,0,{template_guid}}},"CommonMXL",{{1,"ru","Common MXL"}},"",0,0,00000000-0000-0000-0000-000000000000,0}}"#
        );
        let template_value =
            parse_v8_json(&format!(r#"{{1,{{4,{template_desc},0}},0}}"#)).unwrap();
        let files = vec![ConfigFile {
            filename: template_guid.into(),
            value: template_value,
            has_config_name: false,
        }];
        let text = r#"{8,1,11,{0},0,1,2,1,0,0,1,0,{16,1,{1,1,{"ru","Common MXL"}},0},0,{1,"Area1",{1,{1,-1,0,-1,0,00000000-0000-0000-0000-000000000000},0}}}"#;
        let mut bytes = b"MOXCEL".to_vec();
        bytes.extend_from_slice(&[0, 8, 0, 1, 0, 11, 0]);
        bytes.extend_from_slice(UTF8_BOM);
        bytes.extend_from_slice(text.as_bytes());
        let mut entries = vec![crate::storage::dt::DtEntry {
            name: format!("{template_guid}.0"),
            data: crate::storage::deflate::encode(&bytes),
        }];
        let templates = decode_templates(&files, &mut entries);
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].name, "CommonMXL");
        let mxl = templates[0].template.as_ref().expect("decoded common MXL");
        assert_eq!(mxl.decoded().rows.len(), 1);

        // Legacy ordinary-form `.0` container with named `form` and `module`
        // chunks: both the layout and the module must be extracted.
        let layout = b"\xef\xbb\xbf{3,{}}";
        let module = "// module\nПроцедура Тест()\nКонецПроцедуры";
        let container = build_module_container_fixture(&[layout, module.as_bytes()]);
        let entry = crate::storage::dt::DtEntry {
            name: "10000000-0000-0000-0000-000000000092.0".into(),
            data: crate::storage::deflate::encode(&container),
        };
        let (module_out, layout_out) = decode_form_resource(&entry);
        assert_eq!(module_out.map(|(_, source)| source), Some(module.to_string()));
        assert!(layout_out.is_some());
    }

    fn cache_test_dir(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "remove1c-loader-cache-{}-{}-{}",
            tag,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_layout_text(module: &str) -> String {
        format!(
            r#"{{3,{{49,0,0,0,0,1,0,0,00000000-0000-0000-0000-000000000000,0,
                {{1,1,{{"ru","Форма"}}}},0,0,1,0,1,0,3,0,
                {{29,0,0,0,0,"Команда",{{1,0}},1,{{0}},{{0}},2,1}},
                "{module}"
            }}}}"#
        )
    }

    #[test]
    fn form_layout_cache_hits_invalidates_on_source_change_and_recovers_from_corrupt_entry() {
        use crate::core::cache::{Cache, CachePolicy, SourceFingerprint};
        use crate::meta::form_layout::FORM_LAYOUT_CACHE_NAMESPACE;

        let dir = cache_test_dir("form");
        let cache = Cache::with_policy(
            &dir,
            CachePolicy {
                compression: true,
                max_bytes: 0,
                max_entries: 0,
                max_age: None,
            },
        );
        let layout_text = sample_layout_text("Процедура ПриОткрытии()\\nКонецПроцедуры");
        let entry_name = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.0";
        let entry = crate::storage::dt::DtEntry {
            name: entry_name.into(),
            data: crate::storage::deflate::encode(layout_text.as_bytes()),
        };
        let (module, layout) = decode_form_resource_cached(&entry, Some(&cache));
        assert!(module.is_none());
        let parsed = layout.expect("layout parsed");
        assert_eq!(parsed.title.as_deref(), Some("Форма"));
        assert!(!parsed.module.is_empty());
        assert!(cache.contains(FORM_LAYOUT_CACHE_NAMESPACE, entry_name));

        // Hit: replace the cached binary payload with a distinguishable layout
        // for the same source fingerprint. If the loader truly uses the cache
        // it must return the cached payload without reparsing the text.
        let source = SourceFingerprint::from_label_bytes(&entry.name, &entry.data);
        let mut cached_layout = parsed.clone();
        cached_layout.title = Some("ИзКэша".to_string());
        cache
            .put(
                FORM_LAYOUT_CACHE_NAMESPACE,
                entry_name,
                &source,
                &cached_layout.encode_binary(),
            )
            .unwrap();
        let (_, hit) = decode_form_resource_cached(&entry, Some(&cache));
        assert_eq!(hit.unwrap().title.as_deref(), Some("ИзКэша"));

        // Source change: the entry bytes changed, so the old fingerprint no
        // longer matches and the loader reparses the new layout text.
        let new_text = sample_layout_text("Процедура Новая()\\nКонецПроцедуры");
        let changed = crate::storage::dt::DtEntry {
            name: entry_name.into(),
            data: crate::storage::deflate::encode(new_text.as_bytes()),
        };
        let (_, reparsed) = decode_form_resource_cached(&changed, Some(&cache));
        let reparsed = reparsed.unwrap();
        assert_eq!(reparsed.title.as_deref(), Some("Форма"));
        assert_eq!(reparsed.module, "Процедура Новая()\\nКонецПроцедуры");

        // Corrupt entry payload for the current source must be ignored and
        // replaced by a freshly parsed layout.
        let new_source = SourceFingerprint::from_label_bytes(&changed.name, &changed.data);
        cache
            .put(
                FORM_LAYOUT_CACHE_NAMESPACE,
                entry_name,
                &new_source,
                b"not-a-form-layout",
            )
            .unwrap();
        let (_, recovered) = decode_form_resource_cached(&changed, Some(&cache));
        assert_eq!(recovered.unwrap(), reparsed);
        let stored = cache
            .get(FORM_LAYOUT_CACHE_NAMESPACE, entry_name, &new_source)
            .expect("repaired cache entry");
        assert!(crate::meta::form_layout::FormLayout::decode_binary(&stored).is_ok());

        // No cache at all parses directly and returns the same result.
        let (_, direct) = decode_form_resource_cached(&changed, None);
        assert_eq!(direct.unwrap(), reparsed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn form_layout_cache_falls_back_when_cache_directory_is_unusable() {
        use crate::core::cache::{Cache, CachePolicy};

        let dir = cache_test_dir("blocked");
        let blocker = dir.join("not-a-directory");
        std::fs::write(&blocker, b"file").unwrap();
        let cache = Cache::with_policy(
            blocker.join("cache"),
            CachePolicy {
                compression: true,
                max_bytes: 0,
                max_entries: 0,
                max_age: None,
            },
        );
        let layout_text = sample_layout_text("Процедура Тест()\\nКонецПроцедуры");
        let entry = crate::storage::dt::DtEntry {
            name: "12345678-1234-1234-1234-1234567890ab.0".into(),
            data: crate::storage::deflate::encode(layout_text.as_bytes()),
        };
        let (_, layout) = decode_form_resource_cached(&entry, Some(&cache));
        let layout = layout.expect("parse must succeed despite unusable cache");
        assert_eq!(layout.title.as_deref(), Some("Форма"));
        assert!(!layout.module.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn take_resource_form_moves_layout_and_deduplicates_identical_module() {
        use crate::meta::form_layout::FormLayout;

        let source = "Процедура Тест()\\nКонецПроцедуры";
        let mut with_standalone = FormResource {
            standalone_module: Some(source.to_string()),
            layout: Some(FormLayout {
                module: source.to_string(),
                title: Some("Форма".to_string()),
                ..FormLayout::default()
            }),
        };
        let (module, layout) = take_resource_form(&mut with_standalone);
        assert_eq!(module, source);
        let layout = layout.expect("layout moved");
        assert_eq!(layout.title.as_deref(), Some("Форма"));
        assert!(layout.module.is_empty(), "duplicate module copy must be cleared");
        assert!(with_standalone.layout.is_none());
        assert!(with_standalone.standalone_module.is_none());

        let mut layout_only = FormResource {
            standalone_module: None,
            layout: Some(FormLayout {
                module: source.to_string(),
                ..FormLayout::default()
            }),
        };
        let (module, layout) = take_resource_form(&mut layout_only);
        assert_eq!(module, source);
        assert!(layout.expect("layout moved").module.is_empty());
    }

    #[test]
    fn composite_attribute_patterns_decode_as_any_type() {
        let cat_guid = "10000000-0000-0000-0000-0000000000a1";
        let attr_guid = "10000000-0000-0000-0000-0000000000a2";
        let text = format!(
            r##"{{1,{{56,{}}},1,{{"c",1,{{2,{},{{"Pattern",{{"S",10}},{{"N",5,0}}}}}}}}}}"##,
            desc_v8(cat_guid, "CompositeCatalog", "CompositeCatalog"),
            desc_v8(attr_guid, "CompositeAttr", "CompositeAttr"),
        );
        let files = vec![ConfigFile {
            filename: cat_guid.into(),
            value: parse_v8_json(&text).unwrap(),
            has_config_name: false,
        }];
        let config = build_configuration_from_files(&files, &[], None).unwrap();
        let catalog = config.object("CompositeCatalog").expect("catalog");
        assert_eq!(catalog.attributes.len(), 1);
        assert_eq!(catalog.attributes[0].ty, TypeDef::Any);
    }

    #[test]
    fn w15c_meta_real_base_guarded() {
        if std::env::var("REMOVE1C_REAL_BASE_TEST").ok().as_deref() != Some("1") {
            return;
        }
        for (path, label) in [
            (
                std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD"),
                "InfoBaseClone",
            ),
            (
                std::path::Path::new(r"C:\Users\victor\Documents\AccBase\1Cv8.1CD"),
                "AccBase",
            ),
        ] {
            if !path.exists() {
                continue;
            }
            let file = Cd1File::open(path).unwrap();
            let config = load_configuration(&file).unwrap();
            let docs: Vec<&MetadataObject> = config
                .objects
                .iter()
                .filter(|o| o.kind == ObjectKind::Document)
                .collect();
            let posting_true = docs.iter().filter(|o| o.posting).count();
            let posting_false = docs.len() - posting_true;
            let number_auto_true = docs.iter().filter(|o| o.number_auto).count();
            let number_auto_false = docs.len() - number_auto_true;
            let forms = config.common_forms();
            let forms_with_module = forms.iter().filter(|f| !f.module.is_empty()).count();
            let forms_with_layout = forms.iter().filter(|f| f.layout.is_some()).count();
            eprintln!(
                "W15C {}: documents={} posting=true:{} posting=false:{} number_auto=true:{} number_auto=false:{} common_forms={} with_module={} with_layout={}",
                label,
                docs.len(),
                posting_true,
                posting_false,
                number_auto_true,
                number_auto_false,
                forms.len(),
                forms_with_module,
                forms_with_layout
            );
            if label == "InfoBaseClone" {
                assert_eq!(docs.len(), 1);
                assert_eq!(posting_true, 1);
                assert_eq!(number_auto_true, 1);
                // InfoBaseClone stores object forms as class 0 wrappers around
                // tag 13, not common forms (class 4).
                assert!(forms.is_empty());
            } else {
                assert_eq!(docs.len(), 268);
                assert_eq!(posting_true, 234);
                assert_eq!(posting_false, 34);
                assert_eq!(number_auto_true, 261);
                assert_eq!(number_auto_false, 7);
                assert_eq!(forms.len(), 433);
            }
        }
    }
}


