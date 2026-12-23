//! Typed storage for every table and row of a `.dt` dump (`DataBase` section)
//! and of a `1Cv8.1CD` file (`DBSCHEMA` tables).
//!
//! The modeled loader ([`super::dt_load`]) turns catalogs, documents, registers
//! and constants into runtime objects. A real infobase dump also contains many
//! tables that are not modeled yet (accounting registers, charts of accounts,
//! sequences, change-log/auxiliary tables, tabular sections of unmodeled
//! objects, ...). [`RawTableStore`] keeps **all** of them: every schema table
//! that has at least one row, with every row decoded into a typed
//! [`RawValue`] aligned to the schema fields.
//!
//! Memory layout (W27-3):
//!
//! * [`RawValue`] stays a compact enum (24 bytes on 64-bit): repeated text
//!   cells share one [`SharedStr`] (`Arc<str>`), repeated binary payloads
//!   share one [`SharedBytes`] (`Arc<[u8]>`), references store an interned
//!   table-name id ([`InternedName`], 4 bytes) instead of a heap `String`, and
//!   GUIDs are stored inline as their raw 16 bytes.
//! * [`RawTableStore`] stores tables in a **compact encoded form** by default
//!   ([`RawStoreMode::Compact`]): cells are encoded into one byte stream per
//!   table with column-independent tags, varint string/bytes/reference-id pool
//!   ids and a global interned table-name id. Repeated strings, dates, binary
//!   versions and reference ids are stored once per table. A table is
//!   materialized into the public [`RawTable`] representation on first access
//!   (`table`/`iter`/`table_mut`/`remove`), and the compact bytes are then
//!   released. `REMOVE1C_RAW_MODE=full` keeps the eager materialized
//!   representation instead (same public values).
//! * [`RawTable`] stores one table with its schema metadata (fields, type
//!   labels, kind, owner) and rows aligned to the schema fields. Composite
//!   fields (several schema types) and generic references (`R` without a target
//!   table) span several DT row values; they are decoded from their slots
//!   (union tag `1..8`, schema type order) into one typed [`RawValue`] cell.
//!   Leading row values that are not part of the schema field list (the parent
//!   id/service columns of `VT*` sub-table rows, see
//!   [`super::dt_load::row_position`]) are preserved in [`RawTable::prefixes`]
//!   instead of being lost.
//! * [`RawTableStore`] is a name-indexed collection (`BTreeMap`) of the
//!   non-empty tables. Empty schema tables are not materialized: they have no
//!   rows to keep and their schema is still available in the [`DbSchema`].
//!
//! [`RawTableStore`] is attached to [`super::db::Db`] behind an `Arc`, so
//! cloning a `Db` for a transaction or a document-module rollback is cheap and
//! the raw dump is never duplicated unless it is explicitly mutated
//! (copy-on-write via `Arc::make_mut`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::io::Read;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Instant;

use super::dt_load::{dt_number, dt_text, timing_log};
use crate::meta::loader::{
    resolve_physical_column, DbSchema, SchemaField, SchemaTable, SchemaType,
};
use crate::storage::cd1::{Cd1Field, Cd1File, Cd1Table, Cd1Value};
use crate::storage::dt::{ticks_to_date, DtReader, DtValue};

/// Lossless shared text cell (`String`/`Date`). Cloning is an `Arc` clone, so
/// repeated strings/dates stored in a materialized [`RawTable`] share one
/// allocation.
#[derive(Clone)]
pub struct SharedStr(Arc<str>);

impl SharedStr {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for SharedStr {
    fn from(value: &str) -> Self {
        SharedStr(Arc::from(value))
    }
}

impl From<String> for SharedStr {
    fn from(value: String) -> Self {
        SharedStr(Arc::from(value))
    }
}

impl From<Box<str>> for SharedStr {
    fn from(value: Box<str>) -> Self {
        SharedStr(Arc::from(value))
    }
}

impl std::ops::Deref for SharedStr {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for SharedStr {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl PartialEq for SharedStr {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for SharedStr {}

impl fmt::Debug for SharedStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for SharedStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lossless shared binary cell (`Bytes`). Cloning is an `Arc` clone.
#[derive(Clone)]
pub struct SharedBytes(Arc<[u8]>);

impl From<&[u8]> for SharedBytes {
    fn from(value: &[u8]) -> Self {
        SharedBytes(Arc::from(value))
    }
}

impl From<Vec<u8>> for SharedBytes {
    fn from(value: Vec<u8>) -> Self {
        SharedBytes(Arc::from(value.into_boxed_slice()))
    }
}

impl From<Box<[u8]>> for SharedBytes {
    fn from(value: Box<[u8]>) -> Self {
        SharedBytes(Arc::from(value))
    }
}

impl std::ops::Deref for SharedBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl PartialEq for SharedBytes {
    fn eq(&self, other: &Self) -> bool {
        self.as_ref() == other.as_ref()
    }
}

impl Eq for SharedBytes {}

impl fmt::Debug for SharedBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_ref(), f)
    }
}

/// Interned reference-table hint name (`Reference53`, `Document56_VT57`,
/// ...). The string pool is process-global and append-only; it only ever holds
/// distinct schema table names (empty names map to id 0), so the footprint is
/// bounded and saves one heap allocation per reference cell.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct InternedName(u32);

struct NamePool {
    names: Vec<&'static str>,
    index: HashMap<&'static str, u32>,
}

fn name_pool() -> &'static RwLock<NamePool> {
    static POOL: OnceLock<RwLock<NamePool>> = OnceLock::new();
    POOL.get_or_init(|| {
        let mut index = HashMap::new();
        index.insert("", 0u32);
        RwLock::new(NamePool {
            names: vec![""],
            index,
        })
    })
}

impl InternedName {
    pub fn empty() -> Self {
        InternedName(0)
    }

    pub fn id(&self) -> u32 {
        self.0
    }

    /// Reconstructs a name id previously produced by [`InternedName::id`].
    /// Used by the compact table decoder; ids in compact data always come from
    /// this process' pool.
    fn from_raw_id(id: u32) -> Self {
        debug_assert!(
            id == 0
                || name_pool()
                    .read()
                    .map(|p| (id as usize) < p.names.len())
                    .unwrap_or(true)
        );
        InternedName(id)
    }

    pub fn as_str(&self) -> &'static str {
        if self.0 == 0 {
            return "";
        }
        let pool = name_pool().read().unwrap_or_else(|e| e.into_inner());
        pool.names
            .get(self.0 as usize)
            .copied()
            .unwrap_or("")
    }
}

impl From<&str> for InternedName {
    fn from(value: &str) -> Self {
        if value.is_empty() {
            return InternedName::empty();
        }
        {
            let pool = name_pool().read().unwrap_or_else(|e| e.into_inner());
            if let Some(&id) = pool.index.get(value) {
                return InternedName(id);
            }
        }
        let mut pool = name_pool().write().unwrap_or_else(|e| e.into_inner());
        if let Some(&id) = pool.index.get(value) {
            return InternedName(id);
        }
        let leaked: &'static str = Box::leak(value.to_string().into_boxed_str());
        let id = pool.names.len() as u32;
        pool.names.push(leaked);
        pool.index.insert(leaked, id);
        InternedName(id)
    }
}

impl From<String> for InternedName {
    fn from(value: String) -> Self {
        InternedName::from(value.as_str())
    }
}

impl From<&String> for InternedName {
    fn from(value: &String) -> Self {
        InternedName::from(value.as_str())
    }
}

impl Default for InternedName {
    fn default() -> Self {
        InternedName::empty()
    }
}

impl std::ops::Deref for InternedName {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for InternedName {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq<str> for InternedName {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for InternedName {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for InternedName {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

impl fmt::Debug for InternedName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for InternedName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A reference value: the hint table from `SchemaType.ref_table` (empty when
/// the schema does not name a target table) and the raw object id bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRef {
    pub table: InternedName,
    pub id: Vec<u8>,
}

/// One decoded cell of a `.dt` table.
///
/// The representation is intentionally compact and lossless for every scalar
/// the `.dt` stream can carry:
///
/// * `Null` - absent field (`None` / flag `0`);
/// * `Bool`, `Number`, `Date` (1C display text from [`ticks_to_date`]);
/// * `String` - text (`S` fields, UTF-16 or byte strings);
/// * `Guid` - GUID value of a field that is not a reference/id;
/// * `Bytes` - binary/version payload (`V`, `B` byte columns, unknown binary);
/// * `Ref` - reference/id: schema `R`/`B`/`E` type with the target table hint
///   and raw id bytes (16-byte GUIDs or arbitrary binary keys);
/// * `List` - nested DT list that is not a flat binary chunk (kept as a tree).
#[derive(Debug, Clone, PartialEq)]
pub enum RawValue {
    Null,
    Bool(bool),
    Number(f64),
    String(SharedStr),
    Date(SharedStr),
    Guid([u8; 16]),
    Bytes(SharedBytes),
    Ref(Box<RawRef>),
    List(Box<[RawValue]>),
}

impl RawValue {
    /// Short lowercase name of the value kind.
    pub fn type_name(&self) -> &'static str {
        match self {
            RawValue::Null => "null",
            RawValue::Bool(_) => "bool",
            RawValue::Number(_) => "number",
            RawValue::String(_) => "string",
            RawValue::Date(_) => "date",
            RawValue::Guid(_) => "guid",
            RawValue::Bytes(_) => "bytes",
            RawValue::Ref(_) => "ref",
            RawValue::List(_) => "list",
        }
    }

    /// Text view of the value; the same text [`fmt::Display`] writes.
    pub fn to_text(&self) -> String {
        self.to_string()
    }

    /// JSON serialization of the value. `Number` that is not finite is
    /// serialized as `null` (JSON has no NaN/Infinity).
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    fn write_json(&self, out: &mut String) {
        match self {
            RawValue::Null => out.push_str("null"),
            RawValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            RawValue::Number(n) => {
                if n.is_finite() {
                    out.push_str(&n.to_string());
                } else {
                    out.push_str("null");
                }
            }
            RawValue::String(s) | RawValue::Date(s) => {
                out.push('"');
                push_json_escaped(out, s);
                out.push('"');
            }
            RawValue::Guid(g) => {
                out.push('"');
                out.push_str(&hex_bytes(g));
                out.push('"');
            }
            RawValue::Bytes(b) => {
                out.push_str("\"0x");
                out.push_str(&hex_bytes(b));
                out.push('"');
            }
            RawValue::Ref(r) => {
                out.push_str("{\"table\":");
                out.push('"');
                push_json_escaped(out, &r.table);
                out.push_str("\",\"id\":\"");
                out.push_str(&hex_bytes(&r.id));
                out.push_str("\"}");
            }
            RawValue::List(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_json(out);
                }
                out.push(']');
            }
        }
    }

    /// Heap bytes owned by this value (excluding the inline `RawValue` size).
    /// For shared strings/bytes this counts the content once per value; use
    /// [`RawTable::approx_bytes`] for a table-wide estimate with sharing.
    pub fn heap_bytes(&self) -> usize {
        match self {
            RawValue::Null | RawValue::Bool(_) | RawValue::Number(_) | RawValue::Guid(_) => 0,
            RawValue::String(s) | RawValue::Date(s) => s.len(),
            RawValue::Bytes(b) => b.len(),
            RawValue::Ref(r) => std::mem::size_of::<RawRef>() + r.id.capacity(),
            RawValue::List(items) => items
                .iter()
                .map(|v| std::mem::size_of::<RawValue>() + v.heap_bytes())
                .sum(),
        }
    }
}

impl fmt::Display for RawValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RawValue::Null => f.write_str("null"),
            RawValue::Bool(b) => write!(f, "{}", b),
            RawValue::Number(n) => write!(f, "{}", n),
            RawValue::String(s) | RawValue::Date(s) => f.write_str(s),
            RawValue::Guid(g) => f.write_str(&hex_bytes(g)),
            RawValue::Bytes(b) => write!(f, "0x{}", hex_bytes(b)),
            RawValue::Ref(r) => write!(f, "{}.{}", r.table, hex_bytes(&r.id)),
            RawValue::List(items) => {
                f.write_str("[")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{}", item)?;
                }
                f.write_str("]")
            }
        }
    }
}

/// Lowercase hex encoding of arbitrary bytes.
pub fn hex_bytes(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn push_json_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
}

/// Human-readable type label of a schema type: `"S"`, `"N"`, or
/// `"R->Reference53"` for reference types.
fn type_label(ty: &crate::meta::loader::SchemaType) -> String {
    if ty.ref_table.is_empty() {
        ty.code.clone()
    } else {
        format!("{}->{}", ty.code, ty.ref_table)
    }
}

/// One raw table: schema metadata plus every decoded row.
#[derive(Debug, Clone, PartialEq)]
pub struct RawTable {
    /// Table name without the leading underscore: `Reference53` for top-level
    /// tables, `Document56_VT57` for sub-tables (`<owner>_<VT name>`).
    pub name: String,
    /// Original `SchemaTable.name` (`Reference53`, `VT57`).
    pub schema_name: String,
    /// `"N"` top-level table, `"I"` inline/sub-table.
    pub kind: String,
    /// Owner table name for sub-tables, empty for top-level tables.
    pub owner: String,
    /// Schema field names in row order.
    pub fields: Vec<String>,
    /// Type labels per field (one entry per schema type of the field).
    pub field_types: Vec<Vec<String>>,
    /// Decoded rows; every row has `fields.len()` cells aligned to `fields`
    /// (absent/`None` fields are [`RawValue::Null`]).
    pub rows: Vec<Vec<RawValue>>,
    /// Leading values of rows that precede the schema-aligned fields (parent
    /// id and service columns of `VT*` rows). Empty unless at least one row of
    /// the table had such a prefix; when non-empty it is parallel to `rows`.
    pub prefixes: Vec<Vec<RawValue>>,
}

impl RawTable {
    /// Builds an empty table description from its schema.
    pub fn from_schema(schema: &SchemaTable) -> RawTable {
        let name = table_full_name(schema);
        RawTable {
            name,
            schema_name: schema.name.clone(),
            kind: schema.kind.clone(),
            owner: schema.owner.clone(),
            fields: schema.fields.iter().map(|f| f.name.clone()).collect(),
            field_types: schema
                .fields
                .iter()
                .map(|f| f.types.iter().map(type_label).collect())
                .collect(),
            rows: Vec::new(),
            prefixes: Vec::new(),
        }
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Index of a field by name (exact match first, then case-insensitive).
    pub fn field_index(&self, name: &str) -> Option<usize> {
        if let Some(pos) = self.fields.iter().position(|f| f == name) {
            return Some(pos);
        }
        self.fields
            .iter()
            .position(|f| f.eq_ignore_ascii_case(name))
    }

    /// Cell at (`row`, `col`) if both are in range.
    pub fn value(&self, row: usize, col: usize) -> Option<&RawValue> {
        self.rows.get(row).and_then(|r| r.get(col))
    }

    /// Cell of `field` at `row` (field resolved by name).
    pub fn field_value(&self, row: usize, field: &str) -> Option<&RawValue> {
        let col = self.field_index(field)?;
        self.value(row, col)
    }

    pub fn rows_iter(&self) -> std::slice::Iter<'_, Vec<RawValue>> {
        self.rows.iter()
    }

    /// Prefix values of `row` (empty when the row has no leading extras).
    pub fn prefix(&self, row: usize) -> &[RawValue] {
        self.prefixes
            .get(row)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Approximate heap + inline memory used by this table. Shared strings and
    /// byte payloads are counted once per distinct allocation.
    pub fn approx_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<RawTable>()
            + self.name.len()
            + self.schema_name.len()
            + self.kind.len()
            + self.owner.len();
        bytes += self.fields.capacity() * std::mem::size_of::<String>()
            + self.fields.iter().map(String::len).sum::<usize>();
        bytes += self.field_types.capacity() * std::mem::size_of::<Vec<String>>();
        for types in &self.field_types {
            bytes += types.capacity() * std::mem::size_of::<String>()
                + types.iter().map(String::len).sum::<usize>();
        }
        let mut seen_str: HashSet<usize> = HashSet::new();
        let mut seen_bytes: HashSet<usize> = HashSet::new();
        bytes += self.rows.capacity() * std::mem::size_of::<Vec<RawValue>>();
        for row in &self.rows {
            bytes += row.capacity() * std::mem::size_of::<RawValue>();
            bytes += row
                .iter()
                .map(|v| value_heap_bytes_shared(v, &mut seen_str, &mut seen_bytes))
                .sum::<usize>();
        }
        if !self.prefixes.is_empty() {
            bytes += self.prefixes.capacity() * std::mem::size_of::<Vec<RawValue>>();
            for prefix in &self.prefixes {
                bytes += prefix.capacity() * std::mem::size_of::<RawValue>();
                bytes += prefix
                    .iter()
                    .map(|v| value_heap_bytes_shared(v, &mut seen_str, &mut seen_bytes))
                    .sum::<usize>();
            }
        }
        bytes
    }
}

