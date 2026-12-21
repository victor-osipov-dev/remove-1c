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
//! Layout:
//!
//! * [`RawValue`] is a compact enum (24 bytes on 64-bit): strings/dates use
//!   `Box<str>`, bytes use `Box<[u8]>`, references box their table name + raw
//!   id, and GUIDs are stored inline as their raw 16 bytes.
//! * [`RawTable`] stores one table with its schema metadata (fields, type
//!   labels, kind, owner) and rows aligned to the schema fields. Composite
//!   fields (several schema types) and generic references (`R` without a target
//!   table) span several DT row values; all of them are kept in one cell as a
//!   [`RawValue::List`]. Leading row values that are not part of the schema
//!   field list (the parent id/service columns of `VT*` sub-table rows, see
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

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Read;
use std::time::Instant;

use super::dt_load::{dt_number, dt_text, timing_log};
use crate::meta::loader::{resolve_physical_column, DbSchema, SchemaField, SchemaTable};
use crate::storage::cd1::{Cd1Field, Cd1File, Cd1Table, Cd1Value};
use crate::storage::dt::{ticks_to_date, DtReader, DtValue};

/// A reference value: the hint table from `SchemaType.ref_table` (empty when
/// the schema does not name a target table) and the raw object id bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRef {
    pub table: String,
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
    String(Box<str>),
    Date(Box<str>),
    Guid([u8; 16]),
    Bytes(Box<[u8]>),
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
    pub fn heap_bytes(&self) -> usize {
        match self {
            RawValue::Null | RawValue::Bool(_) | RawValue::Number(_) | RawValue::Guid(_) => 0,
            RawValue::String(s) | RawValue::Date(s) => s.len(),
            RawValue::Bytes(b) => b.len(),
            RawValue::Ref(r) => {
                std::mem::size_of::<RawRef>() + r.table.len() + r.id.capacity()
            }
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
        let name = if schema.kind == "I" && !schema.owner.is_empty() {
            format!("{}_{}", schema.owner, schema.name)
        } else {
            schema.name.clone()
        };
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

    /// Approximate heap + inline memory used by this table.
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
        bytes += self.rows.capacity() * std::mem::size_of::<Vec<RawValue>>();
        for row in &self.rows {
            bytes += row.capacity() * std::mem::size_of::<RawValue>();
            bytes += row.iter().map(RawValue::heap_bytes).sum::<usize>();
        }
        if !self.prefixes.is_empty() {
            bytes += self.prefixes.capacity() * std::mem::size_of::<Vec<RawValue>>();
            for prefix in &self.prefixes {
                bytes += prefix.capacity() * std::mem::size_of::<RawValue>();
                bytes += prefix.iter().map(RawValue::heap_bytes).sum::<usize>();
            }
        }
        bytes
    }
}

/// Name-indexed collection of raw tables (only tables that have rows).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawTableStore {
    tables: BTreeMap<String, RawTable>,
}

impl RawTableStore {
    pub fn new() -> RawTableStore {
        RawTableStore::default()
    }

    /// Insert (or replace) a table. Empty tables are kept if inserted
    /// explicitly; the streaming collector skips them.
    pub fn insert(&mut self, table: RawTable) -> Option<RawTable> {
        self.tables.insert(table.name.clone(), table)
    }

    /// Table by full name (`Reference53`, `Document56_VT57`) or by the short
    /// schema name of a sub-table (`VT57`).
    pub fn table(&self, name: &str) -> Option<&RawTable> {
        if let Some(table) = self.tables.get(name) {
            return Some(table);
        }
        self.tables
            .values()
            .find(|t| t.schema_name.eq_ignore_ascii_case(name))
    }

    pub fn table_mut(&mut self, name: &str) -> Option<&mut RawTable> {
        if !self.tables.contains_key(name) {
            let key = self
                .tables
                .values()
                .find(|t| t.schema_name.eq_ignore_ascii_case(name))
                .map(|t| t.name.clone())?;
            return self.tables.get_mut(&key);
        }
        self.tables.get_mut(name)
    }

