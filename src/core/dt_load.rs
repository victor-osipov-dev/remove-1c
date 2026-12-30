//! Decoding of `.dt` table rows into 1C runtime values.
//!
//! A `.dt` row is a flat list of field values in `DBSchema` field order (see
//! [`crate::storage::dt::DtReader::read_database`]). This module turns one
//! decoded field into a [`Value`] according to the field's schema type:
//!
//! * `S` string - text (byte strings are UTF-8, lossily decoded);
//! * `N` number - numeric value;
//! * `T` date/time - tenths of milliseconds since 0001-01-01 rendered as the
//!   1C display form `ДД.ММ.ГГГГ ЧЧ:ММ:СС`;
//! * `L` boolean - non-zero is `Истина`;
//! * `B`/`R`/`E` references - raw object id bytes have no resolvable key yet,
//!   so they decode to `Неопределено` (resolved once reference maps exist).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;

use super::db::{
    AccountingEntry, CalculationRecord, CatalogItem, Db, DocumentObject, InformationRecord,
    Movement, ObjectItem, SequenceBoundary, TabularRow,
};
use super::raw_store::{
    field_row_width as raw_field_row_width, RawTableCollector, RawTableStore, RawValue,
};
use super::rowmap::RowMap;
use super::value::{Ref, Value};
use crate::meta::loader::{
    ConfigObjectGuid, DbNameEntry, DbSchema, MetaObjectMapping, SchemaField, SchemaIndex,
    SchemaTable, SchemaType,
};
use crate::meta::{
    AttributeRole, Configuration, ObjectKind, ObjectTableMapping, TabularTableMapping,
};
use crate::storage::cd1::{Cd1File, Cd1Value};
use crate::storage::dt::{
    date_to_ticks, ticks_to_date, DtDocument, DtEntry, DtReader, DtTable, DtValue,
};

/// Appends a timing line to `DT_TIMING_LOG` (or `dt_timing.log`) when the
/// `DT_TIMING` environment variable is set; no-op otherwise.
pub fn timing_log(message: &str) {
    if std::env::var_os("DT_TIMING").is_none() {
        return;
    }
    let path = std::env::var("DT_TIMING_LOG").unwrap_or_else(|_| "dt_timing.log".to_string());
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write;
        let _ = writeln!(file, "{}", message);
    }
}

/// Text of a DT value: UTF-16 strings as-is, byte strings as UTF-8.
pub fn dt_text(value: &DtValue) -> String {
    match value {
        DtValue::Str(s) => s.clone(),
        DtValue::Bin(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        DtValue::Num(n) => n.to_string(),
        DtValue::Guid(g) => g
            .iter()
            .map(|b| format!("{:02x}", b))
            .collect::<String>(),
        DtValue::List(_) => String::new(),
    }
}

/// Numeric value of a DT scalar (booleans are stored as `0`/`1`).
pub fn dt_number(value: &DtValue) -> f64 {
    match value {
        DtValue::Num(n) => *n as f64,
        DtValue::Str(s) => s.trim().replace(',', ".").parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// Actual number of raw DT row values occupied by one schema field.
///
/// Mirrors [`super::raw_store::field_row_width`] (single source of truth):
/// * a multi-type (union) field is serialized as a leading type tag plus one
///   slot per concrete type in schema order (skipping the `E` wildcard marker),
///   with a generic `R`/`E` reference (no target table) taking two slots
///   (`table id` + object id) and an explicit reference taking one;
/// * a single generic `R`/`E` reference takes two slots (`table id` + id);
/// * every other single-type field takes one slot.
///
/// Verified on the real УАТ dump: with this width 33209 of 33210 rows are
/// explained by the schema width (exact, `Marked`-omitted or prefixed sub-table
/// rows; the remaining one is one trailing value short), whereas the old
/// `types.len() + 1` formula over-counted explicit-reference unions by one.
pub fn dt_field_row_width(field: &SchemaField) -> usize {
    super::raw_store::field_row_width(field)
}

fn row_slice<'a>(
    row: &'a [Option<DtValue>],
    pos: usize,
    width: usize,
) -> &'a [Option<DtValue>] {
    if pos >= row.len() {
        return &[];
    }
    let end = pos.saturating_add(width.max(1)).min(row.len());
    &row[pos..end]
}

/// Numeric view of a decoded value (resources of accumulation registers).
pub fn value_number(value: &Value) -> f64 {
    match value {
        Value::Number(n) => *n,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        _ => 0.0,
    }
}

/// Field name with separators and case removed, for matching standard
/// register columns (`AccountDr`, `LineNo`, `СчетДт`).
fn normalized_standard_field(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, '_' | '-' | ' ' | '.'))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn standard_field_position(
    plan: &DtObjectTable,
    row_len: usize,
    matches: impl Fn(&str) -> bool,
) -> Option<(usize, usize)> {
    let (index, name) = plan
        .fields
        .iter()
        .enumerate()
        .find_map(|(index, field)| {
            matches(&normalized_standard_field(field)).then_some((index, field))
        })?;
    let width = plan
        .field_widths
        .get(index)
        .copied()
        .unwrap_or(1)
        .max(1);
    plan.field_position(name, row_len)
        .map(|position| (position, width))
}

fn standard_field_named(
    plan: &DtObjectTable,
    row_len: usize,
    aliases: &[&str],
) -> Option<(usize, usize)> {
    standard_field_position(plan, row_len, |name| aliases.contains(&name))
}

fn standard_field_matching(
    plan: &DtObjectTable,
    row_len: usize,
    predicate: impl Fn(&str) -> bool,
) -> Option<(usize, usize)> {
    standard_field_position(plan, row_len, predicate)
}

/// Resolves a binary object id from a row cell span and falls back to a
/// string key when the id was not seen while building reference maps.
fn resolve_row_reference(
    id: &[u8],
    ref_by_id: &HashMap<Vec<u8>, Ref>,
    fallback_object: Option<&str>,
) -> Value {
    if let Some(found) = ref_by_id.get(id) {
        return Value::Ref(found.clone());
    }
    if let Some(object) = fallback_object {
        return Value::Ref(Ref::new(object, &hex(id)));
    }
    Value::String(hex(id))
}

fn row_cells(row: &[Option<DtValue>], position: usize, width: usize) -> Vec<&DtValue> {
    let end = position.saturating_add(width).min(row.len());
    (position..end).filter_map(|index| at(row, index)).collect()
}

fn decode_standard_scalar(
    row: &[Option<DtValue>],
    plan: &DtObjectTable,
    aliases: &[&str],
    ref_by_id: &HashMap<Vec<u8>, Ref>,
    fallback_object: Option<&str>,
) -> Option<Value> {
    let (position, width) = standard_field_named(plan, row.len(), aliases)?;
    let cells = row_cells(row, position, width);
    if let Some(id) = cells.iter().find_map(|value| binary_key(value)) {
        return Some(resolve_row_reference(&id, ref_by_id, fallback_object));
    }
    let value = cells.first()?;
    match value {
        DtValue::Str(text) if !text.is_empty() => Some(Value::String(text.clone())),
        DtValue::Bin(bytes) => Some(Value::String(String::from_utf8_lossy(bytes).into_owned())),
        DtValue::Num(number) => Some(Value::Number(*number as f64)),
        DtValue::Guid(guid) => Some(resolve_row_reference(guid, ref_by_id, fallback_object)),
        _ => None,
    }
}

fn decode_standard_date(
    row: &[Option<DtValue>],
    plan: &DtObjectTable,
    aliases: &[&str],
) -> Option<String> {
    let (position, width) = standard_field_named(plan, row.len(), aliases)?;
    row_cells(row, position, width)
        .into_iter()
        .find_map(|cell| match cell {
            DtValue::Num(ticks) => Some(ticks_to_date(*ticks)),
            DtValue::Str(text) if !text.is_empty() => Some(text.clone()),
            DtValue::Bin(bytes) if !bytes.is_empty() => {
                Some(String::from_utf8_lossy(bytes).into_owned())
            }
            _ => None,
        })
}

fn decode_standard_bool(
    row: &[Option<DtValue>],
    plan: &DtObjectTable,
    aliases: &[&str],
) -> bool {
    standard_field_named(plan, row.len(), aliases)
        .and_then(|(position, width)| {
            row_cells(row, position, width)
                .into_iter()
                .find_map(|cell| match cell {
                    DtValue::Num(number) => Some(*number != 0),
                    DtValue::Str(text) => Some(text == "1" || text.eq_ignore_ascii_case("true")),
                    _ => None,
                })
        })
        .unwrap_or(false)
}

fn decode_standard_list(
    row: &[Option<DtValue>],
    plan: &DtObjectTable,
    aliases: &[&str],
    ref_by_id: &HashMap<Vec<u8>, Ref>,
    fallback_object: Option<&str>,
) -> Vec<Value> {
    let Some((position, width)) = standard_field_named(plan, row.len(), aliases) else {
        return Vec::new();
    };
    let cells = row_cells(row, position, width);
    let ids: Vec<Vec<u8>> = cells
        .iter()
        .filter_map(|value| binary_key(value))
        .collect();
    if !ids.is_empty() {
        return ids
            .iter()
            .map(|id| resolve_row_reference(id, ref_by_id, fallback_object))
            .collect();
    }
    let mut out = Vec::new();
    for cell in cells {
        match cell {
            DtValue::Str(text) if !text.is_empty() => out.push(Value::String(text.clone())),
            DtValue::Str(_) => {}
            DtValue::Num(number) => out.push(Value::Number(*number as f64)),
            DtValue::Bin(bytes) => {
                let text = String::from_utf8_lossy(bytes).into_owned();
                if !text.is_empty() {
                    out.push(Value::String(text));
                }
            }
            DtValue::Guid(guid) => {
                out.push(resolve_row_reference(guid, ref_by_id, fallback_object))
            }
            DtValue::List(items) => {
                if let Some(id) = binary_key(cell) {
                    out.push(resolve_row_reference(&id, ref_by_id, fallback_object));
                } else {
                    for item in items {
                        match item {
                            DtValue::Str(text) if !text.is_empty() => {
                                out.push(Value::String(text.clone()))
                            }
                            DtValue::Num(number) => out.push(Value::Number(*number as f64)),
                            _ => {}
                        }
                    }
                }
            }
        }
    }
    out
}

/// Real accounting-register tables store subconto slots as `ValueDt1..N`
/// and `ValueCt1..N`; collect them in slot order.
fn decode_indexed_subconto(
    row: &[Option<DtValue>],
    plan: &DtObjectTable,
    prefixes: &[&str],
    ref_by_id: &HashMap<Vec<u8>, Ref>,
    fallback_object: Option<&str>,
) -> Vec<Value> {
    let mut fields: Vec<(u32, usize, usize)> = Vec::new();
    for (index, name) in plan.fields.iter().enumerate() {
        let normalized = normalized_standard_field(name);
        let suffix = prefixes.iter().find_map(|prefix| {
            normalized
                .strip_prefix(prefix)
                .filter(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
                .and_then(|rest| rest.parse::<u32>().ok())
        });
        let Some(order) = suffix else {
            continue;
        };
        let width = plan
            .field_widths
            .get(index)
            .copied()
            .unwrap_or(1)
            .max(1);
        let Some(position) = plan.field_position(name, row.len()) else {
            continue;
        };
        fields.push((order, position, width));
    }
    fields.sort_by_key(|(order, _, _)| *order);
    fields.dedup_by_key(|(order, _, _)| *order);
    let mut out = Vec::new();
    for (_, position, width) in fields {
        for cell in row_cells(row, position, width) {
            if let Some(id) = binary_key(cell) {
                out.push(resolve_row_reference(&id, ref_by_id, fallback_object));
                continue;
            }
            match cell {
                DtValue::Str(text) if !text.is_empty() => {
                    out.push(Value::String(text.clone()))
                }
                DtValue::Bin(bytes) => {
                    let text = String::from_utf8_lossy(bytes).into_owned();
                    if !text.is_empty() {
                        out.push(Value::String(text));
                    }
                }
                DtValue::Num(number) => out.push(Value::Number(*number as f64)),
                DtValue::Guid(guid) => {
                    out.push(resolve_row_reference(guid, ref_by_id, fallback_object))
                }
                _ => {}
            }
        }
    }
    out
}

fn value_is_nonzero(value: &Value) -> bool {
    match value {
        Value::Number(number) => *number != 0.0,
        Value::Bool(flag) => *flag,
        Value::Null | Value::Undefined => false,
        _ => true,
    }
}

const PERIOD_FIELD_NAMES: &[&str] = &["period", "период"];
const RECORDER_FIELD_NAMES: &[&str] = &["recorder", "registrar", "регистратор"];
const ACTIVE_FIELD_NAMES: &[&str] = &["active", "активность"];
const VALUE_DT_FIELD_PREFIXES: &[&str] = &["valuedt", "значениедт"];
const VALUE_CT_FIELD_PREFIXES: &[&str] = &["valuect", "значениект"];
const ACCOUNT_DR_FIELD_NAMES: &[&str] = &[
    "accountdr",
    "accountdt",
    "accountd",
    "счетдт",
    "счетд",
];
const ACCOUNT_CR_FIELD_NAMES: &[&str] = &[
    "accountcr",
    "accountct",
    "accountk",
    "счеткт",
    "счетк",
];
const SUBCONTO_DR_FIELD_NAMES: &[&str] = &[
    "subcontodr",
    "subcontodt",
    "subcontod",
    "субконтодт",
    "субконтод",
];
const SUBCONTO_CR_FIELD_NAMES: &[&str] = &[
    "subcontocr",
    "subcontokt",
    "subcontoct",
    "subcontok",
    "субконтокт",
    "субконток",
];

fn attribute_is_resource(
    meta: Option<&crate::meta::MetadataObject>,
    attribute: &str,
) -> bool {
    let Some(attribute_meta) = meta.and_then(|m| m.attributes.iter().find(|a| a.name == attribute))
    else {
        return false;
    };
    match attribute_meta.role {
        AttributeRole::Resource => true,
        AttributeRole::Dimension => false,
        AttributeRole::Attribute => {
            matches!(attribute_meta.ty, crate::meta::TypeDef::Number { .. })
        }
    }
}

/// Empty references in typed metadata attributes are stored as null/empty
/// reference slots in `.dt`; represent them as `Ref(object, "")` (1C
/// `ПустаяСсылка()`) instead of `Undefined`, so BSL/queries comparing them with
/// `ЗНАЧЕНИЕ(Справочник.X.ПустаяСсылка)` or `<> НЕОПРЕДЕЛЕНО` behave like 1C.
fn coerce_empty_ref(
    value: Value,
    attrs: Option<&[crate::meta::Attribute]>,
    attr_name: &str,
) -> Value {
    if !matches!(value, Value::Undefined) {
        return value;
    }
    let Some(attr) = attrs.and_then(|list| {
        list.iter()
            .find(|a| a.name.eq_ignore_ascii_case(attr_name))
    }) else {
        return value;
    };
    if let crate::meta::TypeDef::Ref { object } = &attr.ty {
        let object = object.trim();
        if !object.is_empty() {
            let plain = object.rsplit('.').next().unwrap_or(object);
            if !plain.is_empty() {
                return Value::Ref(Ref::new(plain, ""));
            }
        }
    }
    value
}

/// Resource classification for registers whose stored layout follows explicit
/// metadata roles strictly when any Dimension/Resource role is present, and
/// falls back to numeric attributes as resources for modeled schemas that
/// only use the generic Attribute role.
fn attribute_is_resource_strict(
    meta: Option<&crate::meta::MetadataObject>,
    attribute: &str,
) -> bool {
    let Some(m) = meta else { return false };
    let explicit = m.attributes.iter().any(|a| {
        matches!(
            a.role,
            AttributeRole::Dimension | AttributeRole::Resource
        )
    });
    let Some(attribute_meta) = m.attributes.iter().find(|a| a.name == attribute) else {
        return false;
    };
    if explicit {
        attribute_meta.role == AttributeRole::Resource
    } else {
        matches!(attribute_meta.ty, crate::meta::TypeDef::Number { .. })
    }
}

/// Decodes one field of a row according to the schema field type.
///
/// `None` (a null field) becomes [`Value::Null`]; reference types stay
/// unresolved and become [`Value::Undefined`] for now.
pub fn field_value(field: &SchemaField, value: Option<&DtValue>) -> Value {
    let Some(value) = value else {
        return Value::Null;
    };
    let code = field.types.first().map(|t| t.code.as_str());
    match code {
        Some("S") => Value::String(dt_text(value)),
        Some("N") => Value::Number(dt_number(value)),
        Some("T") => match value {
            DtValue::Num(ticks) => Value::Date(ticks_to_date(*ticks)),
            other => Value::Date(dt_text(other)),
        },
        Some("L") => Value::Bool(dt_number(value) != 0.0),
        Some("B") => decode_storage_cell(value).unwrap_or(Value::Undefined),
        // R/E: object ids need reference maps to become meaningful keys.
        Some("R") | Some("E") => Value::Undefined,
        _ => match value {
            DtValue::Str(s) => Value::String(s.clone()),
            DtValue::Num(n) => Value::Number(*n as f64),
            _ => decode_storage_cell(value).unwrap_or(Value::Undefined),
        },
    }
}

/// Where one catalog/document lives in a `.dt` dump: the schema table and the
/// field names of its standard columns and attributes.
#[derive(Debug, Clone, PartialEq)]
pub struct DtObjectTable {
    pub object: String,
    pub kind: ObjectKind,
    /// Schema table name (`Reference53`, `Document412`).
    pub table: String,
    /// All schema field names of the table, in row order.
    pub fields: Vec<String>,
    /// Raw DT row width of every field in `fields` (see
    /// [`dt_field_row_width`]).
    pub field_widths: Vec<usize>,
    pub id_field: String,
    pub code_field: Option<String>,
    pub description_field: Option<String>,
    pub marked_field: Option<String>,
    pub number_field: Option<String>,
    pub date_field: Option<String>,
    pub posted_field: Option<String>,
    /// Information registers only: schema field holding the record period.
    pub period_field: Option<String>,
    /// Attribute name -> schema field (type included).
    pub attributes: Vec<(String, SchemaField)>,
    /// Documents only: tabular sections (sub-tables `VT<id>`).
    pub tabular: Vec<DtTabularTable>,
}

impl DtObjectTable {
    /// Start position of `field` in a raw DT row of `row_len` values.
    pub fn field_position(&self, field: &str, row_len: usize) -> Option<usize> {
        row_position_weighted(&self.fields, &self.field_widths, field, row_len)
    }
}

/// One tabular section of a document in a `.dt` dump.
#[derive(Debug, Clone, PartialEq)]
pub struct DtTabularTable {
    pub section: String,
    /// Sub-table name (`VT1622`).
    pub table: String,
    /// All schema field names of the sub-table, in row order.
    pub fields: Vec<String>,
    /// Raw DT row width of every field in `fields`.
    pub field_widths: Vec<usize>,
    /// Row-number field (`LineNo1623`).
    pub line_no_field: String,
    /// Field referencing the owning document (`ID` when present).
    pub parent_field: Option<String>,
    /// Section attribute name -> schema field.
    pub attributes: Vec<(String, SchemaField)>,
}

impl DtTabularTable {
    /// Start position of `field` in a sub-table data slice of `row_len` values.
    pub fn field_position(&self, field: &str, row_len: usize) -> Option<usize> {
        row_position_weighted(&self.fields, &self.field_widths, field, row_len)
    }

    /// Raw DT width of all schema fields of the sub-table.
    pub fn data_width(&self) -> usize {
        self.field_widths
            .iter()
            .copied()
            .sum::<usize>()
            .max(self.fields.len())
    }
}

/// Standard (platform-defined) tabular sections of a ChartOfCalculationTypes:
/// section name -> (`DBSchema` sub-table name, reference field name).
fn standard_chart_calc_ts(section: &str) -> Option<(&'static str, &'static str)> {
    match section.to_lowercase().as_str() {
        "ведущиевидырасчета" | "leadingcalculationtypes" => {
            Some(("LeadingCK", "LeadingCKLeadingCK"))
        }
        "вытесняющиевидырасчета" | "displacingcalculationtypes"
        | "displacedcalculationtypes" => Some(("DisplacedCK", "DisplacedCKDisplCK")),
        "базовыевидырасчета" | "basecalculationtypes" => {
            Some(("BaseCK", "BaseCKBaseCK"))
        }
        _ => None,
    }
}

/// Derives the `.dt` table/field mapping for every catalog and document from
/// the configuration, the `Params` `.si` name maps, `DBNames` and `DBSchema`.
///
/// Unlike the `1CD` path there is no separate physical column renaming: in a
/// dump the schema field name is the column name.
pub fn derive_dt_tables(
    config: &Configuration,
    schema: &DbSchema,
    name_mappings: &[MetaObjectMapping],
    db_names: &[DbNameEntry],
    config_guids: &[ConfigObjectGuid],
) -> Vec<DtObjectTable> {
    let mut out = Vec::new();
    // Several metadata files can share a display name (forms, nested elements
    // and the top-level object itself); keep every candidate and select the one
    // whose GUID matches the resolved DBNames table.
    let mut mapping_index: HashMap<(&str, &str), &MetaObjectMapping> = HashMap::new();
    for m in name_mappings {
        mapping_index
            .entry((m.kind.as_str(), m.name.as_str()))
            .or_insert(m);
    }
    let mut config_guid_index: HashMap<&str, Vec<&ConfigObjectGuid>> = HashMap::new();
    for g in config_guids {
        config_guid_index
            .entry(g.object_name.as_str())
            .or_default()
            .push(g);
    }
    let schema_index: HashMap<String, &crate::meta::loader::SchemaTable> = schema
        .tables
        .iter()
        .map(|t| (t.name.to_ascii_lowercase(), t))
        .collect();
    // `DBNames` has ~40k entries and is probed for every attribute, so index
    // it once by (kind, lowercase guid).
    let mut db_name_index: HashMap<(String, String), u32> = HashMap::new();
    for e in db_names {
        db_name_index
            .entry((e.name.to_ascii_lowercase(), e.guid.to_ascii_lowercase()))
            .or_insert(e.id);
    }
    let db_id = |kind: &str, guid: &str| -> Option<u32> {
        db_name_index
            .get(&(kind.to_ascii_lowercase(), guid.to_ascii_lowercase()))
            .copied()
    };
    for object in &config.objects {
        let prefix = match object.kind {
            ObjectKind::Catalog => "Catalog",
            ObjectKind::Document => "Document",
            ObjectKind::DocumentJournal => "DocumentJournal",
            ObjectKind::BusinessProcess => "BusinessProcess",
            ObjectKind::Task => "Task",
            ObjectKind::InformationRegister => "InformationRegister",
            ObjectKind::AccumulationRegister => "AccumulationRegister",
            ObjectKind::AccountingRegister => "AccountingRegister",
            ObjectKind::Constant => "Constant",
            ObjectKind::Enumeration => "Enumeration",
            ObjectKind::ChartOfAccounts => "ChartOfAccounts",
            ObjectKind::ChartOfCharacteristicTypes => "ChartOfCharacteristicTypes",
            ObjectKind::ChartOfCalculationTypes => "ChartOfCalculationTypes",
            ObjectKind::CalculationRegister => "CalculationRegister",
            ObjectKind::ExchangePlan => "ExchangePlan",
            ObjectKind::Sequence => "Sequence",
            _ => continue,
        };
        let mapping = mapping_index
            .get(&(prefix, object.name.as_str()))
            .copied();
        let candidates: &[&ConfigObjectGuid] = config_guid_index
            .get(object.name.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let table_prefixes = object_table_prefixes(&object.kind);
        // Table name: the `.si` name map when present, otherwise `DBNames`
        // (object/type/file GUID -> table id).
        let (table_name, table_id, table_prefix) = match mapping {
            Some(m) => {
                let prefix: String = m
                    .table_name
                    .chars()
                    .take_while(|c| c.is_ascii_alphabetic())
                    .collect();
                (Some(m.table_name.clone()), Some(m.table_id), prefix)
            }
            None => {
                let mut found = None;
                for prefix in table_prefixes {
                    if let Some((id, _)) = candidates.iter().find_map(|g| {
                        db_id(prefix, &g.object_guid)
                            .or_else(|| db_id(prefix, &g.type_guid))
                            .or_else(|| db_id(prefix, &g.file_guid))
                            .map(|id| (id, *g))
                    }) {
                        found = Some((format!("{}{}", prefix, id), id, prefix.to_string()));
                        break;
                    }
                }
                match found {
                    Some((name, id, prefix)) => (Some(name), Some(id), prefix),
                    None => (None, None, String::new()),
                }
            }
        };
        let Some(table_name) = table_name else {
            continue;
        };
        let config_guid = table_id
            .and_then(|id| {
                db_names
                    .iter()
                    .find(|e| e.name.eq_ignore_ascii_case(&table_prefix) && e.id == id)
                    .map(|e| e.guid.to_ascii_lowercase())
            })
            .and_then(|table_guid| {
                candidates.iter().copied().find(|g| {
                    g.object_guid.eq_ignore_ascii_case(&table_guid)
                        || g.type_guid.eq_ignore_ascii_case(&table_guid)
                        || g.file_guid.eq_ignore_ascii_case(&table_guid)
                })
            })
            .or_else(|| candidates.first().copied());
        let Some(table) = schema_index.get(&table_name.to_ascii_lowercase()).copied() else {
            continue;
        };
        let field = |name: &str| {
            table
                .fields
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(name))
                .map(|f| f.name.clone())
        };
        let id_field = match object.kind {
            ObjectKind::InformationRegister
            | ObjectKind::AccumulationRegister
            | ObjectKind::AccountingRegister
            | ObjectKind::CalculationRegister
            | ObjectKind::Constant
            | ObjectKind::DocumentJournal
            | ObjectKind::BusinessProcess
            | ObjectKind::Task
            | ObjectKind::Sequence => field("ID").unwrap_or_default(),
            _ => match field("ID") {
                Some(f) => f,
                None => continue,
            },
        };
        let attribute_guids = config_guid
            .map(|g| g.attributes.as_slice())
            .unwrap_or(&[]);
        let mut attributes = Vec::new();
        for (index, attr) in object.attributes.iter().enumerate() {
            let guid = attribute_guids
                .iter()
                .find(|g| g.name == attr.name)
                .or_else(|| attribute_guids.get(index))
                .map(|g| g.guid.clone());
            let Some(guid) = guid else {
                continue;
            };
            let Some(id) = db_id("Fld", &guid) else {
                continue;
            };
            let field_name = format!("Fld{}", id);
            // Accounting-register resources can be stored as separate
            // debit/credit columns (`FldNNNDt`/`FldNNNCt`).
            let candidates = [
                field_name.clone(),
                format!("Fld{}Dt", id),
                format!("Fld{}Ct", id),
            ];
            if let Some(schema_field) = table
                .fields
                .iter()
                .find(|f| {
                    candidates
                        .iter()
                        .any(|candidate| f.name.eq_ignore_ascii_case(candidate))
                })
            {
                attributes.push((attr.name.clone(), schema_field.clone()));
            }
        }
        let mut tabular = Vec::new();
        if matches!(
            object.kind,
            ObjectKind::Document
                | ObjectKind::Catalog
                | ObjectKind::ChartOfAccounts
                | ObjectKind::ChartOfCharacteristicTypes
                | ObjectKind::ChartOfCalculationTypes
                | ObjectKind::ExchangePlan
        ) {
            let ts_guids = config_guid
                .map(|g| g.tabular_sections.as_slice())
                .unwrap_or(&[]);
            for (index, ts) in object.tabular_sections.iter().enumerate() {
                if object.kind == ObjectKind::ChartOfCalculationTypes {
                    if let Some((sub_name, value_field)) =
                        standard_chart_calc_ts(&ts.name)
                    {
                        if let Some(sub) = table
                            .sub_tables
                            .iter()
                            .find(|s| s.name.eq_ignore_ascii_case(sub_name))
                        {
                            let Some(line_no_field) = sub.fields.first().map(|f| f.name.clone())
                            else {
                                continue;
                            };
                            let ts_attributes = sub
                                .fields
                                .iter()
                                .find(|f| f.name.eq_ignore_ascii_case(value_field))
                                .map(|f| vec![("ВидРасчета".to_string(), f.clone())])
                                .unwrap_or_default();
                            tabular.push(DtTabularTable {
                                section: ts.name.clone(),
                                table: sub.name.clone(),
                                fields: sub.fields.iter().map(|f| f.name.clone()).collect(),
                                field_widths: sub.fields.iter().map(dt_field_row_width).collect(),
                                line_no_field,
                                parent_field: None,
                                attributes: ts_attributes,
                            });
                        }
                        continue;
                    }
                }
                let Some(ts_info) = ts_guids
                    .iter()
                    .find(|g| g.name == ts.name)
                    .or_else(|| ts_guids.get(index))
                else {
                    continue;
                };
                let Some(vt_id) = db_id("VT", &ts_info.guid) else {
                    continue;
                };
                let sub_name = format!("VT{}", vt_id);
                let Some(sub) = table
                    .sub_tables
                    .iter()
                    .find(|s| s.name.eq_ignore_ascii_case(&sub_name))
                else {
                    continue;
                };
                let Some(line_no_field) = sub
                    .fields
                    .iter()
                    .find(|f| f.name.to_ascii_lowercase().starts_with("lineno"))
                    .map(|f| f.name.clone())
                else {
                    continue;
                };
                let mut ts_attributes = Vec::new();
                for (attr_index, attr) in ts.attributes.iter().enumerate() {
                    let guid = ts_info
                        .attributes
                        .iter()
                        .find(|g| g.name == attr.name)
                        .or_else(|| ts_info.attributes.get(attr_index))
                        .map(|g| g.guid.clone());
                    let Some(guid) = guid else {
                        continue;
                    };
                    let Some(id) = db_id("Fld", &guid) else {
                        continue;
                    };
                    let field_name = format!("Fld{}", id);
                    if let Some(schema_field) = sub
                        .fields
                        .iter()
                        .find(|f| f.name.eq_ignore_ascii_case(&field_name))
                    {
                        ts_attributes.push((attr.name.clone(), schema_field.clone()));
                    }
                }
                tabular.push(DtTabularTable {
                    section: ts.name.clone(),
                    table: sub.name.clone(),
                    fields: sub.fields.iter().map(|f| f.name.clone()).collect(),
                    field_widths: sub.fields.iter().map(dt_field_row_width).collect(),
                    line_no_field,
                    parent_field: sub
                        .fields
                        .iter()
                        .find(|f| f.name.eq_ignore_ascii_case("ID"))
                        .map(|f| f.name.clone()),
                    attributes: ts_attributes,
                });
            }
        }
        let period_field = if (object.kind == ObjectKind::InformationRegister && object.periodic)
            || matches!(
                object.kind,
                ObjectKind::CalculationRegister | ObjectKind::Sequence
            )
        {
            attributes
                .iter()
                .find(|(name, _)| {
                    name.eq_ignore_ascii_case("Период") || name.eq_ignore_ascii_case("Period")
                })
                .map(|(_, f)| f.name.clone())
                .or_else(|| {
                    table
                        .fields
                        .iter()
                        .find(|f| f.name.eq_ignore_ascii_case("Period"))
                        .map(|f| f.name.clone())
                })
                .or_else(|| {
                    // The period is a date column that no configuration
                    // attribute maps to.
                    let mapped: HashSet<&str> =
                        attributes.iter().map(|(_, f)| f.name.as_str()).collect();
                    table
                        .fields
                        .iter()
                        .find(|f| {
                            !mapped.contains(f.name.as_str())
                                && f.types.iter().any(|t| t.code == "T")
                        })
                        .map(|f| f.name.clone())
                })
        } else {
            None
        };
        out.push(DtObjectTable {
            object: object.name.clone(),
            kind: object.kind.clone(),
            table: table.name.clone(),
            fields: table.fields.iter().map(|f| f.name.clone()).collect(),
            field_widths: table.fields.iter().map(dt_field_row_width).collect(),
            id_field,
            code_field: field("Code"),
            description_field: field("Description"),
            marked_field: field("Marked"),
            number_field: field("Number"),
            date_field: field("Date_Time"),
            posted_field: field("Posted"),
            period_field,
            attributes,
            tabular,
        });
    }
    out
}

/// Physical table-name prefixes of metadata kinds observed in real dumps.
/// The first entry of each list is the current 8.3 prefix; alternatives are
/// older layouts kept as fallbacks (only accepted when the schema really has
/// the table).
fn object_table_prefixes(kind: &ObjectKind) -> &'static [&'static str] {
    match kind {
        ObjectKind::Catalog => &["Reference"],
        ObjectKind::Document => &["Document"],
        ObjectKind::DocumentJournal => &["DocumentJournal"],
        ObjectKind::BusinessProcess => &["BPr"],
        ObjectKind::Task => &["Task"],
        ObjectKind::Enumeration => &["Enum"],
        ObjectKind::AccumulationRegister => &["AccumRg"],
        ObjectKind::InformationRegister => &["InfoRg"],
        ObjectKind::Constant => &["Const"],
        ObjectKind::ChartOfAccounts => &["Acc", "ChrtAcct"],
        ObjectKind::ChartOfCharacteristicTypes => &["Chrc"],
        ObjectKind::ChartOfCalculationTypes => &["CKinds"],
        ObjectKind::AccountingRegister => &["AccRg"],
        ObjectKind::CalculationRegister => &["CRg", "CalcRg"],
        ObjectKind::ExchangePlan => &["Node"],
        ObjectKind::Sequence => &["Seq"],
        ObjectKind::FilterCriterion
        | ObjectKind::ExternalDataSource
        | ObjectKind::Report
        | ObjectKind::DataProcessor => &[],
    }
}