/// Heap bytes of one cell, counting shared string/bytes allocations once per
/// table (keyed by their heap data pointer).
fn value_heap_bytes_shared(
    value: &RawValue,
    seen_str: &mut HashSet<usize>,
    seen_bytes: &mut HashSet<usize>,
) -> usize {
    match value {
        RawValue::Null | RawValue::Bool(_) | RawValue::Number(_) | RawValue::Guid(_) => 0,
        RawValue::String(s) | RawValue::Date(s) => {
            let key = s.as_ptr() as usize;
            if seen_str.insert(key) {
                // `Arc<str>` header (two refcounts) + text bytes.
                2 * std::mem::size_of::<usize>() + s.len()
            } else {
                0
            }
        }
        RawValue::Bytes(b) => {
            let key = b.as_ptr() as usize;
            if seen_bytes.insert(key) {
                2 * std::mem::size_of::<usize>() + b.len()
            } else {
                0
            }
        }
        RawValue::Ref(r) => std::mem::size_of::<RawRef>() + r.id.capacity(),
        RawValue::List(items) => items
            .iter()
            .map(|v| std::mem::size_of::<RawValue>() + value_heap_bytes_shared(v, seen_str, seen_bytes))
            .sum(),
    }
}

/// Storage policy for the raw table store (W27-3).
///
/// * `Compact` (default; also accepts `compact`/`lazy` in the environment):
///   rows are encoded into a compact byte stream with pooled strings, byte
///   payloads and reference ids; a table is materialized on demand.
/// * `Full`: the legacy eager [`RawTable`] representation (every row is a
///   `Vec<RawValue>`), still with shared strings and interned reference table
///   names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawStoreMode {
    Compact,
    Full,
}

impl Default for RawStoreMode {
    fn default() -> Self {
        RawStoreMode::Compact
    }
}

impl RawStoreMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            RawStoreMode::Compact => "compact",
            RawStoreMode::Full => "full",
        }
    }

    pub fn parse(value: &str) -> RawStoreMode {
        match value.trim().to_ascii_lowercase().as_str() {
            "full" | "eager" => RawStoreMode::Full,
            _ => RawStoreMode::Compact,
        }
    }

    /// Reads `REMOVE1C_RAW_MODE` (`full` or `compact`/`lazy`). An explicit,
    /// non-empty value always wins (kept for backwards compatibility).
    /// Otherwise the mode follows the storage settings via
    /// [`RawStoreMode::from_settings`].
    pub fn from_env() -> RawStoreMode {
        match std::env::var("REMOVE1C_RAW_MODE") {
            Ok(value) if !value.trim().is_empty() => RawStoreMode::parse(&value),
            _ => RawStoreMode::from_settings(&super::storage::storage_settings()),
        }
    }

    /// Default mode implied by [`StorageSettings`](super::storage::StorageSettings).
    ///
    /// The compact encoding stays the default in every storage mode (W27-3):
    /// it is smaller and decodes on demand, which matches `disk`/`hybrid`'s
    /// bounded-memory policy as well as `memory`/`auto`. `raw_cache_mb`
    /// budgets decoded raw data (reported through `memory_status` and clamped
    /// by memory limits via `resolved_raw_cache_bytes`); it does **not** switch
    /// the store to the eager `Full` layout or spill tables to disk — compact
    /// raw tables stay in RAM. Use the explicit `REMOVE1C_RAW_MODE=full`
    /// override for the eager layout.
    pub fn from_settings(settings: &super::storage::StorageSettings) -> RawStoreMode {
        match settings.resolved_mode() {
            super::storage::StorageMode::Disk
            | super::storage::StorageMode::Hybrid
            | super::storage::StorageMode::Memory
            | super::storage::StorageMode::Auto => RawStoreMode::Compact,
        }
    }
}

fn table_full_name(schema: &SchemaTable) -> String {
    if schema.kind == "I" && !schema.owner.is_empty() {
        format!("{}_{}", schema.owner, schema.name)
    } else {
        schema.name.clone()
    }
}

// ---- Compact raw table representation --------------------------------

const TAG_NULL: u8 = 0;
const TAG_FALSE: u8 = 1;
const TAG_TRUE: u8 = 2;
const TAG_NUMBER: u8 = 3;
const TAG_STRING: u8 = 4;
const TAG_DATE: u8 = 5;
const TAG_GUID: u8 = 6;
const TAG_BYTES: u8 = 7;
const TAG_REF: u8 = 8;
const TAG_LIST: u8 = 9;

fn write_varint(out: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn read_varint(data: &[u8], pos: &mut usize) -> u32 {
    let mut value = 0u32;
    let mut shift = 0u32;
    loop {
        let byte = *data
            .get(*pos)
            .expect("compact raw table: varint past end of data");
        *pos += 1;
        value |= ((byte & 0x7f) as u32) << shift;
        if byte & 0x80 == 0 || shift >= 28 {
            return value;
        }
        shift += 7;
    }
}

/// Compact encoded table: metadata plus a self-delimiting cell stream.
/// Strings (String/Date), binary payloads and reference ids are interned in
/// per-table pools; reference table names use the global [`InternedName`] id.
struct CompactRawTable {
    name: String,
    schema_name: String,
    kind: String,
    owner: String,
    fields: Vec<String>,
    field_types: Vec<Vec<String>>,
    strings: Vec<Box<str>>,
    bytes: Vec<Box<[u8]>>,
    ref_ids: Vec<Box<[u8]>>,
    data: Vec<u8>,
    row_count: usize,
    has_prefixes: bool,
}

impl CompactRawTable {
    fn approx_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<CompactRawTable>()
            + self.name.len()
            + self.schema_name.len()
            + self.kind.len()
            + self.owner.len();
        bytes += self.fields.capacity() * std::mem::size_of::<String>()
            + self.fields.iter().map(String::len).sum::<usize>();
        bytes += self.field_types.capacity() * std::mem::size_of::<Vec<String>>();
        for types in &self.field_types {
            bytes += types.capacity() * std::mem::size_of::<String>()
                + types.iter().map(String::len).sum::<usize>();
        }
        bytes += self.strings.capacity() * std::mem::size_of::<Box<str>>()
            + self.strings.iter().map(|s| s.len()).sum::<usize>();
        bytes += self.bytes.capacity() * std::mem::size_of::<Box<[u8]>>()
            + self.bytes.iter().map(|b| b.len()).sum::<usize>();
        bytes += self.ref_ids.capacity() * std::mem::size_of::<Box<[u8]>>()
            + self.ref_ids.iter().map(|b| b.len()).sum::<usize>();
        bytes += self.data.capacity();
        bytes
    }

    fn materialize(&self) -> RawTable {
        let strings: Vec<SharedStr> = self
            .strings
            .iter()
            .map(|s| SharedStr::from(s.as_ref()))
            .collect();
        let bytes: Vec<SharedBytes> = self
            .bytes
            .iter()
            .map(|b| SharedBytes::from(b.as_ref()))
            .collect();
        let mut decoder = CompactDecoder {
            strings: &strings,
            bytes: &bytes,
            ref_ids: &self.ref_ids,
            data: &self.data,
            pos: 0,
        };
        let columns = self.fields.len();
        let mut rows = Vec::with_capacity(self.row_count);
        let mut prefixes = if self.has_prefixes {
            Vec::with_capacity(self.row_count)
        } else {
            Vec::new()
        };
        for _ in 0..self.row_count {
            let prefix_len = read_varint(decoder.data, &mut decoder.pos) as usize;
            if self.has_prefixes {
                let mut prefix = Vec::with_capacity(prefix_len);
                for _ in 0..prefix_len {
                    prefix.push(decoder.cell());
                }
                prefixes.push(prefix);
            }
            let mut row = Vec::with_capacity(columns);
            for _ in 0..columns {
                row.push(decoder.cell());
            }
            rows.push(row);
        }
        RawTable {
            name: self.name.clone(),
            schema_name: self.schema_name.clone(),
            kind: self.kind.clone(),
            owner: self.owner.clone(),
            fields: self.fields.clone(),
            field_types: self.field_types.clone(),
            rows,
            prefixes,
        }
    }
}

struct CompactDecoder<'a> {
    strings: &'a [SharedStr],
    bytes: &'a [SharedBytes],
    ref_ids: &'a [Box<[u8]>],
    data: &'a [u8],
    pos: usize,
}

impl<'a> CompactDecoder<'a> {
    fn cell(&mut self) -> RawValue {
        let tag = *self
            .data
            .get(self.pos)
            .expect("compact raw table: cell tag past end of data");
        self.pos += 1;
        match tag {
            TAG_NULL => RawValue::Null,
            TAG_FALSE => RawValue::Bool(false),
            TAG_TRUE => RawValue::Bool(true),
            TAG_NUMBER => {
                let mut raw = [0u8; 8];
                raw.copy_from_slice(
                    self.data
                        .get(self.pos..self.pos + 8)
                        .expect("compact raw table: truncated number"),
                );
                self.pos += 8;
                RawValue::Number(f64::from_le_bytes(raw))
            }
            TAG_STRING => {
                let id = read_varint(self.data, &mut self.pos) as usize;
                RawValue::String(self.strings[id].clone())
            }
            TAG_DATE => {
                let id = read_varint(self.data, &mut self.pos) as usize;
                RawValue::Date(self.strings[id].clone())
            }
            TAG_GUID => {
                let mut guid = [0u8; 16];
                guid.copy_from_slice(
                    self.data
                        .get(self.pos..self.pos + 16)
                        .expect("compact raw table: truncated guid"),
                );
                self.pos += 16;
                RawValue::Guid(guid)
            }
            TAG_BYTES => {
                let id = read_varint(self.data, &mut self.pos) as usize;
                RawValue::Bytes(self.bytes[id].clone())
            }
            TAG_REF => {
                let table_id = read_varint(self.data, &mut self.pos);
                let id_id = read_varint(self.data, &mut self.pos) as usize;
                let source = &self.ref_ids[id_id];
                let id = if source.is_empty() {
                    Vec::new()
                } else {
                    source.to_vec()
                };
                RawValue::Ref(Box::new(RawRef {
                    table: InternedName::from_raw_id(table_id),
                    id,
                }))
            }
            TAG_LIST => {
                let len = read_varint(self.data, &mut self.pos) as usize;
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(self.cell());
                }
                RawValue::List(items.into_boxed_slice())
            }
            other => panic!("compact raw table: unknown cell tag {}", other),
        }
    }
}

struct CompactTableBuilder {
    name: String,
    schema_name: String,
    kind: String,
    owner: String,
    fields: Vec<String>,
    field_types: Vec<Vec<String>>,
    field_hints: Vec<Option<InternedName>>,
    owner_name: InternedName,
    strings: HashMap<Box<str>, u32>,
    bytes: HashMap<Box<[u8]>, u32>,
    ref_ids: HashMap<Box<[u8]>, u32>,
    data: Vec<u8>,
    row_count: usize,
    has_prefixes: bool,
}

impl CompactTableBuilder {
    fn new(schema: &SchemaTable) -> CompactTableBuilder {
        let name = table_full_name(schema);
        let fields: Vec<String> = schema.fields.iter().map(|f| f.name.clone()).collect();
        let field_types: Vec<Vec<String>> = schema
            .fields
            .iter()
            .map(|f| f.types.iter().map(type_label).collect())
            .collect();
        let field_hints = schema
            .fields
            .iter()
            .map(|f| ref_hint(f).map(InternedName::from))
            .collect();
        let mut strings: HashMap<Box<str>, u32> = HashMap::new();
        strings.insert(Box::from(""), 0);
        let mut bytes: HashMap<Box<[u8]>, u32> = HashMap::new();
        bytes.insert(Vec::new().into_boxed_slice(), 0);
        let mut ref_ids: HashMap<Box<[u8]>, u32> = HashMap::new();
        ref_ids.insert(Vec::new().into_boxed_slice(), 0);
        let capacity = fields.len() * 8;
        CompactTableBuilder {
            name,
            schema_name: schema.name.clone(),
            kind: schema.kind.clone(),
            owner: schema.owner.clone(),
            fields,
            field_types,
            field_hints,
            owner_name: InternedName::from(schema.owner.as_str()),
            strings,
            bytes,
            ref_ids,
            data: Vec::with_capacity(capacity),
            row_count: 0,
            has_prefixes: false,
        }
    }

    fn field_hint(&self, index: usize) -> Option<InternedName> {
        self.field_hints.get(index).copied().flatten()
    }

    fn string_id(&mut self, value: &str) -> u32 {
        if let Some(&id) = self.strings.get(value) {
            return id;
        }
        let id = self.strings.len() as u32;
        self.strings.insert(Box::from(value), id);
        id
    }

    fn bytes_id(&mut self, value: &[u8]) -> u32 {
        if let Some(&id) = self.bytes.get(value) {
            return id;
        }
        let id = self.bytes.len() as u32;
        self.bytes.insert(value.to_vec().into_boxed_slice(), id);
        id
    }

    fn ref_id(&mut self, value: &[u8]) -> u32 {
        if let Some(&id) = self.ref_ids.get(value) {
            return id;
        }
        let id = self.ref_ids.len() as u32;
        self.ref_ids.insert(value.to_vec().into_boxed_slice(), id);
        id
    }

    fn push_null(&mut self) {
        self.data.push(TAG_NULL);
    }

    fn push_bool(&mut self, value: bool) {
        self.data.push(if value { TAG_TRUE } else { TAG_FALSE });
    }

    fn push_number(&mut self, value: f64) {
        self.data.push(TAG_NUMBER);
        self.data.extend_from_slice(&value.to_le_bytes());
    }

    fn push_string(&mut self, value: &str) {
        let id = self.string_id(value);
        self.data.push(TAG_STRING);
        write_varint(&mut self.data, id);
    }

    fn push_date(&mut self, value: &str) {
        let id = self.string_id(value);
        self.data.push(TAG_DATE);
        write_varint(&mut self.data, id);
    }

    fn push_guid(&mut self, value: [u8; 16]) {
        self.data.push(TAG_GUID);
        self.data.extend_from_slice(&value);
    }

    fn push_bytes(&mut self, value: &[u8]) {
        let id = self.bytes_id(value);
        self.data.push(TAG_BYTES);
        write_varint(&mut self.data, id);
    }

    fn push_ref(&mut self, table: InternedName, id: &[u8]) {
        self.data.push(TAG_REF);
        write_varint(&mut self.data, table.id());
        let id_id = self.ref_id(id);
        write_varint(&mut self.data, id_id);
    }

    fn push_list_header(&mut self, len: usize) {
        self.data.push(TAG_LIST);
        write_varint(&mut self.data, len as u32);
    }

    fn push_value(&mut self, value: &RawValue) {
        match value {
            RawValue::Null => self.push_null(),
            RawValue::Bool(flag) => self.push_bool(*flag),
            RawValue::Number(number) => self.push_number(*number),
            RawValue::String(text) => self.push_string(text),
            RawValue::Date(text) => self.push_date(text),
            RawValue::Guid(guid) => self.push_guid(*guid),
            RawValue::Bytes(bytes) => self.push_bytes(bytes),
            RawValue::Ref(reference) => self.push_ref(reference.table, &reference.id),
            RawValue::List(items) => {
                self.push_list_header(items.len());
                for item in items.iter() {
                    self.push_value(item);
                }
            }
        }
    }

    /// Encodes one loose DT value the same way [`decode_loose_value`] does.
    fn push_loose_dt(&mut self, value: Option<&DtValue>) {
        match value {
            None => self.push_null(),
            Some(DtValue::Num(n)) => self.push_number(*n as f64),
            Some(DtValue::Str(s)) => self.push_string(s.as_str()),
            Some(DtValue::Bin(bytes)) => self.push_bytes(bytes),
            Some(DtValue::Guid(g)) => self.push_guid(*g),
            Some(DtValue::List(items)) => {
                self.push_list_header(items.len());
                for item in items {
                    self.push_loose_dt(Some(item));
                }
            }
        }
    }

    fn write_prefix_len(&mut self, len: usize) {
        write_varint(&mut self.data, len as u32);
    }

    /// Appends one row from already decoded cells (used for 1CD).
    fn push_row_values(&mut self, prefix: &[RawValue], cells: &[RawValue]) {
        write_varint(&mut self.data, prefix.len() as u32);
        if !prefix.is_empty() {
            self.has_prefixes = true;
            for value in prefix {
                self.push_value(value);
            }
        }
        for value in cells {
            self.push_value(value);
        }
        self.row_count += 1;
    }