    pub fn remove(&mut self, name: &str) -> Option<RawTable> {
        if let Some(table) = self.tables.remove(name) {
            return Some(table);
        }
        let key = self
            .tables
            .values()
            .find(|t| t.schema_name.eq_ignore_ascii_case(name))
            .map(|t| t.name.clone())?;
        self.tables.remove(&key)
    }

    /// Names of the stored tables (sorted).
    pub fn table_names(&self) -> Vec<&str> {
        self.tables.keys().map(String::as_str).collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &RawTable)> {
        self.tables.iter()
    }

    /// Number of stored tables (tables with rows).
    pub fn len(&self) -> usize {
        self.tables.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tables.is_empty()
    }

    pub fn total_rows(&self) -> usize {
        self.tables.values().map(RawTable::row_count).sum()
    }

    pub fn total_cells(&self) -> usize {
        self.tables
            .values()
            .map(|t| t.rows.iter().map(Vec::len).sum::<usize>())
            .sum()
    }

    /// Approximate memory footprint of all stored tables in bytes.
    pub fn approx_bytes(&self) -> usize {
        std::mem::size_of::<RawTableStore>()
            + self.tables.len() * std::mem::size_of::<(String, RawTable)>()
            + self
                .tables
                .values()
                .map(|t| t.name.len() + t.approx_bytes())
                .sum::<usize>()
    }