/// Builds the metadata object -> raw table/field mapping for every object
/// that has a table in `DBSchema` (catalogs, documents, journals, processes,
/// tasks, constants, enumerations, accumulation/information/accounting/
/// calculation registers, charts of accounts/characteristic/calculation
/// types, exchange plans, sequences).
///
/// Table names come from the `.si` mapping or from `DBNames` (table/type/file
/// GUID -> table id). Attribute fields come from `ConfigObjectGuid` attribute
/// GUID -> `DBNames` `Fld` id -> `FldNNN` (with `FldNNNDt`/`FldNNNCt` for
/// accounting-register resources), verified against the schema table; an
/// unmatched attribute set of the same size as the table's unused `FldNNN`
/// fields is paired positionally. Tabular sections map through `DBNames` `VT`
/// ids to schema sub-tables (`<owner>_VT<id>`).
pub fn derive_object_table_mappings(
    config: &Configuration,
    schema: &DbSchema,
    name_mappings: &[MetaObjectMapping],
    db_names: &[DbNameEntry],
    config_guids: &[ConfigObjectGuid],
) -> Vec<ObjectTableMapping> {
    let mut out = Vec::new();
    // Index `.si` mappings by metadata kind and name (a metadata file with
    // the same name as a nested element must not shadow the main object).
    let mut mapping_index: HashMap<(String, String), &MetaObjectMapping> = HashMap::new();
    for m in name_mappings {
        let Some(kind) = m.object_kind() else {
            continue;
        };
        mapping_index
            .entry((format!("{:?}", kind), m.name.clone()))
            .or_insert(m);
    }
    let mut config_guid_index: HashMap<&str, Vec<&ConfigObjectGuid>> = HashMap::new();
    for g in config_guids {
        config_guid_index
            .entry(g.object_name.as_str())
            .or_default()
            .push(g);
    }
    let schema_index: HashMap<String, &crate::meta::loader::SchemaTable> = schema
        .tables
        .iter()
        .map(|t| (t.name.to_ascii_lowercase(), t))
        .collect();
    let mut db_name_index: HashMap<(String, String), u32> = HashMap::new();
    for e in db_names {
        db_name_index
            .entry((e.name.to_ascii_lowercase(), e.guid.to_ascii_lowercase()))
            .or_insert(e.id);
    }
    let db_id = |kind: &str, guid: &str| -> Option<u32> {
        db_name_index
            .get(&(kind.to_ascii_lowercase(), guid.to_ascii_lowercase()))
            .copied()
    };
    // Shared service fields (for example `Fld1348` present in many tables with
    // the same GUID) are not object attributes and must never be paired
    // positionally with an attribute.
    let mut fld_usage: HashMap<String, usize> = HashMap::new();
    for table in &schema.tables {
        for field in &table.fields {
            let lower = field.name.to_ascii_lowercase();
            if lower.starts_with("fld") && lower[3..].chars().all(|c| c.is_ascii_digit()) {
                *fld_usage.entry(lower).or_insert(0) += 1;
            }
        }
    }
    for object in &config.objects {
        let kind_key = format!("{:?}", object.kind);
        let mapping = mapping_index
            .get(&(kind_key, object.name.clone()))
            .copied()
            .filter(|m| !m.table_name.is_empty());
        let prefixes = object_table_prefixes(&object.kind);
        let candidates: &[&ConfigObjectGuid] = config_guid_index
            .get(object.name.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let fallback_table = |prefix: &str| -> Option<(String, u32)> {
            candidates.iter().find_map(|g| {
                db_id(prefix, &g.object_guid)
                    .or_else(|| db_id(prefix, &g.type_guid))
                    .or_else(|| db_id(prefix, &g.file_guid))
                    .map(|id| (format!("{}{}", prefix, id), id))
            })
        };
        let mut resolved: Option<(String, u32, &crate::meta::loader::SchemaTable)> = None;
        if let Some(m) = mapping {
            if let Some(table) = schema_index.get(&m.table_name.to_ascii_lowercase()).copied() {
                resolved = Some((m.table_name.clone(), m.table_id, table));
            }
        }
        if resolved.is_none() {
            for prefix in prefixes {
                if let Some((table_name, table_id)) = fallback_table(prefix) {
                    if let Some(table) = schema_index.get(&table_name.to_ascii_lowercase()).copied() {
                        resolved = Some((table_name, table_id, table));
                        break;
                    }
                }
            }
        }
        let Some((table_name, table_id, table)) = resolved else {
            continue;
        };
        let table_prefix: String = table_name
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect();
        let table_guid = db_names
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(&table_prefix) && e.id == table_id)
            .map(|e| e.guid.to_ascii_lowercase());
        let config_guid = table_guid
            .as_deref()
            .and_then(|guid| {
                candidates.iter().copied().find(|g| {
                    g.object_guid.eq_ignore_ascii_case(guid)
                        || g.type_guid.eq_ignore_ascii_case(guid)
                        || g.file_guid.eq_ignore_ascii_case(guid)
                })
            })
            .or_else(|| candidates.first().copied());
        let field = |name: &str| {
            table
                .fields
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(name))
                .map(|f| f.name.clone())
        };
        let id_field = field("ID");
        let code_field = field("Code");
        let description_field = field("Description");
        let marked_field = field("Marked");
        let number_field = field("Number");
        let date_field = field("Date_Time").or_else(|| field("Date"));
        let posted_field = field("Posted");
        let period_field = field("Period");
        let recorder_field = field("Recorder").or_else(|| field("Registrar"));
        let active_field = field("Active");

        let attribute_guids = config_guid
            .map(|g| g.attributes.as_slice())
            .unwrap_or(&[]);
        let mut fields: BTreeMap<String, String> = BTreeMap::new();
        let mut used_fields: HashSet<String> = HashSet::new();
        let mut pending: Vec<usize> = Vec::new();
        for (index, attr) in object.attributes.iter().enumerate() {
            if fields.contains_key(&attr.name) {
                continue;
            }
            let guid = attribute_guids
                .iter()
                .find(|g| g.name.eq_ignore_ascii_case(&attr.name))
                .or_else(|| attribute_guids.get(index))
                .map(|g| g.guid.clone());
            let mut matched = None;
            if let Some(guid) = guid {
                if let Some(id) = db_id("Fld", &guid) {
                    for candidate in [
                        format!("Fld{}", id),
                        format!("Fld{}Dt", id),
                        format!("Fld{}Ct", id),
                    ] {
                        if let Some(sf) = table
                            .fields
                            .iter()
                            .find(|f| f.name.eq_ignore_ascii_case(&candidate))
                        {
                            matched = Some(sf.name.clone());
                            break;
                        }
                    }
                }
            }
            if let Some(fname) = matched {
                used_fields.insert(fname.to_ascii_lowercase());
                fields.insert(attr.name.clone(), fname);
            } else {
                pending.push(index);
            }
        }
        // Positional fallback for objects whose CONFIG GUIDs do not resolve
        // through DBNames (e.g. ChartOfCalculationTypes/Sequence headers): pair
        // the unmatched attributes with the table's unused `FldNNN` columns
        // only when the counts match exactly, so no arbitrary guesses are made.
        if !pending.is_empty() {
            let unused_flds: Vec<String> = table
                .fields
                .iter()
                .filter(|f| {
                    let lower = f.name.to_ascii_lowercase();
                    !used_fields.contains(&lower)
                        && lower.starts_with("fld")
                        && lower[3..].chars().all(|c| c.is_ascii_digit())
                        && fld_usage.get(&lower).copied().unwrap_or(1) <= 1
                })
                .map(|f| f.name.clone())
                .collect();
            if unused_flds.len() == pending.len() {
                for (attr_index, fname) in pending.into_iter().zip(unused_flds) {
                    let attr = &object.attributes[attr_index];
                    fields.entry(attr.name.clone()).or_insert(fname);
                }
            }
        }
        // Tabular sections: metadata GUID -> DBNames `VT` id -> schema sub-table.
        let mut tabular = Vec::new();
        let ts_guids = config_guid
            .map(|g| g.tabular_sections.as_slice())
            .unwrap_or(&[]);
        for (index, ts) in object.tabular_sections.iter().enumerate() {
            if object.kind == ObjectKind::ChartOfCalculationTypes {
                if let Some((sub_name, value_field)) =
                    standard_chart_calc_ts(&ts.name)
                {
                    if let Some(sub) = table
                        .sub_tables
                        .iter()
                        .find(|s| s.name.eq_ignore_ascii_case(sub_name))
                    {
                        let line_no_field = sub.fields.first().map(|f| f.name.clone());
                        let mut ts_fields: BTreeMap<String, String> = BTreeMap::new();
                        if let Some(f) = sub
                            .fields
                            .iter()
                            .find(|f| f.name.eq_ignore_ascii_case(value_field))
                        {
                            ts_fields.insert("ВидРасчета".to_string(), f.name.clone());
                        }
                        tabular.push(TabularTableMapping {
                            section: ts.name.clone(),
                            table: format!("{}_{}", table.name, sub.name),
                            line_no_field,
                            parent_field: None,
                            fields: ts_fields,
                        });
                    }
                    continue;
                }
            }
            let Some(ts_info) = ts_guids
                .iter()
                .find(|g| g.name.eq_ignore_ascii_case(&ts.name))
                .or_else(|| ts_guids.get(index))
            else {
                continue;
            };
            let Some(vt_id) = db_id("VT", &ts_info.guid) else {
                continue;
            };
            let sub_name = format!("VT{}", vt_id);
            let Some(sub) = table
                .sub_tables
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(&sub_name))
            else {
                continue;
            };
            let line_no_field = sub
                .fields
                .iter()
                .find(|f| f.name.to_ascii_lowercase().starts_with("lineno"))
                .map(|f| f.name.clone());
            let parent_field = sub
                .fields
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case("ID"))
                .map(|f| f.name.clone());
            let mut ts_fields: BTreeMap<String, String> = BTreeMap::new();
            let mut ts_used: HashSet<String> = HashSet::new();
            let mut ts_pending: Vec<usize> = Vec::new();
            for (attr_index, attr) in ts.attributes.iter().enumerate() {
                if ts_fields.contains_key(&attr.name) {
                    continue;
                }
                let guid = ts_info
                    .attributes
                    .iter()
                    .find(|g| g.name.eq_ignore_ascii_case(&attr.name))
                    .or_else(|| ts_info.attributes.get(attr_index))
                    .map(|g| g.guid.clone());
                let mut matched = None;
                if let Some(guid) = guid {
                    if let Some(id) = db_id("Fld", &guid) {
                        let candidate = format!("Fld{}", id);
                        if let Some(sf) = sub
                            .fields
                            .iter()
                            .find(|f| f.name.eq_ignore_ascii_case(&candidate))
                        {
                            matched = Some(sf.name.clone());
                        }
                    }
                }
                if let Some(fname) = matched {
                    ts_used.insert(fname.to_ascii_lowercase());
                    ts_fields.insert(attr.name.clone(), fname);
                } else {
                    ts_pending.push(attr_index);
                }
            }
            if !ts_pending.is_empty() {
                let unused_flds: Vec<String> = sub
                    .fields
                    .iter()
                    .filter(|f| {
                        let lower = f.name.to_ascii_lowercase();
                        !ts_used.contains(&lower)
                            && lower.starts_with("fld")
                            && lower[3..].chars().all(|c| c.is_ascii_digit())
                            && fld_usage.get(&lower).copied().unwrap_or(1) <= 1
                    })
                    .map(|f| f.name.clone())
                    .collect();
                if unused_flds.len() == ts_pending.len() {
                    for (attr_index, fname) in ts_pending.into_iter().zip(unused_flds) {
                        let attr = &ts.attributes[attr_index];
                        ts_fields.entry(attr.name.clone()).or_insert(fname);
                    }
                }
            }
            tabular.push(TabularTableMapping {
                section: ts.name.clone(),
                table: format!("{}_{}", table.name, sub.name),
                line_no_field,
                parent_field,
                fields: ts_fields,
            });
        }
        // Optional change-log table (`ReferenceChngR53` style) with the same
        // GUID as the main table in DBNames.
        let change_table = table_guid.as_deref().and_then(|guid| {
            let chng_prefix = format!("{}ChngR", table_prefix);
            db_names
                .iter()
                .find(|e| {
                    e.name.eq_ignore_ascii_case(&chng_prefix)
                        && e.guid.eq_ignore_ascii_case(guid)
                })
                .map(|e| format!("{}{}", chng_prefix, e.id))
        });
        let action_period = object.kind == ObjectKind::CalculationRegister
            && table
                .fields
                .iter()
                .any(|f| f.name.eq_ignore_ascii_case("ActionPeriod"));
        out.push(ObjectTableMapping {
            object: object.name.clone(),
            kind: object.kind.clone(),
            table: table.name.clone(),
            id_field,
            code_field,
            description_field,
            marked_field,
            number_field,
            date_field,
            posted_field,
            period_field,
            recorder_field,
            active_field,
            action_period,
            fields,
            tabular,
            change_table,
        });
    }
    out
}

/// Flattens the schema in the order the `.dt` `DataBase` section lists table
/// slots: depth-first, each table immediately followed by its sub-tables.
///
/// Verified by matching every non-empty slot's row shape and value types
/// against the candidate schema tables on both real dumps:
/// * UATPro 2.2.31.1 (`.dt` 284 MB): 3546 top-level + 559 sub-tables = 4105
///   schema tables, 4104 data slots; 1177 of 1202 non-empty slots fit the
///   depth-first table (1174 with non-negative type score) versus 558 (only 5
///   non-negative) for a top-level-then-sub-table order. For example slot 1425
///   has 8766 rows of 5 values matching `InfoRg8691` at depth-first index 1425.
/// * Accounting 3.0.111 (BP, `.dt` 877 MB): 6490 top-level + 1343 sub-tables
///   = 7833 schema tables, 7832 data slots; 2046 of 2182 non-empty slots fit
///   the depth-first table (2042 non-negative) versus 879 (15 non-negative)
///   for top-level-then-sub-table.
///
/// Note: simple slot-index listings (like `dt_info rows`) label slots with
/// the top-level schema table list, which is misleading when sub-tables are
/// interleaved; the row shape/type match above is what tells the order.
pub fn flatten_schema_tables(schema: &DbSchema) -> Vec<&str> {
    fn walk<'a>(table: &'a crate::meta::loader::SchemaTable, out: &mut Vec<&'a str>) {
        out.push(table.name.as_str());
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

// ---------------------------------------------------------------------------
// `.dt` export (inverse of the DT readers)
// ---------------------------------------------------------------------------

/// Encodes a [`DbSchema`] into the `DBSchema` value stored in the `DataBase`
/// section of a `.dt` dump (the inverse of
/// [`crate::meta::loader::db_schema_from_dt`]).
///
/// Follows the DT conventions normalized by the loader: one-character codes
/// (table kind/category, field type code) are stored as their ASCII numbers
/// and absent text values (owner, default value, reference table) as `0`.
pub fn db_schema_to_dt(schema: &DbSchema) -> DtValue {
    fn code_value(code: &str) -> DtValue {
        let mut chars = code.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if c.is_ascii() && (32..=126).contains(&(c as u32)) => {
                DtValue::Num(c as i64)
            }
            _ if code.is_empty() => DtValue::Num(0),
            _ => DtValue::Str(code.to_string()),
        }
    }
    fn text_or_zero(text: &str) -> DtValue {
        if text.is_empty() {
            DtValue::Num(0)
        } else {
            DtValue::Str(text.to_string())
        }
    }
    fn counted(items: Vec<DtValue>) -> DtValue {
        let mut out = Vec::with_capacity(items.len() + 1);
        out.push(DtValue::Num(items.len() as i64));
        out.extend(items);
        DtValue::List(out)
    }
    fn type_to_dt(ty: &SchemaType) -> DtValue {
        DtValue::List(vec![
            code_value(&ty.code),
            DtValue::Num(ty.size_raw as i64),
            DtValue::Num(ty.precision as i64),
            text_or_zero(&ty.ref_table),
            DtValue::Num(ty.ref_kind),
        ])
    }
    fn field_to_dt(field: &SchemaField) -> DtValue {
        DtValue::List(vec![
            DtValue::Str(field.name.clone()),
            DtValue::Num(if field.nullable { 1 } else { 0 }),
            counted(field.types.iter().map(type_to_dt).collect()),
            text_or_zero(&field.default_value),
            DtValue::Num(field.extra),
        ])
    }
    fn index_to_dt(index: &SchemaIndex) -> DtValue {
        DtValue::List(vec![
            DtValue::Str(index.name.clone()),
            DtValue::Num(if index.unique { 1 } else { 0 }),
            counted(
                index
                    .fields
                    .iter()
                    .map(|f| DtValue::Str(f.clone()))
                    .collect(),
            ),
        ])
    }
    fn table_to_dt(table: &SchemaTable) -> DtValue {
        DtValue::List(vec![
            DtValue::Str(table.name.clone()),
            code_value(&table.kind),
            DtValue::Num(table.id as i64),
            text_or_zero(&table.owner),
            counted(table.fields.iter().map(field_to_dt).collect()),
            counted(table.sub_tables.iter().map(table_to_dt).collect()),
            counted(table.indexes.iter().map(index_to_dt).collect()),
            DtValue::Num(table.flags),
            code_value(&table.category),
        ])
    }
    let mut tables = Vec::with_capacity(schema.tables.len() + 1);
    tables.push(DtValue::Num(schema.tables.len() as i64));
    tables.extend(schema.tables.iter().map(table_to_dt));
    DtValue::List(vec![DtValue::Num(schema.version), DtValue::List(tables)])
}

/// Formats a numeric cell for a DT row: integral values use a numeric token,
/// fractional values a string token (`dt_number` parses both, and DT numeric
/// tokens are integers only). Precision from the schema type is used when
/// formatting fractional values.
fn number_to_dt(number: f64, field: Option<&SchemaField>) -> DtValue {
    if number.is_finite()
        && number.fract() == 0.0
        && number >= i64::MIN as f64
        && number < i64::MAX as f64
    {
        return DtValue::Num(number as i64);
    }
    if !number.is_finite() {
        return DtValue::Str("0".to_string());
    }
    let precision = field
        .and_then(|field| field.types.first())
        .map(|ty| ty.precision as usize)
        .unwrap_or(0);
    if precision > 0 && precision <= 15 {
        DtValue::Str(format!("{:.*}", precision, number))
    } else {
        DtValue::Str(format!("{}", number))
    }
}

fn ref_id_to_dt(id: &[u8]) -> DtValue {
    if id.is_empty() {
        DtValue::Num(0)
    } else if id.len() == 16 {
        let mut guid = [0u8; 16];
        guid.copy_from_slice(id);
        DtValue::Guid(guid)
    } else {
        DtValue::Bin(id.to_vec())
    }
}

/// Converts one [`RawValue`] cell back into a DT field value.
fn raw_cell_to_dt(cell: &RawValue, field: Option<&SchemaField>) -> Option<DtValue> {
    match cell {
        RawValue::Null => None,
        RawValue::Bool(flag) => Some(DtValue::Num(i64::from(*flag))),
        RawValue::Number(number) => Some(number_to_dt(*number, field)),
        RawValue::String(text) => Some(DtValue::Str(text.to_string())),
        RawValue::Date(text) => Some(
            date_to_ticks(text)
                .map(DtValue::Num)
                .unwrap_or_else(|| DtValue::Str(text.to_string())),
        ),
        RawValue::Guid(guid) => Some(DtValue::Guid(*guid)),
        RawValue::Bytes(bytes) => Some(DtValue::Bin(bytes.to_vec())),
        RawValue::Ref(reference) => Some(ref_id_to_dt(&reference.id)),
        RawValue::List(items) => Some(DtValue::List(
            items
                .iter()
                .filter_map(|item| raw_cell_to_dt(item, None))
                .collect(),
        )),
    }
}