    fn finish(self) -> CompactRawTable {
        let mut strings = vec![Box::<str>::from(""); self.strings.len()];
        for (value, id) in self.strings {
            strings[id as usize] = value;
        }
        let mut bytes = vec![Vec::new().into_boxed_slice(); self.bytes.len()];
        for (value, id) in self.bytes {
            bytes[id as usize] = value;
        }
        let mut ref_ids = vec![Vec::new().into_boxed_slice(); self.ref_ids.len()];
        for (value, id) in self.ref_ids {
            ref_ids[id as usize] = value;
        }
        CompactRawTable {
            name: self.name,
            schema_name: self.schema_name,
            kind: self.kind,
            owner: self.owner,
            fields: self.fields,
            field_types: self.field_types,
            strings,
            bytes,
            ref_ids,
            data: self.data,
            row_count: self.row_count,
            has_prefixes: self.has_prefixes,
        }
    }
}

/// Direct DT -> compact encoder for scalar single-type fields (the common
/// path, avoids allocating a temporary `RawValue` per cell). Mirrors
/// [`decode_typed_value`] branch for branch.
fn encode_typed_scalar_dt(
    out: &mut CompactTableBuilder,
    code: Option<&str>,
    hint: Option<InternedName>,
    value: Option<&DtValue>,
) {
    let Some(value) = value else {
        out.push_null();
        return;
    };
    match value {
        DtValue::Num(n) => match code {
            Some("T") => {
                let text = ticks_to_date(*n);
                out.push_date(&text);
            }
            Some("L") => out.push_bool(*n != 0),
            Some("N") => out.push_number(*n as f64),
            Some("S") if *n == 0 => out.push_string(""),
            Some("S") => {
                let text = dt_text(value);
                out.push_string(&text);
            }
            Some("R") | Some("E") | Some("B") if *n == 0 => {
                if code == Some("B") && hint.is_none() {
                    out.push_bytes(&[]);
                } else {
                    out.push_ref(hint.unwrap_or_else(InternedName::empty), &[]);
                }
            }
            Some("V") if *n == 0 => out.push_bytes(&[]),
            _ => out.push_number(*n as f64),
        },
        DtValue::Str(s) => match code {
            Some("N") => out.push_number(dt_number(value)),
            Some("T") => out.push_date(s.as_str()),
            _ => out.push_string(s.as_str()),
        },
        DtValue::Bin(bytes) => {
            if let Some(table) = hint {
                out.push_ref(table, bytes);
            } else if code == Some("S") {
                let text = dt_text(value);
                out.push_string(&text);
            } else {
                out.push_bytes(bytes);
            }
        }
        DtValue::Guid(g) => {
            if let Some(table) = hint {
                out.push_ref(table, &g[..]);
            } else {
                out.push_guid(*g);
            }
        }
        DtValue::List(items) => {
            out.push_list_header(items.len());
            for item in items {
                out.push_loose_dt(Some(item));
            }
        }
    }
}

/// Direct encoder for a generic two-slot reference (mirrors
/// [`decode_generic_reference_cell`]).
fn encode_generic_ref_dt(out: &mut CompactTableBuilder, values: &[Option<DtValue>]) {
    if values.iter().all(|v| v.is_none()) {
        out.push_null();
        return;
    }
    let mut id: Option<&[u8]> = None;
    let mut numeric_only = true;
    for value in values {
        match value {
            None => {}
            Some(DtValue::Guid(g)) => {
                id = Some(&g[..]);
                break;
            }
            Some(DtValue::Bin(b)) if !b.is_empty() => {
                id = Some(b.as_slice());
                break;
            }
            Some(DtValue::Num(_)) => {}
            Some(_) => numeric_only = false,
        }
    }
    match id {
        Some(id) => out.push_ref(InternedName::empty(), id),
        None if numeric_only => out.push_ref(InternedName::empty(), &[]),
        None => {
            out.push_list_header(values.len());
            for value in values {
                out.push_loose_dt(value.as_ref());
            }
        }
    }
}

fn encode_prefix_dt(
    out: &mut CompactTableBuilder,
    table: &SchemaTable,
    prefix: &[Option<DtValue>],
) {
    for (index, value) in prefix.iter().enumerate() {
        match value {
            Some(DtValue::Guid(g)) if index == 0 && !table.owner.is_empty() => {
                out.push_ref(out.owner_name, &g[..]);
            }
            Some(DtValue::Bin(b)) if index == 0 && !table.owner.is_empty() => {
                out.push_ref(out.owner_name, b);
            }
            other => out.push_loose_dt(other.as_ref()),
        }
    }
}

/// Direct encoder for schema-aligned fields (mirrors [`decode_fields_aligned`]).
fn encode_fields_aligned_dt(
    out: &mut CompactTableBuilder,
    fields: &[SchemaField],
    values: &[Option<DtValue>],
    skip_marked: bool,
) {
    let mut pos = 0usize;
    for (index, field) in fields.iter().enumerate() {
        if skip_marked && field.name.eq_ignore_ascii_case("Marked") {
            out.push_null();
            continue;
        }
        let width = field_row_width(field);
        if pos >= values.len() {
            out.push_null();
        } else {
            let end = (pos + width).min(values.len());
            let slice = &values[pos..end];
            if field.types.len() > 1 {
                let decoded = decode_union_cell(field, slice);
                out.push_value(&decoded);
            } else if width > 1 {
                encode_generic_ref_dt(out, slice);
            } else {
                let hint = out.field_hint(index);
                encode_typed_scalar_dt(
                    out,
                    field_code(field),
                    hint,
                    slice.first().and_then(|v| v.as_ref()),
                );
            }
        }
        pos += width;
    }
}

/// Direct row encoder with the same alignment rules as
/// [`decode_raw_row_with_prefix`].
fn encode_row_dt(out: &mut CompactTableBuilder, table: &SchemaTable, row: &[Option<DtValue>]) {
    let fields = &table.fields;
    let has_marked = fields
        .iter()
        .any(|f| f.name.eq_ignore_ascii_case("Marked"));
    let width_all: usize = fields.iter().map(field_row_width).sum();
    let width_no_marked: usize = fields
        .iter()
        .filter(|f| !f.name.eq_ignore_ascii_case("Marked"))
        .map(field_row_width)
        .sum();
    let empty: &[Option<DtValue>] = &[];
    let (prefix, aligned, skip_marked) = if table.kind == "I" && row.len() > width_all {
        let offset = row.len() - width_all;
        (&row[..offset], &row[offset..], false)
    } else if row.len() == width_all {
        (empty, row, false)
    } else if has_marked && row.len() == width_no_marked {
        (empty, row, true)
    } else if row.len() > width_all {
        let offset = row.len() - width_all;
        (&row[..offset], &row[offset..], false)
    } else {
        let skip_marked = has_marked && row.len() <= width_no_marked;
        (empty, row, skip_marked)
    };
    out.write_prefix_len(prefix.len());
    if !prefix.is_empty() {
        out.has_prefixes = true;
        encode_prefix_dt(out, table, prefix);
    }
    encode_fields_aligned_dt(out, fields, aligned, skip_marked);
    out.row_count += 1;
}

/// Name-indexed collection of raw tables (only tables that have rows).
///
/// Tables loaded from `.dt`/1CD are kept in the compact encoded form until
/// they are accessed (see [`RawStoreMode`]); tables inserted explicitly via
/// [`RawTableStore::insert`] are kept materialized.
pub struct RawTableStore {
    tables: BTreeMap<String, RawTableEntry>,
}

struct RawTableEntry {
    schema_name: String,
    row_count: usize,
    cells_count: usize,
    /// Compact bytes that have not been materialized yet; taken (and released)
    /// by the first `materialize()` call.
    compact: Mutex<Option<Arc<CompactRawTable>>>,
    materialized: OnceLock<RawTable>,
}

impl RawTableEntry {
    fn from_raw(table: RawTable) -> RawTableEntry {
        let schema_name = table.schema_name.clone();
        let row_count = table.row_count();
        let cells_count = table.rows.iter().map(Vec::len).sum();
        let materialized = OnceLock::new();
        let _ = materialized.set(table);
        RawTableEntry {
            schema_name,
            row_count,
            cells_count,
            compact: Mutex::new(None),
            materialized,
        }
    }

    fn from_compact(table: CompactRawTable) -> RawTableEntry {
        let schema_name = table.schema_name.clone();
        let row_count = table.row_count;
        let cells_count = row_count * table.fields.len();
        RawTableEntry {
            schema_name,
            row_count,
            cells_count,
            compact: Mutex::new(Some(Arc::new(table))),
            materialized: OnceLock::new(),
        }
    }

    fn materialize(&self) -> &RawTable {
        self.materialized.get_or_init(|| {
            let compact = self
                .compact
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .expect("raw table: compact data missing");
            compact.materialize()
        })
    }

    fn materialize_mut(&mut self) -> &mut RawTable {
        if self.materialized.get().is_none() {
            let compact = self
                .compact
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .expect("raw table: compact data missing");
            let _ = self.materialized.set(compact.materialize());
        }
        self.materialized
            .get_mut()
            .expect("raw table: materialization failed")
    }

    fn into_raw(self) -> RawTable {
        if let Some(table) = self.materialized.into_inner() {
            return table;
        }
        let compact = self
            .compact
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
            .expect("raw table: compact data missing");
        compact.materialize()
    }

    fn approx_bytes(&self) -> usize {
        if let Some(table) = self.materialized.get() {
            table.approx_bytes()
        } else {
            self.compact
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|c| c.approx_bytes())
                .unwrap_or(0)
        }
    }
}

impl fmt::Debug for RawTableStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawTableStore")
            .field("tables", &self.tables.keys().collect::<Vec<_>>())
            .field("rows", &self.total_rows())
            .finish()
    }
}

impl Clone for RawTableStore {
    fn clone(&self) -> Self {
        let tables = self
            .tables
            .iter()
            .map(|(name, entry)| {
                let compact = Mutex::new(
                    entry
                        .compact
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_ref()
                        .map(Arc::clone),
                );
                let materialized = OnceLock::new();
                if let Some(table) = entry.materialized.get() {
                    let _ = materialized.set(table.clone());
                }
                (
                    name.clone(),
                    RawTableEntry {
                        schema_name: entry.schema_name.clone(),
                        row_count: entry.row_count,
                        cells_count: entry.cells_count,
                        compact,
                        materialized,
                    },
                )
            })
            .collect();
        RawTableStore { tables }
    }
}

impl PartialEq for RawTableStore {
    fn eq(&self, other: &Self) -> bool {
        if self.tables.len() != other.tables.len() {
            return false;
        }
        self.tables.iter().all(|(name, left)| {
            other
                .tables
                .get(name)
                .map(|right| left.materialize() == right.materialize())
                .unwrap_or(false)
        })
    }
}

impl Default for RawTableStore {
    fn default() -> Self {
        RawTableStore {
            tables: BTreeMap::new(),
        }
    }
}

impl RawTableStore {
    pub fn new() -> RawTableStore {
        RawTableStore::default()
    }

    /// Insert (or replace) a table in materialized form. Empty tables are kept
    /// if inserted explicitly; the streaming collector skips them.
    pub fn insert(&mut self, table: RawTable) -> Option<RawTable> {
        let name = table.name.clone();
        self.tables
            .insert(name, RawTableEntry::from_raw(table))
            .map(RawTableEntry::into_raw)
    }

    fn insert_compact(&mut self, table: CompactRawTable) -> Option<RawTable> {
        let name = table.name.clone();
        self.tables
            .insert(name, RawTableEntry::from_compact(table))
            .map(RawTableEntry::into_raw)
    }

    /// Table by full name (`Reference53`, `Document56_VT57`) or by the short
    /// schema name of a sub-table (`VT57`). Materializes the table on demand.
    pub fn table(&self, name: &str) -> Option<&RawTable> {
        if let Some(entry) = self.tables.get(name) {
            return Some(entry.materialize());
        }
        self.tables
            .values()
            .find(|entry| entry.schema_name.eq_ignore_ascii_case(name))
            .map(RawTableEntry::materialize)
    }

    pub fn table_mut(&mut self, name: &str) -> Option<&mut RawTable> {
        if !self.tables.contains_key(name) {
            let key = self
                .tables
                .values()
                .find(|entry| entry.schema_name.eq_ignore_ascii_case(name))
                .map(|entry| entry.schema_name.clone())?;
            // Locate by schema name in the map keys.
            let full_key = self
                .tables
                .iter()
                .find(|(_, entry)| entry.schema_name == key)
                .map(|(k, _)| k.clone())?;
            return self.tables.get_mut(&full_key).map(|e| e.materialize_mut());
        }
        self.tables.get_mut(name).map(RawTableEntry::materialize_mut)
    }

    pub fn remove(&mut self, name: &str) -> Option<RawTable> {
        if let Some(entry) = self.tables.remove(name) {
            return Some(entry.into_raw());
        }
        let key = self
            .tables
            .iter()
            .find(|(_, entry)| entry.schema_name.eq_ignore_ascii_case(name))
            .map(|(key, _)| key.clone())?;
        self.tables.remove(&key).map(RawTableEntry::into_raw)
    }

    /// Names of the stored tables (sorted).
    pub fn table_names(&self) -> Vec<&str> {
        self.tables.keys().map(String::as_str).collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &RawTable)> {
        self.tables.iter().map(|(name, entry)| (name, entry.materialize()))
    }

    /// Number of stored tables (tables with rows).
    pub fn len(&self) -> usize {
        self.tables.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tables.is_empty()
    }

    pub fn total_rows(&self) -> usize {
        self.tables.values().map(|entry| entry.row_count).sum()
    }

    pub fn total_cells(&self) -> usize {
        self.tables.values().map(|entry| entry.cells_count).sum()
    }

    /// Approximate memory footprint of all stored tables in bytes (compact
    /// encoded size for tables that have not been materialized yet).
    pub fn approx_bytes(&self) -> usize {
        std::mem::size_of::<RawTableStore>()
            + self.tables.len() * std::mem::size_of::<(String, RawTableEntry)>()
            + self
                .tables
                .iter()
                .map(|(name, entry)| name.len() + entry.approx_bytes())
                .sum::<usize>()
    }

    /// The `n` tables with the most rows (descending row count, then name).
    pub fn top_tables(&self, n: usize) -> Vec<&RawTable> {
        let mut tables: Vec<(&String, &RawTableEntry)> = self.tables.iter().collect();
        tables.sort_by(|(a_name, a), (b_name, b)| {
            b.row_count
                .cmp(&a.row_count)
                .then_with(|| a_name.cmp(b_name))
        });
        tables.truncate(n);
        tables
            .into_iter()
            .map(|(_, entry)| entry.materialize())
            .collect()
    }

    pub fn clear(&mut self) {
        self.tables.clear();
    }
}

/// Reference target hint of a field: the first `R`/`B`/`E` schema type that
/// names a target table.
fn ref_hint(field: &SchemaField) -> Option<&str> {
    field
        .types
        .iter()
        .find(|t| matches!(t.code.as_str(), "R" | "B" | "E") && !t.ref_table.is_empty())
        .map(|t| t.ref_table.as_str())
}

fn field_code(field: &SchemaField) -> Option<&str> {
    field.types.first().map(|t| t.code.as_str())
}

fn decode_loose_value(value: Option<&DtValue>) -> RawValue {
    match value {
        None => RawValue::Null,
        Some(DtValue::Num(n)) => RawValue::Number(*n as f64),
        Some(DtValue::Str(s)) => RawValue::String(s.as_str().into()),
        Some(DtValue::Bin(bytes)) => RawValue::Bytes(bytes.as_slice().into()),
        Some(DtValue::Guid(g)) => RawValue::Guid(*g),
        Some(DtValue::List(items)) => RawValue::List(
            items
                .iter()
                .map(|item| decode_loose_value(Some(item)))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        ),
    }
}

/// Number of raw DT row values occupied by one schema field.
///
/// Matches the real `.dt` layout verified on the real configurations (and the
/// typed loader's [`super::dt_load::dt_field_row_width`]):
///
/// * a multi-type (union) field is a leading type tag (`1..8`) plus one slot
///   per concrete type in schema order, skipping the `E` wildcard marker; a
///   generic `R`/`E` reference (no target table) takes two slots (`table id` +
///   object id) and an explicit `R/Table` reference takes one;
/// * a single generic `R`/`E` reference takes two slots;
/// * every other single-type field takes one slot.
pub fn field_row_width(field: &SchemaField) -> usize {
    if field.types.len() <= 1 {
        return match field.types.first() {
            Some(ty) if is_generic_ref(ty) => 2,
            _ => 1,
        };
    }
    let mut width = 1usize; // leading type tag
    for ty in &field.types {
        if ty.code == "E" {
            continue;
        }
        width += if is_generic_ref(ty) { 2 } else { 1 };
    }
    width
}