    /// The `n` tables with the most rows (descending row count, then name).
    pub fn top_tables(&self, n: usize) -> Vec<&RawTable> {
        let mut tables: Vec<&RawTable> = self.tables.values().collect();
        tables.sort_by(|a, b| {
            b.row_count()
                .cmp(&a.row_count())
                .then_with(|| a.name.cmp(&b.name))
        });
        tables.truncate(n);
        tables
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
/// * Ordinary fields occupy one value.
/// * Composite fields (more than one schema type, typically with the generic
///   `E` code) are expanded in `.dt` rows to `types.len() + 1` values, e.g.
///   `Chrc704`'s `Fld12255` with 6 types takes 7 values, `Reference94`'s
///   `Fld4941` with `["E", "R"]` takes 3 values.
/// * A generic reference field (single `R`/`E` type without a target
///   `ref_table`, e.g. `Recorder` of an accumulation register or `Document` of
///   a document journal) occupies two values: a kind/tag value followed by the
///   object id. Checked on BP 3.0.111 where every non-sub-table row length is
///   explained by these rules (0 top-level prefixed rows afterwards).
pub fn field_row_width(field: &SchemaField) -> usize {
    if field.types.len() > 1 {
        field.types.len() + 1
    } else if let Some(ty) = field.types.first() {
        if matches!(ty.code.as_str(), "R" | "E") && ty.ref_table.is_empty() {
            2
        } else {
            1
        }
    } else {
        1
    }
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
    let Some(value) = value else {
        return RawValue::Null;
    };
    let code = field.and_then(field_code);
    let hint = field.and_then(ref_hint);
    match value {
        DtValue::Num(n) => match code {
            Some("T") => RawValue::Date(ticks_to_date(*n).into_boxed_str()),
            Some("L") => RawValue::Bool(*n != 0),
            Some("N") => RawValue::Number(*n as f64),
            Some("S") if *n == 0 => RawValue::String("".into()),
            Some("S") => RawValue::String(dt_text(value).into_boxed_str()),
            Some("R") | Some("E") | Some("B") if *n == 0 => {
                if code == Some("B") && hint.is_none() {
                    // Binary zero of a plain binary field.
                    RawValue::Bytes(Vec::new().into_boxed_slice())
                } else {
                    RawValue::Ref(Box::new(RawRef {
                        table: hint.unwrap_or("").to_string(),
                        id: Vec::new(),
                    }))
                }
            }
            Some("V") if *n == 0 => RawValue::Bytes(Vec::new().into_boxed_slice()),
            _ => RawValue::Number(*n as f64),
        },
        DtValue::Str(s) => match code {
            Some("N") => RawValue::Number(dt_number(value)),
            Some("T") => RawValue::Date(s.as_str().into()),
            _ => RawValue::String(s.as_str().into()),
        },
        DtValue::Bin(bytes) => {
            if let Some(table) = field.and_then(ref_hint) {
                RawValue::Ref(Box::new(RawRef {
                    table: table.to_string(),
                    id: bytes.clone(),
                }))
            } else if code == Some("S") {
                RawValue::String(dt_text(value).into_boxed_str())
            } else {
                RawValue::Bytes(bytes.as_slice().into())
            }
        }
        DtValue::Guid(g) => {
            if let Some(table) = field.and_then(ref_hint) {
                RawValue::Ref(Box::new(RawRef {
                    table: table.to_string(),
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
                    table: table.owner.clone(),
                    id: g.to_vec(),
                }))
            }
            Some(DtValue::Bin(b)) if index == 0 && !table.owner.is_empty() => {
                RawValue::Ref(Box::new(RawRef {
                    table: table.owner.clone(),
                    id: b.clone(),
                }))
            }
            other => decode_loose_value(other.as_ref()),
        };
        out.push(decoded);
    }
    out
}

/// Decodes one schema field from the `values` slice that occupies its raw
/// row width: a scalar for ordinary fields, or [`RawValue::List`] with the
/// preserved raw components for composite (multi-type) and generic reference
/// (two-value) fields.
fn decode_field_slice(field: &SchemaField, values: &[Option<DtValue>]) -> RawValue {
    if field_row_width(field) > 1 {
        RawValue::List(
            values
                .iter()
                .map(|v| decode_loose_value(v.as_ref()))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        )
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
///   `types.len() + 1` for a composite multi-type field);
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
    index: usize,
    schema: &'a SchemaTable,
    table: RawTable,
}

impl<'a> RawTableBuilder<'a> {
    fn new(index: usize, schema: &'a SchemaTable) -> Self {
        RawTableBuilder {
            index,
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

/// Streaming collector for all tables of a `.dt` dump.
///
/// Feed rows in `DataBase` order via [`RawTableCollector::push_row`] with the
/// table index from `DtReader::read_database` (an index into
/// [`flatten_schema_table_refs`]); call [`RawTableCollector::finish`] to obtain
/// the [`RawTableStore`]. Tables with zero rows are skipped.
pub struct RawTableCollector<'a> {
    flat: Vec<&'a SchemaTable>,
    store: RawTableStore,
    current: Option<RawTableBuilder<'a>>,
    row_count: usize,
    unknown_rows: usize,
}

impl<'a> RawTableCollector<'a> {
    pub fn new(schema: &'a DbSchema) -> Self {
        RawTableCollector {
            flat: flatten_schema_table_refs(schema),
            store: RawTableStore::default(),
            current: None,
            row_count: 0,
            unknown_rows: 0,
        }
    }

    fn flush(&mut self) {
        if let Some(builder) = self.current.take() {
            if !builder.table.rows.is_empty() {
                self.store.insert(builder.table);
            }
        }
    }

    /// Adds one decoded dump row for the table at `index` in flattened schema
    /// order.
    pub fn push_row(&mut self, index: usize, row: &[Option<DtValue>]) {
        if self.current.as_ref().map(|b| b.index) != Some(index) {
            self.flush();
            match self.flat.get(index) {
                Some(schema) => self.current = Some(RawTableBuilder::new(index, schema)),
                None => {
                    self.unknown_rows += 1;
                    return;
                }
            }
        }
        if let Some(builder) = self.current.as_mut() {
            builder.push(row);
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
        "timing raw read_database: {:.2}s (tables={} rows={} cells={} approx={} bytes unknown_rows={})",
        started.elapsed().as_secs_f64(),
        store.len(),
        store.total_rows(),
        store.total_cells(),
        store.approx_bytes(),
        unknown_rows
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
    timing_log(&format!(
        "timing raw read_cd1: {:.2}s (tables={} rows={} cells={} approx={} bytes)",
        started.elapsed().as_secs_f64(),
        store.len(),
        store.total_rows(),
        store.total_cells(),
        store.approx_bytes()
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
        Cd1Value::DateTime(d) => RawValue::Date(d.to_string().into_boxed_str()),
        Cd1Value::Version(v) => RawValue::Bytes(v.as_bytes().to_vec().into_boxed_slice()),
        Cd1Value::Binary(bytes) => match hint {
            Some(target) => RawValue::Ref(Box::new(RawRef {
                table: target.to_string(),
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
                    RawValue::String(String::from_utf16_lossy(&units).into_boxed_str())
                } else {
                    RawValue::Bytes(bytes.into_boxed_slice())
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
                table: schema_table.owner.clone(),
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
        // Composite field with 3 schema types occupies 3 + 1 = 4 row values.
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
        assert_eq!(field_row_width(&table.fields[3]), 4);
        // Row omits Marked: ID, Text, Union(4 values), Tail -> 1+1+4+1 = 7.
        let tail_id = [9u8; 16];
        let row = vec![
            Some(DtValue::Guid([1; 16])),
            Some(DtValue::Str("текст".into())),
            Some(DtValue::Num(1)),
            Some(DtValue::Num(0)),
            Some(DtValue::Str("x".into())),
            Some(DtValue::Guid([5; 16])),
            Some(DtValue::Guid(tail_id)),
        ];
        let cells = decode_raw_row(&table, &row);
        assert_eq!(cells.len(), 5);
        assert!(is_ref(&cells[0], "Reference94", &[1; 16]));
        assert_eq!(cells[1], RawValue::Null, "omitted Marked stays Null");
        assert_eq!(cells[2], RawValue::String("текст".into()));
        let RawValue::List(union) = &cells[3] else {
            panic!("composite field must be preserved as a list: {:?}", cells[3]);
        };
        assert_eq!(
            union.as_ref(),
            &[
                RawValue::Number(1.0),
                RawValue::Number(0.0),
                RawValue::String("x".into()),
                RawValue::Guid([5; 16]),
            ]
        );
        assert!(
            is_ref(&cells[4], "Reference94", &tail_id),
            "Tail must stay aligned after the expanded composite field"
        );
        // Same row with Marked present: width = 1+1+1+4+1 = 8.
        let mut full = vec![Some(DtValue::Guid([1; 16]))];
        full.push(Some(DtValue::Num(1)));
        full.extend(row[1..].iter().cloned());
        let full_cells = decode_raw_row(&table, &full);
        assert_eq!(full_cells[1], RawValue::Bool(true));
        assert_eq!(full_cells[2], RawValue::String("текст".into()));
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
                RawValue::Bytes(Vec::new().into_boxed_slice()),
            ),
            (
                schema_type("B", ""),
                RawValue::Bytes(Vec::new().into_boxed_slice()),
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
        // target table -> tag + id), composite Value ["E", "R"] -> 3 values,
        // and trailing Fld1348.
        let table = schema_table(
            "AccRgED30326",
            "N",
            "",
            vec![
                field("Period", vec![schema_type("T", "")]),
                field("Recorder", vec![schema_type("R", "")]),
                field(
                    "Value",
                    vec![schema_type("E", ""), schema_type("R", "Chrc1318")],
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
            Some(DtValue::Num(290)),
            Some(DtValue::Guid(value_id)),
            Some(DtValue::Num(7)),
        ];
        let cells = decode_raw_row(&table, &row);
        assert_eq!(cells.len(), 4);
        assert_eq!(cells[0], RawValue::Date(ticks_to_date(ticks).into()));
        assert_eq!(
            cells[1],
            RawValue::List(
                vec![
                    RawValue::Number(512.0),
                    RawValue::Guid(recorder_id),
                ]
                .into_boxed_slice()
            )
        );
        assert_eq!(
            cells[2],
            RawValue::List(
                vec![
                    RawValue::Number(8.0),
                    RawValue::Number(290.0),
                    RawValue::Guid(value_id),
                ]
                .into_boxed_slice()
            )
        );
        assert_eq!(cells[3], RawValue::Number(7.0));
        // A leading extra value belongs to the row prefix (like VT rows).
        let mut with_prefix = vec![Some(DtValue::Num(0))];
        with_prefix.extend(row.iter().cloned());
        let (prefix, cells2) = decode_raw_row_with_prefix(&table, &with_prefix);
        assert_eq!(prefix, vec![RawValue::Number(0.0)]);
        assert_eq!(cells2, cells);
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
}