/// Expands one raw schema-field cell into the DT row values it occupies
/// (`field_row_width` slots for composite multi-type and generic reference
/// fields). 1CD raw store cells are scalar per schema field, so such a scalar
/// is placed in the leading slot and the remaining slots are padded with
/// nulls, keeping the DT row aligned for every following field.
fn raw_field_slots(cell: &RawValue, field: &SchemaField) -> Vec<Option<DtValue>> {
    let width = raw_field_row_width(field).max(1);
    if width == 1 {
        return vec![raw_cell_to_dt(cell, Some(field))];
    }
    match cell {
        RawValue::List(items) => {
            let mut slots: Vec<Option<DtValue>> =
                items.iter().map(|item| raw_cell_to_dt(item, None)).collect();
            slots.truncate(width);
            slots.resize(width, None);
            slots
        }
        other => {
            let mut slots = Vec::with_capacity(width);
            slots.push(raw_cell_to_dt(other, Some(field)));
            slots.resize(width, None);
            slots
        }
    }
}

/// Builds the `DataBase` table row lists for every flattened schema table
/// (depth-first, each table followed by its sub-tables) from a raw table
/// store of the same schema. Tables without stored rows become empty lists.
pub fn raw_tables_to_dt_tables(schema: &DbSchema, store: &RawTableStore) -> Vec<DtTable> {
    let flat = super::raw_store::flatten_schema_table_refs(schema);
    flat.iter()
        .map(|schema_table| {
            let full_name = if schema_table.kind == "I" && !schema_table.owner.is_empty() {
                format!("{}_{}", schema_table.owner, schema_table.name)
            } else {
                schema_table.name.clone()
            };
            let Some(table) = store.table(&full_name) else {
                return Vec::new();
            };
            table
                .rows
                .iter()
                .enumerate()
                .map(|(row_index, cells)| {
                    let mut row: Vec<Option<DtValue>> = Vec::new();
                    if let Some(prefix) = table.prefixes.get(row_index) {
                        for value in prefix {
                            row.push(raw_cell_to_dt(value, None));
                        }
                    }
                    for (field, cell) in schema_table.fields.iter().zip(cells.iter()) {
                        row.extend(raw_field_slots(cell, field));
                    }
                    row
                })
                .collect()
        })
        .collect()
}

/// Reads the `PARAMS` file store of a 1CD file as `.dt`-style entries
/// (`FILENAME` + raw `BINARYDATA` bytes, still compressed exactly as stored).
fn cd1_param_entries(file: &Cd1File) -> Result<Vec<DtEntry>, String> {
    let Some(table) = file.table("PARAMS") else {
        return Ok(Vec::new());
    };
    let rows = file
        .table_rows(table)
        .map_err(|e| format!("PARAMS rows: {}", e))?;
    let mut out = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if row.is_empty() {
            continue;
        }
        let filename = match file
            .value(table, row, "FILENAME")
            .map_err(|e| format!("PARAMS row {} FILENAME: {}", index, e))?
        {
            Cd1Value::Text(name) => name,
            other => {
                return Err(format!(
                    "PARAMS row {} FILENAME: expected text, got {:?}",
                    index, other
                ))
            }
        };
        let blob = file
            .value(table, row, "BINARYDATA")
            .map_err(|e| format!("PARAMS row {} BINARYDATA: {}", index, e))?;
        let data = match file.resolve_blob(table, &blob) {
            Some(Ok(bytes)) => bytes,
            Some(Err(e)) => return Err(format!("PARAMS row {} BINARYDATA: {}", index, e)),
            None => Vec::new(),
        };
        out.push(DtEntry {
            name: filename,
            data,
        });
    }
    Ok(out)
}

/// Builds a `.dt` document from a `1Cv8.1CD` infobase: the `Config` and
/// `Params` file stores, the `DBSchema` converted to its DT representation and
/// every schema table's rows (flattened depth-first) reconstructed from the
/// typed raw tables of the 1CD file. The source file is only read.
pub fn dt_document_from_cd1(file: &Cd1File) -> Result<DtDocument, String> {
    let schema_text = crate::meta::loader::load_dbschema(file)?;
    let schema = crate::meta::loader::parse_db_schema(&schema_text)?;
    let config_entries = crate::meta::loader::load_config_entries(file)?;
    let param_entries = cd1_param_entries(file)?;
    let raw_store = super::raw_store::raw_tables_from_cd1(file, &schema);
    let tables = raw_tables_to_dt_tables(&schema, &raw_store);
    let mut document = DtDocument::new();
    document.set_folder("Config", config_entries);
    document.set_folder("Params", param_entries);
    document.set_database(db_schema_to_dt(&schema), tables);
    Ok(document)
}

/// Exports a `1Cv8.1CD` infobase as a `.dt` dump into `out`.
pub fn export_cd1_to_dt<W: std::io::Write>(file: &Cd1File, out: &mut W) -> Result<(), String> {
    let document = dt_document_from_cd1(file)?;
    document.write_to(out)
}

/// Rows collected for one planned table (field values in schema order).
pub type DtRows = Vec<Vec<Option<DtValue>>>;

/// Streams the `DataBase` section of a dump and builds a [`Db`] for the
/// planned catalogs and documents (see [`derive_dt_tables`]).
pub fn load_dt_db<R: Read>(
    src: R,
    config: &Configuration,
    schema: &DbSchema,
    tables: &[DtObjectTable],
) -> Result<Db, String> {
    // The DataBase section lists tables depth-first: each table followed
    // immediately by its sub-tables (see flatten_schema_tables).
    let flat = flatten_schema_tables(schema);
    let index_of: HashMap<&str, usize> = flat
        .iter()
        .enumerate()
        .map(|(i, name)| (*name, i))
        .collect();
    let mut plan_by_index: HashMap<usize, usize> = HashMap::new();
    for (plan_index, plan) in tables.iter().enumerate() {
        if let Some(index) = index_of.get(plan.table.as_str()) {
            plan_by_index.insert(*index, plan_index);
        }
    }
    let mut ts_by_index: HashMap<usize, (usize, usize)> = HashMap::new();
    for (plan_index, plan) in tables.iter().enumerate() {
        for (ts_index, ts) in plan.tabular.iter().enumerate() {
            if let Some(index) = index_of.get(ts.table.as_str()) {
                ts_by_index.insert(*index, (plan_index, ts_index));
            }
        }
    }
    let started = std::time::Instant::now();
    let mut collected: Vec<DtRows> = vec![Vec::new(); tables.len()];
    let mut ts_collected: HashMap<(usize, usize), DtRows> = HashMap::new();
    // Every row of every schema table is also decoded into the typed raw
    // store (not only the planned tables), in the same streaming pass.
    let mut raw_collector = RawTableCollector::new(schema);
    DtReader::new(src)?.read_database(|index, values| {
        raw_collector.push_row(index, &values);
        if let Some(plan_index) = plan_by_index.get(&index) {
            collected[*plan_index].push(values);
        } else if let Some(key) = ts_by_index.get(&index) {
            ts_collected.entry(*key).or_default().push(values);
        }
        Ok(())
    })?;
    timing_log(&format!("timing read_database: {:.2}s ({} rows collected, raw rows={})", started.elapsed().as_secs_f64(), collected.iter().map(|r| r.len()).sum::<usize>() + ts_collected.values().map(Vec::len).sum::<usize>(), raw_collector.row_count()));
    let mut db = build_dt_db(config, tables, collected, &ts_collected)?;
    db.set_raw_tables(raw_collector.finish());
    Ok(db)
}