fn is_generic_ref(ty: &SchemaType) -> bool {
    matches!(ty.code.as_str(), "R" | "E") && ty.ref_table.is_empty()
}

/// Decodes one field value according to its schema field type.
///
/// The actual DT value kind is authoritative for preserving data: a GUID or
/// binary value in a reference-typed field becomes a [`RawValue::Ref`] carrying
/// the `SchemaType.ref_table` hint and the raw id bytes; a binary value in a
/// non-reference field becomes [`RawValue::Bytes`]; a string in a non-string
/// field stays a string; dates become [`RawValue::Date`], numbers
/// [`RawValue::Number`], booleans [`RawValue::Bool`].
///
/// Real dumps encode the empty/default value of non-numeric fields as the
/// numeric zero (`Num(0)`): empty string (`S` -> `String("")`), empty version
/// or binary (`V`/`B` -> empty `Bytes`), empty reference (`R`/`E` -> `Ref`
/// with an empty id), empty date (`T` -> `01.01.0001 00:00:00`), `false` for
/// `L`, `0` for `N`. Absent fields are `None` (the row has no value slot) and
/// always become [`RawValue::Null`].
pub fn decode_raw_field(field: Option<&SchemaField>, value: Option<&DtValue>) -> RawValue {
    decode_typed_value(field.and_then(field_code), field.and_then(ref_hint), value)
}

fn decode_type_value(ty: &SchemaType, value: Option<&DtValue>) -> RawValue {
    let hint = if matches!(ty.code.as_str(), "R" | "B" | "E") && !ty.ref_table.is_empty() {
        Some(ty.ref_table.as_str())
    } else {
        None
    };
    decode_typed_value(Some(ty.code.as_str()), hint, value)
}

fn decode_typed_value(
    code: Option<&str>,
    hint: Option<&str>,
    value: Option<&DtValue>,
) -> RawValue {
    let Some(value) = value else {
        return RawValue::Null;
    };
    match value {
        DtValue::Num(n) => match code {
            Some("T") => RawValue::Date(ticks_to_date(*n).into()),
            Some("L") => RawValue::Bool(*n != 0),
            Some("N") => RawValue::Number(*n as f64),
            Some("S") if *n == 0 => RawValue::String("".into()),
            Some("S") => RawValue::String(dt_text(value).into()),
            Some("R") | Some("E") | Some("B") if *n == 0 => {
                if code == Some("B") && hint.is_none() {
                    // Binary zero of a plain binary field.
                    RawValue::Bytes(Vec::new().into())
                } else {
                    RawValue::Ref(Box::new(RawRef {
                        table: InternedName::from(hint.unwrap_or("")),
                        id: Vec::new(),
                    }))
                }
            }
            Some("V") if *n == 0 => RawValue::Bytes(Vec::new().into()),
            _ => RawValue::Number(*n as f64),
        },
        DtValue::Str(s) => match code {
            Some("N") => RawValue::Number(dt_number(value)),
            Some("T") => RawValue::Date(s.as_str().into()),
            _ => RawValue::String(s.as_str().into()),
        },
        DtValue::Bin(bytes) => {
            if let Some(table) = hint {
                RawValue::Ref(Box::new(RawRef {
                    table: InternedName::from(table),
                    id: bytes.clone(),
                }))
            } else if code == Some("S") {
                RawValue::String(dt_text(value).into())
            } else {
                RawValue::Bytes(bytes.as_slice().into())
            }
        }
        DtValue::Guid(g) => {
            if let Some(table) = hint {
                RawValue::Ref(Box::new(RawRef {
                    table: InternedName::from(table),
                    id: g.to_vec(),
                }))
            } else {
                RawValue::Guid(*g)
            }
        }
        DtValue::List(items) => RawValue::List(
            items
                .iter()
                .map(|item| decode_loose_value(Some(item)))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        ),
    }
}

/// Decodes the leading values of a row that are outside the schema field list
/// (for `VT*` rows: the parent id followed by service columns). The first
/// value becomes a [`RawValue::Ref`] to the owning table when the table has an
/// owner and the value is a GUID/binary id.
fn decode_prefix(table: &SchemaTable, prefix: &[Option<DtValue>]) -> Vec<RawValue> {
    let mut out = Vec::with_capacity(prefix.len());
    for (index, value) in prefix.iter().enumerate() {
        let decoded = match value {
            Some(DtValue::Guid(g)) if index == 0 && !table.owner.is_empty() => {
                RawValue::Ref(Box::new(RawRef {
                    table: InternedName::from(table.owner.as_str()),
                    id: g.to_vec(),
                }))
            }
            Some(DtValue::Bin(b)) if index == 0 && !table.owner.is_empty() => {
                RawValue::Ref(Box::new(RawRef {
                    table: InternedName::from(table.owner.as_str()),
                    id: b.clone(),
                }))
            }
            other => decode_loose_value(other.as_ref()),
        };
        out.push(decoded);
    }
    out
}

fn loose_slots(values: &[Option<DtValue>]) -> RawValue {
    RawValue::List(
        values
            .iter()
            .map(|v| decode_loose_value(v.as_ref()))
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    )
}

/// Decodes the two slots (`table id` + object id) of a generic `R`/`E`
/// reference (no target table) into [`RawValue::Ref`] with an empty table
/// hint; an empty/zero reference keeps an empty id (queries map it to
/// `Undefined`).
fn decode_generic_reference_cell(values: &[Option<DtValue>]) -> RawValue {
    if values.iter().all(|v| v.is_none()) {
        return RawValue::Null;
    }
    let mut id: Option<Vec<u8>> = None;
    let mut numeric_only = true;
    for value in values {
        match value {
            None => {}
            Some(DtValue::Guid(g)) => {
                id = Some(g.to_vec());
                break;
            }
            Some(DtValue::Bin(b)) if !b.is_empty() => {
                id = Some(b.clone());
                break;
            }
            Some(DtValue::Num(_)) => {}
            Some(_) => numeric_only = false,
        }
    }
    match id {
        Some(id) => RawValue::Ref(Box::new(RawRef {
            table: InternedName::empty(),
            id,
        })),
        None if numeric_only => RawValue::Ref(Box::new(RawRef {
            table: InternedName::empty(),
            id: Vec::new(),
        })),
        None => loose_slots(values),
    }
}

/// Decodes a multi-type (union) field cell: slot 0 is the type tag
/// (`1` undefined/empty, `2` bool, `3` number, `4` date, `5` string,
/// `6`/`7` binary/version, `8` reference), followed by one slot per concrete
/// type in schema order (skipping the `E` wildcard marker; generic references
/// take two slots). Mirrors the typed loader's slot decoding.
fn decode_union_cell(field: &SchemaField, values: &[Option<DtValue>]) -> RawValue {
    if values.iter().all(|v| v.is_none()) {
        return RawValue::Null;
    }
    let tag = match values.first().and_then(|v| v.as_ref()) {
        Some(DtValue::Num(n)) => *n,
        Some(DtValue::Str(text)) => text.trim().parse::<i64>().unwrap_or(-1),
        Some(_) => return loose_slots(values),
        None => return loose_slots(values),
    };
    if tag == 0 || tag == 1 {
        return RawValue::Null;
    }
    let tag_code = match tag {
        2 => "L",
        3 => "N",
        4 => "T",
        5 => "S",
        6 => "B",
        7 => "V",
        8 => "R",
        _ => return loose_slots(values),
    };
    let mut start = 1usize;
    let mut candidates: Vec<(&SchemaType, usize, usize)> = Vec::new();
    for ty in &field.types {
        if ty.code == "E" {
            continue;
        }
        let width = if is_generic_ref(ty) { 2 } else { 1 };
        candidates.push((ty, start, width));
        start += width;
    }
    let slice = |slot_start: usize, width: usize| -> &[Option<DtValue>] {
        if slot_start >= values.len() {
            &[]
        } else {
            let end = (slot_start + width).min(values.len());
            &values[slot_start..end]
        }
    };
    let mut fallback: Option<RawValue> = None;
    for (ty, slot_start, width) in candidates {
        let matches_type = match tag {
            8 => matches!(ty.code.as_str(), "R" | "E"),
            6 => matches!(ty.code.as_str(), "B" | "V"),
            7 => matches!(ty.code.as_str(), "V" | "B"),
            _ => ty.code == tag_code,
        };
        if !matches_type {
            continue;
        }
        let sub = slice(slot_start, width);
        if tag_code == "R" {
            let decoded = if is_generic_ref(ty) {
                decode_generic_reference_cell(sub)
            } else {
                decode_type_value(ty, sub.first().and_then(|v| v.as_ref()))
            };
            if matches!(&decoded, RawValue::Ref(r) if !r.id.is_empty()) {
                return decoded;
            }
            if fallback.is_none() {
                fallback = Some(decoded);
            }
            continue;
        }
        return decode_type_value(ty, sub.first().and_then(|v| v.as_ref()));
    }
    fallback.unwrap_or(RawValue::Null)
}

/// Decodes one schema field from the `values` slice that occupies its raw
/// row width: a scalar for ordinary fields, a union-tag/slot value for
/// composite (multi-type) fields, and a [`RawValue::Ref`] for generic
/// two-slot references.
fn decode_field_slice(field: &SchemaField, values: &[Option<DtValue>]) -> RawValue {
    if field.types.len() > 1 {
        decode_union_cell(field, values)
    } else if field_row_width(field) > 1 {
        decode_generic_reference_cell(values)
    } else {
        decode_raw_field(Some(field), values.first().and_then(|v| v.as_ref()))
    }
}

/// Decodes `fields` from `values`, advancing by [`field_row_width`] per field.
/// Missing trailing values (short rows) become `Null`; `skip_marked` leaves
/// the `Marked` field `Null` without consuming values.
fn decode_fields_aligned(
    fields: &[SchemaField],
    values: &[Option<DtValue>],
    skip_marked: bool,
) -> Vec<RawValue> {
    let mut cells = Vec::with_capacity(fields.len());
    let mut pos = 0usize;
    for field in fields {
        if skip_marked && field.name.eq_ignore_ascii_case("Marked") {
            cells.push(RawValue::Null);
            continue;
        }
        let width = field_row_width(field);
        if pos >= values.len() {
            cells.push(RawValue::Null);
        } else {
            let end = (pos + width).min(values.len());
            cells.push(decode_field_slice(field, &values[pos..end]));
        }
        pos += width;
    }
    cells
}

/// Decodes a row into schema-aligned cells and (possibly empty) leading prefix
/// values.
///
/// Alignment rules (verified against both real dumps):
///
/// * every schema field occupies [`field_row_width`] values (1 normally,
///   1 tag + concrete slots for a union field, 2 for a generic reference);
/// * real `VT*` (and other inline) rows start with extra prefix values
///   (parent id + service columns): the schema fields are right-aligned to
///   the tail of the row and the leading values are returned as the prefix;
/// * object rows usually omit the `Marked` column even though it is in the
///   schema: when the row length matches the width without `Marked`, the
///   `Marked` cell becomes `Null` and later fields stay aligned;
/// * otherwise a shorter row (missing trailing fields, e.g. `ExtensionsInfo`
///   rows without `Version`) maps the available values from the start and
///   fills the rest with `Null`;
/// * a top-level row longer than its schema width (should not happen in the
///   tested dumps) preserves the leading extras as prefix and right-aligns.
pub fn decode_raw_row_with_prefix(
    table: &SchemaTable,
    row: &[Option<DtValue>],
) -> (Vec<RawValue>, Vec<RawValue>) {
    let fields = &table.fields;
    let has_marked = fields
        .iter()
        .any(|f| f.name.eq_ignore_ascii_case("Marked"));
    let width_all: usize = fields.iter().map(field_row_width).sum();
    let width_no_marked: usize = fields
        .iter()
        .filter(|f| !f.name.eq_ignore_ascii_case("Marked"))
        .map(field_row_width)
        .sum();

    if table.kind == "I" && row.len() > width_all {
        let offset = row.len() - width_all;
        let prefix = decode_prefix(table, &row[..offset]);
        let cells = decode_fields_aligned(fields, &row[offset..], false);
        return (prefix, cells);
    }
    if row.len() == width_all {
        return (Vec::new(), decode_fields_aligned(fields, row, false));
    }
    if has_marked && row.len() == width_no_marked {
        return (Vec::new(), decode_fields_aligned(fields, row, true));
    }
    if row.len() > width_all {
        let offset = row.len() - width_all;
        let prefix = decode_prefix(table, &row[..offset]);
        let cells = decode_fields_aligned(fields, &row[offset..], false);
        return (prefix, cells);
    }
    let skip_marked = has_marked && row.len() <= width_no_marked;
    (Vec::new(), decode_fields_aligned(fields, row, skip_marked))
}

/// Decodes one row into schema-aligned cells (one [`RawValue`] per schema
/// field). Leading values beyond the schema fields (`VT*` prefixes) are not
/// included; use [`decode_raw_row_with_prefix`] to get them too. Absent or
/// `None` values become [`RawValue::Null`].
pub fn decode_raw_row(table: &SchemaTable, row: &[Option<DtValue>]) -> Vec<RawValue> {
    decode_raw_row_with_prefix(table, row).1
}

/// Flattens the schema in the order the `.dt` `DataBase` section lists table
/// slots: depth-first, each table immediately followed by its sub-tables (see
/// [`super::dt_load::flatten_schema_tables`] for the real-dump row-shape
/// evidence). References are returned alongside the names from
/// [`super::dt_load::flatten_schema_tables`].
pub fn flatten_schema_table_refs(schema: &DbSchema) -> Vec<&SchemaTable> {
    fn walk<'a>(table: &'a SchemaTable, out: &mut Vec<&'a SchemaTable>) {
        out.push(table);
        for sub in &table.sub_tables {
            walk(sub, out);
        }
    }
    let mut out = Vec::with_capacity(schema.tables.len());
    for table in &schema.tables {
        walk(table, &mut out);
    }
    out
}

struct RawTableBuilder<'a> {
    schema: &'a SchemaTable,
    table: RawTable,
}

impl<'a> RawTableBuilder<'a> {
    fn new(schema: &'a SchemaTable) -> Self {
        RawTableBuilder {
            schema,
            table: RawTable::from_schema(schema),
        }
    }

    fn push(&mut self, row: &[Option<DtValue>]) {
        let (prefix, cells) = decode_raw_row_with_prefix(self.schema, row);
        if !prefix.is_empty() {
            if self.table.prefixes.is_empty() {
                self.table
                    .prefixes
                    .resize_with(self.table.rows.len(), Vec::new);
            }
            self.table.prefixes.push(prefix);
        } else if !self.table.prefixes.is_empty() {
            self.table.prefixes.push(Vec::new());
        }
        self.table.rows.push(cells);
    }
}

enum CurrentTableBuilder<'a> {
    Compact {
        index: usize,
        schema: &'a SchemaTable,
        table: CompactTableBuilder,
    },
    Full {
        index: usize,
        builder: RawTableBuilder<'a>,
    },
}

impl<'a> CurrentTableBuilder<'a> {
    fn index(&self) -> usize {
        match self {
            CurrentTableBuilder::Compact { index, .. } => *index,
            CurrentTableBuilder::Full { index, .. } => *index,
        }
    }
}

/// Streaming collector for all tables of a `.dt` dump.
///
/// Feed rows in `DataBase` order via [`RawTableCollector::push_row`] with the
/// table index from `DtReader::read_database` (an index into
/// [`flatten_schema_table_refs`]); call [`RawTableCollector::finish`] to obtain
/// the [`RawTableStore`]. Tables with zero rows are skipped.
pub struct RawTableCollector<'a> {
    flat: Vec<&'a SchemaTable>,
    store: RawTableStore,
    mode: RawStoreMode,
    current: Option<CurrentTableBuilder<'a>>,
    row_count: usize,
    unknown_rows: usize,
}

impl<'a> RawTableCollector<'a> {
    pub fn new(schema: &'a DbSchema) -> Self {
        RawTableCollector::with_mode(schema, RawStoreMode::from_env())
    }

    /// Creates a collector with an explicit storage policy.
    pub fn with_mode(schema: &'a DbSchema, mode: RawStoreMode) -> Self {
        RawTableCollector {
            flat: flatten_schema_table_refs(schema),
            store: RawTableStore::default(),
            mode,
            current: None,
            row_count: 0,
            unknown_rows: 0,
        }
    }