/// Builds a [`Db`] from already collected rows: catalogs become items keyed by
/// code (an id-based fallback when the code is empty), documents are saved by
/// number, and reference attributes are resolved through the id -> object key
/// maps of the same dump pass.
pub fn build_dt_db(
    config: &Configuration,
    tables: &[DtObjectTable],
    collected: Vec<DtRows>,
    ts_collected: &HashMap<(usize, usize), DtRows>,
) -> Result<Db, String> {
    let timing = std::env::var_os("DT_TIMING").is_some();
    let started = std::time::Instant::now();
    let mut db = Db::new(config.clone());
    if timing {
        timing_log(&format!("timing db_new: {:.2}s", started.elapsed().as_secs_f64()));
    }

    // Pass 1: raw object id -> reference for catalogs and documents.
    let mut ref_maps: HashMap<String, HashMap<Vec<u8>, Ref>> = HashMap::new();
    let mut ref_by_id: HashMap<Vec<u8>, Ref> = HashMap::new();
    for (plan, rows) in tables.iter().zip(collected.iter()) {
        if plan.kind == ObjectKind::Enumeration {
            // Enumeration fields in raw tables store the value GUID; map it
            // to the same `Ref(enum name, member name)` used by BSL
            // (`Перечисления.X.Y`) and by `db.enumerations`.
            let id_pos = plan
                .fields
                .iter()
                .position(|f| f.eq_ignore_ascii_case("ID"));
            let order_pos = plan
                .fields
                .iter()
                .position(|f| f.eq_ignore_ascii_case("EnumOrder"));
            let mut items: Vec<(f64, Vec<u8>)> = Vec::new();
            if let Some(id_pos) = id_pos {
                for row in rows {
                    let Some(id) = plan
                        .field_position(&plan.fields[id_pos], row.len())
                        .and_then(|p| at(row, p))
                        .and_then(binary_key)
                    else {
                        continue;
                    };
                    let order = order_pos
                        .and_then(|idx| plan.field_position(&plan.fields[idx], row.len()))
                        .and_then(|p| at(row, p))
                        .map(dt_number)
                        .unwrap_or(0.0);
                    items.push((order, id));
                }
            }
            items.sort_by(|a, b| {
                a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal)
            });
            let names: Vec<String> = config
                .object(&plan.object)
                .map(|m| m.attributes.iter().map(|a| a.name.clone()).collect())
                .unwrap_or_default();
            let mut map = HashMap::new();
            for (index, (_, id)) in items.into_iter().enumerate() {
                let key = names.get(index).cloned().unwrap_or_else(|| hex(&id));
                map.insert(id, Ref::new(&plan.object, &key));
            }
            for (id, reference) in &map {
                ref_by_id.entry(id.clone()).or_insert_with(|| reference.clone());
            }
            ref_maps.insert(plan.table.clone(), map);
            continue;
        }
        let key_field = match plan.kind {
            ObjectKind::Catalog
            | ObjectKind::ChartOfAccounts
            | ObjectKind::ChartOfCharacteristicTypes
            | ObjectKind::ChartOfCalculationTypes
            | ObjectKind::ExchangePlan
            | ObjectKind::FilterCriterion => plan.code_field.as_ref(),
            ObjectKind::Document => plan.number_field.as_ref(),
            _ => None,
        };
        let mut map = HashMap::new();
        let mut used: HashSet<String> = HashSet::new();
        for row in rows {
            let Some(id_pos) = plan.field_position(&plan.id_field, row.len()) else {
                continue;
            };
            let key_pos = key_field.and_then(|f| plan.field_position(f, row.len()));
            let Some(id) = at(row, id_pos).and_then(binary_key) else { continue };
            let mut key = key_pos
                .and_then(|p| at(row, p))
                .map(|v| text_value(v).unwrap_or_else(|| dt_text(v)))
                .filter(|k| !k.is_empty())
                .unwrap_or_else(|| format!("#{}", hex(&id)));
            // A document number is only unique within its date, so documents
            // sharing a number are kept under a disambiguated key.
            if plan.kind == ObjectKind::Document {
                if !used.insert(key.clone()) {
                    let date = plan
                        .date_field
                        .as_ref()
                        .and_then(|f| plan.field_position(f, row.len()))
                        .and_then(|p| at(row, p))
                        .map(|v| ticks_to_date(dt_number(v) as i64))
                        .unwrap_or_default();
                    let mut candidate = format!("{} от {}", key, date);
                    let mut n = 2usize;
                    while !used.insert(candidate.clone()) {
                        candidate = format!("{} от {} №{}", key, date, n);
                        n += 1;
                    }
                    key = candidate;
                }
            } else if key_field.is_some() && !used.insert(key.clone()) {
                // Reference catalogs (and charts) may contain duplicate codes
                // when uniqueness checking is disabled in the configuration;
                // keep every row under a disambiguated key instead of dropping
                // data.
                let base = key.clone();
                let mut n = 2usize;
                loop {
                    key = format!("{}#{}", base, n);
                    if used.insert(key.clone()) {
                        break;
                    }
                    n += 1;
                }
            }
            map.insert(id, Ref::new(&plan.object, &key));
        }
        for (id, reference) in &map {
            ref_by_id.entry(id.clone()).or_insert_with(|| reference.clone());
        }
        ref_maps.insert(plan.table.clone(), map);
    }

    // Table name / numeric table id -> metadata object name, used to resolve
    // references stored with a generic table id (for example union fields)
    // when the target row is not in `ref_by_id`.
    let mut table_objects: HashMap<String, String> = HashMap::new();
    let mut table_id_objects: HashMap<u32, String> = HashMap::new();
    for plan in tables {
        table_objects
            .entry(plan.table.to_ascii_lowercase())
            .or_insert_with(|| plan.object.clone());
        let digits: String = plan
            .table
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if let Ok(id) = digits.parse::<u32>() {
            table_id_objects.entry(id).or_insert_with(|| plan.object.clone());
        }
    }
    let ctx = DecodeContext {
        ref_maps: &ref_maps,
        ref_by_id: &ref_by_id,
        table_objects: &table_objects,
        table_id_objects: &table_id_objects,
    };

    // Pass 2: create catalog items and documents.
    for (plan, rows) in tables.iter().zip(collected.iter()) {
        let plan_started = std::time::Instant::now();
        match plan.kind {
            ObjectKind::Catalog => {
                let catalog_meta = config.object_of_kind(&plan.object, ObjectKind::Catalog);
                let catalog_attrs = catalog_meta.map(|m| m.attributes.as_slice());
                // Append directly: `create_catalog_item` plus `catalog_item_mut`
                // would scan the growing item list twice per row (O(n^2) on real
                // catalogs with >10k rows). The key computed in pass 1 already
                // disambiguates duplicate codes.
                for row in rows {
                    let code_pos = plan
                        .code_field
                        .as_ref()
                        .and_then(|f| plan.field_position(f, row.len()));
                    let description_pos = plan
                        .description_field
                        .as_ref()
                        .and_then(|f| plan.field_position(f, row.len()));
                    let marked_pos = plan
                        .marked_field
                        .as_ref()
                        .and_then(|f| plan.field_position(f, row.len()));
                    let base_code = code_pos
                        .and_then(|p| at(row, p))
                        .map(|v| text_value(v).unwrap_or_else(|| dt_text(v)))
                        .unwrap_or_default();
                    let code = if base_code.is_empty() {
                        let id = plan.field_position(&plan.id_field, row.len())
                            .and_then(|p| at(row, p))
                            .and_then(binary_key)
                            .unwrap_or_default();
                        format!("#{}", hex(&id))
                    } else {
                        base_code
                    };
                    // Keep the pass-1 key (duplicate codes get a suffix).
                    let code = plan
                        .field_position(&plan.id_field, row.len())
                        .and_then(|p| at(row, p))
                        .and_then(binary_key)
                        .and_then(|id| {
                            ref_maps
                                .get(&plan.table)
                                .and_then(|m| m.get(&id))
                                .map(|r| r.key.clone())
                        })
                        .unwrap_or(code);
                    let description = description_pos
                        .and_then(|p| at(row, p))
                        .map(|v| text_value(v).unwrap_or_else(|| dt_text(v)))
                        .unwrap_or_default();
                    let marked = marked_pos
                        .and_then(|p| at(row, p))
                        .map(|v| dt_number(v) != 0.0)
                        .unwrap_or(false);
                    let mut attrs = RowMap::new();
                    for (attr_name, field) in &plan.attributes {
                        let value = decode_field_named(
                            &plan.fields,
                            &plan.field_widths,
                            row,
                            &field.name,
                            field,
                            &ctx,
                        );
                        attrs.insert_str(attr_name, coerce_empty_ref(value, catalog_attrs, attr_name));
                    }
                    let item = CatalogItem {
                        code,
                        description,
                        attrs,
                        marked,
                        tabular: RowMap::new(),
                    };
                    let _ = db.push_loaded_catalog_item(&plan.object, item);
                }
            }
            ObjectKind::Document => {
                let document_meta = config.object_of_kind(&plan.object, ObjectKind::Document);
                let document_attrs = document_meta.map(|m| m.attributes.as_slice());
                for row in rows {
                    let number_pos = plan
                        .number_field
                        .as_ref()
                        .and_then(|f| plan.field_position(f, row.len()));
                    let date_pos = plan
                        .date_field
                        .as_ref()
                        .and_then(|f| plan.field_position(f, row.len()));
                    let posted_pos = plan
                        .posted_field
                        .as_ref()
                        .and_then(|f| plan.field_position(f, row.len()));
                    let marked_pos = plan
                        .marked_field
                        .as_ref()
                        .and_then(|f| plan.field_position(f, row.len()));
                    let base_number = number_pos
                        .and_then(|p| at(row, p))
                        .map(|v| text_value(v).unwrap_or_else(|| dt_text(v)))
                        .unwrap_or_default();
                    let date = date_pos
                        .and_then(|p| at(row, p))
                        .map(|v| ticks_to_date(dt_number(v) as i64))
                        .unwrap_or_default();
                    // Keep the same key pass 1 gave the reference, so a
                    // duplicated number is stored under its disambiguated key;
                    // documents without a number use the `#id` fallback key.
                    let number = plan.field_position(&plan.id_field, row.len())
                        .and_then(|p| at(row, p))
                        .and_then(binary_key)
                        .and_then(|id| {
                            ref_maps
                                .get(&plan.table)
                                .and_then(|m| m.get(&id))
                                .map(|r| r.key.clone())
                        })
                        .unwrap_or(base_number);
                    if number.is_empty() {
                        continue;
                    }
                    let mut attrs = RowMap::new();
                    for (attr_name, field) in &plan.attributes {
                        let value = decode_field_named(
                            &plan.fields,
                            &plan.field_widths,
                            row,
                            &field.name,
                            field,
                            &ctx,
                        );
                        attrs.insert_str(attr_name, coerce_empty_ref(value, document_attrs, attr_name));
                    }
                    let document = DocumentObject {
                        number,
                        date,
                        posted: posted_pos
                            .and_then(|p| at(row, p))
                            .map(|v| dt_number(v) != 0.0)
                            .unwrap_or(false),
                        marked: marked_pos
                            .and_then(|p| at(row, p))
                            .map(|v| dt_number(v) != 0.0)
                            .unwrap_or(false),
                        written: true,
                        attrs,
                        tabular: RowMap::new(),
                    };
                    let _ = db.push_loaded_document(&plan.object, document);
                }
            }
            ObjectKind::InformationRegister => {
                let meta = config.object_of_kind(&plan.object, ObjectKind::InformationRegister);
                for row in rows {
                    let mut record = InformationRecord {
                        period: None,
                        recorder: None,
                        dims: RowMap::new(),
                        resources: RowMap::new(),
                    };
                    if let Some((position, width)) = standard_field_named(plan, row.len(), RECORDER_FIELD_NAMES) {
                        let cells: Vec<Option<DtValue>> = row
                            .iter()
                            .skip(position)
                            .take(width)
                            .cloned()
                            .collect();
                        if let Value::Ref(reference) = decode_ref_cells(&cells, None, &ctx) {
                            record.recorder = Some(reference);
                        }
                    }
                    let period_pos = plan
                        .period_field
                        .as_ref()
                        .and_then(|f| plan.field_position(f, row.len()));
                    if let Some(p) = period_pos {
                        if let Some(v) = at(row, p) {
                            let ticks = dt_number(v) as i64;
                            if ticks != 0 {
                                record.period = Some(ticks_to_date(ticks));
                            }
                        }
                    }
                    for (attr_name, field) in &plan.attributes {
                        if plan
                            .period_field
                            .as_ref()
                            .map(|p| p.eq_ignore_ascii_case(&field.name))
                            .unwrap_or(false)
                        {
                            continue;
                        }
                        let value = decode_field_named(
                            &plan.fields,
                            &plan.field_widths,
                            row,
                            &field.name,
                            field,
                            &ctx,
                        );
                        let value = coerce_empty_ref(value, meta.map(|m| m.attributes.as_slice()), attr_name);
                        if attribute_is_resource_strict(meta, attr_name) {
                            record.resources.insert_str(attr_name, value);
                        } else {
                            record.dims.insert_str(attr_name, value);
                        }
                    }
                    // Dump rows are the stored records themselves: append them
                    // directly instead of the O(n) duplicate scan done by
                    // `write_information_record` for every row.
                    db.information_registers
                        .entry(plan.object.clone())
                        .or_default()
                        .push(record);
                }
            }
            ObjectKind::AccumulationRegister => {
                let meta = config.object_of_kind(&plan.object, ObjectKind::AccumulationRegister);
                for row in rows {
                    let registrar = standard_field_named(plan, row.len(), RECORDER_FIELD_NAMES)
                        .map(|(position, width)| {
                            let cells: Vec<Option<DtValue>> = row
                                .iter()
                                .skip(position)
                                .take(width)
                                .cloned()
                                .collect();
                            decode_ref_cells(&cells, None, &ctx)
                        })
                        .unwrap_or(Value::Undefined);
                    let registrar = match registrar {
                        Value::Ref(reference) => reference,
                        _ => Ref::new(&plan.object, ""),
                    };
                    let mut dims = RowMap::new();
                    let mut resources = RowMap::new();
                    for (attr_name, field) in &plan.attributes {
                        let value = decode_field_named(
                            &plan.fields,
                            &plan.field_widths,
                            row,
                            &field.name,
                            field,
                            &ctx,
                        );
                        let value = coerce_empty_ref(value, meta.map(|m| m.attributes.as_slice()), attr_name);
                        if attribute_is_resource(meta, attr_name) {
                            resources.insert_str(attr_name, value_number(&value));
                        } else {
                            dims.insert_str(attr_name, value);
                        }
                    }
                    let record_kind = plan
                        .fields
                        .iter()
                        .position(|f| {
                            f.eq_ignore_ascii_case("RecordKind")
                                || f.eq_ignore_ascii_case("_RecordKind")
                        })
                        .and_then(|index| {
                            let name = &plan.fields[index];
                            plan.field_position(name, row.len()).map(|p| (p, index))
                        })
                        .and_then(|(p, _)| at(row, p))
                        .map(|v| dt_number(v))
                        .unwrap_or(0.0);
                    db.registers
                        .entry(plan.object.clone())
                        .or_default()
                        .push(Movement {
                            registrar,
                            dims,
                            resources,
                            record_kind,
                        });
                }
            }
            ObjectKind::AccountingRegister => {
                let meta = config.object_of_kind(&plan.object, ObjectKind::AccountingRegister);
                let chart_fallback = config
                    .objects
                    .iter()
                    .find(|o| o.kind == ObjectKind::ChartOfAccounts)
                    .map(|o| o.name.as_str());
                let subconto_fallback = config
                    .objects
                    .iter()
                    .find(|o| o.kind == ObjectKind::ChartOfCharacteristicTypes)
                    .map(|o| o.name.as_str());
                let mut auto_line = db
                    .accounting_registers
                    .get(&plan.object)
                    .map(|entries| entries.iter().map(|e| e.line_no).max().unwrap_or(0))
                    .unwrap_or(0);
                for row in rows {
                    let inactive = standard_field_named(plan, row.len(), ACTIVE_FIELD_NAMES)
                        .and_then(|(position, width)| {
                            row_cells(row, position, width)
                                .into_iter()
                                .find_map(|value| match value {
                                    DtValue::Num(number) => Some(*number == 0),
                                    DtValue::Str(text) => {
                                        Some(text == "0" || text.eq_ignore_ascii_case("false"))
                                    }
                                    _ => None,
                                })
                        })
                        .unwrap_or(false);
                    if inactive {
                        continue;
                    }
                    let period = standard_field_named(plan, row.len(), PERIOD_FIELD_NAMES)
                        .or_else(|| {
                            plan.period_field.as_ref().and_then(|field| {
                                plan.fields
                                    .iter()
                                    .position(|f| f.eq_ignore_ascii_case(field))
                                    .map(|index| {
                                        let width = plan
                                            .field_widths
                                            .get(index)
                                            .copied()
                                            .unwrap_or(1)
                                            .max(1);
                                        (plan.field_position(&plan.fields[index], row.len())
                                            .unwrap_or(0), width)
                                    })
                            })
                        })
                        .and_then(|(position, width)| {
                            row_cells(row, position, width).first().copied().cloned()
                        })
                        .and_then(|value| match value {
                            DtValue::Num(ticks) => Some(ticks_to_date(ticks)),
                            other => {
                                let text = dt_text(&other);
                                (!text.is_empty()).then_some(text)
                            }
                        });
                    let recorder = standard_field_named(plan, row.len(), RECORDER_FIELD_NAMES)
                        .and_then(|(position, width)| {
                            let cells: Vec<Option<DtValue>> = row
                                .iter()
                                .skip(position)
                                .take(width)
                                .cloned()
                                .collect();
                            match decode_ref_cells(&cells, None, &ctx) {
                                Value::Ref(reference) => Some(reference),
                                _ => cells.iter().find_map(|cell| match cell {
                                    Some(DtValue::Str(text)) if !text.is_empty() => {
                                        Some(Ref::new(&plan.object, text))
                                    }
                                    _ => None,
                                }),
                            }
                        });
                    let parsed_line =
                        standard_field_matching(plan, row.len(), |name| {
                            name == "lineno"
                                || name == "номерстроки"
                                || (name.starts_with("lineno")
                                    && name[6..].chars().all(|c| c.is_ascii_digit()))
                        })
                        .and_then(|(position, width)| {
                            row_cells(row, position, width).into_iter().find_map(|value| {
                                match value {
                                    DtValue::Num(number) if *number > 0 => {
                                        Some(*number as u32)
                                    }
                                    DtValue::Str(text) => text.trim().parse::<u32>().ok(),
                                    _ => None,
                                }
                            })
                        });
                    let line_no = parsed_line.unwrap_or_else(|| {
                        auto_line = auto_line.saturating_add(1);
                        auto_line
                    });
                    if line_no > auto_line {
                        auto_line = line_no;
                    }
                    let debit_account = decode_standard_scalar(
                        row,
                        plan,
                        ACCOUNT_DR_FIELD_NAMES,
                        &ref_by_id,
                        chart_fallback,
                    )
                    .unwrap_or(Value::Null);
                    let credit_account = decode_standard_scalar(
                        row,
                        plan,
                        ACCOUNT_CR_FIELD_NAMES,
                        &ref_by_id,
                        chart_fallback,
                    )
                    .unwrap_or(Value::Null);
                    let mut debit_subconto = decode_indexed_subconto(
                        row,
                        plan,
                        VALUE_DT_FIELD_PREFIXES,
                        &ref_by_id,
                        subconto_fallback,
                    );
                    if debit_subconto.is_empty() {
                        debit_subconto = decode_standard_list(
                            row,
                            plan,
                            SUBCONTO_DR_FIELD_NAMES,
                            &ref_by_id,
                            subconto_fallback,
                        );
                    }
                    let mut credit_subconto = decode_indexed_subconto(
                        row,
                        plan,
                        VALUE_CT_FIELD_PREFIXES,
                        &ref_by_id,
                        subconto_fallback,
                    );
                    if credit_subconto.is_empty() {
                        credit_subconto = decode_standard_list(
                            row,
                            plan,
                            SUBCONTO_CR_FIELD_NAMES,
                            &ref_by_id,
                            subconto_fallback,
                        );
                    }
                    let mut dims = RowMap::new();
                    let mut resources = RowMap::new();
                    for (attr_name, field) in &plan.attributes {
                        let is_resource = attribute_is_resource(meta, attr_name);
                        let single = || {
                            plan.field_position(&field.name, row.len()).map(|_| {
                                decode_field_named(
                                    &plan.fields,
                                    &plan.field_widths,
                                    row,
                                    &field.name,
                                    field,
                                    &ctx,
                                )
                            })
                        };
                        let mut value = None;
                        if is_resource {
                            let normalized = normalized_standard_field(&field.name);
                            let base = normalized
                                .strip_suffix("dt")
                                .or_else(|| normalized.strip_suffix("ct"));
                            if let Some(base) = base {
                                let find_field = |suffix: &str| {
                                    let target = format!("{}{}", base, suffix);
                                    plan.fields.iter().find(|name| {
                                        normalized_standard_field(name) == target
                                    })
                                };
                                let decode_side = |name: Option<&String>| {
                                    name.and_then(|name| {
                                        plan.field_position(name, row.len()).map(|_| {
                                            decode_field_named(
                                                &plan.fields,
                                                &plan.field_widths,
                                                row,
                                                name,
                                                field,
                                                &ctx,
                                            )
                                        })
                                    })
                                };
                                let debit = decode_side(find_field("dt"));
                                let credit = decode_side(find_field("ct"));
                                value = match (debit, credit) {
                                    (Some(debit), Some(credit)) => {
                                        if value_is_nonzero(&debit) {
                                            Some(debit)
                                        } else if value_is_nonzero(&credit) {
                                            Some(credit)
                                        } else {
                                            Some(debit)
                                        }
                                    }
                                    (Some(debit), None) => Some(debit),
                                    (None, Some(credit)) => Some(credit),
                                    (None, None) => None,
                                };
                            }
                        }
                        let value = value.or_else(single).unwrap_or(Value::Null);
                        let value = coerce_empty_ref(value, meta.map(|m| m.attributes.as_slice()), attr_name);
                        if is_resource {
                            resources.insert_str(attr_name, value);
                        } else {
                            dims.insert_str(attr_name, value);
                        }
                    }
                    let entry = AccountingEntry {
                        recorder,
                        line_no,
                        period,
                        debit_account,
                        credit_account,
                        debit_subconto,
                        credit_subconto,
                        dims,
                        resources,
                    };
                    db.accounting_registers
                        .entry(plan.object.clone())
                        .or_default()
                        .push(entry);
                }
            }
            ObjectKind::Constant => {
                let value_pos = plan
                    .attributes
                    .first()
                    .and_then(|(_, f)| plan.field_position(&f.name, rows.first().map(|r| r.len()).unwrap_or(0)));
                let value_pos = match value_pos {
                    Some(p) => Some(p),
                    None => plan
                        .fields
                        .iter()
                        .position(|f| !f.eq_ignore_ascii_case("RecordKey")),
                };
                if let Some(pos) = value_pos {
                    if let Some(row) = rows.last() {
                        let value = match plan.attributes.first() {
                            Some((_, field)) => decode_field_named(
                                &plan.fields,
                                &plan.field_widths,
                                row,
                                &field.name,
                                field,
                                &ctx,
                            ),
                            None => at(row, pos)
                                .map(|v| Value::String(dt_text(v)))
                                .unwrap_or(Value::Null),
                        };
                        let value = config
                            .object_extras_for(&plan.object)
                            .and_then(|e| e.constant_type.as_ref())
                            .map(|ty| ty.coerce_value(value.clone()))
                            .unwrap_or(value);
                        db.constants.insert(plan.object.clone(), value);
                    }
                }
            }
            ObjectKind::Enumeration => {
                let id_pos = plan
                    .fields
                    .iter()
                    .position(|f| f.eq_ignore_ascii_case("ID"));
                let order_pos = plan
                    .fields
                    .iter()
                    .position(|f| f.eq_ignore_ascii_case("EnumOrder"));
                let mut items: Vec<(f64, String)> = Vec::new();
                if let Some(id_pos) = id_pos {
                    for row in rows {
                        let Some(id) = plan
                            .field_position(&plan.fields[id_pos], row.len())
                            .and_then(|p| at(row, p))
                            .and_then(binary_key)
                        else {
                            continue;
                        };
                        let order = order_pos
                            .and_then(|idx| plan.field_position(&plan.fields[idx], row.len()))
                            .and_then(|p| at(row, p))
                            .map(dt_number)
                            .unwrap_or(0.0);
                        items.push((order, hex(&id)));
                    }
                }
                items.sort_by(|a, b| {
                    a.0.partial_cmp(&b.0)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                let names: Vec<String> = config
                    .object(&plan.object)
                    .map(|m| m.attributes.iter().map(|a| a.name.clone()).collect())
                    .unwrap_or_default();
                db.enumerations.insert(
                    plan.object.clone(),
                    items
                        .into_iter()
                        .enumerate()
                        .map(|(index, (_, id))| {
                            let key = names.get(index).cloned().unwrap_or(id);
                            Value::Ref(Ref::new(&plan.object, &key))
                        })
                        .collect(),
                );
            }
            ObjectKind::DocumentJournal
            | ObjectKind::BusinessProcess
            | ObjectKind::Task => {
                let row_meta = config.object_of_kind(&plan.object, plan.kind.clone());
                let row_attrs = row_meta.map(|m| m.attributes.as_slice());
                for row in rows {
                    let mut record = RowMap::new();
                    let id = plan.field_position(&plan.id_field, row.len())
                        .and_then(|p| at(row, p))
                        .and_then(binary_key)
                        .map(|id| hex(&id))
                        .unwrap_or_default();
                    record.insert("ID".to_string(), Value::String(id));
                    for (attr_name, field) in &plan.attributes {
                        let value = decode_field_named(
                            &plan.fields,
                            &plan.field_widths,
                            row,
                            &field.name,
                            field,
                            &ctx,
                        );
                        record.insert_str(attr_name, coerce_empty_ref(value, row_attrs, attr_name));
                    }
                    db.object_rows
                        .entry(plan.object.clone())
                        .or_default()
                        .push(record);
                }
            }
            ObjectKind::ChartOfAccounts
            | ObjectKind::ChartOfCharacteristicTypes
            | ObjectKind::ChartOfCalculationTypes
            | ObjectKind::ExchangePlan
            | ObjectKind::FilterCriterion => {
                let item_meta = config.object_of_kind(&plan.object, plan.kind.clone());
                let item_attrs = item_meta.map(|m| m.attributes.as_slice());
                for row in rows {
                    let id = plan
                        .field_position(&plan.id_field, row.len())
                        .and_then(|p| at(row, p))
                        .and_then(binary_key);
                    let key_pos = plan
                        .code_field
                        .as_ref()
                        .or(plan.number_field.as_ref())
                        .and_then(|f| plan.field_position(f, row.len()));
                    let raw_code = key_pos
                        .and_then(|p| at(row, p))
                        .map(|v| text_value(v).unwrap_or_else(|| dt_text(v)))
                        .unwrap_or_default();
                    let code = if raw_code.is_empty() {
                        match &id {
                            Some(id) => format!("#{}", hex(id)),
                            None => continue,
                        }
                    } else {
                        raw_code
                    };
                    let code = id
                        .as_ref()
                        .and_then(|id| {
                            ref_maps
                                .get(&plan.table)
                                .and_then(|m| m.get(id))
                                .map(|r| r.key.clone())
                        })
                        .unwrap_or(code);
                    let description = plan
                        .description_field
                        .as_ref()
                        .and_then(|f| plan.field_position(f, row.len()))
                        .and_then(|p| at(row, p))
                        .map(|v| text_value(v).unwrap_or_else(|| dt_text(v)))
                        .unwrap_or_default();
                    let marked = plan
                        .marked_field
                        .as_ref()
                        .and_then(|f| plan.field_position(f, row.len()))
                        .and_then(|p| at(row, p))
                        .map(|v| dt_number(v) != 0.0)
                        .unwrap_or(false);
                    let mut attrs = RowMap::new();
                    for (attr_name, field) in &plan.attributes {
                        let value = decode_field_named(
                            &plan.fields,
                            &plan.field_widths,
                            row,
                            &field.name,
                            field,
                            &ctx,
                        );
                        attrs.insert_str(attr_name, coerce_empty_ref(value, item_attrs, attr_name));
                    }
                    let item = ObjectItem {
                        code,
                        description,
                        marked,
                        attrs,
                        tabular: RowMap::new(),
                    };
                    if let Some(store) = db.mapped_items_map_mut(&plan.kind) {
                        store
                            .entry(plan.object.clone())
                            .or_default()
                            .push(item);
                    }
                }
            }
            ObjectKind::CalculationRegister => {
                let meta = config.object_of_kind(&plan.object, ObjectKind::CalculationRegister);
                let calc_fallback = config
                    .objects
                    .iter()
                    .find(|o| o.kind == ObjectKind::ChartOfCalculationTypes)
                    .map(|o| o.name.as_str());
                let mut auto_line = 0u32;
                for row in rows {
                    let active = match standard_field_named(plan, row.len(), ACTIVE_FIELD_NAMES) {
                        Some((position, width)) => row_cells(row, position, width)
                            .into_iter()
                            .map(|v| match v {
                                DtValue::Num(n) => Some(*n != 0),
                                DtValue::Str(s) => {
                                    Some(s == "1" || s.eq_ignore_ascii_case("true"))
                                }
                                _ => None,
                            })
                            .next()
                            .flatten()
                            .unwrap_or(true),
                        None => true,
                    };
                    let period = plan
                        .period_field
                        .as_ref()
                        .and_then(|f| {
                            plan.field_position(f, row.len())
                                .and_then(|p| at(row, p))
                                .map(|v| match v {
                                    DtValue::Num(ticks) => Some(ticks_to_date(*ticks)),
                                    DtValue::Str(s) if !s.is_empty() => Some(s.clone()),
                                    _ => None,
                                })
                        })
                        .flatten()
                        .or_else(|| {
                            let names: Vec<&str> =
                                ["period", "период"].iter().copied().collect();
                            decode_standard_date(row, plan, &names)
                        });
                    let recorder = standard_field_named(plan, row.len(), RECORDER_FIELD_NAMES)
                        .and_then(|(position, width)| {
                            let cells: Vec<Option<DtValue>> = row
                                .iter()
                                .skip(position)
                                .take(width)
                                .cloned()
                                .collect();
                            match decode_ref_cells(&cells, None, &ctx) {
                                Value::Ref(reference) => Some(reference),
                                _ => None,
                            }
                        });
                    let parsed_line =
                        standard_field_matching(plan, row.len(), |name| {
                            name == "lineno"
                                || name == "номерстроки"
                                || (name.starts_with("lineno")
                                    && name[6..].chars().all(|c| c.is_ascii_digit()))
                        })
                        .and_then(|(position, width)| {
                            row_cells(row, position, width).into_iter().find_map(|value| {
                                match value {
                                    DtValue::Num(number) if *number > 0 => {
                                        Some(*number as u32)
                                    }
                                    DtValue::Str(text) => text.trim().parse::<u32>().ok(),
                                    _ => None,
                                }
                            })
                        });
                    let line_no = parsed_line.unwrap_or_else(|| {
                        auto_line += 1;
                        auto_line
                    });
                    if line_no > auto_line {
                        auto_line = line_no;
                    }
                    let storno = decode_standard_bool(
                        row,
                        plan,
                        &["storno", "сторно"],
                    );
                    let calc_kind = decode_standard_scalar(
                        row,
                        plan,
                        &["calckind", "видрасчета"],
                        &ref_by_id,
                        calc_fallback,
                    )
                    .unwrap_or(Value::Null);
                    let action_period = decode_standard_date(
                        row,
                        plan,
                        &["actionperiod", "периоддействия"],
                    );
                    let action_period_from = decode_standard_date(
                        row,
                        plan,
                        &["apdatefrom", "периоддействияначало"],
                    );
                    let action_period_till = decode_standard_date(
                        row,
                        plan,
                        &["apdatetill", "периоддействияконец"],
                    );
                    let base_period_from = decode_standard_date(
                        row,
                        plan,
                        &["bpdatefrom", "базовыйпериодначало"],
                    );
                    let base_period_till = decode_standard_date(
                        row,
                        plan,
                        &["bpdatetill", "базовыйпериодконец"],
                    );
                    let mut dims = RowMap::new();
                    let mut resources = RowMap::new();
                    for (attr_name, field) in &plan.attributes {
                        let value = decode_field_named(
                            &plan.fields,
                            &plan.field_widths,
                            row,
                            &field.name,
                            field,
                            &ctx,
                        );
                        // `СторноТекущегоПериода` is an optional correction
                        // dimension: 1C exposes its unset value as
                        // `Неопределено` in queries (BSL checks `= Неопределено`,
                        // `<> Неопределено` and `НЕ СторноТекущегоПериода`),
                        // unlike regular dimensions that default to an empty
                        // reference.
                        let value = if attr_name.eq_ignore_ascii_case("СторноТекущегоПериода") {
                            match value {
                                Value::Undefined => Value::Undefined,
                                Value::Ref(r) if r.key.is_empty() => Value::Undefined,
                                other => other,
                            }
                        } else {
                            coerce_empty_ref(value, meta.map(|m| m.attributes.as_slice()), attr_name)
                        };
                        if attribute_is_resource_strict(meta, attr_name) {
                            resources.insert_str(attr_name, value);
                        } else {
                            dims.insert_str(attr_name, value);
                        }
                    }
                    db.calculation_registers
                        .entry(plan.object.clone())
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
            }
            ObjectKind::Sequence => {
                let meta = config.object_of_kind(&plan.object, ObjectKind::Sequence);
                for row in rows {
                    let period = plan
                        .period_field
                        .as_ref()
                        .and_then(|f| {
                            plan.field_position(f, row.len())
                                .and_then(|p| at(row, p))
                                .map(|v| match v {
                                    DtValue::Num(ticks) => Some(ticks_to_date(*ticks)),
                                    DtValue::Str(s) if !s.is_empty() => Some(s.clone()),
                                    _ => None,
                                })
                        })
                        .flatten()
                        .or_else(|| {
                            decode_standard_date(row, plan, &["period", "период"])
                        });
                    let recorder =
                        standard_field_named(plan, row.len(), RECORDER_FIELD_NAMES).and_then(
                            |(position, width)| {
                                let cells: Vec<Option<DtValue>> = row
                                    .iter()
                                    .skip(position)
                                    .take(width)
                                    .cloned()
                                    .collect();
                                match decode_ref_cells(&cells, None, &ctx) {
                                    Value::Ref(reference) => Some(reference),
                                    _ => None,
                                }
                            },
                        );
                    let mut dims = RowMap::new();
                    let mut resources = RowMap::new();
                    for (attr_name, field) in &plan.attributes {
                        let value = decode_field_named(
                            &plan.fields,
                            &plan.field_widths,
                            row,
                            &field.name,
                            field,
                            &ctx,
                        );
                        let value = coerce_empty_ref(value, meta.map(|m| m.attributes.as_slice()), attr_name);
                        if attribute_is_resource(meta, attr_name) {
                            resources.insert_str(attr_name, value);
                        } else {
                            dims.insert_str(attr_name, value);
                        }
                    }
                    db.sequences
                        .entry(plan.object.clone())
                        .or_default()
                        .push(SequenceBoundary {
                            period,
                            recorder,
                            dims,
                            resources,
                        });
                }
            }
            _ => {}
        }
        let elapsed = plan_started.elapsed().as_secs_f64();
        if timing && elapsed > 0.2 {
            timing_log(&format!(
                "timing plan {:?} {} rows {}: {:.2}s",
                plan.kind,
                plan.object,
                rows.len(),
                elapsed
            ));
        }
    }

    // Pass 3: attach tabular section rows to their documents.
    let pass3_started = std::time::Instant::now();
    let mut ts_rows_seen = 0usize;
    let mut ts_rows_attached = 0usize;
    let mut ts_missing_parent = 0usize;
    let mut ts_missing_owner = 0usize;
    for ((plan_index, ts_index), rows) in ts_collected {
        let plan = &tables[*plan_index];
        let ts = &plan.tabular[*ts_index];
        let ts_attrs = config
            .object_of_kind(&plan.object, plan.kind.clone())
            .and_then(|m| {
                m.tabular_sections
                    .iter()
                    .find(|t| t.name.eq_ignore_ascii_case(&ts.section))
            })
            .map(|t| t.attributes.as_slice());
        let Some(id_map) = ref_maps.get(&plan.table) else {
            continue;
        };
        for row in rows {
            ts_rows_seen += 1;
            // Real `VT` rows start with the parent object id followed by
            // service values, while the schema fields are right-aligned:
            // `row.len() - data_width` is the offset of the first schema
            // field (`data_width` accounts for composite/generic fields).
            let (parent_id, data): (Vec<u8>, &[Option<DtValue>]) =
                if row.len() > ts.data_width() {
                    let offset = row.len() - ts.data_width();
                    let parent = at(row, 0).and_then(binary_key).unwrap_or_default();
                    (parent, &row[offset..])
                } else {
                    let Some(parent_pos) = ts
                        .parent_field
                        .as_ref()
                        .and_then(|f| ts.field_position(f, row.len()))
                    else {
                        continue;
                    };
                    let parent = at(row, parent_pos).and_then(binary_key).unwrap_or_default();
                    (parent, row.as_slice())
                };
            if parent_id.is_empty() {
                ts_missing_parent += 1;
                if timing {
                    timing_log(&format!(
                        "timing ts missing parent id in {} for {}",
                        ts.table, plan.object
                    ));
                }
                continue;
            }
            let line_pos = ts.field_position(&ts.line_no_field, data.len());
            let Some(parent) = id_map.get(&parent_id) else {
                ts_missing_parent += 1;
                if timing {
                    timing_log(&format!(
                        "timing ts parent not found in {} for {} (id {})",
                        ts.table,
                        plan.object,
                        hex(&parent_id)
                    ));
                }
                continue;
            };
            let mut tabular_row = TabularRow::new();
            if let Some(p) = line_pos {
                if let Some(v) = at(data, p) {
                    tabular_row.insert_str(&ts.line_no_field, Value::Number(dt_number(v)));
                }
            }
            for (attr_name, field) in &ts.attributes {
                let value = decode_field_named(
                    &ts.fields,
                    &ts.field_widths,
                    data,
                    &field.name,
                    field,
                    &ctx,
                );
                tabular_row.insert_str(attr_name, coerce_empty_ref(value, ts_attrs, attr_name));
            }
            match plan.kind {
                ObjectKind::Document => {
                    if let Some(document) = db.document_mut(&plan.object, &parent.key) {
                        document
                            .tabular
                            .entry(ts.section.clone())
                            .or_default()
                            .push(tabular_row);
                        ts_rows_attached += 1;
                    } else {
                        ts_missing_owner += 1;
                        if timing {
                            timing_log(&format!(
                                "timing ts owner document {} {} not found for {}",
                                plan.object, parent.key, ts.table
                            ));
                        }
                    }
                }
                ObjectKind::Catalog => {
                    if let Some(item) = db.catalog_item_mut(&plan.object, &parent.key) {
                        item.tabular
                            .entry(ts.section.clone())
                            .or_default()
                            .push(tabular_row);
                        ts_rows_attached += 1;
                    } else {
                        ts_missing_owner += 1;
                        if timing {
                            timing_log(&format!(
                                "timing ts owner catalog item {} {} not found for {}",
                                plan.object, parent.key, ts.table
                            ));
                        }
                    }
                }
                ObjectKind::ChartOfAccounts
                | ObjectKind::ChartOfCharacteristicTypes
                | ObjectKind::ChartOfCalculationTypes
                | ObjectKind::ExchangePlan
                | ObjectKind::FilterCriterion => {
                    if let Some(item) = db.mapped_item_mut(&plan.kind, &plan.object, &parent.key) {
                        item.tabular
                            .entry(ts.section.clone())
                            .or_default()
                            .push(tabular_row);
                        ts_rows_attached += 1;
                    } else {
                        ts_missing_owner += 1;
                        if timing {
                            timing_log(&format!(
                                "timing ts owner mapped item {} {} not found for {}",
                                plan.object, parent.key, ts.table
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if timing {
        timing_log(&format!(
            "timing tabular rows seen={} attached={} missing_parent={} missing_owner={}",
            ts_rows_seen, ts_rows_attached, ts_missing_parent, ts_missing_owner
        ));
    }
    timing_log(&format!(
        "timing pass2+pass3 total: {:.2}s (pass3 {:.2}s)",
        started.elapsed().as_secs_f64(),
        pass3_started.elapsed().as_secs_f64()
    ));
    Ok(db)
}

/// Row position of a schema field.
///
/// Object rows do not carry the `Marked` column (it is stored elsewhere), so
/// when a row is one value short every field after `Marked` is shifted by one.
/// Confirmed on the accounting 3.0.111 dump: `Reference371` has 7 fields and 6
/// row values (`ID, Version, PredefinedID, Code, Description, Fld1348`), and
/// `Document477` has 25 fields and 24 values. This legacy helper assumes one
/// row value per field; use [`row_position_weighted`] (or
/// [`DtObjectTable::field_position`]) for rows with composite/generic fields.
pub fn row_position(fields: &[String], field: &str, row_len: usize) -> Option<usize> {
    row_position_weighted(fields, &[], field, row_len)
}

/// Row position of a schema field where every field occupies `widths[i]` raw
/// DT values (see [`dt_field_row_width`]); a missing width defaults to 1.
///
/// Mirrors the raw store alignment: the `Marked` column is skipped when the
/// row is shorter than the full schema width (and fits without `Marked`), and
/// composite fields advance the position by their expanded width so fields
/// after them do not shift.
pub fn row_position_weighted(
    fields: &[String],
    widths: &[usize],
    field: &str,
    row_len: usize,
) -> Option<usize> {
    let width_of = |index: usize| {
        widths
            .get(index)
            .copied()
            .filter(|w| *w > 0)
            .unwrap_or(1)
    };
    let total: usize = (0..fields.len()).map(width_of).sum();
    let marked = fields
        .iter()
        .position(|f| f.eq_ignore_ascii_case("Marked"));
    let skip_marked = match marked {
        Some(index) => {
            let width_no_marked = total.saturating_sub(width_of(index));
            row_len < total && row_len <= width_no_marked
        }
        None => false,
    };
    let mut pos = 0usize;
    for (index, f) in fields.iter().enumerate() {
        let present = !(skip_marked && Some(index) == marked);
        if f.eq_ignore_ascii_case(field) {
            return if present && pos < row_len { Some(pos) } else { None };
        }
        if present {
            pos += width_of(index);
        }
    }
    None
}

/// Non-null value at a row position.
fn at(row: &[Option<DtValue>], pos: usize) -> Option<&DtValue> {
    row.get(pos).and_then(|v| v.as_ref())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Raw identity bytes of a value: GUIDs, byte strings or concatenated chunks.
fn binary_key(value: &DtValue) -> Option<Vec<u8>> {
    match value {
        DtValue::Guid(g) => Some(g.to_vec()),
        DtValue::Bin(b) if !b.is_empty() => Some(b.clone()),
        DtValue::List(items) => {
            let mut out = Vec::new();
            for item in items {
                if let DtValue::Bin(b) = item {
                    out.extend_from_slice(b);
                }
            }
            if out.is_empty() {
                None
            } else {
                Some(out)
            }
        }
        _ => None,
    }
}

fn text_value(value: &DtValue) -> Option<String> {
    match value {
        DtValue::Str(s) => Some(s.clone()),
        DtValue::Bin(_) => Some(dt_text(value)),
        _ => None,
    }
}

/// Context shared by row decoders: reference maps built from the loaded dump
/// plus table-name/id -> metadata object lookup for fallback references.
struct DecodeContext<'a> {
    ref_maps: &'a HashMap<String, HashMap<Vec<u8>, Ref>>,
    ref_by_id: &'a HashMap<Vec<u8>, Ref>,
    table_objects: &'a HashMap<String, String>,
    table_id_objects: &'a HashMap<u32, String>,
}

impl<'a> DecodeContext<'a> {
    fn resolve_ref(
        &self,
        id: &[u8],
        explicit_table: Option<&str>,
        table_id: Option<u32>,
    ) -> Value {
        if id.is_empty() {
            return Value::Undefined;
        }
        if let Some(table) = explicit_table {
            if let Some(found) = self.ref_maps.get(table).and_then(|map| map.get(id)) {
                return Value::Ref(found.clone());
            }
        }
        if let Some(found) = self.ref_by_id.get(id) {
            return Value::Ref(found.clone());
        }
        let object = explicit_table
            .and_then(|table| self.table_objects.get(&table.to_ascii_lowercase()).cloned())
            .or_else(|| {
                table_id.and_then(|id| self.table_id_objects.get(&id).cloned())
            });
        match object {
            Some(object) => Value::Ref(Ref::new(&object, &hex(id))),
            None => Value::Undefined,
        }
    }
}

/// Decodes a reference value from its raw slot(s).
///
/// An explicit reference (`ref_table` set) stores just the object id; a
/// generic one stores `[table id, object id]`. Empty references (numeric zero
/// or empty id) decode to `Undefined`.
fn decode_ref_cells(
    cells: &[Option<DtValue>],
    explicit_table: Option<&str>,
    ctx: &DecodeContext,
) -> Value {
    let mut table_id: Option<u32> = None;
    let mut id: Option<Vec<u8>> = None;
    for cell in cells {
        let Some(value) = cell.as_ref() else { continue };
        if explicit_table.is_none() && id.is_none() && table_id.is_none() {
            if let DtValue::Num(n) = value {
                if *n > 0 && *n <= u32::MAX as i64 {
                    table_id = Some(*n as u32);
                }
                continue;
            }
        }
        if id.is_none() {
            id = binary_key(value);
        }
    }
    match id {
        Some(id) if !id.is_empty() => {
            ctx.resolve_ref(&id, explicit_table, table_id.filter(|id| *id != 0))
        }
        _ => Value::Undefined,
    }
}

fn decode_scalar_code(code: &str, cell: Option<&DtValue>) -> Value {
    let Some(value) = cell else {
        return Value::Null;
    };
    match code {
        "S" => Value::String(dt_text(value)),
        "N" => Value::Number(dt_number(value)),
        "T" => match value {
            DtValue::Num(ticks) => Value::Date(ticks_to_date(*ticks)),
            other => Value::Date(dt_text(other)),
        },
        "L" => Value::Bool(dt_number(value) != 0.0),
        "B" => decode_storage_cell(value).unwrap_or(Value::Undefined),
        _ => match value {
            DtValue::Str(s) => Value::String(s.clone()),
            DtValue::Num(n) => Value::Number(*n as f64),
            DtValue::Guid(g) => Value::String(hex(g)),
            _ => decode_storage_cell(value).unwrap_or(Value::Undefined),
        },
    }
}

/// Decodes a `ХранилищеЗначения` cell (raw serialized bytes) into the
/// runtime marker structure returned by `.Получить()`.
fn decode_storage_cell(value: &DtValue) -> Option<Value> {
    let DtValue::Bin(bytes) = value else {
        return None;
    };
    let decoded = crate::storage::serialized::decode_value_storage(bytes)?;
    let mut s = BTreeMap::new();
    s.insert(
        "\u{1}1c_kind".to_string(),
        Value::String("ХранилищеЗначения".to_string()),
    );
    s.insert("Значение".to_string(), decoded);
    Some(Value::Structure(s))
}

/// Decodes one complete schema field value from its raw slot sequence.
///
/// Union (multi-type) fields start with a type tag (`1` undefined, `2` bool,
/// `3` number, `4` date, `5` string, `8` reference) followed by one slot per
/// concrete type in schema order (a generic reference takes two slots). This
/// is the layout observed in real `.dt` dumps; the previous loader read only
/// the first slot and therefore turned every union value into a number or
/// `Undefined`.
fn decode_schema_field_parts(
    field: &SchemaField,
    cells: &[Option<DtValue>],
    ctx: &DecodeContext,
) -> Value {
    if cells.is_empty() {
        return Value::Null;
    }
    if cells.iter().all(|cell| cell.is_none()) {
        return Value::Null;
    }
    if field.types.len() > 1 {
        let tag = match cells.first().and_then(|cell| cell.as_ref()) {
            Some(DtValue::Num(n)) => *n,
            Some(DtValue::Str(text)) => text.trim().parse::<i64>().unwrap_or(0),
            _ => return Value::Undefined,
        };
        if tag == 1 {
            return Value::Undefined;
        }
        let tag_code = match tag {
            2 => "L",
            3 => "N",
            4 => "T",
            5 => "S",
            6 => "B",
            7 => "V",
            8 => "R",
            _ => return Value::Undefined,
        };
        let mut start = 1usize;
        let mut candidates: Vec<(&SchemaType, usize, usize)> = Vec::new();
        for ty in &field.types {
            if ty.code == "E" {
                continue;
            }
            let generic = matches!(ty.code.as_str(), "R" | "E") && ty.ref_table.is_empty();
            let width = if generic { 2 } else { 1 };
            candidates.push((ty, start, width));
            start += width;
        }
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
            let end = (slot_start + width).min(cells.len());
            let sub = if slot_start < cells.len() {
                &cells[slot_start..end]
            } else {
                &[]
            };
            if tag_code == "R" {
                let explicit = (!ty.ref_table.is_empty()).then_some(ty.ref_table.as_str());
                let value = decode_ref_cells(sub, explicit, ctx);
                if !matches!(value, Value::Undefined) {
                    return value;
                }
                continue;
            }
            return decode_scalar_code(
                if tag_code == "B" { "B" } else { ty.code.as_str() },
                sub.first().and_then(|cell| cell.as_ref()),
            );
        }
        return Value::Undefined;
    }
    if let Some(ty) = field.types.first() {
        if matches!(ty.code.as_str(), "R" | "E") {
            let explicit = (!ty.ref_table.is_empty()).then_some(ty.ref_table.as_str());
            return decode_ref_cells(cells, explicit, ctx);
        }
        return decode_scalar_code(
            &ty.code,
            cells.iter().find_map(|cell| cell.as_ref()),
        );
    }
    Value::Null
}

/// Decodes one schema field of a row using its name and the row's field layout.
fn decode_field_named(
    fields: &[String],
    widths: &[usize],
    row: &[Option<DtValue>],
    name: &str,
    field: &SchemaField,
    ctx: &DecodeContext,
) -> Value {
    let Some(index) = fields.iter().position(|f| f.eq_ignore_ascii_case(name)) else {
        return Value::Null;
    };
    let Some(pos) = row_position_weighted(fields, widths, name, row.len()) else {
        return Value::Null;
    };
    let width = widths
        .get(index)
        .copied()
        .filter(|w| *w > 0)
        .unwrap_or_else(|| dt_field_row_width(field));
    decode_schema_field_parts(field, row_slice(row, pos, width), ctx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::loader::SchemaType;
    use crate::meta::{Attribute, AttributeRole, MetadataObject, TypeDef};

    fn field(code: &str) -> SchemaField {
        SchemaField {
            name: "X".into(),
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

    #[test]
    fn decodes_scalar_field_values() {
        assert_eq!(
            field_value(&field("S"), Some(&DtValue::Str("привет".into()))),
            Value::String("привет".into())
        );
        assert_eq!(
            field_value(&field("S"), Some(&DtValue::Bin(b"abc".to_vec()))),
            Value::String("abc".into())
        );
        assert_eq!(
            field_value(&field("N"), Some(&DtValue::Num(42))),
            Value::Number(42.0)
        );
        assert_eq!(
            field_value(&field("T"), Some(&DtValue::Num(719_162 * 86_400 * 10_000))),
            Value::Date("01.01.1970 00:00:00".into())
        );
        assert_eq!(
            field_value(&field("L"), Some(&DtValue::Num(1))),
            Value::Bool(true)
        );
        assert_eq!(
            field_value(&field("L"), Some(&DtValue::Num(0))),
            Value::Bool(false)
        );
        assert_eq!(field_value(&field("S"), None), Value::Null);
        assert_eq!(
            field_value(&field("B"), Some(&DtValue::Bin(vec![0xAB, 0x01]))),
            Value::Undefined
        );
    }

    fn schema_field(name: &str) -> SchemaField {
        SchemaField {
            name: name.into(),
            nullable: false,
            types: vec![SchemaType {
                code: "N".into(),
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

    #[test]
    fn derives_dt_tables_for_catalogs_and_documents() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            object_tables: Vec::new(),
            objects: vec![
                MetadataObject {
                    name: "Товары".into(),
                    synonym: "Товары".into(),
                    kind: ObjectKind::Catalog,
                    attributes: vec![Attribute {
                        name: "Артикул".into(),
                        synonym: "Артикул".into(),
                        ty: TypeDef::String { length: 20 },
                        required: false,
                        role: AttributeRole::Attribute,
                    }],
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: false,
                    number_length: 0,
                    number_auto: true,
                    periodic: false,
                },
                MetadataObject {
                    name: "Заказ".into(),
                    synonym: "Заказ".into(),
                    kind: ObjectKind::Document,
                    attributes: Vec::new(),
                    tabular_sections: vec![crate::meta::TabularSection {
                        name: "Услуги".into(),
                        synonym: "Услуги".into(),
                        attributes: vec![Attribute {
                            name: "Сумма".into(),
                            synonym: "Сумма".into(),
                            ty: TypeDef::Number {
                                length: 15,
                                precision: 2,
                            },
                            required: false,
                            role: AttributeRole::Attribute,
                        }],
                    }],
                    forms: Vec::new(),
                    module: String::new(),
                    posting: true,
                    number_length: 9,
                    number_auto: true,
                    periodic: false,
                },
            ],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        metadata_refs: Vec::new(),
        object_extras: Default::default(),
        common_modules: Vec::new(),
        templates: Vec::new(),
        };
        let schema = DbSchema {
            version: 0,
            tables: vec![
                crate::meta::loader::SchemaTable {
                    name: "Reference53".into(),
                    kind: "N".into(),
                    id: 53,
                    owner: String::new(),
                    fields: ["ID", "Code", "Description", "Marked", "Fld59"]
                        .iter()
                        .map(|f| schema_field(f))
                        .collect(),
                    sub_tables: Vec::new(),
                    indexes: Vec::new(),
                    category: "R".into(),
                    flags: 1,
                },
                crate::meta::loader::SchemaTable {
                    name: "Document412".into(),
                    kind: "N".into(),
                    id: 412,
                    owner: String::new(),
                    fields: ["ID", "Number", "Date_Time", "Posted", "Marked"]
                        .iter()
                        .map(|f| schema_field(f))
                        .collect(),
                    sub_tables: vec![crate::meta::loader::SchemaTable {
                        name: "VT100".into(),
                        kind: "I".into(),
                        id: 0,
                        owner: "Document412".into(),
                        fields: ["LineNo101", "ID", "Fld102"]
                            .iter()
                            .map(|f| schema_field(f))
                            .collect(),
                        sub_tables: Vec::new(),
                        indexes: Vec::new(),
                        category: "R".into(),
                        flags: 1,
                    }],
                    indexes: Vec::new(),
                    category: "R".into(),
                    flags: 1,
                },
            ],
        };
        let mapping = |kind: &str, name: &str, table: &str, id: u32| MetaObjectMapping {
            source_file: "a.si".into(),
            canonical_name: format!("{}.{}", kind, name),
            display_name: name.into(),
            kind: kind.into(),
            name: name.into(),
            table_name: table.into(),
            table_id: id,
            object_guid: "g".into(),
            type_guid: "t".into(),
        };
        let name_mappings = vec![
            mapping("Catalog", "Товары", "Reference53", 53),
            mapping("Document", "Заказ", "Document412", 412),
        ];
        let db_names = vec![
            DbNameEntry {
                guid: "attr-guid".into(),
                name: "Fld".into(),
                id: 59,
            },
            DbNameEntry {
                guid: "ts-guid".into(),
                name: "VT".into(),
                id: 100,
            },
            DbNameEntry {
                guid: "sum-guid".into(),
                name: "Fld".into(),
                id: 102,
            },
        ];
        let config_guids = vec![
            ConfigObjectGuid {
                object_name: "Товары".into(),
                object_guid: "obj-guid".into(),
                file_guid: String::new(),
                type_guid: "obj-type-guid".into(),
                attributes: vec![crate::meta::loader::ConfigNamedGuid {
                    name: "Артикул".into(),
                    guid: "attr-guid".into(),
                }],
                tabular_sections: Vec::new(),
            },
            ConfigObjectGuid {
                object_name: "Заказ".into(),
                object_guid: "doc-guid".into(),
                file_guid: String::new(),
                type_guid: "doc-type-guid".into(),
                attributes: Vec::new(),
                tabular_sections: vec![crate::meta::loader::ConfigTabularGuid {
                    name: "Услуги".into(),
                    guid: "ts-guid".into(),
                    attributes: vec![crate::meta::loader::ConfigNamedGuid {
                        name: "Сумма".into(),
                        guid: "sum-guid".into(),
                    }],
                }],
            },
        ];

        let tables = derive_dt_tables(&config, &schema, &name_mappings, &db_names, &config_guids);
        assert_eq!(tables.len(), 2);

        let catalog = &tables[0];
        assert_eq!(catalog.object, "Товары");
        assert_eq!(catalog.table, "Reference53");
        assert_eq!(catalog.id_field, "ID");
        assert_eq!(catalog.code_field.as_deref(), Some("Code"));
        assert_eq!(catalog.description_field.as_deref(), Some("Description"));
        assert_eq!(catalog.marked_field.as_deref(), Some("Marked"));
        assert_eq!(catalog.number_field, None);
        assert_eq!(catalog.fields.len(), 5);
        assert_eq!(catalog.attributes.len(), 1);
        assert_eq!(catalog.attributes[0].0, "Артикул");
        assert_eq!(catalog.attributes[0].1.name, "Fld59");

        let document = &tables[1];
        assert_eq!(document.kind, ObjectKind::Document);
        assert_eq!(document.table, "Document412");
        assert_eq!(document.number_field.as_deref(), Some("Number"));
        assert_eq!(document.date_field.as_deref(), Some("Date_Time"));
        assert_eq!(document.posted_field.as_deref(), Some("Posted"));
        assert_eq!(document.code_field, None);
        assert_eq!(document.tabular.len(), 1);
        let ts = &document.tabular[0];
        assert_eq!(ts.section, "Услуги");
        assert_eq!(ts.table, "VT100");
        assert_eq!(ts.line_no_field, "LineNo101");
        assert_eq!(ts.parent_field.as_deref(), Some("ID"));
        assert_eq!(ts.fields, vec!["LineNo101", "ID", "Fld102"]);
        assert_eq!(ts.attributes.len(), 1);
        assert_eq!(ts.attributes[0].0, "Сумма");
        assert_eq!(ts.attributes[0].1.name, "Fld102");
    }

    #[test]
    fn derives_dt_tables_from_db_names_without_si_maps() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            object_tables: Vec::new(),
            objects: vec![MetadataObject {
                name: "Товары".into(),
                synonym: "Товары".into(),
                kind: ObjectKind::Catalog,
                attributes: Vec::new(),
                tabular_sections: Vec::new(),
                forms: Vec::new(),
                module: String::new(),
                posting: false,
                number_length: 0,
                number_auto: true,
                periodic: false,
            }],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        metadata_refs: Vec::new(),
        object_extras: Default::default(),
        common_modules: Vec::new(),
        templates: Vec::new(),
        };
        let schema = DbSchema {
            version: 0,
            tables: vec![crate::meta::loader::SchemaTable {
                name: "Reference53".into(),
                kind: "N".into(),
                id: 53,
                owner: String::new(),
                fields: ["ID", "Code", "Description", "Marked"]
                    .iter()
                    .map(|f| schema_field(f))
                    .collect(),
                sub_tables: Vec::new(),
                indexes: Vec::new(),
                category: "R".into(),
                flags: 1,
            }],
        };
        // No `.si` name maps: the table comes from DBNames by object GUID.
        let db_names = vec![DbNameEntry {
            guid: "obj-guid".into(),
            name: "Reference".into(),
            id: 53,
        }];
        let config_guids = vec![ConfigObjectGuid {
            object_name: "Товары".into(),
            object_guid: "obj-guid".into(),
            file_guid: String::new(),
            type_guid: "obj-type-guid".into(),
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
        }];

        let tables = derive_dt_tables(&config, &schema, &[], &db_names, &config_guids);
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].table, "Reference53");
        assert_eq!(tables[0].code_field.as_deref(), Some("Code"));
    }

    #[test]
    fn row_position_skips_the_missing_marked_column() {
        let fields: Vec<String> = ["ID", "Version", "Marked", "Date_Time", "Number", "Posted"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // Object rows carry no Marked value: 5 values for 6 fields.
        assert_eq!(row_position(&fields, "ID", 5), Some(0));
        assert_eq!(row_position(&fields, "Version", 5), Some(1));
        assert_eq!(row_position(&fields, "Marked", 5), None);
        assert_eq!(row_position(&fields, "Date_Time", 5), Some(2));
        assert_eq!(row_position(&fields, "Number", 5), Some(3));
        assert_eq!(row_position(&fields, "Posted", 5), Some(4));
        // A full row keeps every field in place.
        assert_eq!(row_position(&fields, "Marked", 6), Some(2));
        assert_eq!(row_position(&fields, "Number", 6), Some(4));
    }

    #[test]
    fn weighted_row_positions_account_for_composite_and_generic_fields() {
        let fields: Vec<String> = [
            "ID",
            "Marked",
            "Recorder",
            "Union",
            "Tail",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        // ID 1, Marked 1, generic Recorder 2, composite Union 3, Tail 1.
        let widths = vec![1usize, 1, 2, 3, 1];
        // Without Marked: 1 + 2 + 3 + 1 = 7 values.
        assert_eq!(row_position_weighted(&fields, &widths, "ID", 7), Some(0));
        assert_eq!(row_position_weighted(&fields, &widths, "Marked", 7), None);
        assert_eq!(row_position_weighted(&fields, &widths, "Recorder", 7), Some(1));
        assert_eq!(row_position_weighted(&fields, &widths, "Union", 7), Some(3));
        assert_eq!(row_position_weighted(&fields, &widths, "Tail", 7), Some(6));
        // With Marked: 8 values, every field present.
        assert_eq!(row_position_weighted(&fields, &widths, "Marked", 8), Some(1));
        assert_eq!(row_position_weighted(&fields, &widths, "Recorder", 8), Some(2));
        assert_eq!(row_position_weighted(&fields, &widths, "Union", 8), Some(4));
        assert_eq!(row_position_weighted(&fields, &widths, "Tail", 8), Some(7));
        // Missing widths default to one value per field.
        assert_eq!(row_position_weighted(&fields, &[], "Tail", 5), Some(4));
    }

    #[test]
    fn loads_information_register_records() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            object_tables: Vec::new(),
            objects: vec![MetadataObject {
                name: "Цены".into(),
                synonym: "Цены".into(),
                kind: ObjectKind::InformationRegister,
                attributes: vec![
                    Attribute {
                        name: "Период".into(),
                        synonym: "Период".into(),
                        ty: TypeDef::Date,
                        required: false,
                        role: AttributeRole::Attribute,
                    },
                    Attribute {
                        name: "Скидка".into(),
                        synonym: "Скидка".into(),
                        ty: TypeDef::Number {
                            length: 10,
                            precision: 2,
                        },
                        required: false,
                        role: AttributeRole::Attribute,
                    },
                ],
                tabular_sections: Vec::new(),
                forms: Vec::new(),
                module: String::new(),
                posting: false,
                number_length: 0,
                number_auto: false,
                periodic: true,
            }],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        metadata_refs: Vec::new(),
        object_extras: Default::default(),
        common_modules: Vec::new(),
        templates: Vec::new(),
        };
        let tables = vec![DtObjectTable {
            object: "Цены".into(),
            kind: ObjectKind::InformationRegister,
            table: "InfoRg100".into(),
            fields: ["Fld1", "Fld2"].iter().map(|f| f.to_string()).collect(),
            field_widths: Vec::new(),
            id_field: String::new(),
            code_field: None,
            description_field: None,
            marked_field: None,
            number_field: None,
            date_field: None,
            posted_field: None,
            period_field: Some("Fld1".into()),
            attributes: vec![
                ("Период".into(), schema_field("Fld1")),
                ("Скидка".into(), schema_field("Fld2")),
            ],
            tabular: Vec::new(),
        }];
        let rows = vec![vec![
            Some(DtValue::Num(719_162 * 86_400 * 10_000)),
            Some(DtValue::Num(5)),
        ]];
        let db = build_dt_db(&config, &tables, vec![rows], &HashMap::new()).expect("build db");
        let records = db.information_records("Цены");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].period.as_deref(), Some("01.01.1970 00:00:00"));
        assert_eq!(records[0].resources.get("Скидка"), Some(&Value::Number(5.0)));
        assert!(!records[0].dims.contains_key("Период"));
    }

    #[test]
    fn loads_accumulation_register_movements_with_recorder() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            object_tables: Vec::new(),
            objects: vec![
                MetadataObject {
                    name: "Заказ".into(),
                    synonym: "Заказ".into(),
                    kind: ObjectKind::Document,
                    attributes: Vec::new(),
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: true,
                    number_length: 4,
                    number_auto: false,
                    periodic: false,
                },
                MetadataObject {
                    name: "Остатки".into(),
                    synonym: "Остатки".into(),
                    kind: ObjectKind::AccumulationRegister,
                    attributes: vec![
                        Attribute {
                            name: "Склад".into(),
                            synonym: "Склад".into(),
                            ty: TypeDef::String { length: 20 },
                            required: false,
                            role: AttributeRole::Attribute,
                        },
                        Attribute {
                            name: "Количество".into(),
                            synonym: "Количество".into(),
                            ty: TypeDef::Number {
                                length: 10,
                                precision: 2,
                            },
                            required: false,
                            role: AttributeRole::Attribute,
                        },
                    ],
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: false,
                    number_length: 0,
                    number_auto: false,
                    periodic: false,
                },
            ],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        metadata_refs: Vec::new(),
        object_extras: Default::default(),
        common_modules: Vec::new(),
        templates: Vec::new(),
        };
        let text_field = |name: &str| {
            let mut field = schema_field(name);
            field.types[0].code = "S".into();
            field
        };
        let doc_id = DtValue::Guid([3u8; 16]);
        let tables = vec![
            DtObjectTable {
                object: "Заказ".into(),
                kind: ObjectKind::Document,
                table: "Document412".into(),
                fields: ["ID", "Number", "Date_Time", "Posted", "Marked"]
                    .iter()
                    .map(|f| f.to_string())
                    .collect(),
                field_widths: Vec::new(),
                id_field: "ID".into(),
                code_field: None,
                description_field: None,
                marked_field: Some("Marked".into()),
                number_field: Some("Number".into()),
                date_field: Some("Date_Time".into()),
                posted_field: Some("Posted".into()),
                period_field: None,
                attributes: Vec::new(),
                tabular: Vec::new(),
            },
            DtObjectTable {
                object: "Остатки".into(),
                kind: ObjectKind::AccumulationRegister,
                table: "AccRg200".into(),
                fields: ["Recorder", "Fld1", "Fld2"]
                    .iter()
                    .map(|f| f.to_string())
                    .collect(),
                field_widths: Vec::new(),
                id_field: String::new(),
                code_field: None,
                description_field: None,
                marked_field: None,
                number_field: None,
                date_field: None,
                posted_field: None,
                period_field: None,
                attributes: vec![
                    ("Склад".into(), text_field("Fld1")),
                    ("Количество".into(), schema_field("Fld2")),
                ],
                tabular: Vec::new(),
            },
        ];
        let doc_rows = vec![vec![
            Some(doc_id.clone()),
            Some(DtValue::Str("0001".into())),
            Some(DtValue::Num(719_162 * 86_400 * 10_000)),
            Some(DtValue::Num(1)),
            Some(DtValue::Num(0)),
        ]];
        let reg_rows = vec![vec![
            Some(doc_id.clone()),
            Some(DtValue::Str("Основной".into())),
            Some(DtValue::Num(7)),
        ]];
        let db =
            build_dt_db(&config, &tables, vec![doc_rows, reg_rows], &HashMap::new()).unwrap();
        let movements = db.register_movements("Остатки");
        assert_eq!(movements.len(), 1);
        assert_eq!(movements[0].registrar, Ref::new("Заказ", "0001"));
        assert_eq!(
            movements[0].dims.get("Склад"),
            Some(&Value::String("Основной".into()))
        );
        assert_eq!(movements[0].resources.get("Количество"), Some(&7.0));
    }

    #[test]
    fn loads_accounting_register_entries() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            object_tables: Vec::new(),
            objects: vec![
                MetadataObject {
                    name: "Заказ".into(),
                    synonym: "Заказ".into(),
                    kind: ObjectKind::Document,
                    attributes: Vec::new(),
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: true,
                    number_length: 4,
                    number_auto: false,
                    periodic: false,
                },
                MetadataObject {
                    name: "БухУчет".into(),
                    synonym: "Бухгалтерский учёт".into(),
                    kind: ObjectKind::AccountingRegister,
                    attributes: vec![
                        Attribute {
                            name: "Организация".into(),
                            synonym: "Организация".into(),
                            ty: TypeDef::String { length: 20 },
                            required: false,
                            role: AttributeRole::Dimension,
                        },
                        Attribute {
                            name: "Сумма".into(),
                            synonym: "Сумма".into(),
                            ty: TypeDef::Number {
                                length: 15,
                                precision: 2,
                            },
                            required: false,
                            role: AttributeRole::Resource,
                        },
                    ],
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: false,
                    number_length: 0,
                    number_auto: false,
                    periodic: false,
                },
            ],
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let text_field = |name: &str| {
            let mut field = schema_field(name);
            field.types[0].code = "S".into();
            field
        };
        let doc_id = DtValue::Guid([3u8; 16]);
        let ticks = 719_162 * 86_400 * 10_000;
        let tables = vec![
            DtObjectTable {
                object: "Заказ".into(),
                kind: ObjectKind::Document,
                table: "Document412".into(),
                fields: ["ID", "Number", "Date_Time", "Posted", "Marked"]
                    .iter()
                    .map(|f| f.to_string())
                    .collect(),
                field_widths: Vec::new(),
                id_field: "ID".into(),
                code_field: None,
                description_field: None,
                marked_field: Some("Marked".into()),
                number_field: Some("Number".into()),
                date_field: Some("Date_Time".into()),
                posted_field: Some("Posted".into()),
                period_field: None,
                attributes: Vec::new(),
                tabular: Vec::new(),
            },
            DtObjectTable {
                object: "БухУчет".into(),
                kind: ObjectKind::AccountingRegister,
                table: "AccRg300".into(),
                fields: [
                    "ID",
                    "Period",
                    "Recorder",
                    "LineNo",
                    "AccountDr",
                    "AccountCr",
                    "SubcontoDr",
                    "SubcontoCt",
                    "Fld1",
                    "Fld2",
                ]
                .iter()
                .map(|f| f.to_string())
                .collect(),
                field_widths: Vec::new(),
                id_field: "ID".into(),
                code_field: None,
                description_field: None,
                marked_field: None,
                number_field: None,
                date_field: None,
                posted_field: None,
                period_field: Some("Period".into()),
                attributes: vec![
                    ("Организация".into(), text_field("Fld1")),
                    ("Сумма".into(), schema_field("Fld2")),
                ],
                tabular: Vec::new(),
            },
        ];
        let doc_rows = vec![vec![
            Some(doc_id.clone()),
            Some(DtValue::Str("0001".into())),
            Some(DtValue::Num(ticks)),
            Some(DtValue::Num(1)),
            Some(DtValue::Num(0)),
        ]];
        let entry_rows = vec![
            vec![
                Some(DtValue::Guid([7u8; 16])),
                Some(DtValue::Num(ticks)),
                Some(doc_id.clone()),
                Some(DtValue::Num(1)),
                Some(DtValue::Str("41".into())),
                Some(DtValue::Str("60".into())),
                Some(DtValue::Str("Товар".into())),
                Some(DtValue::Str("Поставщик".into())),
                Some(DtValue::Str("ООО".into())),
                Some(DtValue::Num(250)),
            ],
            // A row without an explicit line number gets the next one.
            vec![
                Some(DtValue::Guid([8u8; 16])),
                Some(DtValue::Num(ticks)),
                Some(doc_id.clone()),
                Some(DtValue::Num(0)),
                Some(DtValue::Str("90.02".into())),
                Some(DtValue::Str("41".into())),
                None,
                None,
                Some(DtValue::Str("ООО".into())),
                Some(DtValue::Num(50)),
            ],
        ];
        let db =
            build_dt_db(&config, &tables, vec![doc_rows, entry_rows], &HashMap::new()).unwrap();
        let entries = db.accounting_entries("БухУчет");
        assert_eq!(entries.len(), 2);
        let first = &entries[0];
        assert_eq!(first.recorder, Some(Ref::new("Заказ", "0001")));
        assert_eq!(first.line_no, 1);
        assert_eq!(first.period.as_deref(), Some(ticks_to_date(ticks).as_str()));
        assert_eq!(first.debit_account, Value::String("41".into()));
        assert_eq!(first.credit_account, Value::String("60".into()));
        assert_eq!(first.debit_subconto, vec![Value::String("Товар".into())]);
        assert_eq!(
            first.credit_subconto,
            vec![Value::String("Поставщик".into())]
        );
        assert_eq!(
            first.dims.get("Организация"),
            Some(&Value::String("ООО".into()))
        );
        assert_eq!(first.resources.get("Сумма"), Some(&Value::Number(250.0)));
        assert_eq!(entries[1].line_no, 2);
        assert!(entries[1].debit_subconto.is_empty());
    }

    #[test]
    fn loads_real_accounting_register_layout_into_typed_entries() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            object_tables: Vec::new(),
            objects: vec![
                MetadataObject {
                    name: "Заказ".into(),
                    synonym: "Заказ".into(),
                    kind: ObjectKind::Document,
                    attributes: Vec::new(),
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: true,
                    number_length: 4,
                    number_auto: false,
                    periodic: false,
                },
                MetadataObject {
                    name: "ПланСчетов".into(),
                    synonym: "План счетов".into(),
                    kind: ObjectKind::ChartOfAccounts,
                    attributes: Vec::new(),
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: false,
                    number_length: 0,
                    number_auto: false,
                    periodic: false,
                },
                MetadataObject {
                    name: "БухУчет".into(),
                    synonym: "Бухгалтерский учёт".into(),
                    kind: ObjectKind::AccountingRegister,
                    attributes: vec![
                        Attribute {
                            name: "Организация".into(),
                            synonym: "Организация".into(),
                            ty: TypeDef::String { length: 20 },
                            required: false,
                            role: AttributeRole::Dimension,
                        },
                        Attribute {
                            name: "Сумма".into(),
                            synonym: "Сумма".into(),
                            ty: TypeDef::Number {
                                length: 15,
                                precision: 2,
                            },
                            required: false,
                            role: AttributeRole::Resource,
                        },
                    ],
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: false,
                    number_length: 0,
                    number_auto: false,
                    periodic: false,
                },
            ],
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let text_field = |name: &str| {
            let mut field = schema_field(name);
            field.types[0].code = "S".into();
            field
        };
        let doc_id = DtValue::Guid([3u8; 16]);
        let debit_account_id = DtValue::Guid([4u8; 16]);
        let credit_account_id = DtValue::Guid([5u8; 16]);
        let ticks = 719_162 * 86_400 * 10_000;
        let tables = vec![
            DtObjectTable {
                object: "Заказ".into(),
                kind: ObjectKind::Document,
                table: "Document412".into(),
                fields: ["ID", "Number", "Date_Time", "Posted", "Marked"]
                    .iter()
                    .map(|f| f.to_string())
                    .collect(),
                field_widths: Vec::new(),
                id_field: "ID".into(),
                code_field: None,
                description_field: None,
                marked_field: Some("Marked".into()),
                number_field: Some("Number".into()),
                date_field: Some("Date_Time".into()),
                posted_field: Some("Posted".into()),
                period_field: None,
                attributes: Vec::new(),
                tabular: Vec::new(),
            },
            DtObjectTable {
                object: "ПланСчетов".into(),
                kind: ObjectKind::ChartOfAccounts,
                table: "Acc200".into(),
                fields: ["ID", "Code"]
                    .iter()
                    .map(|f| f.to_string())
                    .collect(),
                field_widths: Vec::new(),
                id_field: "ID".into(),
                code_field: Some("Code".into()),
                description_field: None,
                marked_field: None,
                number_field: None,
                date_field: None,
                posted_field: None,
                period_field: None,
                attributes: Vec::new(),
                tabular: Vec::new(),
            },
            DtObjectTable {
                object: "БухУчет".into(),
                kind: ObjectKind::AccountingRegister,
                table: "AccRg300".into(),
                fields: [
                    "ID",
                    "Period",
                    "Recorder",
                    "LineNo",
                    "Active",
                    "AccountDt",
                    "AccountCt",
                    "ValueDt1",
                    "ValueDt2",
                    "ValueCt1",
                    "ValueCt2",
                    "Fld1",
                    "Fld2Dt",
                    "Fld2Ct",
                ]
                .iter()
                .map(|f| f.to_string())
                .collect(),
                field_widths: Vec::new(),
                id_field: "ID".into(),
                code_field: None,
                description_field: None,
                marked_field: None,
                number_field: None,
                date_field: None,
                posted_field: None,
                period_field: Some("Period".into()),
                attributes: vec![
                    ("Организация".into(), text_field("Fld1")),
                    ("Сумма".into(), schema_field("Fld2Dt")),
                ],
                tabular: Vec::new(),
            },
        ];
        let doc_rows = vec![vec![
            Some(doc_id.clone()),
            Some(DtValue::Str("0001".into())),
            Some(DtValue::Num(ticks)),
            Some(DtValue::Num(1)),
            Some(DtValue::Num(0)),
        ]];
        let chart_rows = vec![
            vec![
                Some(debit_account_id.clone()),
                Some(DtValue::Str("41".into())),
            ],
            vec![
                Some(credit_account_id.clone()),
                Some(DtValue::Str("60".into())),
            ],
        ];
        let active_row = vec![
            Some(DtValue::Guid([9u8; 16])),
            Some(DtValue::Num(ticks)),
            Some(doc_id.clone()),
            Some(DtValue::Num(5)),
            Some(DtValue::Num(1)),
            Some(debit_account_id.clone()),
            Some(credit_account_id.clone()),
            Some(DtValue::Str("Товар".into())),
            Some(DtValue::Str("Склад".into())),
            Some(DtValue::Str("Поставщик".into())),
            None,
            Some(DtValue::Str("ООО".into())),
            Some(DtValue::Num(0)),
            Some(DtValue::Num(100)),
        ];
        let mut inactive_row = active_row.clone();
        inactive_row[0] = Some(DtValue::Guid([10u8; 16]));
        inactive_row[4] = Some(DtValue::Num(0));
        let entry_rows = vec![active_row, inactive_row];
        let db = build_dt_db(
            &config,
            &tables,
            vec![doc_rows, chart_rows, entry_rows],
            &HashMap::new(),
        )
        .unwrap();
        let entries = db.accounting_entries("БухУчет");
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.recorder, Some(Ref::new("Заказ", "0001")));
        assert_eq!(entry.line_no, 5);
        assert_eq!(entry.period.as_deref(), Some(ticks_to_date(ticks).as_str()));
        assert_eq!(entry.debit_account, Value::Ref(Ref::new("ПланСчетов", "41")));
        assert_eq!(entry.credit_account, Value::Ref(Ref::new("ПланСчетов", "60")));
        assert_eq!(
            entry.debit_subconto,
            vec![
                Value::String("Товар".into()),
                Value::String("Склад".into())
            ]
        );
        assert_eq!(
            entry.credit_subconto,
            vec![Value::String("Поставщик".into())]
        );
        assert_eq!(
            entry.dims.get("Организация"),
            Some(&Value::String("ООО".into()))
        );
        assert_eq!(entry.resources.get("Сумма"), Some(&Value::Number(100.0)));
    }

    #[test]
    fn derives_accounting_register_dt_tables_with_resource_pairs() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            object_tables: Vec::new(),
            objects: vec![MetadataObject {
                name: "БухУчет".into(),
                synonym: "Бухгалтерский учёт".into(),
                kind: ObjectKind::AccountingRegister,
                attributes: vec![
                    Attribute {
                        name: "Организация".into(),
                        synonym: "Организация".into(),
                        ty: TypeDef::String { length: 20 },
                        required: false,
                        role: AttributeRole::Dimension,
                    },
                    Attribute {
                        name: "Сумма".into(),
                        synonym: "Сумма".into(),
                        ty: TypeDef::Number {
                            length: 15,
                            precision: 2,
                        },
                        required: false,
                        role: AttributeRole::Resource,
                    },
                ],
                tabular_sections: Vec::new(),
                forms: Vec::new(),
                module: String::new(),
                posting: false,
                number_length: 0,
                number_auto: false,
                periodic: false,
            }],
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let schema = DbSchema {
            version: 0,
            tables: vec![crate::meta::loader::SchemaTable {
                name: "AccRg300".into(),
                kind: "N".into(),
                id: 300,
                owner: String::new(),
                fields: [
                    "Period",
                    "Recorder",
                    "LineNo",
                    "Active",
                    "AccountDt",
                    "AccountCt",
                    "ValueDt1",
                    "Fld100",
                    "Fld101Dt",
                    "Fld101Ct",
                ]
                .iter()
                .map(|f| schema_field(f))
                .collect(),
                sub_tables: Vec::new(),
                indexes: Vec::new(),
                category: "R".into(),
                flags: 1,
            }],
        };
        let db_names = vec![
            DbNameEntry {
                guid: "reg-guid".into(),
                name: "AccRg".into(),
                id: 300,
            },
            DbNameEntry {
                guid: "org-guid".into(),
                name: "Fld".into(),
                id: 100,
            },
            DbNameEntry {
                guid: "sum-guid".into(),
                name: "Fld".into(),
                id: 101,
            },
        ];
        let config_guids = vec![ConfigObjectGuid {
            object_name: "БухУчет".into(),
            object_guid: "reg-guid".into(),
            file_guid: String::new(),
            type_guid: String::new(),
            attributes: vec![
                crate::meta::loader::ConfigNamedGuid {
                    name: "Организация".into(),
                    guid: "org-guid".into(),
                },
                crate::meta::loader::ConfigNamedGuid {
                    name: "Сумма".into(),
                    guid: "sum-guid".into(),
                },
            ],
            tabular_sections: Vec::new(),
        }];
        let tables = derive_dt_tables(&config, &schema, &[], &db_names, &config_guids);
        assert_eq!(tables.len(), 1);
        let table = &tables[0];
        assert_eq!(table.kind, ObjectKind::AccountingRegister);
        assert_eq!(table.table, "AccRg300");
        assert_eq!(table.id_field, "");
        assert_eq!(table.attributes.len(), 2);
        assert_eq!(table.attributes[0].0, "Организация");
        assert_eq!(table.attributes[0].1.name, "Fld100");
        assert_eq!(table.attributes[1].0, "Сумма");
        assert_eq!(table.attributes[1].1.name, "Fld101Dt");
    }

    #[test]
    fn loads_constants_and_enumeration_values() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            object_tables: Vec::new(),
            objects: vec![
                MetadataObject {
                    name: "Курс".into(),
                    synonym: "Курс".into(),
                    kind: ObjectKind::Constant,
                    attributes: vec![Attribute {
                        name: "Значение".into(),
                        synonym: "Значение".into(),
                        ty: TypeDef::Number {
                            length: 10,
                            precision: 2,
                        },
                        required: false,
                        role: AttributeRole::Attribute,
                    }],
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: false,
                    number_length: 0,
                    number_auto: false,
                    periodic: false,
                },
                MetadataObject {
                    name: "Статус".into(),
                    synonym: "Статус".into(),
                    kind: ObjectKind::Enumeration,
                    attributes: Vec::new(),
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: false,
                    number_length: 0,
                    number_auto: false,
                    periodic: false,
                },
            ],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        metadata_refs: Vec::new(),
        object_extras: Default::default(),
        common_modules: Vec::new(),
        templates: Vec::new(),
        };
        let tables = vec![
            DtObjectTable {
                object: "Курс".into(),
                kind: ObjectKind::Constant,
                table: "Const100".into(),
                fields: ["Fld101", "RecordKey"].iter().map(|f| f.to_string()).collect(),
                field_widths: Vec::new(),
                id_field: String::new(),
                code_field: None,
                description_field: None,
                marked_field: None,
                number_field: None,
                date_field: None,
                posted_field: None,
                period_field: None,
                attributes: vec![("Значение".into(), schema_field("Fld101"))],
                tabular: Vec::new(),
            },
            DtObjectTable {
                object: "Статус".into(),
                kind: ObjectKind::Enumeration,
                table: "Enum200".into(),
                fields: ["ID", "EnumOrder"]
                    .iter()
                    .map(|f| f.to_string())
                    .collect(),
                field_widths: Vec::new(),
                id_field: "ID".into(),
                code_field: None,
                description_field: None,
                marked_field: None,
                number_field: None,
                date_field: None,
                posted_field: None,
                period_field: None,
                attributes: Vec::new(),
                tabular: Vec::new(),
            },
        ];
        let const_rows = vec![vec![
            Some(DtValue::Num(42)),
            Some(DtValue::Guid([9u8; 16])),
        ]];
        let enum_rows = vec![
            vec![Some(DtValue::Guid([1u8; 16])), Some(DtValue::Num(2))],
            vec![Some(DtValue::Guid([2u8; 16])), Some(DtValue::Num(1))],
        ];
        let db = build_dt_db(
            &config,
            &tables,
            vec![const_rows, enum_rows],
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(db.constants.get("Курс"), Some(&Value::Number(42.0)));
        let values = db.enumerations.get("Статус").unwrap();
        assert_eq!(values.len(), 2);
        assert_eq!(
            values[0],
            Value::Ref(Ref::new("Статус", &hex(&[2u8; 16])))
        );
    }

    #[test]
    fn loads_catalog_tabular_sections() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            object_tables: Vec::new(),
            objects: vec![MetadataObject {
                name: "Товары".into(),
                synonym: "Товары".into(),
                kind: ObjectKind::Catalog,
                attributes: Vec::new(),
                tabular_sections: vec![crate::meta::TabularSection {
                    name: "Штрихкоды".into(),
                    synonym: "Штрихкоды".into(),
                    attributes: vec![Attribute {
                        name: "Штрих".into(),
                        synonym: "Штрих".into(),
                        ty: TypeDef::String { length: 20 },
                        required: false,
                        role: AttributeRole::Attribute,
                    }],
                }],
                forms: Vec::new(),
                module: String::new(),
                posting: false,
                number_length: 0,
                number_auto: false,
                periodic: false,
            }],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        metadata_refs: Vec::new(),
        object_extras: Default::default(),
        common_modules: Vec::new(),
        templates: Vec::new(),
        };
        let mut text_field = schema_field("Fld2");
        text_field.types[0].code = "S".into();
        let tables = vec![DtObjectTable {
            object: "Товары".into(),
            kind: ObjectKind::Catalog,
            table: "Reference53".into(),
            fields: ["ID", "Code", "Description", "Marked"]
                .iter()
                .map(|f| f.to_string())
                .collect(),
            field_widths: Vec::new(),
            id_field: "ID".into(),
            code_field: Some("Code".into()),
            description_field: Some("Description".into()),
            marked_field: Some("Marked".into()),
            number_field: None,
            date_field: None,
            posted_field: None,
            period_field: None,
            attributes: Vec::new(),
            tabular: vec![DtTabularTable {
                section: "Штрихкоды".into(),
                table: "VT90".into(),
                fields: ["LineNo1", "Fld2"]
                    .iter()
                    .map(|f| f.to_string())
                    .collect(),
                field_widths: Vec::new(),
                line_no_field: "LineNo1".into(),
                parent_field: None,
                attributes: vec![("Штрих".into(), text_field)],
            }],
        }];
        let item_id = DtValue::Guid([5u8; 16]);
        let item_rows = vec![vec![
            Some(item_id.clone()),
            Some(DtValue::Str("001".into())),
            Some(DtValue::Str("Товар".into())),
            Some(DtValue::Num(0)),
        ]];
        // Real `VT` row: parent id first, service values, then right-aligned
        // schema fields (`LineNo`, `Fld2`).
        let ts_rows = vec![vec![
            Some(item_id),
            Some(DtValue::Num(0)),
            Some(DtValue::Num(1)),
            Some(DtValue::Str("460000000001".into())),
        ]];
        let mut ts_collected = HashMap::new();
        ts_collected.insert((0usize, 0usize), ts_rows);
        let db = build_dt_db(&config, &tables, vec![item_rows], &ts_collected).unwrap();
        let item = db.catalog_item("Товары", "001").unwrap();
        let rows = item.tabular_rows("Штрихкоды");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].get("Штрих"),
            Some(&Value::String("460000000001".into()))
        );
    }

    #[test]
    fn resolves_table_guid_from_the_metadata_file_name() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            object_tables: Vec::new(),
            objects: vec![MetadataObject {
                name: "Товары".into(),
                synonym: "Товары".into(),
                kind: ObjectKind::Catalog,
                attributes: Vec::new(),
                tabular_sections: Vec::new(),
                forms: Vec::new(),
                module: String::new(),
                posting: false,
                number_length: 0,
                number_auto: false,
                periodic: false,
            }],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        metadata_refs: Vec::new(),
        object_extras: Default::default(),
        common_modules: Vec::new(),
        templates: Vec::new(),
        };
        let schema = DbSchema {
            version: 0,
            tables: vec![crate::meta::loader::SchemaTable {
                name: "Reference53".into(),
                kind: "N".into(),
                id: 53,
                owner: String::new(),
                fields: ["ID", "Code", "Description"]
                    .iter()
                    .map(|f| schema_field(f))
                    .collect(),
                sub_tables: Vec::new(),
                indexes: Vec::new(),
                category: "R".into(),
                flags: 1,
            }],
        };
        let db_names = vec![DbNameEntry {
            guid: "file-guid".into(),
            name: "Reference".into(),
            id: 53,
        }];
        // A same-named nested metadata file comes first; the top-level entry
        // is identified by its file GUID matching the DBNames table entry.
        let nested = ConfigObjectGuid {
            object_name: "Товары".into(),
            object_guid: "nested-obj".into(),
            type_guid: "nested-type".into(),
            file_guid: "nested-file".into(),
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
        };
        let top = ConfigObjectGuid {
            object_name: "Товары".into(),
            object_guid: "top-obj".into(),
            type_guid: "top-type".into(),
            file_guid: "file-guid".into(),
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
        };
        let tables = derive_dt_tables(&config, &schema, &[], &db_names, &[nested, top]);
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].table, "Reference53");
    }

    #[test]
    fn flattens_the_schema_depth_first() {
        let table = |name: &str, subs: Vec<crate::meta::loader::SchemaTable>| {
            crate::meta::loader::SchemaTable {
                name: name.into(),
                kind: if name.starts_with("VT") { "I".into() } else { "N".into() },
                id: 0,
                owner: if name.starts_with("VT") {
                    "Document412".into()
                } else {
                    String::new()
                },
                fields: vec![schema_field("ID")],
                sub_tables: subs,
                indexes: Vec::new(),
                category: "R".into(),
                flags: 1,
            }
        };
        let schema = DbSchema {
            version: 0,
            tables: vec![
                table(
                    "Reference53",
                    vec![table("VT100", Vec::new()), table("VT101", Vec::new())],
                ),
                table("Document412", vec![table("VT200", Vec::new())]),
                table("Enum7", Vec::new()),
            ],
        };
        // DataBase slots: each table immediately followed by its sub-tables.
        assert_eq!(
            flatten_schema_tables(&schema),
            vec!["Reference53", "VT100", "VT101", "Document412", "VT200", "Enum7"]
        );
        let refs = crate::core::raw_store::flatten_schema_table_refs(&schema);
        let ref_names: Vec<&str> = refs.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(ref_names, flatten_schema_tables(&schema));
    }

    #[test]
    fn builds_a_db_from_collected_dt_rows() {
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            object_tables: Vec::new(),
            objects: vec![
                MetadataObject {
                    name: "Товары".into(),
                    synonym: "Товары".into(),
                    kind: ObjectKind::Catalog,
                    attributes: vec![Attribute {
                        name: "Артикул".into(),
                        synonym: "Артикул".into(),
                        ty: TypeDef::String { length: 20 },
                        required: false,
                        role: AttributeRole::Attribute,
                    }],
                    tabular_sections: Vec::new(),
                    forms: Vec::new(),
                    module: String::new(),
                    posting: false,
                    number_length: 0,
                    number_auto: true,
                    periodic: false,
                },
                MetadataObject {
                    name: "Заказ".into(),
                    synonym: "Заказ".into(),
                    kind: ObjectKind::Document,
                    attributes: Vec::new(),
                    tabular_sections: vec![crate::meta::TabularSection {
                        name: "Услуги".into(),
                        synonym: "Услуги".into(),
                        attributes: vec![Attribute {
                            name: "Сумма".into(),
                            synonym: "Сумма".into(),
                            ty: TypeDef::Number {
                                length: 15,
                                precision: 2,
                            },
                            required: false,
                            role: AttributeRole::Attribute,
                        }],
                    }],
                    forms: Vec::new(),
                    module: String::new(),
                    posting: true,
                    number_length: 9,
                    number_auto: true,
                    periodic: false,
                },
            ],
            subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        metadata_refs: Vec::new(),
        object_extras: Default::default(),
        common_modules: Vec::new(),
        templates: Vec::new(),
        };
        let mut ref_field = schema_field("Fld59");
        ref_field.types[0].code = "R".into();
        ref_field.types[0].ref_table = "Reference53".into();
        let schema = DbSchema {
            version: 0,
            tables: vec![
                crate::meta::loader::SchemaTable {
                    name: "Reference53".into(),
                    kind: "N".into(),
                    id: 53,
                    owner: String::new(),
                    fields: ["ID", "Code", "Description", "Marked"]
                        .iter()
                        .map(|f| schema_field(f))
                        .chain(std::iter::once(ref_field.clone()))
                        .collect(),
                    sub_tables: Vec::new(),
                    indexes: Vec::new(),
                    category: "R".into(),
                    flags: 1,
                },
                crate::meta::loader::SchemaTable {
                    name: "Document412".into(),
                    kind: "N".into(),
                    id: 412,
                    owner: String::new(),
                    fields: ["ID", "Number", "Date_Time", "Posted", "Marked"]
                        .iter()
                        .map(|f| schema_field(f))
                        .collect(),
                    sub_tables: vec![crate::meta::loader::SchemaTable {
                        name: "VT100".into(),
                        kind: "I".into(),
                        id: 0,
                        owner: "Document412".into(),
                        fields: ["LineNo101", "ID", "Fld102"]
                            .iter()
                            .map(|f| schema_field(f))
                            .collect(),
                        sub_tables: Vec::new(),
                        indexes: Vec::new(),
                        category: "R".into(),
                        flags: 1,
                    }],
                    indexes: Vec::new(),
                    category: "R".into(),
                    flags: 1,
                },
            ],
        };
        let mapping = |kind: &str, name: &str, table: &str, id: u32| MetaObjectMapping {
            source_file: "a.si".into(),
            canonical_name: format!("{}.{}", kind, name),
            display_name: name.into(),
            kind: kind.into(),
            name: name.into(),
            table_name: table.into(),
            table_id: id,
            object_guid: "g".into(),
            type_guid: "t".into(),
        };
        let name_mappings = vec![mapping("Catalog", "Товары", "Reference53", 53)];
        let db_names = vec![
            DbNameEntry {
                guid: "attr-guid".into(),
                name: "Fld".into(),
                id: 59,
            },
            DbNameEntry {
                guid: "vt-guid".into(),
                name: "VT".into(),
                id: 100,
            },
            // The document has no `.si` mapping: its table is found through
            // the CONFIG type GUID in DBNames.
            DbNameEntry {
                guid: "doc-type-guid".into(),
                name: "Document".into(),
                id: 412,
            },
        ];
        let config_guids = vec![
            ConfigObjectGuid {
                object_name: "Товары".into(),
                object_guid: "obj-guid".into(),
                file_guid: String::new(),
                type_guid: "obj-type-guid".into(),
                attributes: vec![crate::meta::loader::ConfigNamedGuid {
                    name: "Артикул".into(),
                    guid: "attr-guid".into(),
                }],
                tabular_sections: Vec::new(),
            },
            ConfigObjectGuid {
                object_name: "Заказ".into(),
                object_guid: "doc-guid".into(),
                file_guid: String::new(),
                type_guid: "doc-type-guid".into(),
                attributes: Vec::new(),
                tabular_sections: vec![crate::meta::loader::ConfigTabularGuid {
                    name: "Услуги".into(),
                    guid: "vt-guid".into(),
                    attributes: Vec::new(),
                }],
            },
        ];
        let tables = derive_dt_tables(&config, &schema, &name_mappings, &db_names, &config_guids);

        let item_id = DtValue::Guid([1u8; 16]);
        let catalog_rows = vec![
            vec![
                Some(item_id.clone()),
                Some(DtValue::Str("001".into())),
                Some(DtValue::Str("Товар 1".into())),
                Some(DtValue::Num(0)),
                Some(item_id.clone()),
            ],
            vec![
                Some(DtValue::Guid([2u8; 16])),
                Some(DtValue::Str(String::new())),
                Some(DtValue::Str("Без кода".into())),
                Some(DtValue::Num(1)),
                None,
            ],
        ];
        let document_rows = vec![
            vec![
                Some(DtValue::Guid([3u8; 16])),
                Some(DtValue::Str("0001".into())),
                Some(DtValue::Num(719_162 * 86_400 * 10_000)),
                Some(DtValue::Num(1)),
                Some(DtValue::Num(0)),
            ],
            // Same number, other date: both documents must survive.
            vec![
                Some(DtValue::Guid([4u8; 16])),
                Some(DtValue::Str("0001".into())),
                Some(DtValue::Num(719_163 * 86_400 * 10_000)),
                Some(DtValue::Num(0)),
                Some(DtValue::Num(0)),
            ],
        ];
        let mut ts_rows = HashMap::new();
        ts_rows.insert(
            (1usize, 0usize),
            vec![
                vec![
                    Some(DtValue::Num(1)),
                    Some(DtValue::Guid([3u8; 16])),
                    Some(DtValue::Num(10)),
                ],
                vec![
                    Some(DtValue::Num(1)),
                    Some(DtValue::Guid([4u8; 16])),
                    Some(DtValue::Num(20)),
                ],
            ],
        );
        let db = build_dt_db(
            &config,
            &tables,
            vec![catalog_rows, document_rows],
            &ts_rows,
        )
        .expect("build db");

        let items = db.catalog_items("Товары");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].code, "001");
        assert_eq!(items[0].description, "Товар 1");
        assert_eq!(
            items[0].attrs.get("Артикул"),
            Some(&Value::Ref(Ref::new("Товары", "001")))
        );
        assert!(items[1].code.starts_with('#'));
        assert_eq!(items[1].description, "Без кода");
        assert!(items[1].marked);

        let documents = db.documents("Заказ");
        assert_eq!(documents.len(), 2);
        assert_eq!(documents[0].number, "0001");
        assert_eq!(documents[0].date, "01.01.1970 00:00:00");
        assert!(documents[0].posted);
        assert!(!documents[0].marked);
        assert_eq!(documents[1].number, "0001 от 02.01.1970 00:00:00");
        assert_eq!(documents[1].date, "02.01.1970 00:00:00");
        assert!(!documents[1].posted);
        // Each tabular row follows the parent id, not the shared number.
        assert_eq!(documents[0].tabular_rows("Услуги").len(), 1);
        assert_eq!(documents[1].tabular_rows("Услуги").len(), 1);
    }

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
        for value in values {
            dt_field(out, value.as_ref());
        }
        dt_close(out);
    }

    #[test]
    fn load_dt_db_attaches_raw_tables_for_all_schema_tables() {
        let config = crate::meta::demo::demo_configuration();
        let schema = DbSchema {
            version: 0,
            tables: vec![
                crate::meta::loader::SchemaTable {
                    name: "Reference53".into(),
                    kind: "N".into(),
                    id: 53,
                    owner: String::new(),
                    fields: [
                        ("ID", "R", "Reference53"),
                        ("Code", "S", ""),
                        ("Description", "S", ""),
                        ("Marked", "L", ""),
                        ("Fld59", "N", ""),
                    ]
                    .iter()
                    .map(|(name, code, ref_table)| SchemaField {
                        name: (*name).into(),
                        nullable: true,
                        types: vec![SchemaType {
                            code: (*code).into(),
                            size_raw: 0,
                            length: 0,
                            precision: 0,
                            ref_table: (*ref_table).into(),
                            ref_kind: 0,
                        }],
                        default_value: String::new(),
                        extra: 0,
                    })
                    .collect(),
                    sub_tables: Vec::new(),
                    indexes: Vec::new(),
                    category: "R".into(),
                    flags: 1,
                },
                crate::meta::loader::SchemaTable {
                    name: "Document412".into(),
                    kind: "N".into(),
                    id: 412,
                    owner: String::new(),
                    fields: ["ID", "Number", "Marked"]
                        .iter()
                        .map(|f| schema_field(f))
                        .collect(),
                    sub_tables: vec![crate::meta::loader::SchemaTable {
                        name: "VT100".into(),
                        kind: "I".into(),
                        id: 0,
                        owner: "Document412".into(),
                        fields: vec![
                            schema_field("LineNo101"),
                            schema_field("ID"),
                            {
                                let mut f = schema_field("Fld102");
                                f.types[0].code = "S".into();
                                f
                            },
                        ],
                        sub_tables: Vec::new(),
                        indexes: Vec::new(),
                        category: "R".into(),
                        flags: 1,
                    }],
                    indexes: Vec::new(),
                    category: "R".into(),
                    flags: 1,
                },
            ],
        };
        // DataBase section: table 0 (Reference53), table 1 (Document412, no
        // rows), table 2 (VT100).
        let mut tokens = Vec::new();
        dt_open(&mut tokens);
        dt_bin(&mut tokens, b"DataBase");
        dt_open(&mut tokens); // container
        dt_open(&mut tokens); // DBSchema [0, [0]]
        dt_num(&mut tokens, 0);
        dt_open(&mut tokens);
        dt_num(&mut tokens, 0);
        dt_close(&mut tokens);
        dt_close(&mut tokens);
        // Reference53: a row without Marked (4 values for 5 fields).
        dt_open(&mut tokens);
        dt_num(&mut tokens, 0);
        dt_row(
            &mut tokens,
            &[
                Some(DtValue::Guid([1; 16])),
                Some(DtValue::Str("001".into())),
                Some(DtValue::Str("Товар".into())),
                Some(DtValue::Num(77)),
            ],
        );
        dt_close(&mut tokens);
        // Document412: empty table.
        dt_open(&mut tokens);
        dt_num(&mut tokens, 0);
        dt_close(&mut tokens);
        // VT100: parent id + service value, then LineNo/ID/Fld102.
        dt_open(&mut tokens);
        dt_num(&mut tokens, 0);
        dt_row(
            &mut tokens,
            &[
                Some(DtValue::Guid([2; 16])),
                Some(DtValue::Num(0)),
                Some(DtValue::Num(1)),
                Some(DtValue::Num(5)),
                Some(DtValue::Str("ячейка".into())),
            ],
        );
        dt_close(&mut tokens);
        dt_close(&mut tokens); // container
        dt_close(&mut tokens); // DataBase
        let body = crate::storage::deflate::encode(&tokens);
        let dump = [b"1CIBDmpF3".as_slice(), body.as_slice()].concat();

        // No modeled plans: the raw store must still receive every row.
        let db = load_dt_db(dump.as_slice(), &config, &schema, &[]).expect("load dt db");
        assert!(db.catalog_items("Номенклатура").is_empty());
        let raw = db.raw_tables();
        assert_eq!(raw.len(), 2, "empty Document412 is not materialized");
        assert_eq!(raw.table_names(), vec!["Document412_VT100", "Reference53"]);
        assert_eq!(raw.total_rows(), 2);
        assert_eq!(db.raw_table("VT100").map(|t| t.row_count()), Some(1));
        let reference = db.raw_table("Reference53").unwrap();
        assert_eq!(reference.field_value(0, "Code").map(|v| v.to_text()), Some("001".into()));
        assert_eq!(reference.field_value(0, "Marked"), Some(&crate::core::raw_store::RawValue::Null));
        // The last row value belongs to Fld59 despite the missing Marked.
        assert_eq!(
            reference.field_value(0, "Fld59"),
            Some(&crate::core::raw_store::RawValue::Number(77.0))
        );
        let vt = db.raw_table("Document412_VT100").unwrap();
        assert_eq!(vt.prefix(0).len(), 2);
        assert_eq!(
            vt.prefix(0)[0].to_text(),
            format!("Document412.{}", hex(&[2; 16]))
        );
        assert_eq!(vt.value(0, 0).map(|v| v.to_text()), Some("1".into()));
        assert_eq!(
            vt.field_value(0, "Fld102").map(|v| v.to_text()),
            Some("ячейка".into())
        );
    }

    #[test]
    fn builds_remaining_kinds_and_typed_objects_from_dt_rows() {
        use crate::meta::loader::SchemaType;
        let attr = |name: &str, ty: TypeDef| Attribute {
            name: name.into(),
            synonym: name.into(),
            ty,
            required: false,
            role: AttributeRole::Attribute,
        };
        let obj = |name: &str, kind: ObjectKind, attributes: Vec<Attribute>| MetadataObject {
            name: name.into(),
            synonym: name.into(),
            kind,
            attributes,
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let config = Configuration {
            name: "dt-remaining".into(),
            synonym: "dt-remaining".into(),
            version: "1".into(),
            objects: vec![
                obj(
                    "ChartA",
                    ObjectKind::ChartOfAccounts,
                    vec![attr("Flag", TypeDef::Boolean)],
                ),
                obj(
                    "CharA",
                    ObjectKind::ChartOfCharacteristicTypes,
                    vec![attr("Flag", TypeDef::Boolean)],
                ),
                obj(
                    "CalcChart",
                    ObjectKind::ChartOfCalculationTypes,
                    vec![attr("Num", TypeDef::Number { length: 8, precision: 0 })],
                ),
                obj(
                    "PlanA",
                    ObjectKind::ExchangePlan,
                    vec![attr("Flag", TypeDef::Boolean)],
                ),
                obj(
                    "FilterA",
                    ObjectKind::FilterCriterion,
                    vec![attr("Flag", TypeDef::Boolean)],
                ),
                obj(
                    "Doc",
                    ObjectKind::Document,
                    Vec::new(),
                ),
                obj(
                    "SeqA",
                    ObjectKind::Sequence,
                    vec![
                        attr("Org", TypeDef::String { length: 20 }),
                        attr("Val", TypeDef::Number { length: 10, precision: 2 }),
                    ],
                ),
                obj(
                    "CalcReg",
                    ObjectKind::CalculationRegister,
                    vec![
                        attr("Org", TypeDef::String { length: 20 }),
                        attr("Amount", TypeDef::Number { length: 10, precision: 2 }),
                    ],
                ),
            ],
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };

        let typed = |name: &str, code: &str| {
            let mut field = schema_field(name);
            field.types[0] = SchemaType {
                code: code.into(),
                size_raw: 0,
                length: 0,
                precision: 0,
                ref_table: String::new(),
                ref_kind: 0,
            };
            field
        };
        let base_plan = |object: &str, kind: ObjectKind, table: &str, attrs: Vec<(&str, SchemaField)>| {
            DtObjectTable {
                object: object.into(),
                kind,
                table: table.into(),
                fields: ["ID", "Code", "Description", "Marked"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                field_widths: Vec::new(),
                id_field: "ID".into(),
                code_field: Some("Code".into()),
                description_field: Some("Description".into()),
                marked_field: Some("Marked".into()),
                number_field: None,
                date_field: None,
                posted_field: None,
                period_field: None,
                attributes: attrs
                    .into_iter()
                    .map(|(a, f)| (a.to_string(), f))
                    .collect(),
                tabular: Vec::new(),
            }
        };
        let mut chart = base_plan(
            "ChartA",
            ObjectKind::ChartOfAccounts,
            "Acc1",
            vec![("Flag", typed("Fld1", "L"))],
        );
        chart.fields.push("Fld1".into());
        let mut char = base_plan(
            "CharA",
            ObjectKind::ChartOfCharacteristicTypes,
            "Chrc2",
            vec![("Flag", typed("Fld2", "L"))],
        );
        char.fields.push("Fld2".into());
        char.tabular.push(crate::core::dt_load::DtTabularTable {
            section: "Lines".into(),
            table: "Chrc2_VT3".into(),
            fields: ["ID", "LineNo3", "Fld4"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            field_widths: vec![1, 1, 1],
            line_no_field: "LineNo3".into(),
            parent_field: Some("ID".into()),
            attributes: vec![("Note".into(), typed("Fld4", "S"))],
        });
        let mut calc_chart = base_plan(
            "CalcChart",
            ObjectKind::ChartOfCalculationTypes,
            "CKinds3",
            vec![("Num", typed("Fld3", "N"))],
        );
        calc_chart.fields.push("Fld3".into());
        let mut plan = base_plan(
            "PlanA",
            ObjectKind::ExchangePlan,
            "Node4",
            vec![("Flag", typed("Fld4", "L"))],
        );
        plan.fields.push("Fld4".into());
        let mut filter = base_plan(
            "FilterA",
            ObjectKind::FilterCriterion,
            "FC6",
            vec![("Flag", typed("Fld5", "L"))],
        );
        filter.fields.push("Fld5".into());
        let doc = DtObjectTable {
            object: "Doc".into(),
            kind: ObjectKind::Document,
            table: "Document7".into(),
            fields: ["ID", "Number", "Date_Time", "Posted", "Marked"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            field_widths: Vec::new(),
            id_field: "ID".into(),
            code_field: None,
            description_field: None,
            marked_field: Some("Marked".into()),
            number_field: Some("Number".into()),
            date_field: Some("Date_Time".into()),
            posted_field: Some("Posted".into()),
            period_field: None,
            attributes: Vec::new(),
            tabular: Vec::new(),
        };
        let seq = DtObjectTable {
            object: "SeqA".into(),
            kind: ObjectKind::Sequence,
            table: "Seq8".into(),
            fields: ["Period", "Recorder", "Fld8", "Fld9"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            field_widths: Vec::new(),
            id_field: String::new(),
            code_field: None,
            description_field: None,
            marked_field: None,
            number_field: None,
            date_field: None,
            posted_field: None,
            period_field: Some("Period".into()),
            attributes: vec![
                ("Org".into(), typed("Fld8", "S")),
                ("Val".into(), typed("Fld9", "N")),
            ],
            tabular: Vec::new(),
        };
        let calc_reg = DtObjectTable {
            object: "CalcReg".into(),
            kind: ObjectKind::CalculationRegister,
            table: "CRg9".into(),
            fields: [
                "Period",
                "Recorder",
                "LineNo",
                "Active",
                "CalcKind",
                "ActionPeriod",
                "APDateFrom",
                "APDateTill",
                "BPDateFrom",
                "BPDateTill",
                "Storno",
                "Fld11",
                "Fld12",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            field_widths: Vec::new(),
            id_field: String::new(),
            code_field: None,
            description_field: None,
            marked_field: None,
            number_field: None,
            date_field: None,
            posted_field: None,
            period_field: Some("Period".into()),
            attributes: vec![
                ("Org".into(), typed("Fld11", "S")),
                ("Amount".into(), typed("Fld12", "N")),
            ],
            tabular: Vec::new(),
        };
        let tables = vec![
            chart, char, calc_chart, plan, filter, doc, seq, calc_reg,
        ];
        let ticks = |day: i64| 719_162 + day;
        let dt_ticks = |day: i64| Some(DtValue::Num((ticks(day)) * 86_400 * 10_000));
        let rows = vec![
            vec![vec![
                Some(DtValue::Guid([0x11; 16])),
                Some(DtValue::Str("01".into())),
                Some(DtValue::Str("Main".into())),
                Some(DtValue::Num(0)),
                Some(DtValue::Num(1)),
            ]],
            vec![vec![
                Some(DtValue::Guid([0x22; 16])),
                Some(DtValue::Str("C1".into())),
                Some(DtValue::Str("Char".into())),
                Some(DtValue::Num(1)),
                Some(DtValue::Num(0)),
            ]],
            vec![vec![
                Some(DtValue::Guid([0x33; 16])),
                Some(DtValue::Str("K1".into())),
                Some(DtValue::Str("Kind".into())),
                Some(DtValue::Num(0)),
                Some(DtValue::Num(7)),
            ]],
            vec![vec![
                Some(DtValue::Guid([0x44; 16])),
                Some(DtValue::Str(String::new())),
                Some(DtValue::Str("Node".into())),
                Some(DtValue::Num(0)),
                Some(DtValue::Num(1)),
            ]],
            vec![vec![
                Some(DtValue::Guid([0x55; 16])),
                Some(DtValue::Str("F1".into())),
                Some(DtValue::Str("Filter".into())),
                Some(DtValue::Num(0)),
                Some(DtValue::Num(1)),
            ]],
            vec![vec![
                Some(DtValue::Guid([0x99; 16])),
                Some(DtValue::Str("0001".into())),
                dt_ticks(0),
                Some(DtValue::Num(1)),
                Some(DtValue::Num(0)),
            ]],
            vec![vec![
                dt_ticks(1),
                Some(DtValue::Guid([0x99; 16])),
                Some(DtValue::Str("OrgA".into())),
                Some(DtValue::Num(12)),
            ]],
            vec![vec![
                dt_ticks(2),
                Some(DtValue::Guid([0x99; 16])),
                Some(DtValue::Num(1)),
                Some(DtValue::Num(1)),
                Some(DtValue::Guid([0x77; 16])),
                dt_ticks(3),
                dt_ticks(4),
                dt_ticks(5),
                dt_ticks(6),
                dt_ticks(7),
                Some(DtValue::Num(1)),
                Some(DtValue::Str("OrgA".into())),
                Some(DtValue::Num(5)),
            ]],
        ];
        let mut ts_collected = HashMap::new();
        ts_collected.insert(
            (1usize, 0usize),
            vec![vec![
                Some(DtValue::Guid([0x22; 16])),
                Some(DtValue::Num(1)),
                Some(DtValue::Str("alpha".into())),
            ]],
        );
        let db = build_dt_db(&config, &tables, rows, &ts_collected).unwrap();
        let accounts = db.chart_of_account_items("ChartA");
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].code, "01");
        assert_eq!(accounts[0].attrs.get("Flag"), Some(&Value::Bool(true)));
        let chars = db.chart_of_characteristic_type_items("CharA");
        assert_eq!(chars.len(), 1);
        assert!(chars[0].marked);
        assert_eq!(
            chars[0].tabular_rows("Lines")[0].get("Note"),
            Some(&Value::String("alpha".into()))
        );
        let calc = db.chart_of_calculation_type_items("CalcChart");
        assert_eq!(calc[0].attrs.get("Num"), Some(&Value::Number(7.0)));
        let nodes = db.exchange_plan_items("PlanA");
        assert_eq!(nodes[0].code, format!("#{}", hex(&[0x44; 16])));
        assert_eq!(nodes[0].attrs.get("Flag"), Some(&Value::Bool(true)));
        assert_eq!(db.filter_criterion_items("FilterA")[0].code, "F1");

        let seq = db.sequence_boundaries("SeqA");
        assert_eq!(seq.len(), 1);
        assert_eq!(seq[0].recorder, Some(Ref::new("Doc", "0001")));
        assert_eq!(seq[0].dims.get("Org"), Some(&Value::String("OrgA".into())));
        assert_eq!(seq[0].resources.get("Val"), Some(&Value::Number(12.0)));

        let records = db.calculation_records("CalcReg");
        assert_eq!(records.len(), 1);
        let rec = &records[0];
        assert_eq!(rec.recorder, Some(Ref::new("Doc", "0001")));
        assert_eq!(rec.line_no, 1);
        assert!(rec.active);
        assert!(rec.storno);
        assert_eq!(
            rec.calc_kind,
            Value::Ref(Ref::new("CalcChart", &hex(&[0x77; 16])))
        );
        assert_eq!(rec.dims.get("Org"), Some(&Value::String("OrgA".into())));
        assert_eq!(rec.resources.get("Amount"), Some(&Value::Number(5.0)));
        assert!(rec.action_period.is_some());
        assert!(rec.base_period_till.is_some());
    }

    fn schema_type_full(code: &str, ref_table: &str) -> SchemaType {
        SchemaType {
            code: code.into(),
            size_raw: 0x8000_0000 | 9,
            length: 9,
            precision: 2,
            ref_table: ref_table.into(),
            ref_kind: 2,
        }
    }

    fn schema_field_with(name: &str, types: Vec<SchemaType>) -> SchemaField {
        SchemaField {
            name: name.into(),
            nullable: true,
            types,
            default_value: String::new(),
            extra: 0,
        }
    }

    #[test]
    fn db_schema_encodes_to_dt_and_parses_back() {
        let schema = DbSchema {
            version: 1,
            tables: vec![
                SchemaTable {
                    name: "Reference53".into(),
                    kind: "N".into(),
                    id: 53,
                    owner: String::new(),
                    fields: vec![
                        schema_field_with("ID", vec![schema_type_full("R", "Reference53")]),
                        SchemaField {
                            name: "Code".into(),
                            nullable: false,
                            types: vec![SchemaType {
                                code: "S".into(),
                                size_raw: 0x8000_0009,
                                length: 9,
                                precision: 0,
                                ref_table: String::new(),
                                ref_kind: 0,
                            }],
                            default_value: "\"\"".into(),
                            extra: 0,
                        },
                        schema_field_with(
                            "Union",
                            vec![
                                schema_type_full("E", ""),
                                schema_type_full("L", ""),
                                schema_type_full("N", ""),
                            ],
                        ),
                    ],
                    sub_tables: vec![SchemaTable {
                        name: "VT57".into(),
                        kind: "I".into(),
                        id: 0,
                        owner: "Reference53".into(),
                        fields: vec![
                            schema_field_with("LineNo58", vec![schema_type_full("N", "")]),
                            schema_field_with("ID", vec![schema_type_full("R", "Reference53")]),
                        ],
                        sub_tables: Vec::new(),
                        indexes: Vec::new(),
                        category: "I".into(),
                        flags: 1,
                    }],
                    indexes: vec![SchemaIndex {
                        name: "IX_Reference53_Code".into(),
                        unique: true,
                        fields: vec!["Code".into()],
                    }],
                    category: "R".into(),
                    flags: 1,
                },
                SchemaTable {
                    name: "Document56".into(),
                    kind: "N".into(),
                    id: 56,
                    owner: String::new(),
                    fields: vec![schema_field_with(
                        "ID",
                        vec![schema_type_full("R", "Document56")],
                    )],
                    sub_tables: Vec::new(),
                    indexes: Vec::new(),
                    category: "R".into(),
                    flags: 1,
                },
            ],
        };
        let encoded = db_schema_to_dt(&schema);
        let DtValue::List(top) = &encoded else {
            panic!("DBSchema must be a list");
        };
        assert_eq!(top[0], DtValue::Num(1));
        let DtValue::List(body) = &top[1] else {
            panic!("DBSchema table list must be a list");
        };
        assert_eq!(body[0], DtValue::Num(2));
        let DtValue::List(table0) = &body[1] else {
            panic!("schema table must be a list");
        };
        assert_eq!(table0[0], DtValue::Str("Reference53".into()));
        assert_eq!(table0[1], DtValue::Num(b'N' as i64));
        assert_eq!(table0[2], DtValue::Num(53));
        // Absent owner is numeric zero, not an empty string.
        assert_eq!(table0[3], DtValue::Num(0));
        assert_eq!(table0[7], DtValue::Num(1));
        assert_eq!(table0[8], DtValue::Num(b'R' as i64));
        let DtValue::List(fields) = &table0[4] else {
            panic!("fields list");
        };
        assert_eq!(fields[0], DtValue::Num(3));
        let DtValue::List(field0) = &fields[1] else {
            panic!("field list");
        };
        assert_eq!(field0[0], DtValue::Str("ID".into()));
        assert_eq!(field0[1], DtValue::Num(1));
        let DtValue::List(types) = &field0[2] else {
            panic!("types list");
        };
        let DtValue::List(type0) = &types[1] else {
            panic!("type list");
        };
        assert_eq!(type0[0], DtValue::Num(b'R' as i64));
        assert_eq!(type0[1], DtValue::Num(0x8000_0009));
        assert_eq!(type0[2], DtValue::Num(2));
        assert_eq!(type0[3], DtValue::Str("Reference53".into()));
        assert_eq!(type0[4], DtValue::Num(2));
        let DtValue::List(field1) = &fields[2] else {
            panic!("field 1 list");
        };
        assert_eq!(field1[1], DtValue::Num(0));
        assert_eq!(field1[3], DtValue::Str("\"\"".into()));
        let DtValue::List(indexes) = &table0[6] else {
            panic!("indexes list");
        };
        let DtValue::List(index0) = &indexes[1] else {
            panic!("index list");
        };
        assert_eq!(index0[0], DtValue::Str("IX_Reference53_Code".into()));
        assert_eq!(index0[1], DtValue::Num(1));
        assert_eq!(
            index0[2],
            DtValue::List(vec![DtValue::Num(1), DtValue::Str("Code".into())])
        );

        let parsed = crate::meta::loader::db_schema_from_dt(&encoded).expect("parse DBSchema");
        assert_eq!(parsed, schema);
    }

    #[test]
    fn raw_tables_convert_to_dt_rows_and_roundtrip() {
        let composite = schema_field_with(
            "Union",
            vec![
                schema_type_full("E", ""),
                schema_type_full("L", ""),
                schema_type_full("N", ""),
            ],
        );
        let fields = vec![
            schema_field_with("ID", vec![schema_type_full("R", "Reference53")]),
            schema_field_with("Code", vec![schema_type_full("S", "")]),
            SchemaField {
                name: "Amount".into(),
                nullable: true,
                types: vec![SchemaType {
                    code: "N".into(),
                    size_raw: 11,
                    length: 11,
                    precision: 2,
                    ref_table: String::new(),
                    ref_kind: 0,
                }],
                default_value: String::new(),
                extra: 0,
            },
            schema_field_with("Flag", vec![schema_type_full("L", "")]),
            schema_field_with("Date", vec![schema_type_full("T", "")]),
            schema_field_with("Blob", vec![schema_type_full("B", "")]),
            schema_field_with("Ref", vec![schema_type_full("R", "Reference53")]),
            composite.clone(),
        ];
        let table_schema = SchemaTable {
            name: "Reference53".into(),
            kind: "N".into(),
            id: 53,
            owner: String::new(),
            fields: fields.clone(),
            sub_tables: vec![SchemaTable {
                name: "VT57".into(),
                kind: "I".into(),
                id: 0,
                owner: "Reference53".into(),
                fields: vec![
                    schema_field_with("LineNo58", vec![schema_type_full("N", "")]),
                    schema_field_with("ID", vec![schema_type_full("R", "Reference53")]),
                ],
                sub_tables: Vec::new(),
                indexes: Vec::new(),
                category: "I".into(),
                flags: 1,
            }],
            indexes: Vec::new(),
            category: "R".into(),
            flags: 1,
        };
        let schema = DbSchema {
            version: 0,
            tables: vec![table_schema.clone()],
        };
        let mut store = RawTableStore::new();
        let mut table = crate::core::raw_store::RawTable::from_schema(&table_schema);
        table.rows.push(vec![
            RawValue::Ref(Box::new(crate::core::raw_store::RawRef {
                table: "Reference53".into(),
                id: vec![0x11; 16],
            })),
            RawValue::String("001".into()),
            RawValue::Number(42.0),
            RawValue::Bool(true),
            RawValue::Date("15.12.2026 13:19:13".into()),
            RawValue::Bytes(vec![1, 2, 3].into()),
            RawValue::Ref(Box::new(crate::core::raw_store::RawRef {
                table: "Reference53".into(),
                id: Vec::new(),
            })),
            RawValue::List(
                vec![
                    RawValue::Number(3.0),
                    RawValue::Number(0.0),
                    RawValue::Number(9.0),
                ]
                .into(),
            ),
        ]);
        table.rows.push(vec![
            RawValue::Ref(Box::new(crate::core::raw_store::RawRef {
                table: "Reference53".into(),
                id: vec![0x33; 16],
            })),
            RawValue::String("".into()),
            RawValue::Number(12.5),
            RawValue::Bool(false),
            RawValue::Date("01.01.0001 00:00:00".into()),
            RawValue::Bytes(Vec::new().into()),
            RawValue::Ref(Box::new(crate::core::raw_store::RawRef {
                table: "Reference53".into(),
                id: vec![0x44; 16],
            })),
            RawValue::Number(7.0),
        ]);
        store.insert(table);
        let mut sub = crate::core::raw_store::RawTable::from_schema(&table_schema.sub_tables[0]);
        sub.prefixes.push(vec![RawValue::Ref(Box::new(
            crate::core::raw_store::RawRef {
                table: "Reference53".into(),
                id: vec![0x11; 16],
            },
        ))]);
        sub.rows
            .push(vec![RawValue::Number(1.0), RawValue::Number(0.0)]);
        store.insert(sub);

        let dt_tables = raw_tables_to_dt_tables(&schema, &store);
        assert_eq!(dt_tables.len(), 2);
        assert_eq!(dt_tables[0].len(), 2);
        assert_eq!(dt_tables[1].len(), 1);
        let ticks = date_to_ticks("15.12.2026 13:19:13").unwrap();
        assert_eq!(
            dt_tables[0][0],
            vec![
                Some(DtValue::Guid([0x11; 16])),
                Some(DtValue::Str("001".into())),
                Some(DtValue::Num(42)),
                Some(DtValue::Num(1)),
                Some(DtValue::Num(ticks)),
                Some(DtValue::Bin(vec![1, 2, 3])),
                Some(DtValue::Num(0)),
                Some(DtValue::Num(3)),
                Some(DtValue::Num(0)),
                Some(DtValue::Num(9)),
            ]
        );
        assert_eq!(
            dt_tables[0][1],
            vec![
                Some(DtValue::Guid([0x33; 16])),
                Some(DtValue::Str(String::new())),
                Some(DtValue::Str("12.50".into())),
                Some(DtValue::Num(0)),
                Some(DtValue::Num(0)),
                Some(DtValue::Bin(Vec::new())),
                Some(DtValue::Guid([0x44; 16])),
                Some(DtValue::Num(7)),
                None,
                None,
            ]
        );
        assert_eq!(
            dt_tables[1][0],
            vec![
                Some(DtValue::Guid([0x11; 16])),
                Some(DtValue::Num(1)),
                Some(DtValue::Num(0)),
            ]
        );

        let mut document = DtDocument::new();
        document.set_database(db_schema_to_dt(&schema), dt_tables.clone());
        let dump = document.to_bytes();
        let sections = DtReader::new(dump.as_slice())
            .unwrap()
            .read_folders_with_schema(&[])
            .expect("read schema from exported DT");
        let schema_after = crate::meta::loader::db_schema_from_dt(
            sections.database_schema.as_ref().expect("DBSchema"),
        )
        .expect("parse exported DBSchema");
        assert_eq!(schema_after, schema);
        let mut read_rows: Vec<DtTable> = vec![Vec::new(); 2];
        let names = DtReader::new(dump.as_slice())
            .unwrap()
            .read_database(|index, row| {
                read_rows[index].push(row);
                Ok(())
            })
            .expect("read exported database");
        // `read_database` names only the top-level schema tables; sub-tables
        // are visited as extra flattened slots (index 1 is `VT57` here).
        assert_eq!(names, vec!["Reference53".to_string()]);
        assert_eq!(read_rows, dt_tables);
    }

    #[test]
    fn exports_infobaseclone_cd1_to_dt_and_reads_it_back() {
        let real = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !real.exists() {
            return;
        }
        // Work on a temporary copy; the original base is only read by `copy`.
        let dir = std::env::temp_dir().join(format!(
            "remove1c-dt-export-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let source_path = dir.join("source.1CD");
        let dt_path = dir.join("export.dt");
        let outcome: Result<(), String> = (|| {
            std::fs::copy(real, &source_path).map_err(|e| format!("copy base: {}", e))?;
            let file = Cd1File::open(&source_path).map_err(|e| e.to_string())?;
            let schema_text = crate::meta::loader::load_dbschema(&file)?;
            let schema = crate::meta::loader::parse_db_schema(&schema_text)?;
            let raw_before = crate::core::raw_store::raw_tables_from_cd1(&file, &schema);
            let (config_before, db_before) =
                crate::core::persist::load_from_cd1(&file).map_err(|e| e.to_string())?;
            let config_entries = crate::meta::loader::load_config_entries(&file)?;
            let params_expected = file
                .table("PARAMS")
                .map(|table| {
                    file.table_rows(table)
                        .map(|rows| rows.iter().filter(|row| !row.is_empty()).count())
                        .unwrap_or(0)
                })
                .unwrap_or(0);

            let document = dt_document_from_cd1(&file)?;
            let config_folder = document
                .folders
                .iter()
                .find(|folder| folder.name == "Config")
                .map(|folder| folder.entries.len())
                .unwrap_or(0);
            let params_folder = document
                .folders
                .iter()
                .find(|folder| folder.name == "Params")
                .map(|folder| folder.entries.len())
                .unwrap_or(0);
            assert_eq!(config_folder, config_entries.len());
            assert_eq!(params_folder, params_expected);
            document.write_file(&dt_path)?;
            let bytes = std::fs::read(&dt_path).map_err(|e| e.to_string())?;
            assert_eq!(&bytes[..9], b"1CIBDmpF3");

            // Folders and DBSchema round-trip exactly through DtReader.
            let sections = DtReader::new(bytes.as_slice())
                .map_err(|e| e)?
                .read_folders_with_schema(&["Config", "Params"])?;
            assert_eq!(sections.folders["Config"], config_entries);
            assert_eq!(sections.folders["Params"].len(), params_expected);
            assert_eq!(sections.database_schema, Some(db_schema_to_dt(&schema)));
            let schema_after = crate::meta::loader::db_schema_from_dt(
                sections.database_schema.as_ref().expect("DBSchema"),
            )?;
            assert_eq!(schema_after, schema);

            // Configuration read from the exported `.dt`.
            let config_from_dt = crate::meta::loader::load_configuration_from_dt(bytes.as_slice())?;
            assert_eq!(config_from_dt.objects.len(), config_before.objects.len());
            let object_keys = |config: &Configuration| -> Vec<(String, String)> {
                config
                    .objects
                    .iter()
                    .map(|object| (object.name.clone(), format!("{:?}", object.kind)))
                    .collect()
            };
            assert_eq!(object_keys(&config_from_dt), object_keys(&config_before));
            // Both `.dt` loaders expose the same metadata type-GUID map as the
            // 1CD CF loader, so form layout `#guid` hints resolve identically.
            assert_eq!(
                config_from_dt.form_type_guids(),
                config_before.form_type_guids()
            );

            // Full database read from the exported `.dt`.
            let mut cursor = std::io::Cursor::new(&bytes);
            let (config_loaded, db_after, tables_after) =
                crate::meta::loader::load_dt_database(&mut cursor)?;
            let plans = crate::meta::loader::load_dt_plans(&mut std::io::Cursor::new(&bytes))?;
            assert_eq!(plans.config.form_type_guids(), config_before.form_type_guids());
            assert_eq!(plans.schema, schema);
            assert_eq!(plans.config.objects.len(), config_before.objects.len());
            assert_eq!(tables_after.len(), plans.tables.len());

            let raw_after = db_after.raw_tables();
            assert_eq!(raw_after.len(), raw_before.len());
            assert_eq!(raw_after.total_rows(), raw_before.total_rows());
            assert_eq!(raw_after.total_cells(), raw_before.total_cells());
            let table_counts = |store: &RawTableStore| -> Vec<(String, usize)> {
                store
                    .iter()
                    .map(|(name, table)| (name.clone(), table.row_count()))
                    .collect()
            };
            assert_eq!(table_counts(raw_after), table_counts(&raw_before));

            let summarize = |config: &Configuration, db: &crate::core::Db| -> BTreeMap<String, usize> {
                let mut out = BTreeMap::new();
                out.insert("objects".to_string(), config.objects.len());
                for object in &config.objects {
                    match object.kind {
                        ObjectKind::Catalog => {
                            let items = db.catalog_items(&object.name);
                            out.insert(format!("catalog:{}", object.name), items.len());
                            out.insert(
                                format!("catalog_tabular:{}", object.name),
                                items
                                    .iter()
                                    .map(|item| item.tabular.values().map(Vec::len).sum::<usize>())
                                    .sum(),
                            );
                        }
                        ObjectKind::Document => {
                            let docs = db.documents(&object.name);
                            out.insert(format!("document:{}", object.name), docs.len());
                            out.insert(
                                format!("document_tabular:{}", object.name),
                                docs.iter()
                                    .map(|doc| doc.tabular.values().map(Vec::len).sum::<usize>())
                                    .sum(),
                            );
                        }
                        ObjectKind::InformationRegister => {
                            out.insert(
                                format!("inforeg:{}", object.name),
                                db.information_records(&object.name).len(),
                            );
                        }
                        ObjectKind::AccumulationRegister => {
                            out.insert(
                                format!("accumreg:{}", object.name),
                                db.register_movements(&object.name).len(),
                            );
                        }
                        _ => {}
                    }
                }
                let constants = db
                    .constants
                    .values()
                    .filter(|value| !matches!(value, Value::Undefined))
                    .count();
                out.insert("constants".to_string(), constants);
                out.insert(
                    "enumeration_values".to_string(),
                    db.enumerations.values().map(Vec::len).sum(),
                );
                let object_rows: usize = db.object_rows.values().map(Vec::len).sum();
                out.insert("object_rows".to_string(), object_rows);
                out
            };
            assert_eq!(
                summarize(&config_loaded, &db_after),
                summarize(&config_before, &db_before)
            );
            assert!(tables_after
                .iter()
                .any(|plan| !db_after.catalog_items(&plan.object).is_empty()
                    || !db_after.documents(&plan.object).is_empty()));
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&dir);
        outcome.expect("InfoBaseClone DT export/readback");
    }

    #[test]
    fn dt_field_row_width_matches_real_union_layouts() {
        let field = |types: &[(&str, &str)]| {
            schema_field_with(
                "F",
                types
                    .iter()
                    .map(|(code, table)| schema_type_full(code, table))
                    .collect(),
            )
        };
        assert_eq!(dt_field_row_width(&field(&[("S", "")])), 1);
        assert_eq!(dt_field_row_width(&field(&[("R", "")])), 2);
        assert_eq!(dt_field_row_width(&field(&[("R", "Reference53")])), 1);
        // E is the union marker and takes no slot of its own.
        assert_eq!(dt_field_row_width(&field(&[("E", ""), ("R", "")])), 3);
        assert_eq!(dt_field_row_width(&field(&[("E", ""), ("L", ""), ("N", "")])), 3);
        assert_eq!(dt_field_row_width(&field(&[("E", ""), ("L", ""), ("S", "")])), 3);
        assert_eq!(
            dt_field_row_width(&field(&[("E", ""), ("S", ""), ("R", "Reference53")])),
            3
        );
        // Generic R takes two slots (table id + object id).
        assert_eq!(
            dt_field_row_width(&field(&[
                ("E", ""),
                ("L", ""),
                ("N", ""),
                ("T", ""),
                ("S", ""),
                ("R", "")
            ])),
            7
        );
        assert_eq!(
            dt_field_row_width(&field(&[
                ("E", ""),
                ("L", ""),
                ("N", ""),
                ("T", ""),
                ("S", ""),
                ("R", "Reference91")
            ])),
            6
        );
    }

    fn test_decode_context<'a>(
        ref_maps: &'a HashMap<String, HashMap<Vec<u8>, Ref>>,
        ref_by_id: &'a HashMap<Vec<u8>, Ref>,
        table_objects: &'a HashMap<String, String>,
        table_id_objects: &'a HashMap<u32, String>,
    ) -> DecodeContext<'a> {
        DecodeContext {
            ref_maps,
            ref_by_id,
            table_objects,
            table_id_objects,
        }
    }

    #[test]
    fn decodes_composite_union_values_from_real_layout() {
        let item_id = [0x11u8; 16];
        let item_ref = Ref::new("Товары", "001");
        let mut map = HashMap::new();
        map.insert(item_id.to_vec(), item_ref.clone());
        let mut ref_maps = HashMap::new();
        ref_maps.insert("Reference53".to_string(), map.clone());
        let mut ref_by_id = HashMap::new();
        ref_by_id.insert(item_id.to_vec(), item_ref.clone());
        let mut table_objects = HashMap::new();
        table_objects.insert("reference53".to_string(), "Товары".to_string());
        let mut table_id_objects = HashMap::new();
        table_id_objects.insert(53u32, "Товары".to_string());
        let ctx = test_decode_context(
            &ref_maps,
            &ref_by_id,
            &table_objects,
            &table_id_objects,
        );
        let union = schema_field_with(
            "Union",
            vec![
                schema_type_full("E", ""),
                schema_type_full("L", ""),
                schema_type_full("N", ""),
                schema_type_full("T", ""),
                schema_type_full("S", ""),
                schema_type_full("R", ""),
            ],
        );
        let ticks = 719_162 * 86_400 * 10_000i64;
        let z = || Some(DtValue::Num(0));
        assert_eq!(
            decode_schema_field_parts(&union, &[Some(DtValue::Num(1)), z(), z(), z(), z(), z(), z()], &ctx),
            Value::Undefined
        );
        assert_eq!(
            decode_schema_field_parts(
                &union,
                &[Some(DtValue::Num(2)), Some(DtValue::Num(1)), z(), z(), z(), z(), z()],
                &ctx
            ),
            Value::Bool(true)
        );
        assert_eq!(
            decode_schema_field_parts(
                &union,
                &[Some(DtValue::Num(3)), z(), Some(DtValue::Num(60)), z(), z(), z(), z()],
                &ctx
            ),
            Value::Number(60.0)
        );
        assert_eq!(
            decode_schema_field_parts(
                &union,
                &[Some(DtValue::Num(4)), z(), z(), Some(DtValue::Num(ticks)), z(), z(), z()],
                &ctx
            ),
            Value::Date("01.01.1970 00:00:00".into())
        );
        assert_eq!(
            decode_schema_field_parts(
                &union,
                &[
                    Some(DtValue::Num(5)),
                    z(),
                    z(),
                    z(),
                    Some(DtValue::Bin(b"abc".to_vec())),
                    z(),
                    z()
                ],
                &ctx
            ),
            Value::String("abc".into())
        );
        assert_eq!(
            decode_schema_field_parts(
                &union,
                &[
                    Some(DtValue::Num(8)),
                    z(),
                    z(),
                    z(),
                    z(),
                    Some(DtValue::Num(53)),
                    Some(DtValue::Guid(item_id))
                ],
                &ctx
            ),
            Value::Ref(item_ref.clone())
        );
        assert_eq!(
            decode_schema_field_parts(
                &union,
                &[None, None, None, None, None, None, None],
                &ctx
            ),
            Value::Null
        );

        let explicit = schema_field_with(
            "Ref",
            vec![
                schema_type_full("E", ""),
                schema_type_full("S", ""),
                schema_type_full("R", "Reference53"),
            ],
        );
        assert_eq!(
            decode_schema_field_parts(
                &explicit,
                &[Some(DtValue::Num(8)), Some(DtValue::Num(0)), Some(DtValue::Guid(item_id))],
                &ctx
            ),
            Value::Ref(item_ref.clone())
        );
        let numeric = schema_field_with(
            "Num",
            vec![schema_type_full("E", ""), schema_type_full("L", ""), schema_type_full("N", "")],
        );
        assert_eq!(
            decode_schema_field_parts(
                &numeric,
                &[Some(DtValue::Num(3)), Some(DtValue::Num(0)), Some(DtValue::Num(42))],
                &ctx
            ),
            Value::Number(42.0)
        );

        let generic = schema_field_with("Recorder", vec![schema_type_full("R", "")]);
        assert_eq!(dt_field_row_width(&generic), 2);
        assert_eq!(
            decode_schema_field_parts(
                &generic,
                &[Some(DtValue::Num(53)), Some(DtValue::Guid(item_id))],
                &ctx
            ),
            Value::Ref(item_ref)
        );
        let explicit_single =
            schema_field_with("Ref", vec![schema_type_full("R", "Reference53")]);
        assert_eq!(
            decode_schema_field_parts(&explicit_single, &[Some(DtValue::Guid(item_id))], &ctx),
            Value::Ref(Ref::new("Товары", "001"))
        );
    }

    fn meta_object(
        name: &str,
        kind: ObjectKind,
        attributes: Vec<Attribute>,
    ) -> MetadataObject {
        MetadataObject {
            name: name.into(),
            synonym: name.into(),
            kind,
            attributes,
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        }
    }

    fn empty_configuration(objects: Vec<MetadataObject>) -> Configuration {
        Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1".into(),
            object_tables: Vec::new(),
            objects,
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        }
    }

    #[test]
    fn numeric_and_duplicate_catalog_codes_are_preserved() {
        let config = empty_configuration(vec![meta_object(
            "Товары",
            ObjectKind::Catalog,
            Vec::new(),
        )]);
        let tables = vec![DtObjectTable {
            object: "Товары".into(),
            kind: ObjectKind::Catalog,
            table: "Reference53".into(),
            fields: ["ID", "Code", "Description", "Marked"]
                .iter()
                .map(|f| f.to_string())
                .collect(),
            field_widths: Vec::new(),
            id_field: "ID".into(),
            code_field: Some("Code".into()),
            description_field: Some("Description".into()),
            marked_field: Some("Marked".into()),
            number_field: None,
            date_field: None,
            posted_field: None,
            period_field: None,
            attributes: Vec::new(),
            tabular: Vec::new(),
        }];
        let rows = vec![
            vec![
                Some(DtValue::Guid([1u8; 16])),
                Some(DtValue::Num(22)),
                Some(DtValue::Str("Первый".into())),
                Some(DtValue::Num(0)),
            ],
            vec![
                Some(DtValue::Guid([2u8; 16])),
                Some(DtValue::Num(22)),
                Some(DtValue::Str("Второй".into())),
                Some(DtValue::Num(0)),
            ],
        ];
        let db = build_dt_db(&config, &tables, vec![rows], &HashMap::new()).unwrap();
        let items = db.catalog_items("Товары");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].code, "22");
        assert_eq!(items[0].description, "Первый");
        assert_eq!(items[1].code, "22#2");
        assert_eq!(items[1].description, "Второй");
    }

    #[test]
    fn accumulation_recorder_uses_generic_width_and_record_kind_offset() {
        let config = empty_configuration(vec![
            meta_object("Заказ", ObjectKind::Document, Vec::new()),
            meta_object(
                "Остатки",
                ObjectKind::AccumulationRegister,
                vec![Attribute {
                    name: "Количество".into(),
                    synonym: "Количество".into(),
                    ty: TypeDef::Number {
                        length: 10,
                        precision: 2,
                    },
                    required: false,
                    role: AttributeRole::Attribute,
                }],
            ),
        ]);
        let doc_id = [7u8; 16];
        let ticks = 719_162 * 86_400 * 10_000i64;
        let tables = vec![
            DtObjectTable {
                object: "Заказ".into(),
                kind: ObjectKind::Document,
                table: "Document412".into(),
                fields: ["ID", "Number", "Date_Time", "Posted", "Marked"]
                    .iter()
                    .map(|f| f.to_string())
                    .collect(),
                field_widths: Vec::new(),
                id_field: "ID".into(),
                code_field: None,
                description_field: None,
                marked_field: Some("Marked".into()),
                number_field: Some("Number".into()),
                date_field: Some("Date_Time".into()),
                posted_field: Some("Posted".into()),
                period_field: None,
                attributes: Vec::new(),
                tabular: Vec::new(),
            },
            DtObjectTable {
                object: "Остатки".into(),
                kind: ObjectKind::AccumulationRegister,
                table: "AccRg900".into(),
                fields: ["Period", "Recorder", "LineNo", "Active", "RecordKind", "Fld2"]
                    .iter()
                    .map(|f| f.to_string())
                    .collect(),
                field_widths: vec![1, 2, 1, 1, 1, 1],
                id_field: String::new(),
                code_field: None,
                description_field: None,
                marked_field: None,
                number_field: None,
                date_field: None,
                posted_field: None,
                period_field: None,
                attributes: vec![("Количество".into(), schema_field("Fld2"))],
                tabular: Vec::new(),
            },
        ];
        let doc_rows = vec![vec![
            Some(DtValue::Guid(doc_id)),
            Some(DtValue::Str("0001".into())),
            Some(DtValue::Num(ticks)),
            Some(DtValue::Num(1)),
            Some(DtValue::Num(0)),
        ]];
        let reg_rows = vec![vec![
            Some(DtValue::Num(ticks)),
            Some(DtValue::Num(412)),
            Some(DtValue::Guid(doc_id)),
            Some(DtValue::Num(1)),
            Some(DtValue::Num(1)),
            Some(DtValue::Num(1)),
            Some(DtValue::Num(5)),
        ]];
        let db = build_dt_db(&config, &tables, vec![doc_rows, reg_rows], &HashMap::new())
            .unwrap();
        let movements = db.register_movements("Остатки");
        assert_eq!(movements.len(), 1);
        assert_eq!(movements[0].registrar, Ref::new("Заказ", "0001"));
        assert_eq!(movements[0].record_kind, 1.0);
        assert_eq!(movements[0].resources.get("Количество"), Some(&5.0));
    }

    #[test]
    fn tabular_row_with_composite_attribute_attaches_aligned() {
        let config = empty_configuration(vec![meta_object(
            "Товары",
            ObjectKind::Catalog,
            Vec::new(),
        )]);
        let composite = schema_field_with(
            "Fld2",
            vec![
                schema_type_full("E", ""),
                schema_type_full("S", ""),
                schema_type_full("R", "Reference53"),
            ],
        );
        let tables = vec![DtObjectTable {
            object: "Товары".into(),
            kind: ObjectKind::Catalog,
            table: "Reference53".into(),
            fields: ["ID", "Code", "Description", "Marked"]
                .iter()
                .map(|f| f.to_string())
                .collect(),
            field_widths: Vec::new(),
            id_field: "ID".into(),
            code_field: Some("Code".into()),
            description_field: Some("Description".into()),
            marked_field: Some("Marked".into()),
            number_field: None,
            date_field: None,
            posted_field: None,
            period_field: None,
            attributes: Vec::new(),
            tabular: vec![DtTabularTable {
                section: "Строки".into(),
                table: "VT90".into(),
                fields: ["LineNo1", "Fld2", "Fld3"]
                    .iter()
                    .map(|f| f.to_string())
                    .collect(),
                field_widths: vec![1, 3, 1],
                line_no_field: "LineNo1".into(),
                parent_field: None,
                attributes: vec![
                    ("Данные".into(), composite),
                    ("Остаток".into(), schema_field("Fld3")),
                ],
            }],
        }];
        let item_id = [5u8; 16];
        let item_rows = vec![vec![
            Some(DtValue::Guid(item_id)),
            Some(DtValue::Str("001".into())),
            Some(DtValue::Str("Товар".into())),
            Some(DtValue::Num(0)),
        ]];
        let mut ts_rows = HashMap::new();
        ts_rows.insert(
            (0usize, 0usize),
            vec![vec![
                Some(DtValue::Guid(item_id)),
                Some(DtValue::Num(9)),
                Some(DtValue::Num(1)),
                Some(DtValue::Num(5)),
                Some(DtValue::Bin(b"abc".to_vec())),
                Some(DtValue::Num(0)),
                Some(DtValue::Num(7)),
            ]],
        );
        let db = build_dt_db(&config, &tables, vec![item_rows], &ts_rows).unwrap();
        let item = db.catalog_item("Товары", "001").unwrap();
        let rows = item.tabular_rows("Строки");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("Данные"), Some(&Value::String("abc".into())));
        assert_eq!(rows[0].get("Остаток"), Some(&Value::Number(7.0)));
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

    #[test]
    fn real_config_dt_typed_loads_are_gated() {
        if std::env::var("REMOVE1C_REAL_BASE_TEST").ok().as_deref() != Some("1") {
            return;
        }
        let root = std::path::Path::new(r"C:\Users\victor\Desktop\Projects\1c\configs");
        if !root.is_dir() {
            return;
        }
        let cases: &[(&str, usize, usize, usize, usize, usize, usize, usize, usize, usize)] = &[
            // file, objects, tables, catalogs, documents, doc_ts, infos, movements, periods, calc
            ("UATProf_2.2.31.1_new_unlock.dt", 2212, 1803, 6552, 0, 0, 20408, 0, 9, 0),
            ("HRM_3_1_40_24_demo.dt", 3346, 2873, 20505, 844, 34741, 234598, 102133, 3615, 4046),
            ("Enterprise_1_3_290_1_new.dt", 3738, 2575, 28841, 5, 329, 99477, 0, 910, 0),
        ];
        for (file, objects, tables_len, catalogs, docs, doc_ts, infos, movements, periods, calc) in
            cases
        {
            let Some(path) = find_real_config(root, file) else {
                continue;
            };
            let mut source = std::fs::File::open(&path).unwrap();
            let (config, db, tables) =
                crate::meta::loader::load_dt_database(&mut source).unwrap();
            assert_eq!(config.objects.len(), *objects, "{}", file);
            assert_eq!(tables.len(), *tables_len, "{}", file);
            let catalog_items: usize = db.catalogs.values().map(Vec::len).sum();
            assert_eq!(catalog_items, *catalogs, "{}", file);
            let documents: usize = db.documents.values().map(Vec::len).sum();
            assert_eq!(documents, *docs, "{}", file);
            let document_ts: usize = db
                .documents
                .values()
                .flat_map(|docs| docs.iter())
                .map(|doc| doc.tabular.values().map(Vec::len).sum::<usize>())
                .sum();
            assert_eq!(document_ts, *doc_ts, "{}", file);
            let info_total: usize = db.information_registers.values().map(Vec::len).sum();
            assert_eq!(info_total, *infos, "{}", file);
            let movement_total: usize = db.registers.values().map(Vec::len).sum();
            assert_eq!(movement_total, *movements, "{}", file);
            let period_total: usize = db
                .information_registers
                .values()
                .flat_map(|records| records.iter())
                .filter(|record| record.period.is_some())
                .count();
            assert_eq!(period_total, *periods, "{}", file);
            let calc_total: usize = db.calculation_registers.values().map(Vec::len).sum();
            assert_eq!(calc_total, *calc, "{}", file);
        }
    }
}