    fn start_table(&mut self, index: usize, schema: &'a SchemaTable) {
        let builder = match self.mode {
            RawStoreMode::Compact => CurrentTableBuilder::Compact {
                index,
                schema,
                table: CompactTableBuilder::new(schema),
            },
            RawStoreMode::Full => CurrentTableBuilder::Full {
                index,
                builder: RawTableBuilder::new(schema),
            },
        };
        self.current = Some(builder);
    }

    fn flush(&mut self) {
        if let Some(builder) = self.current.take() {
            match builder {
                CurrentTableBuilder::Compact { table, .. } => {
                    if table.row_count > 0 {
                        self.store.insert_compact(table.finish());
                    }
                }
                CurrentTableBuilder::Full { builder, .. } => {
                    if !builder.table.rows.is_empty() {
                        self.store.insert(builder.table);
                    }
                }
            }
        }
    }

    /// Adds one decoded dump row for the table at `index` in flattened schema
    /// order.
    pub fn push_row(&mut self, index: usize, row: &[Option<DtValue>]) {
        if self.current.as_ref().map(|b| b.index()) != Some(index) {
            self.flush();
            match self.flat.get(index) {
                Some(schema) => {
                    let schema: &'a SchemaTable = schema;
                    self.start_table(index, schema);
                }
                None => {
                    self.unknown_rows += 1;
                    return;
                }
            }
        }
        if let Some(builder) = self.current.as_mut() {
            match builder {
                CurrentTableBuilder::Compact {
                    schema, table, ..
                } => encode_row_dt(table, schema, row),
                CurrentTableBuilder::Full { builder, .. } => builder.push(row),
            }
            self.row_count += 1;
        }
    }

    /// Number of rows accepted so far.
    pub fn row_count(&self) -> usize {
        self.row_count
    }

    /// Rows whose table index was outside the flattened schema.
    pub fn unknown_rows(&self) -> usize {
        self.unknown_rows
    }

    /// Flushes the last table and returns the store.
    pub fn finish(mut self) -> RawTableStore {
        self.flush();
        self.store
    }
}

/// Streams the `DataBase` section of a `.dt` dump once and returns every
/// schema table with rows as a typed [`RawTableStore`].
///
/// The schema must be the same `DBSchema` the dump was created with (see
/// [`super::dt_load::flatten_schema_tables`] for the table order). All tables
/// are decoded, including registers and object kinds that are not modeled.
/// The storage policy follows `REMOVE1C_RAW_MODE` (default `compact`, also
/// the storage-settings default for every `StorageMode`).
pub fn load_raw_tables<R: Read>(src: R, schema: &DbSchema) -> Result<RawTableStore, String> {
    let started = Instant::now();
    let mut collector = RawTableCollector::new(schema);
    DtReader::new(src)?.read_database(|index, values| {
        collector.push_row(index, &values);
        Ok(())
    })?;
    let unknown_rows = collector.unknown_rows();
    let store = collector.finish();
    timing_log(&format!(
        "timing raw read_database: {:.2}s (tables={} rows={} cells={} approx={} bytes unknown_rows={} mode={})",
        started.elapsed().as_secs_f64(),
        store.len(),
        store.total_rows(),
        store.total_cells(),
        store.approx_bytes(),
        unknown_rows,
        RawStoreMode::from_env().as_str()
    ));
    Ok(store)
}

/// Builds a [`RawTableStore`] from a loaded `1Cv8.1CD` file using its
/// `DBSCHEMA` (the 1CD counterpart of [`load_raw_tables`] for `.dt` dumps).
///
/// Every schema table (including `VT*` sub-tables) that exists in the file and
/// has at least one non-empty row is decoded into typed [`RawValue`]s aligned
/// to the schema fields:
///
/// * schema fields are matched to physical columns through
///   [`resolve_physical_column`] (`ID` -> `_IDRREF`, reference types ->
///   `_<NAME>RREF`, otherwise `_<NAME>`);
/// * reference columns (schema types `R`/`E`/`B` with a target table) become
///   [`RawValue::Ref`] with the DBSCHEMA table hint; binary columns without a
///   target stay [`RawValue::Bytes`];
/// * versions keep their decoded text as [`RawValue::Bytes`]; text blobs `NT`
///   are decoded from UTF-16LE into [`RawValue::String`] and binary blobs `I`
///   into [`RawValue::Bytes`];
/// * physical columns the schema does not describe are ignored for top-level
///   tables; for `VT*` sub-tables they are kept in [`RawTable::prefixes`] (the
///   first binary id becomes a [`RawValue::Ref`] to the owner table), like in
///   the `.dt` loader;
/// * empty rows are skipped, an unreadable table is skipped and an unreadable
///   cell becomes [`RawValue::Null`].
///
/// Tables with zero rows are not inserted (same as [`RawTableCollector`]).
pub fn raw_tables_from_cd1(file: &Cd1File, schema: &DbSchema) -> RawTableStore {
    let started = Instant::now();
    let mode = RawStoreMode::from_env();
    let mut store = RawTableStore::default();
    for schema_table in flatten_schema_table_refs(schema) {
        let Some(table) = file.table(&schema_table.physical_name()) else {
            continue;
        };
        let Ok(rows) = file.table_rows(table) else {
            continue;
        };
        let columns: Vec<Option<String>> = schema_table
            .fields
            .iter()
            .map(|field| resolve_physical_column(table, field))
            .collect();
        let mapped: BTreeSet<String> = columns.iter().flatten().cloned().collect();
        let prefix_fields: Vec<&Cd1Field> = if schema_table.kind == "I" {
            table
                .fields
                .iter()
                .filter(|field| !mapped.contains(&field.name))
                .collect()
        } else {
            Vec::new()
        };
        match mode {
            RawStoreMode::Compact => {
                let mut builder = CompactTableBuilder::new(schema_table);
                for row in rows.iter().filter(|row| !row.is_empty()) {
                    let mut cells = Vec::with_capacity(schema_table.fields.len());
                    for (field, column) in schema_table.fields.iter().zip(&columns) {
                        let value = column
                            .as_ref()
                            .and_then(|name| file.value(table, row, name).ok());
                        cells.push(match value {
                            Some(value) => raw_cd1_value(file, table, Some(field), &value),
                            None => RawValue::Null,
                        });
                    }
                    let mut prefix = Vec::with_capacity(prefix_fields.len());
                    for (index, field) in prefix_fields.iter().enumerate() {
                        let value = file.value(table, row, &field.name).ok();
                        prefix.push(raw_cd1_prefix_value(
                            file,
                            table,
                            schema_table,
                            index,
                            value,
                        ));
                    }
                    builder.push_row_values(&prefix, &cells);
                }
                if builder.row_count > 0 {
                    store.insert_compact(builder.finish());
                }
            }
            RawStoreMode::Full => {
                let mut raw = RawTable::from_schema(schema_table);
                for row in rows.iter().filter(|row| !row.is_empty()) {
                    let mut cells = Vec::with_capacity(schema_table.fields.len());
                    for (field, column) in schema_table.fields.iter().zip(&columns) {
                        let value = column
                            .as_ref()
                            .and_then(|name| file.value(table, row, name).ok());
                        cells.push(match value {
                            Some(value) => raw_cd1_value(file, table, Some(field), &value),
                            None => RawValue::Null,
                        });
                    }
                    if !prefix_fields.is_empty() {
                        let mut prefix = Vec::with_capacity(prefix_fields.len());
                        for (index, field) in prefix_fields.iter().enumerate() {
                            let value = file.value(table, row, &field.name).ok();
                            prefix.push(raw_cd1_prefix_value(
                                file,
                                table,
                                schema_table,
                                index,
                                value,
                            ));
                        }
                        if raw.prefixes.is_empty() {
                            raw.prefixes.resize_with(raw.rows.len(), Vec::new);
                        }
                        raw.prefixes.push(prefix);
                    } else if !raw.prefixes.is_empty() {
                        raw.prefixes.push(Vec::new());
                    }
                    raw.rows.push(cells);
                }
                if !raw.rows.is_empty() {
                    store.insert(raw);
                }
            }
        }
    }
    timing_log(&format!(
        "timing raw read_cd1: {:.2}s (tables={} rows={} cells={} approx={} bytes mode={})",
        started.elapsed().as_secs_f64(),
        store.len(),
        store.total_rows(),
        store.total_cells(),
        store.approx_bytes(),
        mode.as_str()
    ));
    store
}

/// Decodes one physical 1CD column into a [`RawValue`] using the DBSCHEMA
/// field type (the 1CD counterpart of [`decode_raw_field`]).
fn raw_cd1_value(
    file: &Cd1File,
    table: &Cd1Table,
    field: Option<&SchemaField>,
    value: &Cd1Value,
) -> RawValue {
    let code = field.and_then(field_code);
    let hint = field.and_then(ref_hint);
    match value {
        Cd1Value::Null => RawValue::Null,
        Cd1Value::Bool(b) => RawValue::Bool(*b),
        Cd1Value::Number(n) => match code {
            Some("L") => RawValue::Bool(*n != 0.0),
            _ => RawValue::Number(*n),
        },
        Cd1Value::Text(s) => RawValue::String(s.as_str().into()),
        Cd1Value::DateTime(d) => RawValue::Date(d.to_string().into()),
        Cd1Value::Version(v) => RawValue::Bytes(v.as_bytes().to_vec().into()),
        Cd1Value::Binary(bytes) => match hint {
            Some(target) => RawValue::Ref(Box::new(RawRef {
                table: InternedName::from(target),
                id: bytes.clone(),
            })),
            None => RawValue::Bytes(bytes.as_slice().into()),
        },
        Cd1Value::Blob(blob) => match file.resolve_blob(table, value) {
            Some(Ok(bytes)) => {
                if blob.text {
                    let units: Vec<u16> = bytes
                        .chunks_exact(2)
                        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                        .collect();
                    RawValue::String(String::from_utf16_lossy(&units).into())
                } else {
                    RawValue::Bytes(bytes.into())
                }
            }
            Some(Err(_)) | None => RawValue::Null,
        },
    }
}

/// Decodes a leading sub-table column that is outside the DBSCHEMA field list
/// (the owner id and service columns): the first binary value becomes a
/// [`RawValue::Ref`] to the owning table, everything else uses the generic 1CD
/// conversion.
fn raw_cd1_prefix_value(
    file: &Cd1File,
    table: &Cd1Table,
    schema_table: &SchemaTable,
    index: usize,
    value: Option<Cd1Value>,
) -> RawValue {
    match value {
        None => RawValue::Null,
        Some(Cd1Value::Binary(bytes)) if index == 0 && !schema_table.owner.is_empty() => {
            RawValue::Ref(Box::new(RawRef {
                table: InternedName::from(schema_table.owner.as_str()),
                id: bytes,
            }))
        }
        Some(value) => raw_cd1_value(file, table, None, &value),
    }
}

/// Decodes a `SchemaField` value into `RawValue` (convenience free function).
pub fn decode_raw_value(field: &SchemaField, value: Option<&DtValue>) -> RawValue {
    decode_raw_field(Some(field), value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::loader::{SchemaIndex, SchemaType};

    fn schema_type(code: &str, ref_table: &str) -> SchemaType {
        SchemaType {
            code: code.into(),
            size_raw: 0,
            length: 0,
            precision: 0,
            ref_table: ref_table.into(),
            ref_kind: 0,
        }
    }

    fn field(name: &str, types: Vec<SchemaType>) -> SchemaField {
        SchemaField {
            name: name.into(),
            nullable: true,
            types,
            default_value: String::new(),
            extra: 0,
        }
    }

    fn schema_table(
        name: &str,
        kind: &str,
        owner: &str,
        fields: Vec<SchemaField>,
        sub_tables: Vec<SchemaTable>,
    ) -> SchemaTable {
        SchemaTable {
            name: name.into(),
            kind: kind.into(),
            id: 0,
            owner: owner.into(),
            fields,
            sub_tables,
            indexes: Vec::<SchemaIndex>::new(),
            category: "R".into(),
            flags: 1,
        }
    }

    fn sample_schema() -> DbSchema {
        let reference = schema_table(
            "Reference53",
            "N",
            "",
            vec![
                field("ID", vec![schema_type("R", "Reference53")]),
                field("Version", vec![schema_type("V", "")]),
                field("Code", vec![schema_type("S", "")]),
                field("Description", vec![schema_type("S", "")]),
                field("Marked", vec![schema_type("L", "")]),
                field("Date", vec![schema_type("T", "")]),
                field("Amount", vec![schema_type("N", "")]),
                field("Flag", vec![schema_type("L", "")]),
                field("Blob", vec![schema_type("B", "")]),
                field("Ref", vec![schema_type("R", "Reference53")]),
            ],
            vec![],
        );
        let vt = schema_table(
            "VT57",
            "I",
            "Document56",
            vec![
                field("LineNo58", vec![schema_type("N", "")]),
                field("ID", vec![schema_type("R", "Document56")]),
                field("Fld59", vec![schema_type("S", "")]),
            ],
            vec![],
        );
        let document = schema_table(
            "Document56",
            "N",
            "",
            vec![
                field("ID", vec![schema_type("R", "Document56")]),
                field("Number", vec![schema_type("S", "")]),
                field("Marked", vec![schema_type("L", "")]),
                field("Posted", vec![schema_type("L", "")]),
            ],
            vec![vt],
        );
        DbSchema {
            version: 0,
            tables: vec![reference, document],
        }
    }

    fn is_ref(value: &RawValue, table: &str, id: &[u8]) -> bool {
        matches!(value, RawValue::Ref(r) if r.table == table && r.id == id)
    }

    #[test]
    fn decodes_all_scalar_types_and_references() {
        let schema = sample_schema();
        let reference = schema.table("Reference53").unwrap();
        let id = [0x11u8; 16];
        let ref_id = [0x22u8; 16];
        let date_ticks = 719_162 * 86_400 * 10_000;
        let row = vec![
            Some(DtValue::Guid(id)),
            Some(DtValue::Bin(vec![1, 2, 3, 4])),
            Some(DtValue::Str("Товар".into())),
            Some(DtValue::Str("Описание".into())),
            Some(DtValue::Num(1)),
            Some(DtValue::Num(date_ticks)),
            Some(DtValue::Num(42)),
            Some(DtValue::Num(0)),
            Some(DtValue::Bin(b"abc".to_vec())),
            Some(DtValue::Guid(ref_id)),
        ];
        let cells = decode_raw_row(reference, &row);
        assert_eq!(cells.len(), reference.fields.len());
        assert!(is_ref(&cells[0], "Reference53", &id));
        assert_eq!(cells[1], RawValue::Bytes(vec![1, 2, 3, 4].into()));
        assert_eq!(cells[2], RawValue::String("Товар".into()));
        assert_eq!(cells[3], RawValue::String("Описание".into()));
        assert_eq!(cells[4], RawValue::Bool(true));
        assert_eq!(cells[5], RawValue::Date("01.01.1970 00:00:00".into()));
        assert_eq!(cells[6], RawValue::Number(42.0));
        assert_eq!(cells[7], RawValue::Bool(false));
        assert_eq!(cells[8], RawValue::Bytes(b"abc".as_slice().into()));
        assert!(is_ref(&cells[9], "Reference53", &ref_id));

        // Guid in a field without a reference type is preserved as a Guid.
        let plain = field("G", vec![schema_type("S", "")]);
        assert_eq!(
            decode_raw_value(&plain, Some(&DtValue::Guid([0xab; 16]))),
            RawValue::Guid([0xab; 16])
        );
        // Binary in a ref field (without a target table) keeps the bytes.
        let bare_ref = field("ID", vec![schema_type("R", "")]);
        assert_eq!(
            decode_raw_value(&bare_ref, Some(&DtValue::Bin(vec![9, 8]))),
            RawValue::Bytes(vec![9, 8].into())
        );
        // Null / absent values.
        assert_eq!(decode_raw_value(&plain, None), RawValue::Null);
        assert_eq!(decode_raw_row(reference, &[None, Some(DtValue::Num(2))])[0], RawValue::Null);
        // Single-type field with a ref hint and binary id.
        assert_eq!(
            decode_raw_value(
                &field("Single", vec![schema_type("E", "Reference77")]),
                Some(&DtValue::Bin(vec![7; 16]))
            )
            .to_text(),
            format!("Reference77.{}", hex_bytes(&[7; 16]))
        );
        // Nested DT lists are preserved.
        let list = decode_raw_field(
            None,
            Some(&DtValue::List(vec![
                DtValue::Num(1),
                DtValue::Str("x".into()),
                DtValue::List(vec![DtValue::Guid([3; 16])]),
            ])),
        );
        let nested: Box<[RawValue]> = vec![RawValue::Guid([3; 16])].into_boxed_slice();
        let expected: Box<[RawValue]> = vec![
            RawValue::Number(1.0),
            RawValue::String("x".into()),
            RawValue::List(nested),
        ]
        .into_boxed_slice();
        assert_eq!(list, RawValue::List(expected));
    }

    #[test]
    fn composite_fields_expand_and_empty_zero_decodes_by_type() {
        // Composite field ["E", "L", "N"] occupies 1 tag + 2 concrete slots = 3
        // row values (the E marker takes no slot of its own).
        let table = schema_table(
            "Reference94",
            "N",
            "",
            vec![
                field("ID", vec![schema_type("R", "Reference94")]),
                field("Marked", vec![schema_type("L", "")]),
                field("Text", vec![schema_type("S", "")]),
                field(
                    "Union",
                    vec![
                        schema_type("E", ""),
                        schema_type("L", ""),
                        schema_type("N", ""),
                    ],
                ),
                field("Tail", vec![schema_type("R", "Reference94")]),
            ],
            vec![],
        );
        assert_eq!(field_row_width(&table.fields[0]), 1);
        assert_eq!(field_row_width(&table.fields[3]), 3);
        // Row omits Marked: ID, Text, Union(tag=3 number, L slot 0, N slot 42),
        // Tail -> 1+1+3+1 = 6.
        let tail_id = [9u8; 16];
        let row = vec![
            Some(DtValue::Guid([1; 16])),
            Some(DtValue::Str("текст".into())),
            Some(DtValue::Num(3)),
            Some(DtValue::Num(0)),
            Some(DtValue::Num(42)),
            Some(DtValue::Guid(tail_id)),
        ];
        let cells = decode_raw_row(&table, &row);
        assert_eq!(cells.len(), 5);
        assert!(is_ref(&cells[0], "Reference94", &[1; 16]));
        assert_eq!(cells[1], RawValue::Null, "omitted Marked stays Null");
        assert_eq!(cells[2], RawValue::String("текст".into()));
        assert_eq!(
            cells[3],
            RawValue::Number(42.0),
            "union cell decodes to its tagged N slot"
        );
        assert!(
            is_ref(&cells[4], "Reference94", &tail_id),
            "Tail must stay aligned after the expanded composite field"
        );
        // Same row with Marked present: width = 1+1+1+3+1 = 7.
        let mut full = vec![Some(DtValue::Guid([1; 16]))];
        full.push(Some(DtValue::Num(1)));
        full.extend(row[1..].iter().cloned());
        let full_cells = decode_raw_row(&table, &full);
        assert_eq!(full_cells[1], RawValue::Bool(true));
        assert_eq!(full_cells[2], RawValue::String("текст".into()));
        assert_eq!(full_cells[3], RawValue::Number(42.0));
        assert!(is_ref(&full_cells[4], "Reference94", &tail_id));

        // Numeric zero is the empty/default value of non-numeric fields.
        let cases = [
            (schema_type("S", ""), RawValue::String("".into())),
            (schema_type("N", ""), RawValue::Number(0.0)),
            (schema_type("L", ""), RawValue::Bool(false)),
            (
                schema_type("T", ""),
                RawValue::Date("01.01.0001 00:00:00".into()),
            ),
            (
                schema_type("V", ""),
                RawValue::Bytes(Vec::new().into()),
            ),
            (
                schema_type("B", ""),
                RawValue::Bytes(Vec::new().into()),
            ),
            (
                schema_type("R", "Reference53"),
                RawValue::Ref(Box::new(RawRef {
                    table: "Reference53".into(),
                    id: Vec::new(),
                })),
            ),
        ];
        for (ty, expected) in cases {
            let f = field("F", vec![ty]);
            assert_eq!(
                decode_raw_value(&f, Some(&DtValue::Num(0))),
                expected
            );
        }
        // Non-zero number in an S field keeps its text; string "0" stays "0".
        let s_field = field("F", vec![schema_type("S", "")]);
        assert_eq!(
            decode_raw_value(&s_field, Some(&DtValue::Num(5))),
            RawValue::String("5".into())
        );
        assert_eq!(
            decode_raw_value(&s_field, Some(&DtValue::Str("0".into()))),
            RawValue::String("0".into())
        );
    }

    #[test]
    fn generic_reference_fields_take_two_row_values() {
        // Accumulation register style row: Period, generic Recorder (R without
        // target table -> table id + id, 2 values), composite Value
        // ["E", "S", "R->Chrc1318"] -> tag + S slot + explicit R slot = 3
        // values, and trailing Fld1348.
        let table = schema_table(
            "AccRgED30326",
            "N",
            "",
            vec![
                field("Period", vec![schema_type("T", "")]),
                field("Recorder", vec![schema_type("R", "")]),
                field(
                    "Value",
                    vec![
                        schema_type("E", ""),
                        schema_type("S", ""),
                        schema_type("R", "Chrc1318"),
                    ],
                ),
                field("Fld1348", vec![schema_type("N", "")]),
            ],
            vec![],
        );
        assert_eq!(field_row_width(&table.fields[1]), 2);
        assert_eq!(field_row_width(&table.fields[2]), 3);
        let ticks = 637_745_004_510_000;
        let recorder_id = [0x11u8; 16];
        let value_id = [0x22u8; 16];
        let row = vec![
            Some(DtValue::Num(ticks)),
            Some(DtValue::Num(512)),
            Some(DtValue::Guid(recorder_id)),
            Some(DtValue::Num(8)),
            Some(DtValue::Num(0)),
            Some(DtValue::Guid(value_id)),
            Some(DtValue::Num(7)),
        ];
        let cells = decode_raw_row(&table, &row);
        assert_eq!(cells.len(), 4);
        assert_eq!(cells[0], RawValue::Date(ticks_to_date(ticks).into()));
        assert_eq!(
            cells[1],
            RawValue::Ref(Box::new(RawRef {
                table: "".into(),
                id: recorder_id.to_vec(),
            }))
        );
        assert!(is_ref(&cells[2], "Chrc1318", &value_id));
        assert_eq!(cells[3], RawValue::Number(7.0));
        // A leading extra value belongs to the row prefix (like VT rows).
        let mut with_prefix = vec![Some(DtValue::Num(0))];
        with_prefix.extend(row.iter().cloned());
        let (prefix, cells2) = decode_raw_row_with_prefix(&table, &with_prefix);
        assert_eq!(prefix, vec![RawValue::Number(0.0)]);
        assert_eq!(cells2, cells);
    }

    #[test]
    fn union_tags_and_slots_decode_into_typed_cells() {
        // ["E", "L", "N", "T", "S", "R->Reference53"]:
        // tag + L + N + T + S + explicit R = 6 values.
        let table = schema_table(
            "Reference95",
            "N",
            "",
            vec![
                field(
                    "Union",
                    vec![
                        schema_type("E", ""),
                        schema_type("L", ""),
                        schema_type("N", ""),
                        schema_type("T", ""),
                        schema_type("S", ""),
                        schema_type("R", "Reference53"),
                    ],
                ),
                field("Tail", vec![schema_type("N", "")]),
            ],
            vec![],
        );
        assert_eq!(field_row_width(&table.fields[0]), 6);
        let ticks = 719_162 * 86_400 * 10_000;
        let id = [0x5au8; 16];
        let decode = |slot: Vec<Option<DtValue>>| {
            let mut row = slot;
            row.push(Some(DtValue::Num(99)));
            let cells = decode_raw_row(&table, &row);
            assert_eq!(cells.len(), 2);
            assert_eq!(
                cells[1],
                RawValue::Number(99.0),
                "Tail stays aligned after the union field"
            );
            cells[0].clone()
        };
        let z = || Some(DtValue::Num(0));
        assert_eq!(
            decode(vec![
                Some(DtValue::Num(1)), z(), z(), z(), z(), z()
            ]),
            RawValue::Null
        );
        assert_eq!(
            decode(vec![
                Some(DtValue::Num(2)), Some(DtValue::Num(1)), z(), z(), z(), z()
            ]),
            RawValue::Bool(true)
        );
        assert_eq!(
            decode(vec![
                Some(DtValue::Num(3)), z(), Some(DtValue::Num(42)), z(), z(), z()
            ]),
            RawValue::Number(42.0)
        );
        assert_eq!(
            decode(vec![
                Some(DtValue::Num(4)), z(), z(), Some(DtValue::Num(ticks)), z(), z()
            ]),
            RawValue::Date(ticks_to_date(ticks).into())
        );
        assert_eq!(
            decode(vec![
                Some(DtValue::Num(5)),
                z(),
                z(),
                z(),
                Some(DtValue::Bin(b"abc".to_vec())),
                z()
            ]),
            RawValue::String("abc".into())
        );
        assert_eq!(
            decode(vec![
                Some(DtValue::Num(8)),
                z(),
                z(),
                z(),
                z(),
                Some(DtValue::Guid(id))
            ]),
            RawValue::Ref(Box::new(RawRef {
                table: "Reference53".into(),
                id: id.to_vec(),
            }))
        );
        // Union with a generic R: tag 8, table id 53, object id.
        let generic = schema_table(
            "Reference96",
            "N",
            "",
            vec![
                field(
                    "Union",
                    vec![schema_type("E", ""), schema_type("R", "")],
                ),
                field("Tail", vec![schema_type("R", "Reference96")]),
            ],
            vec![],
        );
        assert_eq!(field_row_width(&generic.fields[0]), 3);
        let tail = [0x77u8; 16];
        let cells = decode_raw_row(
            &generic,
            &[
                Some(DtValue::Num(8)),
                Some(DtValue::Num(53)),
                Some(DtValue::Guid(id)),
                Some(DtValue::Guid(tail)),
            ],
        );
        assert_eq!(
            cells[0],
            RawValue::Ref(Box::new(RawRef {
                table: "".into(),
                id: id.to_vec(),
            }))
        );
        assert!(is_ref(&cells[1], "Reference96", &tail));
        // Generic reference inside a union with a nonzero table id and an
        // empty object id is an empty reference, not a loose list.
        let cells = decode_raw_row(
            &generic,
            &[
                Some(DtValue::Num(8)),
                Some(DtValue::Num(172)),
                Some(DtValue::Num(0)),
                Some(DtValue::Guid(tail)),
            ],
        );
        assert_eq!(
            cells[0],
            RawValue::Ref(Box::new(RawRef {
                table: "".into(),
                id: Vec::new(),
            }))
        );
        assert!(is_ref(&cells[1], "Reference96", &tail));
    }

    #[test]
    fn missing_marked_column_does_not_shift_fields() {
        let schema = sample_schema();
        let document = schema.table("Document56").unwrap();
        // Row without Marked: ID, Number, Posted (3 values for 4 fields).
        let row = vec![
            Some(DtValue::Guid([1; 16])),
            Some(DtValue::Str("0001".into())),
            Some(DtValue::Num(1)),
        ];
        let cells = decode_raw_row(document, &row);
        assert_eq!(cells.len(), 4);
        assert!(is_ref(&cells[0], "Document56", &[1; 16]));
        assert_eq!(cells[1], RawValue::String("0001".into()));
        assert_eq!(cells[2], RawValue::Null, "Marked stays in its own slot");
        assert_eq!(cells[3], RawValue::Bool(true), "Posted is not shifted");
        // Full row keeps Marked in place.
        let full = vec![
            Some(DtValue::Guid([2; 16])),
            Some(DtValue::Str("0002".into())),
            Some(DtValue::Num(0)),
            Some(DtValue::Num(0)),
        ];
        let cells = decode_raw_row(document, &full);
        assert_eq!(cells[2], RawValue::Bool(false));
        assert_eq!(cells[3], RawValue::Bool(false));
        // Shorter rows fill trailing missing fields with Null.
        let short = vec![Some(DtValue::Guid([3; 16]))];
        let cells = decode_raw_row(document, &short);
        assert_eq!(cells[1..], [RawValue::Null, RawValue::Null, RawValue::Null]);
    }

    #[test]
    fn sub_table_rows_keep_their_prefix_and_align_fields() {
        let schema = sample_schema();
        let flat = flatten_schema_table_refs(&schema);
        let names: Vec<&str> = flat.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["Reference53", "Document56", "VT57"]);
        assert_eq!(
            names,
            crate::core::dt_load::flatten_schema_tables(&schema)
        );

        let vt = schema.table("Document56").unwrap().sub_tables[0].clone();
        // Real VT row: parent id (prefix), then service value and the
        // right-aligned schema fields LineNo58, ID, Fld59.
        let parent = [0x33u8; 16];
        let row = vec![
            Some(DtValue::Guid(parent)),
            Some(DtValue::Num(9)),
            Some(DtValue::Num(1)),
            Some(DtValue::Guid([0x44; 16])),
            Some(DtValue::Str("строка".into())),
        ];
        let (prefix, cells) = decode_raw_row_with_prefix(&vt, &row);
        assert_eq!(prefix.len(), 2);
        assert!(is_ref(&prefix[0], "Document56", &parent));
        assert_eq!(prefix[1], RawValue::Number(9.0));
        assert_eq!(
            cells,
            vec![
                RawValue::Number(1.0),
                RawValue::Ref(Box::new(RawRef {
                    table: "Document56".into(),
                    id: vec![0x44; 16],
                })),
                RawValue::String("строка".into()),
            ]
        );
        // Plain decode_raw_row returns only the schema-aligned cells.
        assert_eq!(decode_raw_row(&vt, &row), cells);
    }

    #[test]
    fn collector_stores_tables_by_full_and_short_names() {
        let schema = sample_schema();
        let mut collector = RawTableCollector::new(&schema);
        // Index 0 = Reference53 (one row), index 1 = Document56 (empty, never
        // pushed), index 2 = VT57 (one row with prefix).
        collector.push_row(
            0,
            &[
                Some(DtValue::Guid([1; 16])),
                Some(DtValue::Bin(vec![0; 4])),
                Some(DtValue::Str("Код".into())),
                Some(DtValue::Str("Товар".into())),
                Some(DtValue::Num(0)),
                Some(DtValue::Num(719_162 * 86_400 * 10_000)),
                Some(DtValue::Num(2)),
                Some(DtValue::Num(0)),
                Some(DtValue::Bin(vec![1, 2])),
                None,
            ],
        );
        collector.push_row(
            2,
            &[
                Some(DtValue::Guid([9; 16])),
                Some(DtValue::Num(0)),
                Some(DtValue::Num(1)),
                Some(DtValue::Guid([8; 16])),
                Some(DtValue::Str("ячейка".into())),
            ],
        );
        assert_eq!(collector.row_count(), 2);
        assert_eq!(collector.unknown_rows(), 0);
        let store = collector.finish();
        assert_eq!(store.len(), 2);
        assert_eq!(store.table_names(), vec!["Document56_VT57", "Reference53"]);
        assert_eq!(store.total_rows(), 2);
        assert_eq!(store.total_cells(), 10 + 3);

        // Lookup by full name and by raw schema name.
        let vt = store.table("Document56_VT57").expect("sub-table");
        assert_eq!(vt.kind, "I");
        assert_eq!(vt.owner, "Document56");
        assert_eq!(vt.schema_name, "VT57");
        assert_eq!(store.table("VT57").map(|t| t.name.as_str()), Some("Document56_VT57"));
        assert_eq!(store.table("Document56").map(|t| t.row_count()), None, "empty tables are not materialized");

        let reference = store.table("Reference53").unwrap();
        assert_eq!(reference.row_count(), 1);
        assert_eq!(reference.fields.len(), reference.field_index("Code").unwrap() + 8);
        assert_eq!(reference.field_index("code"), reference.field_index("Code"));
        assert_eq!(reference.value(0, 6), Some(&RawValue::Number(2.0)));
        assert_eq!(
            reference.field_value(0, "Description"),
            Some(&RawValue::String("Товар".into()))
        );
        assert_eq!(reference.value(1, 0), None);
        assert_eq!(reference.rows_iter().count(), 1);
        assert_eq!(reference.field_types[0], vec!["R->Reference53"]);
        assert_eq!(reference.field_types[1], vec!["V"]);

        assert_eq!(vt.row_count(), 1);
        assert_eq!(vt.prefix(0).len(), 2);
        assert_eq!(vt.prefix(1), &[] as &[RawValue]);
        assert_eq!(vt.value(0, 0), Some(&RawValue::Number(1.0)));
        assert_eq!(vt.field_value(0, "Fld59"), Some(&RawValue::String("ячейка".into())));
        assert_eq!(vt.row_count(), 1);
        assert!(reference.approx_bytes() > std::mem::size_of::<RawTable>());
        assert!(store.approx_bytes() > 0);
        let top = store.top_tables(1);
        // Tied row count breaks by name order.
        assert_eq!(top[0].name, "Document56_VT57");
        assert_eq!(store.top_tables(2).len(), 2);
    }

    #[test]
    fn store_insert_mutate_clear_and_value_display_json() {
        let schema = sample_schema();
        let mut store = RawTableStore::new();
        assert!(store.is_empty());
        assert_eq!(store.len(), 0);
        assert_eq!(store.total_rows(), 0);
        let mut table = RawTable::from_schema(&schema.tables[0]);
        table.rows.push(vec![
            RawValue::String("a\"b\n".into()),
            RawValue::Number(2.5),
        ]);
        table.rows.push(vec![]);
        assert_eq!(store.insert(table.clone()), None);
        assert_eq!(store.len(), 1);
        assert_eq!(store.total_rows(), 2);
        store.table_mut("Reference53").unwrap().rows[1] = vec![RawValue::Bool(true)];
        assert_eq!(store.table("Reference53").unwrap().value(1, 0), Some(&RawValue::Bool(true)));
        assert!(store.remove("Reference53").is_some());
        assert!(store.is_empty());
        store.insert(table);
        store.clear();
        assert!(store.is_empty());

        assert_eq!(RawValue::Null.to_string(), "null");
        assert_eq!(RawValue::Bool(true).to_string(), "true");
        assert_eq!(RawValue::Number(42.0).to_string(), "42");
        assert_eq!(RawValue::Date("01.01.2024 00:00:00".into()).to_string(), "01.01.2024 00:00:00");
        assert_eq!(RawValue::Guid([0x0a; 16]).to_string(), "0a".repeat(16));
        assert_eq!(RawValue::Bytes(vec![0xde, 0xad].into()).to_string(), "0xdead");
        let reference = RawValue::Ref(Box::new(RawRef {
            table: "Reference53".into(),
            id: vec![0xab, 0xcd],
        }));
        assert_eq!(reference.to_string(), "Reference53.abcd");
        assert_eq!(reference.to_json(), "{\"table\":\"Reference53\",\"id\":\"abcd\"}");
        assert_eq!(
            RawValue::String("a\"b\n".into()).to_json(),
            "\"a\\\"b\\n\""
        );
        assert_eq!(
            RawValue::List(vec![RawValue::Null, RawValue::Number(1.0)].into()).to_string(),
            "[null, 1]"
        );
        assert_eq!(
            RawValue::List(vec![RawValue::Null, RawValue::Number(1.0)].into()).to_json(),
            "[null,1]"
        );
        assert_eq!(RawValue::Number(f64::NAN).to_json(), "null");
        assert_eq!(reference.type_name(), "ref");
        assert_eq!(reference.to_text(), "Reference53.abcd");
        assert!(reference.heap_bytes() > 0);
    }

    // --- Streaming from a synthetic `.dt` dump -----------------------------

    fn dt_open(out: &mut Vec<u8>) {
        out.push(0x40);
    }
    fn dt_close(out: &mut Vec<u8>) {
        out.push(0x20);
    }
    fn dt_num(out: &mut Vec<u8>, n: i64) {
        out.push(0x11);
        out.extend_from_slice(&n.to_le_bytes());
    }
    fn dt_bin(out: &mut Vec<u8>, bytes: &[u8]) {
        out.push(0x1A);
        out.push(bytes.len() as u8);
        out.extend_from_slice(bytes);
    }
    fn dt_guid(out: &mut Vec<u8>, g: [u8; 16]) {
        out.push(0x15);
        out.extend_from_slice(&g);
    }
    fn dt_str(out: &mut Vec<u8>, s: &str) {
        let units: Vec<u16> = s.encode_utf16().collect();
        out.push(0x17);
        out.push(units.len() as u8);
        for u in units {
            out.extend_from_slice(&u.to_le_bytes());
        }
    }
    fn dt_field(out: &mut Vec<u8>, value: Option<&DtValue>) {
        match value {
            None => dt_num(out, 0),
            Some(v) => {
                dt_num(out, 1);
                match v {
                    DtValue::Num(n) => dt_num(out, *n),
                    DtValue::Str(s) => dt_str(out, s),
                    DtValue::Bin(b) => dt_bin(out, b),
                    DtValue::Guid(g) => dt_guid(out, *g),
                    DtValue::List(_) => dt_num(out, 0),
                }
            }
        }
    }
    fn dt_row(out: &mut Vec<u8>, values: &[Option<DtValue>]) {
        dt_open(out);
        for v in values {
            dt_field(out, v.as_ref());
        }
        dt_close(out);
    }

    /// Builds a minimal dump with a `DataBase` section: two tables, the second
    /// one with two rows (table 0 has one row and table 1 is index 1).
    fn synthetic_dt(rows_per_table: &[Vec<Vec<Option<DtValue>>>]) -> Vec<u8> {
        let mut tokens = Vec::new();
        dt_open(&mut tokens);
        dt_bin(&mut tokens, b"DataBase");
        dt_open(&mut tokens); // container list
        // DBSchema: [0, [0]] (not consulted for row decoding here).
        dt_open(&mut tokens);
        dt_num(&mut tokens, 0);
        dt_open(&mut tokens);
        dt_num(&mut tokens, 0);
        dt_close(&mut tokens);
        dt_close(&mut tokens);
        for rows in rows_per_table {
            dt_open(&mut tokens);
            dt_num(&mut tokens, 0);
            for row in rows {
                dt_row(&mut tokens, row);
            }
            dt_close(&mut tokens);
        }
        dt_close(&mut tokens); // container
        dt_close(&mut tokens); // DataBase
        let body = crate::storage::deflate::encode(&tokens);
        [b"1CIBDmpF3".as_slice(), body.as_slice()].concat()
    }

    #[test]
    fn loads_all_tables_from_a_streamed_database_section() {
        let schema = sample_schema();
        let reference_row = vec![
            Some(DtValue::Guid([1; 16])),
            None,
            Some(DtValue::Str("001".into())),
            Some(DtValue::Str("Товар".into())),
            Some(DtValue::Num(0)),
            Some(DtValue::Num(0)),
            Some(DtValue::Num(10)),
            Some(DtValue::Num(1)),
            Some(DtValue::Bin(vec![0xaa])),
            None,
        ];
        let doc_row = vec![
            Some(DtValue::Guid([2; 16])),
            Some(DtValue::Str("0001".into())),
            Some(DtValue::Num(1)),
        ];
        let vt_row = vec![
            Some(DtValue::Guid([2; 16])),
            Some(DtValue::Num(7)),
            Some(DtValue::Num(1)),
            Some(DtValue::Num(5)),
            Some(DtValue::Str("ячейка".into())),
        ];
        // Table 0 = Reference53, table 1 = Document56, table 2 = VT57.
        let dump = synthetic_dt(&[
            vec![reference_row],
            vec![doc_row],
            vec![vt_row],
        ]);
        let store = load_raw_tables(dump.as_slice(), &schema).expect("load raw tables");
        assert_eq!(store.len(), 3);
        assert_eq!(store.table_names(), vec!["Document56", "Document56_VT57", "Reference53"]);
        assert_eq!(store.total_rows(), 3);
        let reference = store.table("Reference53").unwrap();
        assert_eq!(reference.value(0, 0).map(|v| v.type_name()), Some("ref"));
        assert_eq!(reference.field_value(0, "Code"), Some(&RawValue::String("001".into())));
        assert_eq!(reference.field_value(0, "Blob"), Some(&RawValue::Bytes(vec![0xaa].into())));
        assert_eq!(reference.field_value(0, "Ref"), Some(&RawValue::Null));
        let document = store.table("Document56").unwrap();
        assert_eq!(document.value(0, 2), Some(&RawValue::Null)); // Marked
        assert_eq!(document.value(0, 3), Some(&RawValue::Bool(true))); // Posted
        let vt = store.table("VT57").unwrap();
        assert_eq!(vt.prefix(0).len(), 2);
        assert!(is_ref(&vt.prefix(0)[0], "Document56", &[2; 16]));
        assert_eq!(vt.value(0, 0), Some(&RawValue::Number(1.0)));
        assert_eq!(vt.value(0, 2), Some(&RawValue::String("ячейка".into())));
        // Empty store for a dump without rows.
        let empty_dump = synthetic_dt(&[]);
        let empty = load_raw_tables(empty_dump.as_slice(), &schema).unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn raw_queries_read_union_cells_and_following_fields() {
        use crate::core::{Db, Value};
        use crate::meta::demo::demo_configuration;
        let table = schema_table(
            "Reference94",
            "N",
            "",
            vec![
                field("ID", vec![schema_type("R", "Reference94")]),
                field("Code", vec![schema_type("S", "")]),
                field(
                    "Union",
                    vec![
                        schema_type("E", ""),
                        schema_type("L", ""),
                        schema_type("N", ""),
                        schema_type("R", "Reference94"),
                    ],
                ),
                field("Tail", vec![schema_type("S", "")]),
            ],
            vec![],
        );
        // ID, Code, Union(tag=8 reference, L slot 0, N slot 0, R slot id),
        // Tail => widths 1+1+4+1 = 7.
        let id = [0x42u8; 16];
        let union_ref = [0x43u8; 16];
        let row1 = vec![
            Some(DtValue::Guid(id)),
            Some(DtValue::Str("001".into())),
            Some(DtValue::Num(8)),
            Some(DtValue::Num(0)),
            Some(DtValue::Num(0)),
            Some(DtValue::Guid(union_ref)),
            Some(DtValue::Str("tail-1".into())),
        ];
        // Union tag=3 number, L slot 0, N slot 42, R slot 0.
        let row2 = vec![
            Some(DtValue::Guid([0x44u8; 16])),
            Some(DtValue::Str("002".into())),
            Some(DtValue::Num(3)),
            Some(DtValue::Num(0)),
            Some(DtValue::Num(42)),
            Some(DtValue::Num(0)),
            Some(DtValue::Str("tail-2".into())),
        ];
        let schema = DbSchema {
            version: 0,
            tables: vec![table.clone()],
        };
        let mut collector = RawTableCollector::new(&schema);
        collector.push_row(0, &row1);
        collector.push_row(0, &row2);
        let store = collector.finish();
        let raw = store.table("Reference94").unwrap();
        assert_eq!(raw.fields, vec!["ID", "Code", "Union", "Tail"]);
        assert!(is_ref(&raw.rows[0][2], "Reference94", &union_ref));
        assert_eq!(raw.rows[1][2], RawValue::Number(42.0));
        assert_eq!(
            raw.field_value(0, "Tail"),
            Some(&RawValue::String("tail-1".into()))
        );
        assert_eq!(
            raw.field_value(1, "Tail"),
            Some(&RawValue::String("tail-2".into()))
        );

        let mut db = Db::new(demo_configuration());
        db.set_raw_tables(store);
        let params = BTreeMap::new();
        let result = crate::query::execute(
            &db,
            "ВЫБРАТЬ ID, Code, Union, Tail ИЗ Reference94 УПОРЯДОЧИТЬ ПО Code",
            &params,
        )
        .unwrap();
        assert_eq!(result.columns, vec!["ID", "Code", "Union", "Tail"]);
        assert_eq!(result.rows.len(), 2);
        assert_eq!(result.rows[0][1], Value::String("001".into()));
        match &result.rows[0][2] {
            Value::Ref(r) => assert_eq!(r.key, hex_bytes(&union_ref)),
            other => panic!("expected reference union value, got {:?}", other),
        }
        assert_eq!(result.rows[0][3], Value::String("tail-1".into()));
        assert_eq!(result.rows[1][2], Value::Number(42.0));
        assert_eq!(result.rows[1][3], Value::String("tail-2".into()));
    }

    fn find_real_config(root: &std::path::Path, file_name: &str) -> Option<std::path::PathBuf> {
        let entries = std::fs::read_dir(root).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.file_name().and_then(|n| n.to_str()) == Some(file_name) {
                return Some(path);
            }
            if path.is_dir() {
                if let Some(found) = find_real_config(&path, file_name) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn cell_matches_query(raw: &RawValue, value: &crate::core::Value) -> bool {
        use crate::core::Value;
        match raw {
            RawValue::Null => matches!(value, Value::Null | Value::Undefined),
            RawValue::Bool(b) => matches!(value, Value::Bool(v) if v == b),
            RawValue::Number(n) => {
                matches!(value, Value::Number(v) if (*v - *n).abs() <= 1e-6 * n.abs().max(1.0))
            }
            RawValue::String(s) => match value {
                Value::String(v) => v == s.as_ref(),
                Value::Null | Value::Undefined => s.is_empty(),
                _ => false,
            },
            RawValue::Date(s) => matches!(value, Value::Date(v) if v == s.as_ref()),
            RawValue::Guid(g) => match value {
                Value::String(v) => *v == hex_bytes(g),
                Value::Null | Value::Undefined => g.iter().all(|&b| b == 0),
                _ => false,
            },
            RawValue::Bytes(g) => match value {
                Value::String(v) => *v == hex_bytes(g),
                Value::Null | Value::Undefined => g.is_empty() || g.iter().all(|&b| b == 0),
                _ => false,
            },
            RawValue::Ref(r) => {
                if r.id.is_empty() {
                    matches!(value, Value::Undefined | Value::Null)
                } else {
                    matches!(value, Value::Ref(v) if v.key == hex_bytes(&r.id))
                }
            }
            RawValue::List(_) => true,
        }
    }

    #[test]
    fn real_config_raw_widths_and_queries_are_gated() {
        if std::env::var("REMOVE1C_REAL_BASE_TEST").ok().as_deref() != Some("1") {
            return;
        }
        let root = std::path::Path::new(r"C:\Users\victor\Desktop\Projects\1c\configs");
        if !root.is_dir() {
            return;
        }
        let filter: Vec<String> = std::env::var("REMOVE1C_REAL_FILES")
            .ok()
            .map(|s| s.split(',').map(|x| x.trim().to_string()).collect())
            .unwrap_or_default();
        // (rows, tables, new exact width, Marked-omitted fit, prefixed sub-table
        // rows, remaining unexplained short rows) measured on the real dumps.
        let cases: [(&str, usize, usize, usize, usize, usize, usize); 3] = [
            ("UATProf_2.2.31.1_new_unlock.dt", 33210, 1202, 24016, 7082, 2111, 1),
            ("HRM_3_1_40_24_demo.dt", 959014, 1799, 898771, 21455, 38788, 0),
            ("Enterprise_1_3_290_1_new.dt", 140147, 1053, 106173, 30650, 3324, 0),
        ];
        for (file, exp_rows, exp_tables, exp_exact, exp_no_marked, exp_long, exp_short) in cases {
            if !filter.is_empty() && !filter.iter().any(|f| f == file) {
                continue;
            }
            let Some(path) = find_real_config(root, file) else {
                continue;
            };
            let started = std::time::Instant::now();
            let plans = {
                let mut source = std::fs::File::open(&path).unwrap();
                crate::meta::loader::load_dt_plans(&mut source).unwrap()
            };
            let schema = plans.schema;
            let flat = flatten_schema_table_refs(&schema);
            let widths: Vec<usize> = flat
                .iter()
                .map(|t| t.fields.iter().map(field_row_width).sum())
                .collect();
            let mut collector = RawTableCollector::new(&schema);
            let mut rows = 0usize;
            let mut new_exact = 0usize;
            let mut new_long = 0usize;
            let mut new_short = 0usize;
            let mut no_marked_exact_new = 0usize;
            {
                let mut source = std::fs::File::open(&path).unwrap();
                crate::storage::dt::DtReader::new(&mut source)
                    .unwrap()
                    .read_database(|index, values| {
                        let len = values.len();
                        rows += 1;
                        if let Some(&new) = widths.get(index) {
                            match len.cmp(&new) {
                                std::cmp::Ordering::Equal => new_exact += 1,
                                std::cmp::Ordering::Greater => new_long += 1,
                                std::cmp::Ordering::Less => new_short += 1,
                            }
                            if len < new {
                                let no_marked: usize = flat[index]
                                    .fields
                                    .iter()
                                    .filter(|f| !f.name.eq_ignore_ascii_case("Marked"))
                                    .map(field_row_width)
                                    .sum();
                                if len == no_marked {
                                    no_marked_exact_new += 1;
                                }
                            }
                        }
                        collector.push_row(index, &values);
                        Ok(())
                    })
                    .unwrap();
            }
            let store = collector.finish();
            assert_eq!(rows, exp_rows, "{}", file);
            assert_eq!(store.len(), exp_tables, "{}", file);
            assert_eq!(store.total_rows(), rows, "{}", file);
            assert_eq!(new_exact, exp_exact, "{}", file);
            assert_eq!(no_marked_exact_new, exp_no_marked, "{}", file);
            assert_eq!(new_long, exp_long, "{}", file);
            assert_eq!(new_short - no_marked_exact_new, exp_short, "{}", file);

            let mut db = crate::core::Db::new(crate::meta::demo::demo_configuration());
            db.set_raw_tables(store.clone());
            let params = BTreeMap::new();
            let mut category_samples = Vec::new();
            for category in ["Reference", "Document", "AccumRg"] {
                let mut all: Vec<&RawTable> = store
                    .iter()
                    .filter(|(_, t)| {
                        t.kind == "N" && t.name.starts_with(category) && t.row_count() > 0
                    })
                    .map(|(_, t)| t)
                    .collect();
                all.sort_by_key(|t| std::cmp::Reverse(t.row_count()));
                let Some(top) = all.first() else {
                    continue;
                };
                let mut sample_candidates: Vec<&RawTable> = all
                    .iter()
                    .copied()
                    .filter(|t| t.row_count() <= 5000)
                    .collect();
                sample_candidates.sort_by_key(|t| std::cmp::Reverse(t.row_count()));
                let sample = sample_candidates.first().copied().unwrap_or(top);
                let sql = format!("ВЫБРАТЬ * ИЗ raw.{}", sample.name);
                let result = crate::query::execute(&db, &sql, &params).unwrap();
                assert_eq!(result.rows.len(), sample.row_count(), "{} {}", file, sample.name);
                assert!(result.columns.len() >= sample.fields.len());
                let max_prefix = sample.prefixes.iter().map(Vec::len).max().unwrap_or(0);
                assert_eq!(result.columns.len(), sample.fields.len() + max_prefix);
                let total_rows: usize = all.iter().map(|t| t.row_count()).sum();
                category_samples.push(format!(
                    "{}:{}tables/{}rows top={}({}x{}) q={}({}x{})",
                    category,
                    all.len(),
                    total_rows,
                    top.name,
                    top.row_count(),
                    top.fields.len(),
                    sample.name,
                    sample.row_count(),
                    sample.fields.len()
                ));
            }
            assert!(
                category_samples.len() >= 2
                    && category_samples[0].starts_with("Reference"),
                "{}: {:?}",
                file,
                category_samples
            );

            // Choose a table with a decoded union cell and verify every column
            // (including fields after the union field) through a raw query.
            let mut union_sample = String::from("none");
            let mut decoded_unions = 0usize;
            let mut list_unions = 0usize;
            let mut list_examples: Vec<String> = Vec::new();
            for (name, table) in store.iter() {
                let Some((u_idx, _)) = table
                    .field_types
                    .iter()
                    .enumerate()
                    .find(|(_, types)| types.len() > 1)
                else {
                    continue;
                };
                if table.rows.is_empty() {
                    continue;
                }
                for (ri, row) in table.rows.iter().enumerate() {
                    match row.get(u_idx) {
                        Some(RawValue::List(_)) => {
                            list_unions += 1;
                            if list_examples.len() < 8 {
                                list_examples.push(format!(
                                    "{}#{} row {} types {:?} raw {:?}",
                                    name, table.fields[u_idx], ri, table.field_types[u_idx], row.get(u_idx)
                                ));
                            }
                        }
                        Some(RawValue::Null) | None => {}
                        Some(_) => decoded_unions += 1,
                    }
                }
                if union_sample != "none" {
                    continue;
                }
                if table.row_count() > 20000 {
                    continue;
                }
                let has_value = table
                    .rows
                    .iter()
                    .any(|r| !matches!(r.get(u_idx), Some(RawValue::Null) | Some(RawValue::List(_))));
                if !has_value {
                    continue;
                }
                let sql = format!("ВЫБРАТЬ * ИЗ raw.{}", name);
                let Ok(result) = crate::query::execute(&db, &sql, &params) else {
                    continue;
                };
                assert_eq!(result.rows.len(), table.row_count(), "{} {}", file, name);
                for (ri, raw_row) in table.rows.iter().enumerate() {
                    for (ci, raw_cell) in raw_row.iter().enumerate() {
                        let value = &result.rows[ri][ci];
                        assert!(
                            cell_matches_query(raw_cell, value),
                            "{} {} row {} col {} field {}: raw {:?} query {:?}",
                            file,
                            name,
                            ri,
                            ci,
                            table.fields[ci],
                            raw_cell,
                            value
                        );
                    }
                }
                let (row_idx, _) = table
                    .rows
                    .iter()
                    .enumerate()
                    .find(|(_, r)| !matches!(r.get(u_idx), Some(RawValue::Null) | Some(RawValue::List(_))))
                    .unwrap();
                let col = result
                    .columns
                    .iter()
                    .position(|c| c.eq_ignore_ascii_case(&table.fields[u_idx]))
                    .unwrap();
                let after = if u_idx + 1 < table.fields.len() {
                    format!(
                        "{}={}",
                        table.fields[u_idx + 1],
                        result.rows[row_idx][u_idx + 1].to_1c_string()
                    )
                } else {
                    String::new()
                };
                union_sample = format!(
                    "{}#{}({}) q={}={} after:{}",
                    name,
                    table.fields[u_idx],
                    table.field_types[u_idx].join("+"),
                    result.columns[col],
                    result.rows[row_idx][col].to_1c_string(),
                    after
                );
            }
            assert_eq!(
                list_unions, 0,
                "{}: undecoded union lists remain: {:?}",
                file, list_examples
            );
            assert!(decoded_unions > 0, "{}: no decoded union values", file);
            println!(
                "[raw-measure] {} rows={} exact={} short={} long={} no_marked_fit={} explained_short={} tables={} total_rows={} category=[{}] unions(decoded={} list={}) sample=[{}] elapsed={:.1}s",
                file,
                rows,
                new_exact,
                new_short,
                new_long,
                no_marked_exact_new,
                new_short - no_marked_exact_new,
                store.len(),
                store.total_rows(),
                category_samples.join(" "),
                decoded_unions,
                list_unions,
                union_sample,
                started.elapsed().as_secs_f64()
            );
        }
    }

    #[test]
    fn raw_value_layout_is_compact_and_shared_cells_dedupe() {
        assert!(
            std::mem::size_of::<RawValue>() <= 24,
            "RawValue must stay at most 24 bytes, got {}",
            std::mem::size_of::<RawValue>()
        );
        assert!(
            std::mem::size_of::<RawRef>() <= 32,
            "RawRef must stay at most 32 bytes, got {}",
            std::mem::size_of::<RawRef>()
        );
        assert_eq!(std::mem::size_of::<InternedName>(), 4);
        let a: SharedStr = "повтор".into();
        let b: SharedStr = "повтор".into();
        let c = a.clone();
        assert_eq!(a, b);
        assert!(Arc::ptr_eq(&a.0, &c.0));
        let name = InternedName::from("Reference53");
        let same = InternedName::from("Reference53".to_string());
        assert_eq!(name, same);
        assert_eq!(name.id(), same.id());
        assert_eq!(name, "Reference53");
        assert_eq!(name.to_string(), "Reference53");
        assert_eq!(InternedName::from("").id(), 0);
        let bytes: SharedBytes = vec![1u8, 2, 3].into();
        assert_eq!(bytes.as_ref(), &[1, 2, 3]);
    }

    #[test]
    fn store_mode_names_parse_compact_and_full() {
        assert_eq!(RawStoreMode::parse("full"), RawStoreMode::Full);
        assert_eq!(RawStoreMode::parse(" EAGER "), RawStoreMode::Full);
        assert_eq!(RawStoreMode::parse("compact"), RawStoreMode::Compact);
        assert_eq!(RawStoreMode::parse("lazy"), RawStoreMode::Compact);
        assert_eq!(RawStoreMode::parse(""), RawStoreMode::Compact);
        assert_eq!(RawStoreMode::Compact.as_str(), "compact");
        assert_eq!(RawStoreMode::Full.as_str(), "full");
        assert_eq!(RawStoreMode::default(), RawStoreMode::Compact);
    }

    #[test]
    fn store_mode_defaults_to_compact_for_all_storage_settings() {
        use crate::core::storage::{StorageMode, StorageSettings};
        for mode in [
            StorageMode::Auto,
            StorageMode::Memory,
            StorageMode::Hybrid,
            StorageMode::Disk,
        ] {
            for raw_cache_mb in [0u64, 1, 128, 4096] {
                for limit in [0u64, 256] {
                    let settings = StorageSettings {
                        mode,
                        memory_limit_mb: limit,
                        memory_hard_limit_mb: if limit > 0 { limit * 2 } else { 0 },
                        raw_cache_mb,
                        ..StorageSettings::default()
                    };
                    assert_eq!(
                        RawStoreMode::from_settings(&settings),
                        RawStoreMode::Compact,
                        "mode={:?} limit={} raw_cache_mb={}",
                        mode,
                        limit,
                        raw_cache_mb
                    );
                }
            }
        }
    }

    #[test]
    fn store_mode_env_override_and_settings_fallback() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let previous = std::env::var_os("REMOVE1C_RAW_MODE");

        std::env::set_var("REMOVE1C_RAW_MODE", "full");
        assert_eq!(RawStoreMode::from_env(), RawStoreMode::Full);
        assert_eq!(RawStoreMode::parse("eager"), RawStoreMode::Full);

        std::env::set_var("REMOVE1C_RAW_MODE", "compact");
        assert_eq!(RawStoreMode::from_env(), RawStoreMode::Compact);

        // Blank env values are ignored and fall back to storage settings.
        let settings_guard = crate::core::storage::GLOBAL_SETTINGS_TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let previous_settings = crate::core::storage::storage_settings();
        let mut disk = previous_settings.clone();
        disk.mode = crate::core::storage::StorageMode::Disk;
        crate::core::storage::set_storage_settings(disk);
        std::env::set_var("REMOVE1C_RAW_MODE", "   ");
        assert_eq!(RawStoreMode::from_env(), RawStoreMode::Compact);
        std::env::remove_var("REMOVE1C_RAW_MODE");
        assert_eq!(RawStoreMode::from_env(), RawStoreMode::Compact);
        crate::core::storage::set_storage_settings(previous_settings);
        drop(settings_guard);

        match previous {
            Some(v) => std::env::set_var("REMOVE1C_RAW_MODE", v),
            None => std::env::remove_var("REMOVE1C_RAW_MODE"),
        }
    }

    #[test]
    fn compact_store_roundtrips_all_values_and_materializes_on_demand() {
        let schema = sample_schema();
        let date_ticks = 719_162 * 86_400 * 10_000;
        let id = [0x11u8; 16];
        let repeated_ref = [0x22u8; 16];
        let reference_row = vec![
            Some(DtValue::Guid(id)),
            Some(DtValue::Bin(vec![1, 2, 3, 4])),
            Some(DtValue::Str("001".into())),
            Some(DtValue::Str("Повторяющееся описание".into())),
            Some(DtValue::Num(1)),
            Some(DtValue::Num(date_ticks)),
            Some(DtValue::Num(42)),
            Some(DtValue::Num(0)),
            Some(DtValue::Bin(b"abc".to_vec())),
            Some(DtValue::Guid(repeated_ref)),
        ];
        let vt_row = vec![
            Some(DtValue::Guid(repeated_ref)),
            Some(DtValue::Num(9)),
            Some(DtValue::Num(1)),
            Some(DtValue::Guid([0x44; 16])),
            Some(DtValue::Str("ячейка".into())),
        ];
        let rows_per_table = vec![
            vec![reference_row.clone(); 64],
            vec![],
            vec![vt_row.clone(); 16],
        ];

        let mut compact_collector =
            RawTableCollector::with_mode(&schema, RawStoreMode::Compact);
        let mut full_collector = RawTableCollector::with_mode(&schema, RawStoreMode::Full);
        for (index, rows) in rows_per_table.iter().enumerate() {
            for row in rows {
                compact_collector.push_row(index, row);
                full_collector.push_row(index, row);
            }
        }
        let compact_store = compact_collector.finish();
        let full_store = full_collector.finish();
        // Compact encoded footprint is much smaller before materialization.
        assert!(
            compact_store.approx_bytes() < full_store.approx_bytes(),
            "compact={} full={}",
            compact_store.approx_bytes(),
            full_store.approx_bytes()
        );
        assert_eq!(compact_store.total_rows(), full_store.total_rows());
        assert_eq!(compact_store.total_cells(), full_store.total_cells());
        assert_eq!(compact_store.table_names(), full_store.table_names());

        // On-demand materialization produces identical tables (including VT
        // prefixes, union/generic cells and repeated values).
        let compact_ref = compact_store.table("Reference53").unwrap();
        let full_ref = full_store.table("Reference53").unwrap();
        assert_eq!(compact_ref, full_ref);
        assert_eq!(
            compact_ref.field_value(0, "Code"),
            Some(&RawValue::String("001".into()))
        );
        assert_eq!(
            compact_ref.field_value(0, "Date"),
            Some(&RawValue::Date("01.01.1970 00:00:00".into()))
        );
        assert!(is_ref(
            compact_ref.field_value(0, "Ref").unwrap(),
            "Reference53",
            &repeated_ref
        ));
        let compact_vt = compact_store.table("VT57").unwrap();
        let full_vt = full_store.table("VT57").unwrap();
        assert_eq!(compact_vt, full_vt);
        assert_eq!(compact_vt.prefix(0).len(), 2);
        assert!(is_ref(&compact_vt.prefix(0)[0], "Document56", &repeated_ref));
        assert_eq!(compact_store, full_store);

        // Explicit insert, clone, mutation and removal keep working on a
        // compact store.
        let mut store = compact_store.clone();
        store.insert(compact_ref.clone());
        let cloned_pre = store.clone();
        store.table_mut("Reference53").unwrap().rows[0][2] =
            RawValue::String("changed".into());
        assert_eq!(
            store.table("Reference53").unwrap().value(0, 2),
            Some(&RawValue::String("changed".into()))
        );
        assert_eq!(
            cloned_pre.table("Reference53").unwrap().value(0, 2),
            Some(&RawValue::String("001".into()))
        );
        assert!(store.remove("Reference53").is_some());
        assert!(store.table("Reference53").is_none());
        assert_eq!(store.top_tables(1)[0].name, "Document56_VT57");
    }

    #[test]
    fn compact_store_matches_full_mode_for_real_decoding_rules_in_small_schema() {
        // Union + generic reference + long row with prefix + short/trailing
        // rows: both modes must decode/encode identically.
        let table = schema_table(
            "Reference94",
            "N",
            "",
            vec![
                field("ID", vec![schema_type("R", "Reference94")]),
                field("Marked", vec![schema_type("L", "")]),
                field(
                    "Union",
                    vec![
                        schema_type("E", ""),
                        schema_type("L", ""),
                        schema_type("N", ""),
                        schema_type("R", "Reference94"),
                    ],
                ),
                field("Recorder", vec![schema_type("R", "")]),
                field("Tail", vec![schema_type("S", "")]),
            ],
            vec![],
        );
        let schema = DbSchema {
            version: 0,
            tables: vec![table],
        };
        let row_ref = vec![
            Some(DtValue::Guid([1; 16])),
            Some(DtValue::Num(1)),
            Some(DtValue::Num(8)),
            Some(DtValue::Num(0)),
            Some(DtValue::Num(0)),
            Some(DtValue::Guid([9; 16])),
            Some(DtValue::Num(53)),
            Some(DtValue::Guid([8; 16])),
            Some(DtValue::Str("tail".into())),
        ];
        let row_num = vec![
            Some(DtValue::Guid([2; 16])),
            Some(DtValue::Num(3)),
            Some(DtValue::Num(0)),
            Some(DtValue::Num(7)),
            Some(DtValue::Num(0)),
            Some(DtValue::Num(0)),
            Some(DtValue::Num(0)),
            Some(DtValue::Num(0)),
        ];
        let row_short = vec![Some(DtValue::Guid([3; 16]))];
        let mut compact = RawTableCollector::with_mode(&schema, RawStoreMode::Compact);
        let mut full = RawTableCollector::with_mode(&schema, RawStoreMode::Full);
        for row in [&row_ref, &row_num, &row_short] {
            compact.push_row(0, row);
            full.push_row(0, row);
        }
        let compact_store = compact.finish();
        let full_store = full.finish();
        let a = compact_store.table("Reference94").unwrap();
        let b = full_store.table("Reference94").unwrap();
        assert_eq!(a, b);
        assert!(is_ref(a.field_value(0, "Union").unwrap(), "Reference94", &[9; 16]));
        assert_eq!(a.field_value(1, "Union"), Some(&RawValue::Number(7.0)));
        assert_eq!(
            a.field_value(2, "Union"),
            Some(&RawValue::Null),
            "short row fills missing union cell with Null"
        );
        assert_eq!(a.field_value(2, "Tail"), Some(&RawValue::Null));
    }
}
