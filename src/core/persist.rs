//! Persistence adapter: load `core::Db` from a `1Cv8.1CD` file.
//!
//! Physical table/column mapping is derived from the infobase metadata:
//! `meta::loader::load_configuration` reads CONFIG, `derive_physical_mapping`
//! combines CONFIG GUIDs, PARAMS `DBNames`/`.si` name mappings and `DBSCHEMA`
//! to locate catalog/document tables, built-in columns and tabular sections
//! (`VT<id>` subtables, `Fld<id>` columns matched by attribute GUID).

use super::db::{CatalogItem, Db, DbError, DocumentObject, InformationRecord, Movement, TabularRow};
use super::value::{Ref, Value};
use crate::meta::config_edit::ConfigBundle;
use crate::meta::loader::{
    derive_physical_mapping, load_config_object_guids, load_configuration, load_dbschema,
    load_params, parse_db_names, parse_db_schema, parse_name_mapping, AttributeColumnMapping,
    CatalogMapping, ConfigObjectGuid, DbNameEntry, DbSchema, DocumentMapping, MetaObjectMapping,
    ParamPayload, PhysicalMapping, SchemaField, SchemaTable, TabularSectionMapping,
};
use crate::meta::{
    Attribute, AttributeRole, Configuration, MetadataObject, ObjectKind, ObjectTableMapping,
    TypeDef,
};
use crate::storage::cd1::{FieldSpec, FieldType};
use crate::storage::{
    Cd1Error, Cd1File, Cd1Row, Cd1Table, Cd1Value, Cd1Writer, DateTime,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

fn storage_err(context: &str, e: Cd1Error) -> DbError {
    DbError::Storage(format!("{}: {}", context, e))
}

fn find_table<'a>(file: &'a Cd1File, name: &str) -> Result<&'a Cd1Table, DbError> {
    file.table(name)
        .ok_or_else(|| DbError::ObjectNotFound(format!("table {}", name)))
}

fn non_empty_rows(file: &Cd1File, table: &Cd1Table) -> Result<Vec<Cd1Row>, DbError> {
    let rows = file
        .table_rows(table)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    Ok(rows.into_iter().filter(|r| !r.is_empty()).collect())
}

fn read_field(
    file: &Cd1File,
    table: &Cd1Table,
    row: &Cd1Row,
    field: &str,
) -> Result<Cd1Value, DbError> {
    file.value(table, row, field).map_err(|e| {
        storage_err(&format!("table {} field {}", table.name, field), e)
    })
}

fn expect_text(v: &Cd1Value, what: &str) -> Result<String, DbError> {
    match v {
        Cd1Value::Text(s) => Ok(s.clone()),
        Cd1Value::Null => Ok(String::new()),
        other => Err(DbError::Storage(format!(
            "{}: expected text, got {:?}",
            what, other
        ))),
    }
}

/// Text value for codes/document numbers: real 1CD infobases sometimes store
/// `_NUMBER`/`_CODE` in a numeric physical column (e.g. `Number(2.0)`), so
/// numbers are formatted like 1C does when the DBSCHEMA type is numeric.
fn expect_text_or_number(v: &Cd1Value, what: &str) -> Result<String, DbError> {
    match v {
        Cd1Value::Number(n) => {
            if n.fract() == 0.0 && n.is_finite() && n.abs() < 1e15 {
                Ok(format!("{}", *n as i64))
            } else {
                Ok(format!("{}", n))
            }
        }
        other => expect_text(other, what),
    }
}

fn expect_bool(v: &Cd1Value, what: &str) -> Result<bool, DbError> {
    match v {
        Cd1Value::Bool(b) => Ok(*b),
        Cd1Value::Null => Ok(false),
        other => Err(DbError::Storage(format!(
            "{}: expected bool, got {:?}",
            what, other
        ))),
    }
}

fn expect_number(v: &Cd1Value, what: &str) -> Result<f64, DbError> {
    match v {
        Cd1Value::Number(n) => Ok(*n),
        Cd1Value::Null => Ok(0.0),
        other => Err(DbError::Storage(format!(
            "{}: expected number, got {:?}",
            what, other
        ))),
    }
}

fn expect_date(v: &Cd1Value, what: &str) -> Result<String, DbError> {
    match v {
        Cd1Value::DateTime(d) => Ok(d.to_string()),
        Cd1Value::Null => Ok(String::new()),
        other => Err(DbError::Storage(format!(
            "{}: expected date, got {:?}",
            what, other
        ))),
    }
}

fn expect_binary(v: &Cd1Value, what: &str) -> Result<Vec<u8>, DbError> {
    match v {
        Cd1Value::Binary(b) => Ok(b.clone()),
        other => Err(DbError::Storage(format!(
            "{}: expected binary, got {:?}",
            what, other
        ))),
    }
}

fn is_zero_ref(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| b == 0)
}

fn resolve_catalog_ref(
    idrref: &[u8],
    catalog_ids: &HashMap<Vec<u8>, String>,
    object: &str,
) -> Value {
    if is_zero_ref(idrref) {
        // An all-zero reference id is the empty reference of the target type
        // (1C query: `= Значение(...ПустаяСсылка)` is true, `ЕСТЬ NULL` false).
        return Value::Ref(Ref::new(object, ""));
    }
    match catalog_ids.get(idrref) {
        Some(code) => Value::Ref(Ref::new(object, code)),
        None => Value::Undefined,
    }
}

fn resolve_ref_value(
    idrref: &[u8],
    object: &str,
    ref_maps: &HashMap<String, HashMap<Vec<u8>, String>>,
) -> Value {
    ref_maps
        .get(&object.to_lowercase())
        .map(|map| resolve_catalog_ref(idrref, map, object))
        .unwrap_or(Value::Undefined)
}

fn read_typed_value(
    file: &Cd1File,
    table: &Cd1Table,
    row: &Cd1Row,
    column: &str,
    ty: &TypeDef,
    ref_maps: &HashMap<String, HashMap<Vec<u8>, String>>,
    any_refs: &HashMap<Vec<u8>, Value>,
    table_objects: &HashMap<u32, String>,
) -> Result<Value, DbError> {
    let raw = read_field(file, table, row, column)?;
    match ty {
        TypeDef::String { .. } => Ok(Value::String(expect_text(&raw, column)?)),
        TypeDef::Number { .. } => Ok(Value::Number(expect_number(&raw, column)?)),
        TypeDef::Date => Ok(Value::Date(expect_date(&raw, column)?)),
        TypeDef::Boolean => Ok(Value::Bool(expect_bool(&raw, column)?)),
        TypeDef::Ref { object } => {
            let bytes = match raw {
                Cd1Value::Binary(b) => b,
                // A raw NULL cell (as opposed to an empty reference) is SQL
                // NULL in the 1C query language: `ЕСТЬ NULL` is true and any
                // comparison yields NULL.
                Cd1Value::Null => return Ok(Value::Null),
                other => {
                    return Err(DbError::Storage(format!(
                        "{}: expected reference binary, got {:?}",
                        column, other
                    )))
                }
            };
            if is_zero_ref(&bytes) {
                return Ok(Value::Ref(Ref::new(object, "")));
            }
            Ok(resolve_ref_value(&bytes, object, ref_maps))
        }
        TypeDef::Any => Ok(match raw {
            Cd1Value::Null => Value::Null,
            Cd1Value::Text(s) => Value::String(s),
            Cd1Value::Number(n) => Value::Number(n),
            Cd1Value::Bool(b) => Value::Bool(b),
            Cd1Value::DateTime(d) => Value::Date(d.to_string()),
            Cd1Value::Binary(b) => {
                if is_zero_ref(&b) {
                    // Composite `Any` values store `_TYPE`/`_RTREF` next to
                    // `_RRREF`. A zero/Null type is an unset (SQL NULL) value;
                    // a non-zero type with a zero id is the empty reference of
                    // the type named by `_RTREF` (when that table is known).
                    if let Some(type_col) = composite_sibling(table, column, "_TYPE") {
                        let type_raw = read_field(file, table, row, &type_col)?;
                        let nonzero_type = matches!(
                            &type_raw,
                            Cd1Value::Binary(bytes) if bytes.iter().any(|&x| x != 0)
                        );
                        if !nonzero_type {
                            Value::Null
                        } else {
                            let table_id = composite_sibling(table, column, "_RTREF")
                                .and_then(|c| read_field(file, table, row, &c).ok())
                                .and_then(|v| match v {
                                    Cd1Value::Binary(bytes) if bytes.len() == 4 => {
                                        Some(u32::from_le_bytes([
                                            bytes[0], bytes[1], bytes[2], bytes[3],
                                        ]))
                                    }
                                    _ => None,
                                });
                            match table_id.and_then(|id| table_objects.get(&id)) {
                                Some(object) => Value::Ref(Ref::new(object, "")),
                                None => Value::Undefined,
                            }
                        }
                    } else {
                        any_refs.get(&b).cloned().unwrap_or(Value::Undefined)
                    }
                } else {
                    any_refs.get(&b).cloned().unwrap_or(Value::Undefined)
                }
            }
            _ => Value::Undefined,
        }),
    }
}

/// Next numeric counter after the largest parseable value (`1` if none).
fn next_counter_from_codes<'a>(codes: impl IntoIterator<Item = &'a str>) -> u64 {
    codes
        .into_iter()
        .filter_map(|s| s.trim().parse::<u64>().ok())
        .max()
        .map(|m| m + 1)
        .unwrap_or(1)
}

fn sort_lines(mut lines: Vec<(i64, TabularRow)>) -> Vec<TabularRow> {
    lines.sort_by_key(|(line_no, _)| *line_no);
    lines.into_iter().map(|(_, row)| row).collect()
}

/// Derives `Configuration.object_tables` for a `1Cv8.1CD` source from CONFIG
/// GUID descriptors, PARAMS `.si`/`DBNames` mappings and `DBSCHEMA`, using the
/// same algorithm as the `.dt` loader so 1C-name queries work on 1CD bases.
fn derive_cd1_object_tables(
    file: &Cd1File,
    config: &Configuration,
    schema: &DbSchema,
) -> Vec<ObjectTableMapping> {
    let params = load_params(file).unwrap_or_default();
    let mut name_mappings: Vec<MetaObjectMapping> = Vec::new();
    for param in &params {
        if !param.filename.to_ascii_lowercase().ends_with(".si") {
            continue;
        }
        if let ParamPayload::V8(value) = &param.payload {
            name_mappings.extend(parse_name_mapping(&param.filename, value));
        }
    }
    let db_names = params
        .iter()
        .find(|p| p.filename.eq_ignore_ascii_case("DBNames"))
        .and_then(|p| match &p.payload {
            ParamPayload::V8(value) => parse_db_names(value).ok(),
            _ => None,
        })
        .unwrap_or_default();
    let config_guids = load_config_object_guids(file).unwrap_or_default();
    crate::core::dt_load::derive_object_table_mappings(
        config,
        schema,
        &name_mappings,
        &db_names,
        &config_guids,
    )
}

/// Fills `config.object_tables` for a 1CD configuration when still empty.
fn fill_cd1_object_tables(file: &Cd1File, config: &mut Configuration) {
    if !config.object_tables.is_empty() {
        return;
    }
    if let Ok(text) = load_dbschema(file) {
        if let Ok(schema) = parse_db_schema(&text) {
            let tables = derive_cd1_object_tables(file, config, &schema);
            config.object_tables = tables;
        }
    }
}

/// Finds a 1CD physical table by raw mapping name (`Reference36_VT38`) with
/// or without the leading underscore used in physical table descriptions.
fn resolve_file_table<'a>(file: &'a Cd1File, name: &str) -> Option<&'a Cd1Table> {
    let trimmed = name.trim_start_matches('_');
    file.table(name)
        .or_else(|| file.table(trimmed))
        .or_else(|| file.table(&format!("_{}", trimmed)))
}

/// Resolves a logical/raw 1CD column name (`Fld43`, `LineNo39`, `ID`) to the
/// physical field name, covering reference (`RREF`), composite (`_RRREF`) and
/// plain columns.
fn resolve_raw_column(table: &Cd1Table, raw: &str) -> Option<String> {
    let upper = raw.trim_start_matches('_').to_ascii_uppercase();
    let candidates = [
        format!("_{}_RRREF", upper),
        format!("_{}RREF", upper),
        format!("_{}_RREF", upper),
        format!("_{}", upper),
        upper.clone(),
        raw.to_string(),
    ];
    for candidate in candidates {
        if let Some(field) = table
            .fields
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(&candidate))
        {
            return Some(field.name.clone());
        }
    }
    None
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Numeric table id from a physical 1CD table name (`Enum55` -> 55,
/// `_Reference77_VT79` -> 79); sub-table names are never passed here for
/// reference targets.
fn table_id_from_name(name: &str) -> Option<u32> {
    let trimmed = name.trim_start_matches('_');
    let digits: String = trimmed
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

/// Physical table id -> metadata object name, used to resolve an empty
/// composite reference (`_TYPE` set, `_RTREF` table id, zero `_RRREF`).
fn table_object_names(config: &Configuration) -> HashMap<u32, String> {
    let mut out = HashMap::new();
    for mapping in &config.object_tables {
        if let Some(id) = table_id_from_name(&mapping.table) {
            out.entry(id).or_insert_with(|| mapping.object.clone());
        }
    }
    out
}

/// Reads an enumeration's physical table (`Enum<N>`: `_IDRREF`, `_ENUMORDER`)
/// and pairs each raw id with the metadata value name in `_ENUMORDER` order.
/// Missing/invalid tables return `None`; unknown value names fall back to the
/// lowercase hex id (the same convention as the loader).
fn enumeration_values(
    file: &Cd1File,
    config: &Configuration,
    obj: &MetadataObject,
) -> Option<Vec<(String, Vec<u8>)>> {
    let mapping = config.object_table_of_kind(&obj.name, &ObjectKind::Enumeration)?;
    let table = resolve_file_table(file, &mapping.table)?;
    let id_col = table
        .fields
        .iter()
        .find(|f| {
            f.name.eq_ignore_ascii_case("_IDRREF") || f.name.eq_ignore_ascii_case("_ID")
        })
        .map(|f| f.name.clone())?;
    let order_col = table
        .fields
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case("_ENUMORDER"))
        .map(|f| f.name.clone())?;
    let rows = file.table_rows(table).ok()?;
    let mut items: Vec<(f64, Vec<u8>)> = Vec::new();
    for row in rows.iter().filter(|r| !r.is_empty()) {
        let Ok(Cd1Value::Binary(id)) = file.value(table, row, &id_col) else {
            continue;
        };
        let order = match file.value(table, row, &order_col) {
            Ok(Cd1Value::Number(n)) => n,
            _ => 0.0,
        };
        items.push((order, id));
    }
    items.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let names: Vec<String> = obj.attributes.iter().map(|a| a.name.clone()).collect();
    Some(
        items
            .into_iter()
            .enumerate()
            .map(|(index, (_, id))| {
                let key = names
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| hex_bytes(&id));
                (key, id)
            })
            .collect(),
    )
}

/// Rows of metadata objects that are mapped through `object_tables` but are
/// not catalogs/documents/enumerations/registers (charts of accounts,
/// characteristic types, calculation types, etc.): `(object, raw id, key)`.
/// The key uses the mapped code/number field (like the `.dt` loader); an empty
/// key falls back to `#<hex id>`.
fn mapped_object_rows(file: &Cd1File, config: &Configuration) -> Vec<(String, Vec<u8>, String)> {
    let mut out = Vec::new();
    for m in &config.object_tables {
        if matches!(
            m.kind,
            ObjectKind::Catalog
                | ObjectKind::Document
                | ObjectKind::Enumeration
                | ObjectKind::AccumulationRegister
                | ObjectKind::InformationRegister
                | ObjectKind::AccountingRegister
                | ObjectKind::CalculationRegister
        ) {
            continue;
        }
        let (Some(id_field), Some(key_field)) = (
            m.id_field.as_ref(),
            m.code_field.as_ref().or(m.number_field.as_ref()),
        ) else {
            continue;
        };
        let Some(table) = resolve_file_table(file, &m.table) else {
            continue;
        };
        let (Some(id_col), Some(key_col)) = (
            resolve_raw_column(table, id_field),
            resolve_raw_column(table, key_field),
        ) else {
            continue;
        };
        let Ok(rows) = file.table_rows(table) else {
            continue;
        };
        for row in rows.iter().filter(|r| !r.is_empty()) {
            let Ok(Cd1Value::Binary(id)) = file.value(table, row, &id_col) else {
                continue;
            };
            let key = match file.value(table, row, &key_col) {
                Ok(Cd1Value::Text(s)) => s,
                Ok(Cd1Value::Number(n)) => {
                    if n.fract() == 0.0 && n.is_finite() && n.abs() < 1e15 {
                        format!("{}", n as i64)
                    } else {
                        format!("{}", n)
                    }
                }
                Ok(Cd1Value::Null) => String::new(),
                _ => continue,
            };
            let key = if key.is_empty() {
                format!("#{}", hex_bytes(&id))
            } else {
                key
            };
            out.push((m.object.clone(), id, key));
        }
    }
    out
}

/// Finds a composite column's sibling (`<prefix>_TYPE`, `<prefix>_RTREF`) for
/// a column named `<prefix>_RRREF`.
fn composite_sibling(table: &Cd1Table, column: &str, suffix: &str) -> Option<String> {
    let upper = column.to_ascii_uppercase();
    let prefix = upper.strip_suffix("_RRREF")?;
    let candidate = format!("{}{}", prefix, suffix);
    table
        .fields
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(&candidate))
        .map(|f| f.name.clone())
}

fn load_with_mapping(
    file: &Cd1File,
    config: &Configuration,
    mapping: &PhysicalMapping,
) -> Result<Db, DbError> {
    let mut db = Db::new(config.clone());
    // Raw object table id bytes -> business key (catalog code / document number).
    let mut ref_maps: HashMap<String, HashMap<Vec<u8>, String>> = HashMap::new();
    // Reverse of the above: raw id bytes -> typed reference (register registrars).
    let mut ref_by_id: HashMap<Vec<u8>, Ref> = HashMap::new();
    // Any-typed 1CD fields keep only a binary id; this map resolves them to
    // the typed Value (enumeration/catalog/document reference) by raw id.
    let mut any_refs: HashMap<Vec<u8>, Value> = HashMap::new();

    let table_objects = table_object_names(config);

    // ---- Enumerations ------------------------------------------------------
    // 1CD keeps enumeration rows in `Enum<N>` (`_IDRREF`, `_ENUMORDER`).
    // Metadata value names live in the enumeration's attributes in order, so
    // the Nth row (by EnumOrder) becomes `Ref("<EnumName>", "<ValueName>")`.
    for obj in &config.objects {
        if obj.kind != ObjectKind::Enumeration {
            continue;
        }
        let Some(items) = enumeration_values(file, config, obj) else {
            continue;
        };
        let mut ids = HashMap::new();
        let mut values = Vec::new();
        for (key, id) in items {
            let enum_ref = Value::Ref(Ref::new(&obj.name, &key));
            any_refs.insert(id.clone(), enum_ref.clone());
            ids.insert(id, key);
            values.push(enum_ref);
        }
        if !ids.is_empty() {
            ref_maps.insert(obj.name.to_lowercase(), ids);
        }
        db.enumerations.insert(obj.name.clone(), values);
    }

    // ---- Other mapped objects (charts, external sources, ...) --------------
    // Mapped through `object_tables` with a code/number field, like catalogs
    // and documents, but not materialized as `Db` catalog/document entries.
    for (object, id, key) in mapped_object_rows(file, config) {
        any_refs.insert(id.clone(), Value::Ref(Ref::new(&object, &key)));
        ref_maps
            .entry(object.to_lowercase())
            .or_default()
            .insert(id, key);
    }

    // ---- Catalogs ----------------------------------------------------------
    for cat in &mapping.catalogs {
        let table = find_table(file, &cat.physical_table)?;
        let rows = non_empty_rows(file, table)?;
        let mut ids: HashMap<Vec<u8>, String> = HashMap::new();
        for row in &rows {
            let id = expect_binary(
                &read_field(file, table, row, &cat.id_column)?,
                &cat.id_column,
            )?;
            let code = expect_text_or_number(
                &read_field(file, table, row, &cat.code_column)?,
                &cat.code_column,
            )?;
            let description = expect_text(
                &read_field(file, table, row, &cat.description_column)?,
                &cat.description_column,
            )?;
            let marked = expect_bool(
                &read_field(file, table, row, &cat.marked_column)?,
                &cat.marked_column,
            )?;
            any_refs.insert(id.clone(), Value::Ref(Ref::new(&cat.object_name, &code)));
            let mut attrs = BTreeMap::new();
            for col in &cat.columns {
                let value = read_typed_value(
                    file,
                    table,
                    row,
                    &col.physical_column,
                    &col.ty,
                    &ref_maps,
                    &any_refs,
                    &table_objects,
                )?;
                attrs.insert(col.attribute_name.clone(), value);
            }
            db.create_catalog_item(&cat.object_name, &code, &description)?;
            if let Some(item) = db.catalog_item_mut(&cat.object_name, &code) {
                item.marked = marked;
                item.attrs = attrs;
            }
            ref_by_id.insert(id.clone(), Ref::new(&cat.object_name, &code));
            ids.insert(id, code);
        }
        ref_maps.insert(cat.object_name.to_lowercase(), ids);
        let next = next_counter_from_codes(
            db.catalog_items(&cat.object_name)
                .iter()
                .map(|i| i.code.as_str()),
        );
        db.set_next_catalog_code(&cat.object_name, next);
    }

    // ---- Documents (headers) ----------------------------------------------
    // Keyed by document object name (exact) -> raw table id -> number.
    let mut document_ids_by_name: HashMap<String, HashMap<Vec<u8>, String>> = HashMap::new();
    for doc_map in &mapping.documents {
        let table = find_table(file, &doc_map.physical_table)?;
        let rows = non_empty_rows(file, table)?;
        let mut ids: HashMap<Vec<u8>, String> = HashMap::new();
        let mut max_width = 0usize;
        for row in &rows {
            let id = expect_binary(
                &read_field(file, table, row, &doc_map.id_column)?,
                &doc_map.id_column,
            )?;
            let number = expect_text_or_number(
                &read_field(file, table, row, &doc_map.number_column)?,
                &doc_map.number_column,
            )?;
            let date = expect_date(
                &read_field(file, table, row, &doc_map.date_column)?,
                &doc_map.date_column,
            )?;
            let posted = expect_bool(
                &read_field(file, table, row, &doc_map.posted_column)?,
                &doc_map.posted_column,
            )?;
            let marked = expect_bool(
                &read_field(file, table, row, &doc_map.marked_column)?,
                &doc_map.marked_column,
            )?;
            max_width = max_width.max(number.chars().count());
            any_refs.insert(
                id.clone(),
                Value::Ref(Ref::new(&doc_map.object_name, &number)),
            );
            let mut attrs = BTreeMap::new();
            for col in &doc_map.columns {
                let value = read_typed_value(
                    file,
                    table,
                    row,
                    &col.physical_column,
                    &col.ty,
                    &ref_maps,
                    &any_refs,
                    &table_objects,
                )?;
                attrs.insert(col.attribute_name.clone(), value);
            }
            let doc = DocumentObject {
                number: number.clone(),
                date,
                posted,
                marked,
                written: true,
                attrs,
                tabular: BTreeMap::new(),
            };
            db.push_loaded_document(&doc_map.object_name, doc)?;
            ref_by_id.insert(id.clone(), Ref::new(&doc_map.object_name, &number));
            ids.insert(id, number);
        }
        ref_maps.insert(doc_map.object_name.to_lowercase(), ids.clone());
        document_ids_by_name.insert(doc_map.object_name.clone(), ids);
        if max_width > 0 {
            for obj in &mut db.config.objects {
                if obj.kind == ObjectKind::Document
                    && obj.name == doc_map.object_name
                    && (obj.number_length as usize) < max_width
                {
                    obj.number_length = max_width as u32;
                }
            }
        }
        let next = next_counter_from_codes(
            db.documents(&doc_map.object_name)
                .iter()
                .map(|d| d.number.as_str()),
        );
        db.set_next_document_number(&doc_map.object_name, next);
    }

    // ---- Tabular sections --------------------------------------------------
    for doc_map in &mapping.documents {
        let doc_ids = document_ids_by_name
            .get(&doc_map.object_name)
            .cloned()
            .unwrap_or_default();
        for ts in &doc_map.tabular_sections {
            let table = find_table(file, &ts.physical_table)?;
            let rows = non_empty_rows(file, table)?;
            let mut lines_by_document: HashMap<String, Vec<(i64, TabularRow)>> = HashMap::new();
            for row in &rows {
                let doc_raw = expect_binary(
                    &read_field(file, table, row, &ts.document_id_column)?,
                    &ts.document_id_column,
                )?;
                let Some(doc_number) = doc_ids.get(&doc_raw) else {
                    continue;
                };
                let line_no = expect_number(
                    &read_field(file, table, row, &ts.line_no_column)?,
                    &ts.line_no_column,
                )? as i64;
                let mut tab_row = BTreeMap::new();
                for col in &ts.columns {
                    let value = read_typed_value(
                        file,
                        table,
                        row,
                        &col.physical_column,
                        &col.ty,
                        &ref_maps,
                        &any_refs,
                        &table_objects,
                    )?;
                    tab_row.insert(col.attribute_name.clone(), value);
                }
                lines_by_document
                    .entry(doc_number.clone())
                    .or_default()
                    .push((line_no, tab_row));
            }
            for (doc_number, lines) in lines_by_document {
                if let Some(doc) = db.document_mut(&doc_map.object_name, &doc_number) {
                    doc.tabular
                        .insert(ts.name.clone(), sort_lines(lines));
                }
            }
        }
    }

    // ---- Catalog tabular sections -----------------------------------------
    // `PhysicalMapping` only maps catalogs' header columns; catalog tabular
    // sections come from `Configuration.object_tables` (derived from the
    // source `.si`/`DBNames`/DBSCHEMA in `load_from_cd1`). Load them into
    // `CatalogItem.tabular` like document sections so BSL object access and
    // typed queries see them.
    for object_mapping in &config.object_tables {
        if object_mapping.kind != ObjectKind::Catalog || object_mapping.tabular.is_empty() {
            continue;
        }
        let Some(object) = config.object(&object_mapping.object) else {
            continue;
        };
        for tm in &object_mapping.tabular {
            let Some(table) = resolve_file_table(file, &tm.table) else {
                continue;
            };
            let parent_col = table
                .fields
                .iter()
                .find(|f| f.name.to_ascii_uppercase().ends_with("IDRREF"))
                .map(|f| f.name.clone());
            let line_col = table
                .fields
                .iter()
                .find(|f| f.name.to_ascii_uppercase().starts_with("_LINENO"))
                .map(|f| f.name.clone())
                .or_else(|| {
                    tm.line_no_field
                        .as_deref()
                        .and_then(|f| resolve_raw_column(table, f))
                });
            let (Some(parent_col), Some(line_col)) = (parent_col, line_col) else {
                continue;
            };
            let Some(section) = object.tabular_section(&tm.section) else {
                continue;
            };
            let Ok(rows) = file.table_rows(table) else {
                continue;
            };
            let mut lines_by_owner: HashMap<String, Vec<(i64, TabularRow)>> = HashMap::new();
            for row in rows.iter().filter(|r| !r.is_empty()) {
                let parent = match read_field(file, table, row, &parent_col) {
                    Ok(Cd1Value::Binary(bytes)) if !is_zero_ref(&bytes) => bytes,
                    _ => continue,
                };
                let Some(code) = ref_maps
                    .get(&object_mapping.object.to_lowercase())
                    .and_then(|m| m.get(&parent))
                else {
                    continue;
                };
                let line_no = match read_field(file, table, row, &line_col) {
                    Ok(value) => expect_number(&value, &line_col)? as i64,
                    Err(_) => continue,
                };
                let mut tab_row = TabularRow::new();
                for attr in &section.attributes {
                    let value = match tm
                        .fields
                        .get(&attr.name)
                        .and_then(|raw| resolve_raw_column(table, raw))
                    {
                        Some(column) => read_typed_value(
                            file,
                            table,
                            row,
                            &column,
                            &attr.ty,
                            &ref_maps,
                            &any_refs,
                            &table_objects,
                        )?,
                        None => attr.ty.default_value(),
                    };
                    tab_row.insert(attr.name.clone(), value);
                }
                lines_by_owner
                    .entry(code.clone())
                    .or_default()
                    .push((line_no, tab_row));
            }
            for (code, lines) in lines_by_owner {
                if let Some(item) = db.catalog_item_mut(&object_mapping.object, &code) {
                    item.tabular
                        .insert(section.name.clone(), sort_lines(lines));
                }
            }
        }
    }

    // ---- Registers ---------------------------------------------------------
    let register_maps = derive_register_mappings(file, config);
    load_registers(
        file,
        &mut db,
        &register_maps,
        &ref_by_id,
        &ref_maps,
        &any_refs,
        &table_objects,
    )?;

    // ---- Raw store ---------------------------------------------------------
    // Every DBSCHEMA table in the file (modeled or not) is also kept in the
    // typed raw store, exactly like the `.dt` loader does for dump rows.
    if let Ok(text) = load_dbschema(file) {
        if let Ok(schema) = parse_db_schema(&text) {
            if db.config.object_tables.is_empty() {
                let tables = derive_cd1_object_tables(file, &db.config, &schema);
                db.config.object_tables = tables;
            }
            db.set_raw_tables(super::raw_store::raw_tables_from_cd1(file, &schema));
        }
    }

    Ok(db)
}

/// Load data from `file` using the given configuration and a physical mapping
/// derived from that file's CONFIG + DBNames + DBSCHEMA metadata.
pub fn load_demo(file: &Cd1File, config: &Configuration) -> Result<Db, DbError> {
    let mapping = derive_physical_mapping(file, config).map_err(DbError::Storage)?;
    load_with_mapping(file, config, &mapping)
}

/// Load the real configuration and its data from `file`.
pub fn load_from_cd1(file: &Cd1File) -> Result<(Configuration, Db), DbError> {
    let mut config = load_configuration(file).map_err(DbError::Storage)?;
    fill_cd1_object_tables(file, &mut config);
    let mapping = derive_physical_mapping(file, &config).map_err(DbError::Storage)?;
    let db = load_with_mapping(file, &config, &mapping)?;
    Ok((config, db))
}

/// Data-driven loader: real configuration from CONFIG plus catalogs/documents
/// from physical tables located via DBNames/DBSCHEMA mapping.
pub fn load_database(file: &Cd1File) -> Result<(Configuration, Db), String> {
    load_from_cd1(file).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Write-back (slice 1)
// ---------------------------------------------------------------------------

/// Parse a 1C display date `DD.MM.YYYY H:MM:SS` (empty -> `None`).
fn parse_date_text(s: &str) -> Result<Option<DateTime>, DbError> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let (date_part, time_part) = match s.split_once(' ') {
        Some((d, t)) => (d, t),
        None => (s, ""),
    };
    let bad = || DbError::Storage(format!("bad date {:?} (expected DD.MM.YYYY H:MM:SS)", s));
    let mut dp = date_part.split('.');
    let day: u8 = dp.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
    let month: u8 = dp.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
    let year: u16 = dp.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
    let mut tp = time_part.split(':');
    let hour: u8 = tp.next().unwrap_or("0").parse().map_err(|_| bad())?;
    let minute: u8 = tp.next().unwrap_or("0").parse().map_err(|_| bad())?;
    let second: u8 = tp.next().unwrap_or("0").parse().map_err(|_| bad())?;
    Ok(Some(DateTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
    }))
}

/// Metadata needed to write one reference target: whether the object is an
/// enumeration (unknown values are rejected instead of silently written as an
/// empty reference) and its numeric physical table id (used for composite
/// `_RTREF` type columns).
#[derive(Debug, Clone, Default)]
struct RefTarget {
    table_id: Option<u32>,
    is_enum: bool,
}

/// Reference lookup used by the writer: object name (lower-case) -> business
/// key -> raw 16-byte id, plus per-object metadata from [`RefTarget`].
#[derive(Debug, Clone, Default)]
struct RefIds {
    ids: HashMap<String, HashMap<String, Vec<u8>>>,
    targets: HashMap<String, RefTarget>,
}

impl RefIds {
    fn from_ids(
        ids: HashMap<String, HashMap<String, Vec<u8>>>,
        config: &Configuration,
        mapping: &PhysicalMapping,
    ) -> RefIds {
        let mut targets: HashMap<String, RefTarget> = HashMap::new();
        for obj in &config.objects {
            targets.insert(
                obj.name.to_lowercase(),
                RefTarget {
                    table_id: None,
                    is_enum: obj.kind == ObjectKind::Enumeration,
                },
            );
        }
        for m in &config.object_tables {
            let entry = targets.entry(m.object.to_lowercase()).or_default();
            if let Some(id) = table_id_from_name(&m.table) {
                entry.table_id = Some(id);
            }
            if m.kind == ObjectKind::Enumeration {
                entry.is_enum = true;
            }
        }
        for cat in &mapping.catalogs {
            let entry = targets.entry(cat.object_name.to_lowercase()).or_default();
            if let Some(id) = table_id_from_name(&cat.physical_table) {
                entry.table_id = Some(id);
            }
        }
        for doc in &mapping.documents {
            let entry = targets.entry(doc.object_name.to_lowercase()).or_default();
            if let Some(id) = table_id_from_name(&doc.physical_table) {
                entry.table_id = Some(id);
            }
        }
        RefIds { ids, targets }
    }

    fn lookup(&self, r: &Ref) -> Option<&Vec<u8>> {
        self.ids
            .get(&r.object.to_lowercase())
            .and_then(|m| m.get(&r.key))
    }

    fn is_enum(&self, object: &str) -> bool {
        self.targets
            .get(&object.to_lowercase())
            .map(|t| t.is_enum)
            .unwrap_or(false)
    }

    fn table_id(&self, object: &str) -> Option<u32> {
        self.targets
            .get(&object.to_lowercase())
            .and_then(|t| t.table_id)
    }
}

/// 1CD `_TYPE` byte for a reference/enumeration value inside a composite
/// field (`_TYPE`/`_RTREF`/`_RRREF`), verified against real bases.
const CD1_COMPOSITE_REF_TYPE: u8 = 0x08;

fn value_to_cd1(value: &Value, ty: &TypeDef, refs: &RefIds) -> Result<Cd1Value, DbError> {
    Ok(match ty {
        TypeDef::String { .. } => Cd1Value::Text(value.to_1c_string()),
        TypeDef::Number { .. } => Cd1Value::Number(value.as_number().unwrap_or(0.0)),
        TypeDef::Date => match value {
            Value::Date(s) if !s.is_empty() => {
                Cd1Value::DateTime(parse_date_text(s)?.ok_or_else(|| {
                    DbError::Storage(format!("empty date after non-empty check: {:?}", s))
                })?)
            }
            _ => Cd1Value::Null,
        },
        TypeDef::Boolean => Cd1Value::Bool(matches!(value, Value::Bool(true))),
        TypeDef::Ref { object } => match value {
            // NULL is only representable in nullable physical columns; for a
            // fixed column `Cd1Writer` encodes it as a zero GUID (empty ref).
            Value::Null => Cd1Value::Null,
            Value::Ref(r) if r.key.is_empty() => Cd1Value::Binary(vec![0u8; 16]),
            Value::Ref(r) => match refs.lookup(r) {
                Some(id) => Cd1Value::Binary(id.clone()),
                // An enumeration has no free-form keys: a value missing from
                // the `Enum<N>` table would silently turn into an empty
                // reference if written as a zero GUID, so reject it instead.
                None if refs.is_enum(&r.object) || refs.is_enum(object) => {
                    return Err(DbError::Storage(format!(
                        "enumeration value {}.{} is not present in the infobase enumeration table",
                        r.object, r.key
                    )));
                }
                // Other references keep the historical zero-GUID fallback
                // (e.g. a new catalog/document not saved yet).
                None => Cd1Value::Binary(vec![0u8; 16]),
            },
            _ => Cd1Value::Binary(vec![0u8; 16]),
        },
        TypeDef::Any => match value {
            Value::String(s) => Cd1Value::Text(s.clone()),
            Value::Number(n) => Cd1Value::Number(*n),
            Value::Bool(b) => Cd1Value::Bool(*b),
            Value::Date(s) if !s.is_empty() => {
                Cd1Value::DateTime(parse_date_text(s)?.unwrap())
            }
            Value::Ref(r) if r.key.is_empty() => Cd1Value::Binary(vec![0u8; 16]),
            Value::Ref(r) => match refs.lookup(r) {
                Some(id) => Cd1Value::Binary(id.clone()),
                None => {
                    return Err(DbError::Storage(format!(
                        "reference {}.{} is not present in the infobase tables; cannot save composite value",
                        r.object, r.key
                    )));
                }
            },
            // Null and Undefined both store an unset value (SQL NULL when
            // all composite columns are nullable, zero otherwise).
            _ => Cd1Value::Null,
        },
    })
}

fn set_field_cd1(
    writer: &Cd1Writer,
    table: &Cd1Table,
    row: &mut Cd1Row,
    column: &str,
    value: &Cd1Value,
) -> Result<(), DbError> {
    writer
        .set_row_value(table, row, column, value)
        .map_err(|e| storage_err(&format!("table {} field {}", table.name, column), e))
}

fn set_typed(
    writer: &Cd1Writer,
    table: &Cd1Table,
    row: &mut Cd1Row,
    column: &str,
    value: &Value,
    ty: &TypeDef,
    refs: &RefIds,
) -> Result<(), DbError> {
    let cd1 = value_to_cd1(value, ty, refs)?;
    set_field_cd1(writer, table, row, column, &cd1)?;
    // Composite reference columns (`_FldN_RRREF`) keep the type byte and the
    // target table id in sibling `_FldN_TYPE` / `_FldN_RTREF` columns. Update
    // them together so real 1C (and the loader) see a consistent value; for
    // NULL/Undefined write NULL (or zeros in non-nullable columns).
    if column.to_ascii_uppercase().ends_with("_RRREF") {
        let type_col = composite_sibling(table, column, "_TYPE");
        let rt_col = composite_sibling(table, column, "_RTREF");
        match value {
            Value::Ref(r) => {
                if let Some(c) = type_col {
                    set_field_cd1(
                        writer,
                        table,
                        row,
                        &c,
                        &Cd1Value::Binary(vec![CD1_COMPOSITE_REF_TYPE]),
                    )?;
                }
                if let Some(c) = rt_col {
                    let bytes = refs
                        .table_id(&r.object)
                        .map(|id| id.to_le_bytes().to_vec())
                        .unwrap_or_else(|| vec![0u8; 4]);
                    set_field_cd1(writer, table, row, &c, &Cd1Value::Binary(bytes))?;
                }
            }
            Value::Null | Value::Undefined => {
                if let Some(c) = type_col {
                    set_field_cd1(writer, table, row, &c, &Cd1Value::Null)?;
                }
                if let Some(c) = rt_col {
                    set_field_cd1(writer, table, row, &c, &Cd1Value::Null)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Deterministic 16-byte object id for objects created after load (modeled:
/// 1C uses globally unique ids; we derive a stable pseudo-random one).
fn synth_id(kind: &str, key: &str) -> Vec<u8> {
    fn fnv(seed: u64, s: &str) -> u64 {
        let mut h = seed;
        for b in s.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }
    let a = fnv(0xcbf29ce484222325, &format!("{}:{}", kind, key));
    let b = fnv(0x84222325cbf29ce4, &format!("{}#{}", key, kind));
    let mut out = Vec::with_capacity(16);
    out.extend_from_slice(&a.to_le_bytes());
    out.extend_from_slice(&b.to_le_bytes());
    if out.iter().all(|&x| x == 0) {
        out[0] = 1;
    }
    out
}

fn mark_empty(row: &mut Cd1Row) {
    for b in row.bytes.iter_mut() {
        *b = 0;
    }
    if !row.bytes.is_empty() {
        row.bytes[0] = 1;
    }
}

/// Return an empty slot (zeroed) or append a fresh row.
fn alloc_row(rows: &mut Vec<Cd1Row>, row_length: usize) -> usize {
    if let Some(i) = rows.iter().position(|r| r.is_empty()) {
        rows[i] = Cd1Row {
            bytes: vec![0u8; row_length],
        };
        i
    } else {
        rows.push(Cd1Row {
            bytes: vec![0u8; row_length],
        });
        rows.len() - 1
    }
}

/// Business key -> raw `_IDRREF` per object: catalogs (code), documents
/// (number), enumerations (value name) and other mapped objects such as charts
/// of accounts/characteristic types/calculation types (mapped code/number).
fn build_ref_ids(
    file: &Cd1File,
    config: &Configuration,
    mapping: &PhysicalMapping,
) -> Result<RefIds, DbError> {
    let mut out: HashMap<String, HashMap<String, Vec<u8>>> = HashMap::new();
    for cat in &mapping.catalogs {
        let table = find_table(file, &cat.physical_table)?;
        let mut ids = HashMap::new();
        for row in non_empty_rows(file, table)? {
            let id = expect_binary(
                &read_field(file, table, &row, &cat.id_column)?,
                &cat.id_column,
            )?;
            let code = expect_text_or_number(
                &read_field(file, table, &row, &cat.code_column)?,
                &cat.code_column,
            )?;
            ids.insert(code, id);
        }
        out.insert(cat.object_name.to_lowercase(), ids);
    }
    for doc in &mapping.documents {
        let table = find_table(file, &doc.physical_table)?;
        let mut ids = HashMap::new();
        for row in non_empty_rows(file, table)? {
            let id = expect_binary(
                &read_field(file, table, &row, &doc.id_column)?,
                &doc.id_column,
            )?;
            let number = expect_text_or_number(
                &read_field(file, table, &row, &doc.number_column)?,
                &doc.number_column,
            )?;
            ids.insert(number, id);
        }
        out.insert(doc.object_name.to_lowercase(), ids);
    }
    for obj in &config.objects {
        if obj.kind != ObjectKind::Enumeration {
            continue;
        }
        let Some(items) = enumeration_values(file, config, obj) else {
            continue;
        };
        let ids = out.entry(obj.name.to_lowercase()).or_default();
        for (key, id) in items {
            ids.insert(key, id);
        }
    }
    for (object, id, key) in mapped_object_rows(file, config) {
        out.entry(object.to_lowercase())
            .or_default()
            .insert(key, id);
    }
    Ok(RefIds::from_ids(out, config, mapping))
}

/// Encodes a text code/number into the physical 1CD column type: real bases
/// may store `_NUMBER`/`_CODE` in a numeric column (e.g. an integer document
/// number), while text columns expect `Text`.
fn text_or_number_cd1(table: &Cd1Table, column: &str, text: &str) -> Result<Cd1Value, DbError> {
    let numeric = table
        .field(column)
        .map(|f| {
            matches!(
                f.ftype,
                FieldType::Numeric | FieldType::Number64 | FieldType::Integer64
            )
        })
        .unwrap_or(false);
    if numeric {
        let value: f64 = text.trim().parse().map_err(|_| {
            DbError::Storage(format!(
                "{}: expected number for numeric column, got {:?}",
                column, text
            ))
        })?;
        Ok(Cd1Value::Number(value))
    } else {
        Ok(Cd1Value::Text(text.to_string()))
    }
}

fn save_catalog(
    file: &Cd1File,
    writer: &mut Cd1Writer,
    map: &CatalogMapping,
    items: &[CatalogItem],
    refs: &mut RefIds,
) -> Result<(), DbError> {
    let table = find_table(file, &map.physical_table)?;
    let mut rows = writer
        .table_rows(table)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    let mut by_code: HashMap<String, usize> = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        if row.is_empty() {
            continue;
        }
        let code = expect_text_or_number(
            &read_field(file, table, row, &map.code_column)?,
            &map.code_column,
        )?;
        by_code.insert(code, i);
    }
    let mut live: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        live.push(item.code.clone());
        let idx = match by_code.get(&item.code) {
            Some(&i) => i,
            None => {
                let i = alloc_row(&mut rows, table.row_length);
                let id = synth_id(&map.object_name, &item.code);
                refs.ids
                    .entry(map.object_name.to_lowercase())
                    .or_default()
                    .insert(item.code.clone(), id.clone());
                writer
                    .set_row_value(table, &mut rows[i], &map.id_column, &Cd1Value::Binary(id))
                    .map_err(|e| {
                        storage_err(&format!("table {} field {}", table.name, map.id_column), e)
                    })?;
                i
            }
        };
        let code_value = text_or_number_cd1(table, &map.code_column, &item.code)?;
        writer
            .set_row_value(table, &mut rows[idx], &map.code_column, &code_value)
            .map_err(|e| storage_err(&format!("table {} code", table.name), e))?;
        writer
            .set_row_value(
                table,
                &mut rows[idx],
                &map.description_column,
                &Cd1Value::Text(item.description.clone()),
            )
            .map_err(|e| storage_err(&format!("table {} description", table.name), e))?;
        writer
            .set_row_value(
                table,
                &mut rows[idx],
                &map.marked_column,
                &Cd1Value::Bool(item.marked),
            )
            .map_err(|e| storage_err(&format!("table {} marked", table.name), e))?;
        for col in &map.columns {
            if let Some(v) = item.attrs.get(&col.attribute_name) {
                set_typed(
                    writer,
                    table,
                    &mut rows[idx],
                    &col.physical_column,
                    v,
                    &col.ty,
                    refs,
                )?;
            }
        }
    }
    for (code, &i) in &by_code {
        if !live.iter().any(|c| c == code) {
            mark_empty(&mut rows[i]);
        }
    }
    writer
        .write_table_rows(table, &rows)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))
}

/// Rewrites one catalog tabular section table (`Reference36_VT38`). Catalog
/// VT rows use the same owner-id + line-number layout as document tabular
/// sections; the physical table/columns come from `Configuration.object_tables`
/// (derived from `.si`/`DBNames`/DBSCHEMA by the 1CD loader).
fn save_catalog_tabular(
    file: &Cd1File,
    writer: &mut Cd1Writer,
    config: &Configuration,
    object_mapping: &ObjectTableMapping,
    items: &[CatalogItem],
    refs: &RefIds,
) -> Result<(), DbError> {
    let Some(object) = config.object(&object_mapping.object) else {
        return Ok(());
    };
    let owner_ids = refs
        .ids
        .get(&object_mapping.object.to_lowercase())
        .cloned()
        .unwrap_or_default();
    for tm in &object_mapping.tabular {
        let Some(table) = resolve_file_table(file, &tm.table) else {
            continue;
        };
        let parent_col = table
            .fields
            .iter()
            .find(|f| f.name.to_ascii_uppercase().ends_with("IDRREF"))
            .map(|f| f.name.clone());
        let line_col = table
            .fields
            .iter()
            .find(|f| f.name.to_ascii_uppercase().starts_with("_LINENO"))
            .map(|f| f.name.clone())
            .or_else(|| {
                tm.line_no_field
                    .as_deref()
                    .and_then(|f| resolve_raw_column(table, f))
            });
        let (Some(parent_col), Some(line_col)) = (parent_col, line_col) else {
            continue;
        };
        let Some(section) = object.tabular_section(&tm.section) else {
            continue;
        };
        let mut rows = writer
            .table_rows(table)
            .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
        let mut by_owner: HashMap<Vec<u8>, Vec<(i64, usize)>> = HashMap::new();
        for (i, row) in rows.iter().enumerate() {
            if row.is_empty() {
                continue;
            }
            let owner = expect_binary(
                &read_field(file, table, row, &parent_col)?,
                &parent_col,
            )?;
            let line = expect_number(
                &read_field(file, table, row, &line_col)?,
                &line_col,
            )? as i64;
            by_owner.entry(owner).or_default().push((line, i));
        }
        for lines in by_owner.values_mut() {
            lines.sort_by_key(|(line, _)| *line);
        }
        for item in items {
            let Some(owner) = owner_ids.get(&item.code) else {
                continue;
            };
            let db_lines: &[TabularRow] = item
                .tabular
                .get(&tm.section)
                .map(|v| v.as_slice())
                .unwrap_or(&[]);
            let source = by_owner.get(owner).cloned().unwrap_or_default();
            let total = db_lines.len().max(source.len());
            for j in 0..total {
                if j < db_lines.len() {
                    let idx = if j < source.len() {
                        source[j].1
                    } else {
                        let i = alloc_row(&mut rows, table.row_length);
                        writer
                            .set_row_value(
                                table,
                                &mut rows[i],
                                &parent_col,
                                &Cd1Value::Binary(owner.clone()),
                            )
                            .map_err(|e| {
                                storage_err(&format!("table {} owner", table.name), e)
                            })?;
                        i
                    };
                    writer
                        .set_row_value(
                            table,
                            &mut rows[idx],
                            &line_col,
                            &Cd1Value::Number((j + 1) as f64),
                        )
                        .map_err(|e| storage_err(&format!("table {} line no", table.name), e))?;
                    if let Some(key_col) = table
                        .fields
                        .iter()
                        .find(|f| f.name.eq_ignore_ascii_case("_KEYFIELD"))
                        .map(|f| f.name.clone())
                    {
                        writer
                            .set_row_value(
                                table,
                                &mut rows[idx],
                                &key_col,
                                &Cd1Value::Binary((j as u32).to_le_bytes().to_vec()),
                            )
                            .map_err(|e| {
                                storage_err(&format!("table {} key field", table.name), e)
                            })?;
                    }
                    let line = &db_lines[j];
                    for attr in &section.attributes {
                        let key_or_name = line_key_match(line, &attr.name);
                        let Some(value) = line.get(key_or_name.as_ref()) else {
                            continue;
                        };
                        let Some(column) = tm
                            .fields
                            .get(&attr.name)
                            .and_then(|raw| resolve_raw_column(table, raw))
                        else {
                            continue;
                        };
                        set_typed(
                            writer,
                            table,
                            &mut rows[idx],
                            &column,
                            value,
                            &attr.ty,
                            refs,
                        )?;
                    }
                } else {
                    mark_empty(&mut rows[source[j].1]);
                }
            }
        }
        writer
            .write_table_rows(table, &rows)
            .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    }
    Ok(())
}

fn line_key_match<'a>(line: &'a TabularRow, name: &str) -> std::borrow::Cow<'a, str> {
    if let Some((key, _)) = line.get_key_value(name) {
        return std::borrow::Cow::Borrowed(key.as_str());
    }
    match line.keys().find(|k| k.eq_ignore_ascii_case(name)) {
        Some(key) => std::borrow::Cow::Borrowed(key.as_str()),
        None => std::borrow::Cow::Owned(name.to_string()),
    }
}

/// Rewrite document headers; returns the stored `_IDRREF` per Db document
/// index (in Db order, which mirrors the load order) for tabular sections.
fn save_document_headers(
    file: &Cd1File,
    writer: &mut Cd1Writer,
    map: &DocumentMapping,
    docs: &[DocumentObject],
    refs: &mut RefIds,
) -> Result<Vec<Vec<u8>>, DbError> {
    let table = find_table(file, &map.physical_table)?;
    let mut rows = writer
        .table_rows(table)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    let non_empty: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| !r.is_empty())
        .map(|(i, _)| i)
        .collect();
    let mut source_ids = Vec::with_capacity(non_empty.len());
    for &i in &non_empty {
        source_ids.push(expect_binary(
            &read_field(file, table, &rows[i], &map.id_column)?,
            &map.id_column,
        )?);
    }
    let mut doc_ids = Vec::with_capacity(docs.len());
    for (di, doc) in docs.iter().enumerate() {
        let (idx, id) = if di < non_empty.len() {
            (non_empty[di], source_ids[di].clone())
        } else {
            let i = alloc_row(&mut rows, table.row_length);
            let id = synth_id(&map.object_name, &doc.number);
            writer
                .set_row_value(table, &mut rows[i], &map.id_column, &Cd1Value::Binary(id.clone()))
                .map_err(|e| {
                    storage_err(&format!("table {} field {}", table.name, map.id_column), e)
                })?;
            (i, id)
        };
        // Register the (possibly renumbered/new) document before writing its
        // attributes so references to it resolve during this pass.
        refs.ids
            .entry(map.object_name.to_lowercase())
            .or_default()
            .insert(doc.number.clone(), id.clone());
        let number_value =
            text_or_number_cd1(table, &map.number_column, &doc.number)?;
        writer
            .set_row_value(table, &mut rows[idx], &map.number_column, &number_value)
            .map_err(|e| storage_err(&format!("table {} number", table.name), e))?;
        let date = match parse_date_text(&doc.date)? {
            Some(dt) => Cd1Value::DateTime(dt),
            None => Cd1Value::Null,
        };
        writer
            .set_row_value(table, &mut rows[idx], &map.date_column, &date)
            .map_err(|e| storage_err(&format!("table {} date", table.name), e))?;
        writer
            .set_row_value(
                table,
                &mut rows[idx],
                &map.posted_column,
                &Cd1Value::Bool(doc.posted),
            )
            .map_err(|e| storage_err(&format!("table {} posted", table.name), e))?;
        writer
            .set_row_value(
                table,
                &mut rows[idx],
                &map.marked_column,
                &Cd1Value::Bool(doc.marked),
            )
            .map_err(|e| storage_err(&format!("table {} marked", table.name), e))?;
        for col in &map.columns {
            if let Some(v) = doc.attrs.get(&col.attribute_name) {
                set_typed(
                    writer,
                    table,
                    &mut rows[idx],
                    &col.physical_column,
                    v,
                    &col.ty,
                    refs,
                )?;
            }
        }
        doc_ids.push(id);
    }
    for &i in non_empty.iter().skip(docs.len()) {
        mark_empty(&mut rows[i]);
    }
    writer
        .write_table_rows(table, &rows)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    Ok(doc_ids)
}

fn save_tabular(
    file: &Cd1File,
    writer: &mut Cd1Writer,
    ts: &TabularSectionMapping,
    docs: &[DocumentObject],
    doc_ids: &[Vec<u8>],
    refs: &RefIds,
) -> Result<(), DbError> {
    let table = find_table(file, &ts.physical_table)?;
    let mut rows = writer
        .table_rows(table)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    let mut by_owner: HashMap<Vec<u8>, Vec<(i64, usize)>> = HashMap::new();
    for (i, row) in rows.iter().enumerate() {
        if row.is_empty() {
            continue;
        }
        let owner = expect_binary(
            &read_field(file, table, row, &ts.document_id_column)?,
            &ts.document_id_column,
        )?;
        let line = expect_number(
            &read_field(file, table, row, &ts.line_no_column)?,
            &ts.line_no_column,
        )? as i64;
        by_owner.entry(owner).or_default().push((line, i));
    }
    for lines in by_owner.values_mut() {
        lines.sort_by_key(|(line, _)| *line);
    }
    for (di, doc) in docs.iter().enumerate() {
        let owner = &doc_ids[di];
        let db_lines: &[TabularRow] = doc
            .tabular
            .get(&ts.name)
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let source = by_owner.get(owner).cloned().unwrap_or_default();
        let total = db_lines.len().max(source.len());
        for j in 0..total {
            if j < db_lines.len() {
                let idx = if j < source.len() {
                    source[j].1
                } else {
                    let i = alloc_row(&mut rows, table.row_length);
                    writer
                        .set_row_value(
                            table,
                            &mut rows[i],
                            &ts.document_id_column,
                            &Cd1Value::Binary(owner.clone()),
                        )
                        .map_err(|e| {
                            storage_err(
                                &format!("table {} owner", table.name),
                                e,
                            )
                        })?;
                    i
                };
                writer
                    .set_row_value(
                        table,
                        &mut rows[idx],
                        &ts.line_no_column,
                        &Cd1Value::Number((j + 1) as f64),
                    )
                    .map_err(|e| storage_err(&format!("table {} line no", table.name), e))?;
                if table.field("_KEYFIELD").is_some() {
                    writer
                        .set_row_value(
                            table,
                            &mut rows[idx],
                            "_KEYFIELD",
                            &Cd1Value::Binary((j as u32).to_le_bytes().to_vec()),
                        )
                        .map_err(|e| storage_err(&format!("table {} key field", table.name), e))?;
                }
                let line = &db_lines[j];
                for col in &ts.columns {
                    if let Some(v) = line.get(&col.attribute_name) {
                        set_typed(
                            writer,
                            table,
                            &mut rows[idx],
                            &col.physical_column,
                            v,
                            &col.ty,
                            refs,
                        )?;
                    }
                }
            } else {
                mark_empty(&mut rows[source[j].1]);
            }
        }
    }
    writer
        .write_table_rows(table, &rows)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))
}

/// Write a modified [`Db`] back into a copy of the infobase `source`, saving
/// the result as `target`.
///
/// Supported in this slice: document header fields (date, number, posted,
/// marked, mapped attributes), document tabular section lines
/// (update/insert/delete), catalog item fields (code, description, marked,
/// mapped attributes) including newly created items/documents, and the
/// accumulation/information register main tables (`_AccumRg<id>`,
/// `_InfoRg<id>`). A register main table that does not exist in the infobase is
/// created from the register metadata before its movements are written; totals
/// and turnover tables (`_AccumRgT<id>`, `_AccumRgTn<id>`) are only rewritten
/// when they already exist. Register rows are derived from the `registers` and
/// `information_registers` maps of [`Db`] and matched to physical tables
/// through the same DBSCHEMA/DBNames metadata as catalogs/documents. Blobs,
/// indexes and defragmentation are not rewritten (see `Cd1Writer` docs).
///
/// Documents are matched to stored rows by their load order (the Db keeps the
/// same order as the table rows); catalogs are matched by code. Renumbering a
/// document is therefore supported, but removing documents from `Db` directly
/// is not.
pub fn save_to_cd1(db: &Db, source: &Cd1File, target: &std::path::Path) -> Result<(), DbError> {
    let mapping = derive_physical_mapping(source, &db.config).map_err(DbError::Storage)?;
    let register_maps = derive_register_mappings(source, &db.config);
    let mut writer = Cd1Writer::new(source);
    save_with_mapping(db, source, &mut writer, &mapping, &register_maps)?;
    writer
        .save(target)
        .map_err(|e| storage_err("saving 1CD", e))
}

/// Write the rows of `db` through an already prepared [`Cd1Writer`].
///
/// `file` describes the physical layout the writer currently has: the source
/// infobase for [`save_to_cd1`], or the source plus the schema changes made by
/// [`save_to_cd1_with_schema`] (re-read from the writer bytes before writing
/// rows).
fn save_with_mapping(
    db: &Db,
    file: &Cd1File,
    writer: &mut Cd1Writer,
    mapping: &PhysicalMapping,
    register_maps: &[RegisterMapping],
) -> Result<(), DbError> {
    let mut ref_ids = build_ref_ids(file, &db.config, mapping)?;
    for cat in &mapping.catalogs {
        save_catalog(
            file,
            writer,
            cat,
            db.catalog_items(&cat.object_name),
            &mut ref_ids,
        )?;
    }
    for object_mapping in &db.config.object_tables {
        if object_mapping.kind == ObjectKind::Catalog && !object_mapping.tabular.is_empty() {
            save_catalog_tabular(
                file,
                writer,
                &db.config,
                object_mapping,
                db.catalog_items(&object_mapping.object),
                &ref_ids,
            )?;
        }
    }
    for doc_map in &mapping.documents {
        let docs = db.documents(&doc_map.object_name);
        let doc_ids = save_document_headers(file, writer, doc_map, docs, &mut ref_ids)?;
        for ts in &doc_map.tabular_sections {
            save_tabular(file, writer, ts, docs, &doc_ids, &ref_ids)?;
        }
    }
    save_registers_with_refs(file, writer, db, register_maps, &ref_ids)
}


/// Open `source_path`, write `db` into a copy and save it as `target_path`.
pub fn save_database_copy(
    db: &Db,
    source_path: &std::path::Path,
    target_path: &std::path::Path,
) -> Result<(), DbError> {
    let source = Cd1File::open(source_path).map_err(|e| storage_err("opening source 1CD", e))?;
    save_to_cd1(db, &source, target_path)
}

// ---------------------------------------------------------------------------
// Schema-aware write-back: missing tables and columns
// ---------------------------------------------------------------------------
//
// `save_to_cd1` can only write objects the infobase already describes: the
// physical mapping comes from CONFIG/DBSCHEMA/PARAMS, so an object added to
// `db.config` has no mapping and a new attribute has no column. This path
// closes that gap: it plans the missing tables/columns from the metadata,
// creates them with `Cd1Writer::create_table_with_schema`/`add_field`, and then
// writes the rows through the normal save path (`save_with_mapping`).
//
// Modeled decisions:
// * 1C derives physical ids from GUIDs, which we do not have for modeled
//   edits. New tables/columns get the next free number of their namespace
//   (`Reference<n>`, `Document<n>`, `VT<n>`, `Fld<n>`) taken from
//   DBSCHEMA/.si/DBNames metadata only - never from the physical tables - so
//   applying the same model to an already written copy picks the same names
//   and reuses the tables/columns it created instead of duplicating them;
// * an existing table under the planned name is reused and only missing
//   fields are appended (`add_field` fills them with type defaults for the
//   existing rows);
// * `CONFIG`, `DBSCHEMA` and `PARAMS` are not rewritten, so `load_from_cd1`
//   still describes the source configuration; the written data round trips
//   through `load_demo` with the applied configuration;
// * only catalog/document header and tabular-section tables and register main
//   tables are planned. Indexes, totals/turnover tables and `CONFIG` entries
//   stay as in the source (see the module docs of `save_to_cd1`).

const CATALOG_CODE_LENGTH: u32 = 50;
const CATALOG_DESCRIPTION_LENGTH: u32 = 150;
const DOCUMENT_NUMBER_LENGTH: u32 = 20;

/// Next free ids for physical tables created by the schema-aware writer.
struct SchemaIds {
    reference: u32,
    document: u32,
    vt: u32,
}

impl SchemaIds {
    fn from_metadata(schema: Option<&DbSchema>, mappings: &[MetaObjectMapping]) -> SchemaIds {
        let mut reference = BTreeSet::new();
        let mut document = BTreeSet::new();
        let mut vt = BTreeSet::new();
        let mut note = |name: &str| {
            note_table_id(name, "Reference", &mut reference);
            note_table_id(name, "Document", &mut document);
            note_table_id(name, "VT", &mut vt);
        };
        if let Some(schema) = schema {
            for table in &schema.tables {
                note(&table.name);
                for sub in &table.sub_tables {
                    note(&sub.name);
                }
            }
        }
        for mapping in mappings {
            note(&mapping.table_name);
        }
        let next = |used: &BTreeSet<u32>| used.iter().next_back().copied().unwrap_or(0) + 1;
        SchemaIds {
            reference: next(&reference),
            document: next(&document),
            vt: next(&vt),
        }
    }

    fn next_reference(&mut self) -> u32 {
        let id = self.reference;
        self.reference += 1;
        id
    }

    fn next_document(&mut self) -> u32 {
        let id = self.document;
        self.document += 1;
        id
    }

    fn next_vt(&mut self) -> u32 {
        let id = self.vt;
        self.vt += 1;
        id
    }
}

/// Record the numeric id encoded in a physical/schema table name.
fn note_table_id(name: &str, prefix: &str, used: &mut BTreeSet<u32>) {
    if let Some(rest) = name.strip_prefix(prefix) {
        if let Some(id) = rest
            .split('_')
            .next()
            .and_then(|n| n.parse::<u32>().ok())
        {
            used.insert(id);
        }
    }
}

/// Physical column and 1CD field spec of a metadata attribute named `Fld<id>`.
fn attribute_field(id: u32, ty: &TypeDef) -> (String, FieldSpec) {
    let is_ref = matches!(ty, TypeDef::Ref { .. });
    let column = if is_ref {
        format!("_FLD{}RREF", id)
    } else {
        format!("_FLD{}", id)
    };
    let (ftype, length, precision) = match ty {
        TypeDef::String { length } => (FieldType::TextVar, (*length).max(1), 0),
        TypeDef::Number { length, precision } => (FieldType::Numeric, *length, *precision),
        TypeDef::Date => (FieldType::DateTime, 0, 0),
        TypeDef::Boolean => (FieldType::Bool, 0, 0),
        TypeDef::Ref { .. } => (FieldType::Binary, 16, 0),
        TypeDef::Any => (FieldType::TextVar, 100, 0),
    };
    (
        column.clone(),
        FieldSpec::new(column, ftype, length, precision),
    )
}

/// Next free `Fld<id>`: the largest id known to the metadata (`DBNames`) or
/// already used by the mapping, plus one.
///
/// Physical table fields are deliberately not scanned: a column this writer
/// added earlier is not in the metadata, and counting it would allocate a new
/// id on every apply. `claimed` holds the ids the current mapping already uses;
/// [`allocate_field_id`] reuses an existing unclaimed column at the next id.
fn next_field_id(db_names: &[DbNameEntry], claimed: &BTreeSet<u32>) -> u32 {
    let mut max = 0u32;
    for entry in db_names {
        if entry.name.eq_ignore_ascii_case("Fld") {
            max = max.max(entry.id);
        }
    }
    for id in claimed {
        max = max.max(*id);
    }
    max + 1
}

/// Take the next `Fld<id>` not used by `claimed`.
fn allocate_field_id(next: &mut u32, claimed: &mut BTreeSet<u32>) -> u32 {
    while claimed.contains(next) {
        *next += 1;
    }
    let id = *next;
    claimed.insert(id);
    *next += 1;
    id
}

/// Column ids already used by a mapping.
fn claimed_ids(columns: &[AttributeColumnMapping]) -> BTreeSet<u32> {
    columns.iter().filter_map(|c| c.db_name_id).collect()
}

fn column_mapping(attr: &Attribute, id: u32, physical_column: String) -> AttributeColumnMapping {
    AttributeColumnMapping {
        attribute_name: attr.name.clone(),
        attribute_guid: None,
        db_name_id: Some(id),
        schema_field: format!("Fld{}", id),
        physical_column,
        confirmed_by_guid: false,
        ty: attr.ty.clone(),
    }
}

/// Create `name` with `specs`, or reuse an existing table and append only the
/// fields it is missing.
fn ensure_table(
    source: &Cd1File,
    writer: &mut Cd1Writer,
    name: &str,
    specs: &[FieldSpec],
) -> Result<Cd1Table, DbError> {
    match source.table(name) {
        Some(existing) => {
            let mut table = existing.clone();
            for spec in specs {
                if table.field(&spec.name).is_none() {
                    table = writer.add_field(name, spec.clone()).map_err(|e| {
                        storage_err(&format!("adding field {} to {}", spec.name, name), e)
                    })?;
                }
            }
            Ok(table)
        }
        None => writer
            .create_table_with_schema(name, specs)
            .map_err(|e| storage_err(&format!("creating table {}", name), e)),
    }
}

/// Derive the physical mapping of a single metadata object. A modeled object
/// that the source infobase does not describe yet fails here (no `.si`
/// mapping), which the caller turns into a planned table.
fn derive_object_mapping(
    source: &Cd1File,
    object: &MetadataObject,
) -> Result<PhysicalMapping, String> {
    let config = Configuration {
        name: String::new(),
        synonym: String::new(),
        version: String::new(),
        objects: vec![object.clone()],
        object_tables: Vec::new(),
        subsystems: Vec::new(),
        subsystem_defs: Vec::new(),
        metadata_refs: Vec::new(),
        object_extras: Default::default(),
        common_modules: Vec::new(),
        templates: Vec::new(),
    };
    derive_physical_mapping(source, &config)
}

/// The source configuration's version of `object` (same name and kind), which
/// is the shape the physical mapping can describe. New attributes and tabular
/// sections are added to the mapping afterwards.
fn physical_object<'a>(
    source_config: &'a Configuration,
    object: &MetadataObject,
) -> Option<&'a MetadataObject> {
    source_config
        .object(&object.name)
        .filter(|old| old.kind == object.kind)
}

/// Plan the schema updates needed by `db.config` into `writer` and return the
/// physical mapping to write the rows through.
fn prepare_schema(
    db: &Db,
    source: &Cd1File,
    writer: &mut Cd1Writer,
) -> Result<(PhysicalMapping, Vec<RegisterMapping>), DbError> {
    let source_config = load_configuration(source).map_err(DbError::Storage)?;
    let schema = load_dbschema(source)
        .ok()
        .and_then(|text| parse_db_schema(&text).ok());
    let params = load_params(source).unwrap_or_default();
    let mut name_mappings = Vec::new();
    for param in &params {
        if !param.filename.to_ascii_lowercase().ends_with(".si") {
            continue;
        }
        if let ParamPayload::V8(value) = &param.payload {
            name_mappings.extend(parse_name_mapping(&param.filename, value));
        }
    }
    let db_names: Vec<DbNameEntry> = params
        .iter()
        .find(|p| p.filename.eq_ignore_ascii_case("DBNames"))
        .and_then(|p| match &p.payload {
            ParamPayload::V8(value) => parse_db_names(value).ok(),
            _ => None,
        })
        .unwrap_or_default();

    let mut ids = SchemaIds::from_metadata(schema.as_ref(), &name_mappings);
    let mut mapping = PhysicalMapping::default();
    for object in &db.config.objects {
        match object.kind {
            ObjectKind::Catalog => prepare_catalog(
                source,
                writer,
                &source_config,
                object,
                &db_names,
                &mut ids,
                &mut mapping,
            )?,
            ObjectKind::Document => prepare_document(
                source,
                writer,
                &source_config,
                object,
                &db_names,
                &mut ids,
                &mut mapping,
            )?,
            _ => {}
        }
    }

    let mut register_maps = derive_register_mappings(source, &db.config);
    extend_register_tables(source, writer, &db.config, &mut register_maps, &db_names)?;
    Ok((mapping, register_maps))
}

fn prepare_catalog(
    source: &Cd1File,
    writer: &mut Cd1Writer,
    source_config: &Configuration,
    object: &MetadataObject,
    db_names: &[DbNameEntry],
    ids: &mut SchemaIds,
    out: &mut PhysicalMapping,
) -> Result<(), DbError> {
    match physical_object(source_config, object) {
        Some(base_object) => {
            let mut derived =
                derive_object_mapping(source, base_object).map_err(DbError::Storage)?;
            let mut cat = derived.catalogs.pop().ok_or_else(|| {
                DbError::Storage(format!("no catalog mapping derived for {}", object.name))
            })?;
            extend_catalog_columns(source, writer, &mut cat, object, db_names)?;
            out.catalogs.push(cat);
        }
        None => {
            out.catalogs
                .push(plan_catalog_table(source, writer, object, ids)?);
        }
    }
    Ok(())
}

fn prepare_document(
    source: &Cd1File,
    writer: &mut Cd1Writer,
    source_config: &Configuration,
    object: &MetadataObject,
    db_names: &[DbNameEntry],
    ids: &mut SchemaIds,
    out: &mut PhysicalMapping,
) -> Result<(), DbError> {
    match physical_object(source_config, object) {
        Some(base_object) => {
            let mut derived =
                derive_object_mapping(source, base_object).map_err(DbError::Storage)?;
            let mut doc = derived.documents.pop().ok_or_else(|| {
                DbError::Storage(format!("no document mapping derived for {}", object.name))
            })?;
            extend_document_columns(source, writer, &mut doc, object, db_names)?;
            for section in &object.tabular_sections {
                match doc
                    .tabular_sections
                    .iter()
                    .position(|ts| ts.name == section.name)
                {
                    Some(pos) => extend_tabular_columns(
                        source,
                        writer,
                        &mut doc.tabular_sections[pos],
                        section,
                        db_names,
                    )?,
                    None => add_tabular_mapping(source, writer, &mut doc, section, ids)?,
                }
            }
            out.documents.push(doc);
        }
        None => {
            out.documents
                .push(plan_document_table(source, writer, object, ids)?);
        }
    }
    Ok(())
}

/// Append `Fld<id>` columns for catalog attributes the physical table lacks.
fn extend_catalog_columns(
    source: &Cd1File,
    writer: &mut Cd1Writer,
    cat: &mut CatalogMapping,
    object: &MetadataObject,
    db_names: &[DbNameEntry],
) -> Result<(), DbError> {
    let Some(mut table) = source.table(&cat.physical_table).cloned() else {
        return Ok(());
    };
    let mut claimed = claimed_ids(&cat.columns);
    let mut next = next_field_id(db_names, &claimed);
    for attr in &object.attributes {
        if cat.columns.iter().any(|c| c.attribute_name == attr.name) {
            continue;
        }
        let id = allocate_field_id(&mut next, &mut claimed);
        let (column, spec) = attribute_field(id, &attr.ty);
        if table.field(&column).is_none() {
            table = writer.add_field(&cat.physical_table, spec).map_err(|e| {
                storage_err(
                    &format!("adding field {} to {}", column, cat.physical_table),
                    e,
                )
            })?;
        }
        cat.columns.push(column_mapping(attr, id, column));
    }
    Ok(())
}

/// Append `Fld<id>` columns for document header attributes the table lacks.
fn extend_document_columns(
    source: &Cd1File,
    writer: &mut Cd1Writer,
    doc: &mut DocumentMapping,
    object: &MetadataObject,
    db_names: &[DbNameEntry],
) -> Result<(), DbError> {
    let Some(mut table) = source.table(&doc.physical_table).cloned() else {
        return Ok(());
    };
    let mut claimed = claimed_ids(&doc.columns);
    let mut next = next_field_id(db_names, &claimed);
    for attr in &object.attributes {
        if doc.columns.iter().any(|c| c.attribute_name == attr.name) {
            continue;
        }
        let id = allocate_field_id(&mut next, &mut claimed);
        let (column, spec) = attribute_field(id, &attr.ty);
        if table.field(&column).is_none() {
            table = writer.add_field(&doc.physical_table, spec).map_err(|e| {
                storage_err(
                    &format!("adding field {} to {}", column, doc.physical_table),
                    e,
                )
            })?;
        }
        doc.columns.push(column_mapping(attr, id, column));
    }
    Ok(())
}

/// Append columns for tabular-section columns the physical subtable lacks.
fn extend_tabular_columns(
    source: &Cd1File,
    writer: &mut Cd1Writer,
    ts: &mut TabularSectionMapping,
    section: &crate::meta::TabularSection,
    db_names: &[DbNameEntry],
) -> Result<(), DbError> {
    let Some(mut table) = source.table(&ts.physical_table).cloned() else {
        return Ok(());
    };
    let mut claimed = claimed_ids(&ts.columns);
    let mut next = next_field_id(db_names, &claimed);
    for attr in &section.attributes {
        if ts.columns.iter().any(|c| c.attribute_name == attr.name) {
            continue;
        }
        let id = allocate_field_id(&mut next, &mut claimed);
        let (column, spec) = attribute_field(id, &attr.ty);
        if table.field(&column).is_none() {
            table = writer.add_field(&ts.physical_table, spec).map_err(|e| {
                storage_err(
                    &format!("adding field {} to {}", column, ts.physical_table),
                    e,
                )
            })?;
        }
        ts.columns.push(column_mapping(attr, id, column));
    }
    Ok(())
}

/// Create the main table of a catalog the source infobase does not describe.
fn plan_catalog_table(
    source: &Cd1File,
    writer: &mut Cd1Writer,
    object: &MetadataObject,
    ids: &mut SchemaIds,
) -> Result<CatalogMapping, DbError> {
    let table_id = ids.next_reference();
    let schema_table = format!("Reference{}", table_id);
    let physical_table = format!("_{}", schema_table);
    let mut specs = vec![
        FieldSpec::new("_IDRREF", FieldType::Binary, 16, 0),
        FieldSpec::new("_MARKED", FieldType::Bool, 0, 0),
        FieldSpec::new("_CODE", FieldType::TextVar, CATALOG_CODE_LENGTH, 0),
        FieldSpec::new(
            "_DESCRIPTION",
            FieldType::TextVar,
            CATALOG_DESCRIPTION_LENGTH,
            0,
        ),
    ];
    let mut columns = Vec::new();
    for (i, attr) in object.attributes.iter().enumerate() {
        let id = (i + 1) as u32;
        let (column, spec) = attribute_field(id, &attr.ty);
        specs.push(spec);
        columns.push(column_mapping(attr, id, column));
    }
    ensure_table(source, writer, &physical_table, &specs)?;
    Ok(CatalogMapping {
        object_name: object.name.clone(),
        object_guid: String::new(),
        schema_table,
        physical_table,
        id_column: "_IDRREF".into(),
        code_column: "_CODE".into(),
        description_column: "_DESCRIPTION".into(),
        marked_column: "_MARKED".into(),
        columns,
    })
}

/// Create the header table (and tabular subtable) of a document the source
/// infobase does not describe.
fn plan_document_table(
    source: &Cd1File,
    writer: &mut Cd1Writer,
    object: &MetadataObject,
    ids: &mut SchemaIds,
) -> Result<DocumentMapping, DbError> {
    let table_id = ids.next_document();
    let schema_table = format!("Document{}", table_id);
    let physical_table = format!("_{}", schema_table);
    let mut specs = vec![
        FieldSpec::new("_IDRREF", FieldType::Binary, 16, 0),
        FieldSpec::new("_MARKED", FieldType::Bool, 0, 0),
        FieldSpec::new("_DATE_TIME", FieldType::DateTime, 0, 0),
        FieldSpec::new("_NUMBER", FieldType::TextVar, DOCUMENT_NUMBER_LENGTH, 0),
        FieldSpec::new("_POSTED", FieldType::Bool, 0, 0),
    ];
    let mut columns = Vec::new();
    for (i, attr) in object.attributes.iter().enumerate() {
        let id = (i + 1) as u32;
        let (column, spec) = attribute_field(id, &attr.ty);
        specs.push(spec);
        columns.push(column_mapping(attr, id, column));
    }
    ensure_table(source, writer, &physical_table, &specs)?;
    let mut doc = DocumentMapping {
        object_name: object.name.clone(),
        object_guid: String::new(),
        schema_table,
        physical_table,
        id_column: "_IDRREF".into(),
        number_column: "_NUMBER".into(),
        date_column: "_DATE_TIME".into(),
        posted_column: "_POSTED".into(),
        marked_column: "_MARKED".into(),
        columns,
        tabular_sections: Vec::new(),
    };
    for section in &object.tabular_sections {
        add_tabular_mapping(source, writer, &mut doc, section, ids)?;
    }
    Ok(doc)
}

/// Create the physical subtable of a tabular section the source infobase does
/// not describe.
fn add_tabular_mapping(
    source: &Cd1File,
    writer: &mut Cd1Writer,
    doc: &mut DocumentMapping,
    section: &crate::meta::TabularSection,
    ids: &mut SchemaIds,
) -> Result<(), DbError> {
    let vt_id = ids.next_vt();
    let owner = doc.schema_table.clone();
    let physical_table = format!("_{}_VT{}", owner, vt_id);
    let owner_column = format!("_{}_IDRREF", owner.to_ascii_uppercase());
    let mut specs = vec![
        FieldSpec::new(owner_column.clone(), FieldType::Binary, 16, 0),
        FieldSpec::new("_LINENO", FieldType::Numeric, 9, 0),
    ];
    let mut columns = Vec::new();
    for (i, attr) in section.attributes.iter().enumerate() {
        let id = (i + 1) as u32;
        let (column, spec) = attribute_field(id, &attr.ty);
        specs.push(spec);
        columns.push(column_mapping(attr, id, column));
    }
    ensure_table(source, writer, &physical_table, &specs)?;
    doc.tabular_sections.push(TabularSectionMapping {
        name: section.name.clone(),
        guid: None,
        schema_table: format!("VT{}", vt_id),
        physical_table,
        document_id_column: owner_column,
        line_no_schema_field: "LineNo".into(),
        line_no_column: "_LINENO".into(),
        columns,
        confirmed_by_guid: false,
    });
    Ok(())
}

/// Append `Fld<id>` columns for register attributes whose physical table
/// exists but lacks the column.
fn extend_register_tables(
    source: &Cd1File,
    writer: &mut Cd1Writer,
    config: &Configuration,
    mappings: &mut [RegisterMapping],
    db_names: &[DbNameEntry],
) -> Result<(), DbError> {
    for map in mappings.iter_mut() {
        if map.create_schema.is_some() {
            // The table is created with its complete planned schema on save.
            continue;
        }
        let Some(object) = config.object(&map.object_name) else {
            continue;
        };
        let Some(mut table) = source.table(&map.physical_table).cloned() else {
            continue;
        };
        let mut claimed: BTreeSet<u32> = map.columns.iter().map(|c| {
            c.physical_column
                .trim_start_matches("_FLD")
                .chars()
                .take_while(|ch| ch.is_ascii_digit())
                .collect::<String>()
                .parse::<u32>()
                .unwrap_or(0)
        }).collect();
        claimed.remove(&0);
        let mut next = next_field_id(db_names, &claimed);
        for attr in &object.attributes {
            if map.columns.iter().any(|c| c.attribute_name == attr.name) {
                continue;
            }
            let id = allocate_field_id(&mut next, &mut claimed);
            let (column, spec) = attribute_field(id, &attr.ty);
            if table.field(&column).is_none() {
                table = writer.add_field(&map.physical_table, spec).map_err(|e| {
                    storage_err(
                        &format!("adding field {} to {}", column, map.physical_table),
                        e,
                    )
                })?;
            }
            map.columns.push(RegisterColumnMapping {
                attribute_name: attr.name.clone(),
                physical_column: column,
                ty: attr.ty.clone(),
                is_dimension: attribute_is_dimension(attr),
            });
        }
    }
    Ok(())
}

/// Write `db` into a copy of `source`, creating the physical tables and
/// columns `db.config` needs but the source infobase does not have.
///
/// Existing tables keep their rows; new attributes are appended with
/// [`Cd1Writer::add_field`] (existing rows get the type default), new objects
/// get a table with the metadata-derived schema. The result is written to
/// `target`; `source` is only read. See the section comment above for the
/// modeled id allocation and the `CONFIG` limitation.
pub fn save_to_cd1_with_schema(
    db: &Db,
    source: &Cd1File,
    target: &std::path::Path,
) -> Result<(), DbError> {
    let mut writer = Cd1Writer::new(source);
    let (mapping, register_maps) = prepare_schema(db, source, &mut writer)?;
    // Re-read the writer bytes so the save path sees the prepared layout
    // (created tables, appended fields and migrated rows) while continuing to
    // write through the same writer.
    let prepared = Cd1File::from_bytes(writer.bytes().to_vec())
        .map_err(|e| storage_err("re-reading prepared 1CD", e))?;
    save_with_mapping(db, &prepared, &mut writer, &mapping, &register_maps)?;
    writer
        .save(target)
        .map_err(|e| storage_err("saving 1CD", e))
}

/// Open `source_path`, write `db` into a copy with the schema-aware writer and
/// save it as `target_path`.
pub fn save_database_copy_with_schema(
    db: &Db,
    source_path: &std::path::Path,
    target_path: &std::path::Path,
) -> Result<(), DbError> {
    let source = Cd1File::open(source_path).map_err(|e| storage_err("opening source 1CD", e))?;
    save_to_cd1_with_schema(db, &source, target_path)
}

// ---------------------------------------------------------------------------
// Register tables (slice 3)
// ---------------------------------------------------------------------------
//
// Accumulation registers have `_AccumRg<id>` (records), `_AccumRgT<id>`
// (balance totals) and `_AccumRgTn<id>` (turnover totals); information
// registers have `_InfoRg<id>`. The register object and its attributes are
// located in DBSCHEMA/DBNames exactly like catalog/document fields.
//
// A missing main table is planned from the register metadata and created with
// `Cd1Writer::create_table_with_schema`: standard columns first (`_Period`,
// `_Recorder`, `_LineNo`, `_Active`, `_RecordKind`), then `Fld<id>` attribute
// columns (`_Fld<id>RREF` for references). The `<id>` is the DBNames id of the
// attribute GUID when known, else the DBSCHEMA `Fld<id>` id, else the 1-based
// attribute position. The table name comes from the `.si` mapping/DBSCHEMA when
// known, else `_AccumRg<n>`/`_InfoRg<n>` by register order.
//
// Modeled decisions (see also `save_to_cd1`):
// * a movement has no period of its own, so the accumulation-register period
//   is the registrar document date;
// * `_LineNo` is assigned in movement order per registrar, `_Active` is
//   written as true and `_RecordKind` is the movement's `record_kind`
//   (0 = приход, 1 = расход; posted documents write приход by default);
// * `_DimHash`, `_Splitter`, a composite registrar type column, the
//   information-register `_Recorder`/`_LineNo` columns and the slice tables
//   (`_InfoRgSL`/`_InfoRgSF`) are not maintained; totals/turnover tables are
//   re-aggregated from the movements and are never created (a register created
//   on save therefore has no totals table until one is added elsewhere).

#[derive(Debug, Clone)]
struct RegisterColumnMapping {
    attribute_name: String,
    physical_column: String,
    ty: TypeDef,
    is_dimension: bool,
}

#[derive(Debug, Clone)]
struct RegisterTotalsMapping {
    physical_table: String,
    period_column: Option<String>,
    columns: Vec<RegisterColumnMapping>,
}

#[derive(Debug, Clone)]
struct RegisterMapping {
    object_name: String,
    kind: ObjectKind,
    physical_table: String,
    period_column: Option<String>,
    recorder_column: Option<String>,
    line_no_column: Option<String>,
    active_column: Option<String>,
    record_kind_column: Option<String>,
    columns: Vec<RegisterColumnMapping>,
    totals: Option<RegisterTotalsMapping>,
    turnovers: Option<RegisterTotalsMapping>,
    /// Schema of the main table when it does not exist in the infobase yet.
    /// `None` means the table is already there and is only rewritten.
    create_schema: Option<Vec<FieldSpec>>,
}

/// Main register table planned from configuration metadata (used when the
/// physical table is absent, or when no DBSCHEMA/.si mapping describes it).
struct PlannedRegisterTable {
    fields: Vec<FieldSpec>,
    columns: Vec<RegisterColumnMapping>,
    period_column: Option<String>,
    recorder_column: Option<String>,
    line_no_column: Option<String>,
    active_column: Option<String>,
    record_kind_column: Option<String>,
}

/// Physical column of a DBSCHEMA field (same candidates as the metadata
/// loader: `ID` -> `_IDRREF`, reference types -> `_<NAME>RREF`, else `_<NAME>`).
fn resolve_register_column(file_table: &Cd1Table, schema_field: &SchemaField) -> Option<String> {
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
    // Composite/generated 1CD columns: `Fld88` may be stored only as
    // `_FLD88_TYPE`, `_FLD88_RTREF`, `_FLD88_RRREF` (enumeration/reference
    // value); the RRREF column carries the target id.
    candidates.push(format!("_{}_RRREF", upper));
    candidates.push(format!("_{}_RREF", upper));
    candidates
        .into_iter()
        .find_map(|candidate| file_table.field(&candidate).map(|f| f.name.clone()))
}

fn map_special_field(
    file_table: &Cd1Table,
    schema_table: &SchemaTable,
    logical: &str,
) -> Option<String> {
    let field = schema_table
        .fields
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(logical))?;
    resolve_register_column(file_table, field)
}

fn map_register_columns(
    file_table: &Cd1Table,
    schema_table: &SchemaTable,
    object: &MetadataObject,
    guid_info: Option<&ConfigObjectGuid>,
    db_names: &[DbNameEntry],
) -> Vec<RegisterColumnMapping> {
    let standard = [
        "Period", "Recorder", "LineNo", "Active", "RecordKind", "DimHash", "Splitter", "ID",
        "Version", "Marked",
    ];
    let mut used: Vec<String> = standard.iter().map(|s| s.to_string()).collect();
    let available: Vec<&SchemaField> = schema_table
        .fields
        .iter()
        .filter(|f| !used.iter().any(|u| u.eq_ignore_ascii_case(&f.name)))
        .collect();
    let mut out = Vec::new();
    for (i, attr) in object.attributes.iter().enumerate() {
        let guid = guid_info
            .and_then(|g| {
                g.attributes
                    .iter()
                    .find(|a| a.name == attr.name)
                    .or_else(|| g.attributes.get(i))
            })
            .map(|a| a.guid.clone());
        let mut chosen: Option<&SchemaField> = None;
        if let Some(guid) = &guid {
            if let Some(entry) = db_names
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case("Fld") && e.guid.eq_ignore_ascii_case(guid))
            {
                let field_name = format!("Fld{}", entry.id);
                if let Some(field) = schema_table.fields.iter().find(|f| {
                    f.name.eq_ignore_ascii_case(&field_name)
                        && !used.iter().any(|u| u.eq_ignore_ascii_case(&f.name))
                }) {
                    chosen = Some(field);
                }
            }
        }
        if chosen.is_none() {
            if let Some(field) = available.get(i) {
                if !used.iter().any(|u| u.eq_ignore_ascii_case(&field.name)) {
                    chosen = Some(*field);
                }
            }
        }
        let Some(field) = chosen else { continue };
        let Some(physical_column) = resolve_register_column(file_table, field) else {
            continue;
        };
        used.push(field.name.clone());
        let is_dimension = match attr.role {
            AttributeRole::Dimension => true,
            AttributeRole::Resource => false,
            AttributeRole::Attribute => !matches!(attr.ty, TypeDef::Number { .. }),
        };
        out.push(RegisterColumnMapping {
            attribute_name: attr.name.clone(),
            physical_column,
            ty: attr.ty.clone(),
            is_dimension,
        });
    }
    out
}

/// Physical column for a register attribute field (`Fld<id>`): references use
/// the `RREF` suffix, exactly like [`resolve_register_column`] expects.
fn register_attribute_column(field_id: u32, is_ref: bool) -> String {
    if is_ref {
        format!("_FLD{}RREF", field_id)
    } else {
        format!("_FLD{}", field_id)
    }
}

/// 1CD field type/length for a register attribute.
fn register_field_type(ty: &TypeDef, is_ref: bool) -> (FieldType, u32, u32) {
    if is_ref {
        return (FieldType::Binary, 16, 0);
    }
    match ty {
        TypeDef::String { length } => (FieldType::TextVar, *length, 0),
        TypeDef::Number { length, precision } => (FieldType::Numeric, *length, *precision),
        TypeDef::Date => (FieldType::DateTime, 0, 0),
        TypeDef::Boolean => (FieldType::Bool, 0, 0),
        TypeDef::Ref { .. } => (FieldType::Binary, 16, 0),
        // A heterogeneous value has no single 1CD column; store its 1C text
        // form in a variable text field (modeled fallback).
        TypeDef::Any => (FieldType::TextVar, 100, 0),
    }
}

/// Role classification shared by mapping and planning: an explicit
/// `Dimension`/`Resource` role wins; otherwise a non-numeric attribute is a
/// dimension and a numeric one a resource (see [`AttributeRole`]).
fn attribute_is_dimension(attr: &crate::meta::Attribute) -> bool {
    match attr.role {
        AttributeRole::Dimension => true,
        AttributeRole::Resource => false,
        AttributeRole::Attribute => !matches!(attr.ty, TypeDef::Number { .. }),
    }
}

/// Plan the main table of a register from its metadata.
///
/// Standard columns come first (period, registrar, line number, active,
/// record kind) and attributes follow as `Fld<id>` columns. The `<id>` is the
/// `DBNames` id of the attribute GUID when known, else the matching DBSCHEMA
/// `Fld<id>` id, else the 1-based attribute position; references become
/// `_Fld<id>RREF`.
fn plan_register_table(
    object: &MetadataObject,
    schema_table: Option<&SchemaTable>,
    guid_info: Option<&ConfigObjectGuid>,
    db_names: &[DbNameEntry],
) -> PlannedRegisterTable {
    let is_accumulation = object.kind == ObjectKind::AccumulationRegister;
    let schema_has_period = schema_table
        .map(|st| {
            st.fields
                .iter()
                .any(|f| f.name.eq_ignore_ascii_case("Period"))
        })
        .unwrap_or(false);
    let mut fields = Vec::new();
    let period_column = if is_accumulation || object.periodic || schema_has_period {
        fields.push(FieldSpec::new("_PERIOD", FieldType::DateTime, 0, 0));
        Some("_PERIOD".to_string())
    } else {
        None
    };
    let recorder_column = if is_accumulation {
        fields.push(FieldSpec::new("_RECORDER", FieldType::Binary, 16, 0));
        Some("_RECORDER".to_string())
    } else {
        None
    };
    let line_no_column = if is_accumulation {
        fields.push(FieldSpec::new("_LINENO", FieldType::Numeric, 9, 0));
        Some("_LINENO".to_string())
    } else {
        None
    };
    fields.push(FieldSpec::new("_ACTIVE", FieldType::Bool, 0, 0));
    let active_column = Some("_ACTIVE".to_string());
    let record_kind_column = if is_accumulation {
        fields.push(FieldSpec::new("_RECORDKIND", FieldType::Numeric, 1, 0));
        Some("_RECORDKIND".to_string())
    } else {
        None
    };

    // DBSCHEMA Fld ids in declaration order, used when DBNames has no entry.
    let schema_field_ids: Vec<u32> = schema_table
        .map(|st| {
            st.fields
                .iter()
                .filter_map(|f| {
                    f.name
                        .to_ascii_lowercase()
                        .strip_prefix("fld")
                        .and_then(|n| n.parse::<u32>().ok())
                })
                .collect()
        })
        .unwrap_or_default();

    let mut used_ids = Vec::new();
    let mut columns = Vec::new();
    for (i, attr) in object.attributes.iter().enumerate() {
        let guid_id = guid_info
            .and_then(|g| {
                g.attributes
                    .iter()
                    .find(|a| a.name == attr.name)
                    .or_else(|| g.attributes.get(i))
            })
            .and_then(|a| {
                db_names.iter().find(|e| {
                    e.name.eq_ignore_ascii_case("Fld") && e.guid.eq_ignore_ascii_case(&a.guid)
                })
            })
            .map(|e| e.id);
        let mut field_id = guid_id
            .or_else(|| schema_field_ids.get(i).copied())
            .unwrap_or((i + 1) as u32);
        while used_ids.contains(&field_id) {
            field_id += 1;
        }
        used_ids.push(field_id);

        let schema_field = schema_table.and_then(|st| {
            st.fields
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(&format!("Fld{}", field_id)))
        });
        let is_ref = matches!(attr.ty, TypeDef::Ref { .. })
            || schema_field
                .map(|f| f.types.iter().any(|t| t.code.eq_ignore_ascii_case("R")))
                .unwrap_or(false);
        let column = register_attribute_column(field_id, is_ref);
        let (ftype, length, precision) = register_field_type(&attr.ty, is_ref);
        fields.push(FieldSpec::new(column.clone(), ftype, length, precision));
        columns.push(RegisterColumnMapping {
            attribute_name: attr.name.clone(),
            physical_column: column,
            ty: attr.ty.clone(),
            is_dimension: attribute_is_dimension(attr),
        });
    }

    PlannedRegisterTable {
        fields,
        columns,
        period_column,
        recorder_column,
        line_no_column,
        active_column,
        record_kind_column,
    }
}


fn map_totals_table(
    file: &Cd1File,
    schema: &DbSchema,
    table_id: u32,
    prefix: &str,
    columns: &[RegisterColumnMapping],
) -> Option<RegisterTotalsMapping> {
    let name = format!("{}{}", prefix, table_id);
    let schema_table = schema.table(&name)?;
    let file_table = file.table(&schema_table.physical_name())?;
    Some(RegisterTotalsMapping {
        physical_table: file_table.name.clone(),
        period_column: map_special_field(file_table, schema_table, "Period"),
        columns: columns
            .iter()
            .filter(|c| file_table.field(&c.physical_column).is_some())
            .cloned()
            .collect(),
    })
}

/// Locate the physical tables of accumulation/information registers from the
/// `*.si` name mappings, DBSCHEMA and DBNames.
///
/// When a register has no physical table (or no metadata describes it yet),
/// the mapping is planned from the register metadata instead: the table name
/// comes from `.si`/DBSCHEMA when known, else `_AccumRg<n>`/`_InfoRg<n>` by
/// register order, and the columns follow the standard `Fld<id>` convention.
/// The table itself is created on save (see [`save_registers`]).
fn derive_register_mappings(file: &Cd1File, config: &Configuration) -> Vec<RegisterMapping> {
    let schema = load_dbschema(file)
        .ok()
        .and_then(|text| parse_db_schema(&text).ok());
    let params = load_params(file).unwrap_or_default();
    let mut name_mappings = Vec::new();
    for param in &params {
        if !param.filename.to_ascii_lowercase().ends_with(".si") {
            continue;
        }
        if let ParamPayload::V8(value) = &param.payload {
            name_mappings.extend(parse_name_mapping(&param.filename, value));
        }
    }
    let db_names = params
        .iter()
        .find(|p| p.filename.eq_ignore_ascii_case("DBNames"))
        .and_then(|p| match &p.payload {
            ParamPayload::V8(value) => parse_db_names(value).ok(),
            _ => None,
        })
        .unwrap_or_default();
    let config_guids = load_config_object_guids(file).unwrap_or_default();

    let mut out = Vec::new();
    let mut accum_index = 0usize;
    let mut info_index = 0usize;
    for object in &config.objects {
        let prefix = match object.kind {
            ObjectKind::AccumulationRegister => "AccumulationRegister",
            ObjectKind::InformationRegister => "InformationRegister",
            _ => continue,
        };
        let mapping = name_mappings
            .iter()
            .find(|m| m.kind == prefix && m.name == object.name);
        let schema_table = mapping.and_then(|m| {
            schema
                .as_ref()
                .and_then(|s| s.table(&m.table_name))
        });
        let guid_info = config_guids.iter().find(|g| g.object_name == object.name);

        // Existing table with full metadata: the original path.
        if let (Some(mapping), Some(schema_table)) = (mapping, schema_table) {
            if let Some(file_table) = file.table(&schema_table.physical_name()) {
                let columns =
                    map_register_columns(file_table, schema_table, object, guid_info, &db_names);
                let mut register = RegisterMapping {
                    object_name: object.name.clone(),
                    kind: object.kind.clone(),
                    physical_table: file_table.name.clone(),
                    period_column: map_special_field(file_table, schema_table, "Period"),
                    recorder_column: map_special_field(file_table, schema_table, "Recorder"),
                    line_no_column: map_special_field(file_table, schema_table, "LineNo"),
                    active_column: map_special_field(file_table, schema_table, "Active"),
                    record_kind_column: map_special_field(file_table, schema_table, "RecordKind"),
                    columns,
                    totals: None,
                    turnovers: None,
                    create_schema: None,
                };
                if object.kind == ObjectKind::AccumulationRegister {
                    register.totals = map_totals_table(
                        file,
                        schema.as_ref().unwrap(),
                        mapping.table_id,
                        "AccumRgT",
                        &register.columns,
                    );
                    register.turnovers = map_totals_table(
                        file,
                        schema.as_ref().unwrap(),
                        mapping.table_id,
                        "AccumRgTn",
                        &register.columns,
                    );
                }
                out.push(register);
                continue;
            }
        }

        // Missing table (or missing metadata): plan it from the register.
        let index = match object.kind {
            ObjectKind::AccumulationRegister => {
                let i = accum_index;
                accum_index += 1;
                i
            }
            _ => {
                let i = info_index;
                info_index += 1;
                i
            }
        };
        let physical_table = if let Some(st) = schema_table {
            st.physical_name()
        } else if let Some(m) = mapping {
            format!("_{}", m.table_name)
        } else if object.kind == ObjectKind::AccumulationRegister {
            format!("_AccumRg{}", index + 1)
        } else {
            format!("_InfoRg{}", index + 1)
        };
        let planned = plan_register_table(object, schema_table, guid_info, &db_names);
        let file_table = file.table(&physical_table);
        let table_handle = match file_table {
            Some(t) => t.clone(),
            None => match Cd1Table::from_schema(&physical_table, &planned.fields) {
                Ok(t) => t,
                Err(_) => continue,
            },
        };
        let keep_column = |column: &Option<String>| {
            column
                .as_ref()
                .filter(|c| table_handle.field(c).is_some())
                .cloned()
        };
        let columns: Vec<RegisterColumnMapping> = planned
            .columns
            .into_iter()
            .filter(|c| table_handle.field(&c.physical_column).is_some())
            .collect();
        let mut register = RegisterMapping {
            object_name: object.name.clone(),
            kind: object.kind.clone(),
            physical_table,
            period_column: keep_column(&planned.period_column),
            recorder_column: keep_column(&planned.recorder_column),
            line_no_column: keep_column(&planned.line_no_column),
            active_column: keep_column(&planned.active_column),
            record_kind_column: keep_column(&planned.record_kind_column),
            columns,
            totals: None,
            turnovers: None,
            create_schema: file_table.is_none().then_some(planned.fields),
        };
        if object.kind == ObjectKind::AccumulationRegister {
            if let (Some(schema), Some(table_id)) =
                (schema.as_ref(), mapping.map(|m| m.table_id))
            {
                register.totals = map_totals_table(
                    file,
                    schema,
                    table_id,
                    "AccumRgT",
                    &register.columns,
                );
                register.turnovers = map_totals_table(
                    file,
                    schema,
                    table_id,
                    "AccumRgTn",
                    &register.columns,
                );
            }
        }
        out.push(register);
    }
    out
}

/// Backwards-compatible entry point (tests call it directly with a raw id
/// map); derives reference target metadata from `db.config`.
#[cfg(test)]
fn save_registers(
    file: &Cd1File,
    writer: &mut Cd1Writer,
    db: &Db,
    mappings: &[RegisterMapping],
    ref_ids: &HashMap<String, HashMap<String, Vec<u8>>>,
) -> Result<(), DbError> {
    let refs = RefIds::from_ids(ref_ids.clone(), &db.config, &PhysicalMapping::default());
    save_registers_with_refs(file, writer, db, mappings, &refs)
}

fn save_registers_with_refs(
    file: &Cd1File,
    writer: &mut Cd1Writer,
    db: &Db,
    mappings: &[RegisterMapping],
    refs: &RefIds,
) -> Result<(), DbError> {
    for map in mappings {
        match &map.kind {
            ObjectKind::AccumulationRegister => {
                if let Some(movements) = db.registers.get(&map.object_name) {
                    save_accumulation_register(file, writer, map, movements, db, refs)?;
                }
            }
            ObjectKind::InformationRegister => {
                if let Some(records) = db.information_registers.get(&map.object_name) {
                    save_information_register(file, writer, map, records, refs)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Table of a register: create it from the planned schema when the infobase
/// has no physical table yet, otherwise use the existing one.
fn register_table(
    file: &Cd1File,
    writer: &mut Cd1Writer,
    map: &RegisterMapping,
) -> Result<Cd1Table, DbError> {
    match &map.create_schema {
        Some(schema) => writer
            .create_table_with_schema(&map.physical_table, schema)
            .map_err(|e| storage_err(&format!("creating table {}", map.physical_table), e)),
        None => find_table(file, &map.physical_table).cloned(),
    }
}

fn registrar_period(db: &Db, registrar: &Ref) -> Option<String> {
    db.document(&registrar.object, &registrar.key)
        .map(|d| d.date.clone())
}

fn period_to_cd1(period: Option<&str>) -> Cd1Value {
    match period {
        Some(text) => match parse_date_text(text) {
            Ok(Some(date)) => Cd1Value::DateTime(date),
            _ => Cd1Value::Null,
        },
        None => Cd1Value::Null,
    }
}

fn datetime_key(date: DateTime) -> (u16, u8, u8, u8, u8, u8) {
    (
        date.year,
        date.month,
        date.day,
        date.hour,
        date.minute,
        date.second,
    )
}

fn max_datetime(current: Option<DateTime>, candidate: Option<DateTime>) -> Option<DateTime> {
    match (current, candidate) {
        (Some(a), Some(b)) => Some(if datetime_key(b) > datetime_key(a) { b } else { a }),
        (a, None) => a,
        (None, b) => b,
    }
}

fn dimension_key(
    columns: &[RegisterColumnMapping],
    dims: &BTreeMap<String, Value>,
) -> String {
    columns
        .iter()
        .filter(|c| c.is_dimension)
        .map(|c| {
            dims.get(&c.attribute_name)
                .map(|v| v.to_1c_string())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join("\u{1e}")
}

fn save_accumulation_register(
    file: &Cd1File,
    writer: &mut Cd1Writer,
    map: &RegisterMapping,
    movements: &[Movement],
    db: &Db,
    refs: &RefIds,
) -> Result<(), DbError> {
    let table = register_table(file, writer, map)?;
    let table = &table;
    let mut rows = writer
        .table_rows(table)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    let existing: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| !r.is_empty())
        .map(|(i, _)| i)
        .collect();
    let mut line_no: HashMap<Ref, f64> = HashMap::new();
    for (i, movement) in movements.iter().enumerate() {
        let idx = if i < existing.len() {
            existing[i]
        } else {
            alloc_row(&mut rows, table.row_length)
        };
        if let Some(column) = &map.period_column {
            let period = registrar_period(db, &movement.registrar);
            writer
                .set_row_value(table, &mut rows[idx], column, &period_to_cd1(period.as_deref()))
                .map_err(|e| storage_err(&format!("table {} field {}", table.name, column), e))?;
        }
        if let Some(column) = &map.recorder_column {
            let id = refs
                .ids
                .get(&movement.registrar.object.to_lowercase())
                .and_then(|m| m.get(&movement.registrar.key))
                .cloned()
                .unwrap_or_else(|| {
                    vec![0u8; table.field(column).map(|f| f.length as usize).unwrap_or(16)]
                });
            writer
                .set_row_value(table, &mut rows[idx], column, &Cd1Value::Binary(id))
                .map_err(|e| storage_err(&format!("table {} field {}", table.name, column), e))?;
        }
        if let Some(column) = &map.line_no_column {
            let n = line_no.entry(movement.registrar.clone()).or_insert(0.0);
            *n += 1.0;
            let value = *n;
            writer
                .set_row_value(table, &mut rows[idx], column, &Cd1Value::Number(value))
                .map_err(|e| storage_err(&format!("table {} field {}", table.name, column), e))?;
        }
        if let Some(column) = &map.active_column {
            writer
                .set_row_value(table, &mut rows[idx], column, &Cd1Value::Bool(true))
                .map_err(|e| storage_err(&format!("table {} field {}", table.name, column), e))?;
        }
        if let Some(column) = &map.record_kind_column {
            // 1CD `_RecordKind`: 0 = приход, 1 = расход (verified against
            // real 1C-tur virtual balance/turnover tables).
            writer
                .set_row_value(
                    table,
                    &mut rows[idx],
                    column,
                    &Cd1Value::Number(movement.record_kind),
                )
                .map_err(|e| storage_err(&format!("table {} field {}", table.name, column), e))?;
        }
        for column in &map.columns {
            let value = if column.is_dimension {
                movement
                    .dims
                    .get(&column.attribute_name)
                    .cloned()
                    .unwrap_or_else(|| column.ty.default_value())
            } else if matches!(column.ty, TypeDef::Number { .. }) {
                Value::Number(
                    movement
                        .resources
                        .get(&column.attribute_name)
                        .copied()
                        .unwrap_or(0.0),
                )
            } else {
                continue;
            };
            set_typed(
                writer,
                table,
                &mut rows[idx],
                &column.physical_column,
                &value,
                &column.ty,
                refs,
            )?;
        }
    }
    for &i in existing.iter().skip(movements.len()) {
        mark_empty(&mut rows[i]);
    }
    writer
        .write_table_rows(table, &rows)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;

    if let Some(totals) = &map.totals {
        save_register_totals(file, writer, totals, movements, db, refs, false)?;
    }
    if let Some(turnovers) = &map.turnovers {
        save_register_totals(file, writer, turnovers, movements, db, refs, true)?;
    }
    Ok(())
}

fn save_register_totals(
    file: &Cd1File,
    writer: &mut Cd1Writer,
    map: &RegisterTotalsMapping,
    movements: &[Movement],
    db: &Db,
    refs: &RefIds,
    by_period: bool,
) -> Result<(), DbError> {
    let table = find_table(file, &map.physical_table)?;
    let mut rows = writer
        .table_rows(table)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    // Totals are derived data: every existing row is rebuilt from movements.
    for row in rows.iter_mut() {
        if !row.is_empty() {
            mark_empty(row);
        }
    }
    #[derive(Default)]
    struct Group {
        dims: BTreeMap<String, Value>,
        sums: BTreeMap<String, f64>,
        period: Option<DateTime>,
    }
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    for movement in movements {
        let period = registrar_period(db, &movement.registrar)
            .and_then(|text| parse_date_text(&text).ok().flatten());
        let period_key = if by_period {
            period.map(|p| p.to_string()).unwrap_or_default()
        } else {
            String::new()
        };
        let key = format!(
            "{}\u{1f}{}",
            period_key,
            dimension_key(&map.columns, &movement.dims)
        );
        let group = groups.entry(key).or_default();
        for column in &map.columns {
            if column.is_dimension {
                if let Some(value) = movement.dims.get(&column.attribute_name) {
                    group
                        .dims
                        .entry(column.attribute_name.clone())
                        .or_insert_with(|| value.clone());
                }
            } else if let Some(n) = movement.resources.get(&column.attribute_name) {
                *group.sums.entry(column.attribute_name.clone()).or_insert(0.0) +=
                    *n * movement.sign();
            }
        }
        group.period = max_datetime(group.period, period);
    }
    for group in groups.values() {
        let idx = alloc_row(&mut rows, table.row_length);
        if let Some(column) = &map.period_column {
            let value = match group.period {
                Some(date) => Cd1Value::DateTime(date),
                None => Cd1Value::Null,
            };
            writer
                .set_row_value(table, &mut rows[idx], column, &value)
                .map_err(|e| storage_err(&format!("table {} field {}", table.name, column), e))?;
        }
        for column in &map.columns {
            let value = if column.is_dimension {
                group
                    .dims
                    .get(&column.attribute_name)
                    .cloned()
                    .unwrap_or_else(|| column.ty.default_value())
            } else if matches!(column.ty, TypeDef::Number { .. }) {
                Value::Number(group.sums.get(&column.attribute_name).copied().unwrap_or(0.0))
            } else {
                continue;
            };
            set_typed(
                writer,
                table,
                &mut rows[idx],
                &column.physical_column,
                &value,
                &column.ty,
                refs,
            )?;
        }
    }
    writer
        .write_table_rows(table, &rows)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))
}

fn save_information_register(
    file: &Cd1File,
    writer: &mut Cd1Writer,
    map: &RegisterMapping,
    records: &[InformationRecord],
    refs: &RefIds,
) -> Result<(), DbError> {
    let table = register_table(file, writer, map)?;
    let table = &table;
    let mut rows = writer
        .table_rows(table)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    let existing: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| !r.is_empty())
        .map(|(i, _)| i)
        .collect();
    for (i, record) in records.iter().enumerate() {
        let idx = if i < existing.len() {
            existing[i]
        } else {
            alloc_row(&mut rows, table.row_length)
        };
        if let Some(column) = &map.period_column {
            writer
                .set_row_value(
                    table,
                    &mut rows[idx],
                    column,
                    &period_to_cd1(record.period.as_deref()),
                )
                .map_err(|e| storage_err(&format!("table {} field {}", table.name, column), e))?;
        }
        if let Some(column) = &map.active_column {
            writer
                .set_row_value(table, &mut rows[idx], column, &Cd1Value::Bool(true))
                .map_err(|e| storage_err(&format!("table {} field {}", table.name, column), e))?;
        }
        for column in &map.columns {
            let value = if column.is_dimension {
                record
                    .dims
                    .get(&column.attribute_name)
                    .cloned()
                    .unwrap_or_else(|| column.ty.default_value())
            } else {
                record
                    .resources
                    .get(&column.attribute_name)
                    .cloned()
                    .unwrap_or_else(|| column.ty.default_value())
            };
            set_typed(
                writer,
                table,
                &mut rows[idx],
                &column.physical_column,
                &value,
                &column.ty,
                refs,
            )?;
        }
    }
    for &i in existing.iter().skip(records.len()) {
        mark_empty(&mut rows[i]);
    }
    writer
        .write_table_rows(table, &rows)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))
}

fn load_registers(
    file: &Cd1File,
    db: &mut Db,
    mappings: &[RegisterMapping],
    ref_by_id: &HashMap<Vec<u8>, Ref>,
    ref_maps: &HashMap<String, HashMap<Vec<u8>, String>>,
    any_refs: &HashMap<Vec<u8>, Value>,
    table_objects: &HashMap<u32, String>,
) -> Result<(), DbError> {
    for map in mappings {
        let Some(table) = file.table(&map.physical_table) else {
            continue;
        };
        let rows = non_empty_rows(file, table)?;
        match &map.kind {
            ObjectKind::AccumulationRegister => {
                let mut movements = Vec::new();
                for row in &rows {
                    let registrar = match &map.recorder_column {
                        Some(column) => match read_field(file, table, row, column)? {
                            Cd1Value::Binary(bytes) if !is_zero_ref(&bytes) => ref_by_id
                                .get(&bytes)
                                .cloned()
                                .unwrap_or_else(|| Ref::new("", "")),
                            _ => Ref::new("", ""),
                        },
                        None => Ref::new("", ""),
                    };
                    let mut dims = BTreeMap::new();
                    let mut resources = BTreeMap::new();
                    for column in &map.columns {
                        let value = read_typed_value(
                            file,
                            table,
                            row,
                            &column.physical_column,
                            &column.ty,
                            ref_maps,
                            any_refs,
                            table_objects,
                        )?;
                        if column.is_dimension {
                            dims.insert(column.attribute_name.clone(), value);
                        } else if let Some(n) = value.as_number() {
                            resources.insert(column.attribute_name.clone(), n);
                        }
                    }
                    let record_kind = match &map.record_kind_column {
                        Some(column) => match read_field(file, table, row, column)? {
                            Cd1Value::Number(n) => n,
                            _ => 0.0,
                        },
                        None => 0.0,
                    };
                    movements.push(Movement {
                        registrar,
                        dims,
                        resources,
                        record_kind,
                    });
                }
                db.registers.insert(map.object_name.clone(), movements);
            }
            ObjectKind::InformationRegister => {
                let mut records = Vec::new();
                for row in &rows {
                    let period = match &map.period_column {
                        Some(column) => {
                            let text = expect_date(&read_field(file, table, row, column)?, column)?;
                            if text.is_empty() {
                                None
                            } else {
                                Some(text)
                            }
                        }
                        None => None,
                    };
                    let mut dims = BTreeMap::new();
                    let mut resources = BTreeMap::new();
                    for column in &map.columns {
                        let value = read_typed_value(
                            file,
                            table,
                            row,
                            &column.physical_column,
                            &column.ty,
                            ref_maps,
                            any_refs,
                            table_objects,
                        )?;
                        if column.is_dimension {
                            dims.insert(column.attribute_name.clone(), value);
                        } else {
                            resources.insert(column.attribute_name.clone(), value);
                        }
                    }
                    records.push(InformationRecord {
                        period,
                        dims,
                        resources,
                    });
                }
                db.information_registers
                    .insert(map.object_name.clone(), records);
            }
            _ => {}
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// CONFIG stream write-back (slice 1)
// ---------------------------------------------------------------------------
//
// `CONFIG` is not a single blob: it is a metadata table whose rows are named
// files (`root`, `version`, `versions`, `<guid>`, `<guid>.0`, ...), each stored
// as a raw-DEFLATE blob in the table's blob object (see `meta::loader`). To
// edit the whole configuration as one text document, the files are wrapped in
// a line-oriented bundle:
//
//     #CONFIG-BUNDLE 1
//     #FILE root
//     #DATA {2,5f302bc2-...}
//     #FILE version
//     #DATA {2,1234}
//
// `#DATA` escapes `\`, newline and carriage return (`\\`, `\n`, `\r`); every
// other character is literal, so a file's text round-trips exactly. The UTF-8
// BOM that prefixes the stored payload is stripped when reading and restored
// when writing.

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

/// Encode files as a CONFIG bundle (one implementation lives in
/// [`crate::meta::config_edit::ConfigBundle`]).
fn encode_config_bundle(files: &[(String, String)]) -> String {
    ConfigBundle::from_files(files.to_vec()).serialize()
}

/// Decode a CONFIG bundle into its ordered file pairs.
fn decode_config_bundle(bundle: &str) -> Result<Vec<(String, String)>, DbError> {
    ConfigBundle::parse(bundle)
        .map(ConfigBundle::into_files)
        .map_err(DbError::Storage)
}

pub(crate) fn same_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Replace `target` with `tmp` (on Windows a rename cannot overwrite, so an
/// existing target is removed and the rename retried).
pub(crate) fn replace_file(tmp: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
    match std::fs::rename(tmp, target) {
        Ok(()) => Ok(()),
        Err(first) => {
            if target.exists() {
                std::fs::remove_file(target)?;
                std::fs::rename(tmp, target)
            } else {
                Err(first)
            }
        }
    }
}

/// Decode every `CONFIG` metadata file of the infobase at `source` into one
/// editable text bundle (format documented in this module's source).
///
/// Each payload is inflated with [`crate::storage::deflate::inflate_raw`], a
/// leading UTF-8 BOM is stripped and the file text is escaped line by line.
pub fn configuration_text_from_cd1(source: &std::path::Path) -> Result<String, DbError> {
    let file = Cd1File::open(source).map_err(|e| storage_err("opening source 1CD", e))?;
    let table = find_table(&file, "CONFIG")?;
    let rows = non_empty_rows(&file, table)?;
    let mut files = Vec::with_capacity(rows.len());
    for row in &rows {
        let name = expect_text(
            &read_field(&file, table, row, "FILENAME")?,
            "CONFIG.FILENAME",
        )?;
        let blob = read_field(&file, table, row, "BINARYDATA")?;
        let raw = match file.resolve_blob(table, &blob) {
            Some(Ok(bytes)) => bytes,
            Some(Err(e)) => return Err(storage_err(&format!("CONFIG {} BINARYDATA", name), e)),
            None => Vec::new(),
        };
        if raw.is_empty() {
            continue;
        }
        let decoded = match crate::storage::deflate::inflate_raw(&raw) {
            Ok(inflated) => inflated,
            Err(_) if raw.starts_with(UTF8_BOM) => raw,
            Err(e) => {
                return Err(DbError::Storage(format!(
                    "CONFIG {}: raw DEFLATE: {}",
                    name, e
                )))
            }
        };
        let text = String::from_utf8(decoded).map_err(|e| {
            DbError::Storage(format!("CONFIG {}: payload is not UTF-8: {}", name, e))
        })?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
        files.push((name, text));
    }
    if files.is_empty() {
        return Err(DbError::Storage(
            "CONFIG table has no metadata files".to_string(),
        ));
    }
    Ok(encode_config_bundle(&files))
}

/// Write `config_text` (as produced by [`configuration_text_from_cd1`]) into a
/// copy of `source`, saved as `target`.
///
/// Every `CONFIG` metadata file named in the bundle is re-encoded as
/// `UTF-8 BOM + text`, compressed with raw DEFLATE stored blocks
/// ([`crate::storage::deflate::encode`]), appended to the CONFIG blob object
/// and referenced from its row (`BINARYDATA` offset/size, `DATASIZE`). The
/// source file is only read; the result goes to a temporary file next to
/// `target` and is renamed into place on success, so a failure leaves no
/// partial target. `target` must not resolve to `source`.
pub fn save_configuration_to_copy(
    source: &std::path::Path,
    target: &std::path::Path,
    config_text: &str,
) -> Result<(), DbError> {
    if same_path(source, target) {
        return Err(DbError::Storage(format!(
            "refusing to overwrite the source infobase {}",
            source.display()
        )));
    }
    let edits = decode_config_bundle(config_text)?;
    let file = Cd1File::open(source).map_err(|e| storage_err("opening source 1CD", e))?;
    let table = find_table(&file, "CONFIG")?.clone();

    // Rows are matched by FILENAME, exactly like `meta::loader` locates the
    // CONFIG metadata files.
    let source_rows = file
        .table_rows(&table)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    let mut live: Vec<(usize, String)> = Vec::new();
    for (i, row) in source_rows.iter().enumerate() {
        if row.is_empty() {
            continue;
        }
        let name = expect_text(&read_field(&file, &table, row, "FILENAME")?, "CONFIG.FILENAME")?;
        live.push((i, name));
    }
    for (name, _) in &edits {
        if !live.iter().any(|(_, n)| n == name) {
            return Err(DbError::Storage(format!(
                "CONFIG file {:?} from the bundle is not present in {}",
                name,
                source.display()
            )));
        }
    }

    let mut writer = Cd1Writer::new(&file);
    let mut rows = writer
        .table_rows(&table)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;
    for (idx, name) in &live {
        let Some((_, text)) = edits.iter().find(|(n, _)| n == name) else {
            continue;
        };
        let payload_text = format!("\u{feff}{}", text);
        let payload = crate::storage::deflate::encode(payload_text.as_bytes());
        let row = rows
            .get_mut(*idx)
            .ok_or_else(|| DbError::Storage(format!("CONFIG row {} disappeared", idx)))?;
        writer
            .rewrite_blob_field(&table, row, "BINARYDATA", &payload)
            .map_err(|e| storage_err(&format!("CONFIG {} BINARYDATA", name), e))?;
        if table.field("DATASIZE").is_some() {
            writer
                .set_row_value(&table, row, "DATASIZE", &Cd1Value::Number(payload.len() as f64))
                .map_err(|e| storage_err(&format!("CONFIG {} DATASIZE", name), e))?;
        }
    }
    writer
        .write_table_rows(&table, &rows)
        .map_err(|e| storage_err(&format!("table {}", table.name), e))?;

    let target_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("target.1CD");
    let tmp = target.with_file_name(format!(".{}.{}.tmp", target_name, std::process::id()));
    let result = writer
        .save(&tmp)
        .map_err(|e| storage_err("writing temporary 1CD", e))
        .and_then(|()| {
            replace_file(&tmp, target)
                .map_err(|e| DbError::Storage(format!("renaming temporary 1CD: {}", e)))
        });
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::config_edit::CONFIG_BUNDLE_BANNER;
    use crate::meta::loader::AttributeColumnMapping;
    use crate::storage::DateTime;

    fn row_with(line: i64) -> TabularRow {
        let mut row = TabularRow::new();
        row.insert("line".into(), Value::Number(line as f64));
        row
    }

    #[test]
    fn extracts_text_and_scalar_values() {
        assert_eq!(
            expect_text(&Cd1Value::Text("Демо-товар".into()), "desc").unwrap(),
            "Демо-товар"
        );
        assert_eq!(expect_text(&Cd1Value::Null, "desc").unwrap(), "");
        assert!(expect_text(&Cd1Value::Number(1.0), "desc").is_err());

        assert!(expect_bool(&Cd1Value::Bool(true), "flag").unwrap());
        assert!(!expect_bool(&Cd1Value::Null, "flag").unwrap());
        assert!(expect_bool(&Cd1Value::Text("x".into()), "flag").is_err());

        assert_eq!(expect_number(&Cd1Value::Number(2.5), "n").unwrap(), 2.5);
        assert_eq!(expect_number(&Cd1Value::Null, "n").unwrap(), 0.0);
        assert!(expect_number(&Cd1Value::Bool(true), "n").is_err());

        let dt = Cd1Value::DateTime(DateTime {
            year: 2026,
            month: 12,
            day: 15,
            hour: 13,
            minute: 19,
            second: 13,
        });
        assert_eq!(expect_date(&dt, "date").unwrap(), "15.12.2026 13:19:13");
        assert_eq!(expect_date(&Cd1Value::Null, "date").unwrap(), "");
    }

    #[test]
    fn resolves_refs_and_zero_ids() {
        let mut map = HashMap::new();
        let id = vec![1u8; 16];
        map.insert(id.clone(), "000000001".to_string());

        assert_eq!(
            resolve_catalog_ref(&id, &map, "Номенклатура"),
            Value::Ref(Ref::new("Номенклатура", "000000001"))
        );
        let zero = [0u8; 16];
        assert!(is_zero_ref(&zero));
        assert_eq!(
            resolve_catalog_ref(&zero, &map, "Номенклатура"),
            Value::Ref(Ref::new("Номенклатура", ""))
        );
        let unknown = [7u8; 16];
        assert!(!is_zero_ref(&unknown));
        assert_eq!(
            resolve_catalog_ref(&unknown, &map, "Номенклатура"),
            Value::Undefined
        );
    }

    #[test]
    fn sorts_tabular_lines_by_line_number() {
        let sorted = sort_lines(vec![(3, row_with(3)), (1, row_with(1)), (2, row_with(2))]);
        let lines: Vec<i64> = sorted
            .iter()
            .map(|r| r.get("line").and_then(|v| v.as_number()).unwrap() as i64)
            .collect();
        assert_eq!(lines, vec![1, 2, 3]);
    }

    #[test]
    fn computes_next_counters_from_loaded_numbers() {
        assert_eq!(
            next_counter_from_codes(["000000001", "000000002"]),
            3
        );
        assert_eq!(
            next_counter_from_codes(["000000010", "000000002", "bad"]),
            11
        );
        assert_eq!(next_counter_from_codes(std::iter::empty()), 1);
    }

    // Keep the old column-mapping shape referenced by this helper test so the
    // generic mapping contract stays explicit.
    #[test]
    fn typed_value_uses_mapping_columns() {
        let ty = TypeDef::Ref {
            object: "Номенклатура".into(),
        };
        let col = AttributeColumnMapping {
            attribute_name: "Номенклатура".into(),
            attribute_guid: None,
            db_name_id: Some(59),
            schema_field: "Fld59".into(),
            physical_column: "_FLD59RREF".into(),
            confirmed_by_guid: true,
            ty: ty.clone(),
        };
        assert_eq!(col.schema_field, "Fld59");
        assert_eq!(col.physical_column, "_FLD59RREF");
        assert!(col.confirmed_by_guid);
        let mut ref_maps = HashMap::new();
        let mut ids = HashMap::new();
        ids.insert(vec![1u8; 16], "000000001".to_string());
        ref_maps.insert("номенклатура".to_string(), ids);
        assert_eq!(
            resolve_ref_value(&[1u8; 16], "Номенклатура", &ref_maps),
            Value::Ref(Ref::new("Номенклатура", "000000001"))
        );
    }

    #[test]
    fn loads_real_infobase_data_driven_when_available() {
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = Cd1File::open(path).unwrap();
        let (config, mut db) = load_database(&file).unwrap();
        assert_eq!(config.object("Номенклатура").unwrap().kind, ObjectKind::Catalog);
        assert_eq!(config.object("Заказы").unwrap().kind, ObjectKind::Document);
        assert_eq!(db.catalog_items("Номенклатура").len(), 2);
        assert_eq!(db.documents("Заказы").len(), 2);
        assert_eq!(db.documents("Заказы")[0].number, "000000001");
        assert_eq!(db.documents("Заказы")[0].date, "15.12.2026 13:19:13");
        assert!(db.documents("Заказы")[0].posted);
        assert_eq!(db.documents("Заказы")[1].number, "000000002");
        assert_eq!(db.documents("Заказы")[1].date, "15.12.2026 13:28:38");
        assert!(!db.documents("Заказы")[1].posted);

        let rows = db.documents("Заказы")[0].tabular_rows("Товары");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].get("Номенклатура"),
            Some(&Value::Ref(Ref::new("Номенклатура", "000000001")))
        );
        assert_eq!(rows[0].get("Цена"), Some(&Value::Number(100.0)));
        assert_eq!(rows[0].get("Количество"), Some(&Value::Number(2.0)));
        assert_eq!(rows[0].get("Скидка"), Some(&Value::Number(10.0)));
        assert_eq!(rows[0].get("Сумма"), Some(&Value::Number(180.0)));

        let rows2 = db.documents("Заказы")[1].tabular_rows("Товары");
        assert_eq!(rows2.len(), 3);
        assert_eq!(
            rows2[0].get("Номенклатура"),
            Some(&Value::Ref(Ref::new("Номенклатура", "000000001")))
        );
        // W23-B: the typed 1CD loader keeps an empty reference distinct from
        // NULL/Undefined: rows whose reference column is a zero GUID resolve to
        // an empty reference of the attribute's type (`Ref(obj, "")`).
        assert_eq!(
            rows2[1].get("Номенклатура"),
            Some(&Value::Ref(Ref::new("Номенклатура", "")))
        );
        assert_eq!(
            rows2[2].get("Номенклатура"),
            Some(&Value::Ref(Ref::new("Номенклатура", "")))
        );

        // Auto-numbering continues after the largest loaded numbers.
        let next_cat = db
            .create_catalog_item("Номенклатура", "", "Новый товар")
            .unwrap();
        assert_eq!(next_cat.key, "000000003");
        let new_doc = db.new_document("Заказы").unwrap();
        let next_doc = db.save_document("Заказы", new_doc).unwrap();
        assert_eq!(next_doc, "000000003");
    }

    #[test]
    fn load_demo_with_modeled_config_still_works_when_available() {
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = Cd1File::open(path).unwrap();
        let config = crate::meta::demo::demo_configuration();
        let db = load_demo(&file, &config).unwrap();
        assert_eq!(db.catalog_items("Номенклатура").len(), 2);
        assert_eq!(db.documents("Заказы").len(), 2);
        assert_eq!(db.documents("Заказы")[0].tabular_rows("Товары").len(), 1);
    }

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "remove1c-{}-{}-{}",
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

    #[test]
    fn saves_modified_documents_and_tabular_sections_to_a_copy() {
        let real = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !real.exists() {
            return;
        }
        let dir = TempDir::new("persist-save");
        let source_path = dir.0.join("source.1CD");
        let target_path = dir.0.join("target.1CD");
        std::fs::copy(real, &source_path).unwrap();

        let file = Cd1File::open(&source_path).unwrap();
        let (_config, mut db) = load_from_cd1(&file).unwrap();
        let other_before = db.document("Заказы", "000000002").unwrap().clone();
        let catalog_before = db.catalog_item("Номенклатура", "000000001").unwrap().clone();

        {
            let doc = db.document_mut("Заказы", "000000001").unwrap();
            doc.date = "01.02.2026 10:20:30".into();
            doc.number = "000000009".into();
            doc.posted = false;
            let lines = doc.tabular_rows_mut("Товары");
            lines[0].insert("Количество".into(), Value::Number(5.0));
            let mut extra = TabularRow::new();
            extra.insert(
                "Номенклатура".into(),
                Value::Ref(Ref::new("Номенклатура", "000000002")),
            );
            extra.insert("Цена".into(), Value::Number(50.0));
            extra.insert("Количество".into(), Value::Number(3.0));
            extra.insert("Скидка".into(), Value::Number(0.0));
            extra.insert("Сумма".into(), Value::Number(150.0));
            lines.push(extra);
        }
        db.document_mut("Заказы", "000000002")
            .unwrap()
            .tabular_rows_mut("Товары")
            .pop();

        let new_number = {
            let mut doc = db.new_document("Заказы").unwrap();
            let mut line = TabularRow::new();
            line.insert(
                "Номенклатура".into(),
                Value::Ref(Ref::new("Номенклатура", "000000001")),
            );
            line.insert("Количество".into(), Value::Number(1.0));
            doc.tabular_rows_mut("Товары").push(line);
            db.save_document("Заказы", doc).unwrap()
        };
        let new_catalog = db
            .create_catalog_item("Номенклатура", "", "Новый товар")
            .unwrap();

        save_to_cd1(&db, &file, &target_path).unwrap();

        let saved = Cd1File::open(&target_path).unwrap();
        assert_eq!(
            saved.total_pages as u64 * saved.page_size as u64,
            std::fs::metadata(&target_path).unwrap().len()
        );
        let (_config2, db2) = load_from_cd1(&saved).unwrap();

        let doc = db2
            .document("Заказы", "000000009")
            .expect("renumbered document");
        assert_eq!(doc.date, "01.02.2026 10:20:30");
        assert!(!doc.posted);
        let lines = doc.tabular_rows("Товары");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].get("Количество"), Some(&Value::Number(5.0)));
        assert_eq!(lines[1].get("Сумма"), Some(&Value::Number(150.0)));

        let other = db2.document("Заказы", "000000002").unwrap();
        assert_eq!(other.number, other_before.number);
        assert_eq!(other.date, other_before.date);
        assert_eq!(other.posted, other_before.posted);
        assert_eq!(
            other.tabular_rows("Товары").len(),
            other_before.tabular_rows("Товары").len() - 1
        );

        let catalog = db2.catalog_item("Номенклатура", "000000001").unwrap();
        assert_eq!(catalog.description, catalog_before.description);
        assert_eq!(catalog.marked, catalog_before.marked);

        let added = db2.document("Заказы", &new_number).expect("new document");
        assert_eq!(added.tabular_rows("Товары").len(), 1);
        assert!(db2.catalog_item("Номенклатура", &new_catalog.key).is_some());
    }

    // ---- CONFIG stream write-back -----------------------------------------

    fn real_infobase() -> Option<std::path::PathBuf> {
        let path = std::path::PathBuf::from(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        path.exists().then_some(path)
    }

    fn bundle_section(bundle: &str, name: &str) -> String {
        decode_config_bundle(bundle)
            .unwrap()
            .into_iter()
            .find(|(n, _)| n == name)
            .unwrap_or_else(|| panic!("bundle has no {:?} section", name))
            .1
    }

    fn with_bundle_section(bundle: &str, name: &str, text: &str) -> String {
        let mut found = false;
        let files: Vec<(String, String)> = decode_config_bundle(bundle)
            .unwrap()
            .into_iter()
            .map(|(n, t)| {
                if n == name {
                    found = true;
                    (n, text.to_string())
                } else {
                    (n, t)
                }
            })
            .collect();
        assert!(found, "bundle has no {:?} section", name);
        encode_config_bundle(&files)
    }

    fn copy_real_infobase(tag: &str) -> Option<(TempDir, std::path::PathBuf)> {
        let real = real_infobase()?;
        let dir = TempDir::new(tag);
        let source = dir.0.join("source.1CD");
        std::fs::copy(&real, &source).unwrap();
        Some((dir, source))
    }

    #[test]
    fn config_bundle_round_trips_text() {
        let files = vec![
            ("root".to_string(), "{2,guid,}".to_string()),
            (
                "weird".to_string(),
                "line1\r\nline2\nback\\slash\u{feff}".to_string(),
            ),
            ("empty".to_string(), String::new()),
        ];
        let bundle = encode_config_bundle(&files);
        assert_eq!(decode_config_bundle(&bundle).unwrap(), files);
    }

    #[test]
    fn config_bundle_rejects_malformed_text() {
        assert!(decode_config_bundle("").is_err());
        assert!(decode_config_bundle("#CONFIG-BUNDLE 1\n#DATA x\n").is_err());
        assert!(decode_config_bundle("#CONFIG-BUNDLE 1\n#FILE root\n").is_err());
        assert!(decode_config_bundle("#CONFIG-BUNDLE 1\n#FILE root\n#DATA bad\\q\n").is_err());
        assert!(decode_config_bundle("#CONFIG-BUNDLE 1\njunk\n").is_err());
    }

    #[test]
    fn reads_config_bundle_from_real_infobase() {
        let Some((_dir, source)) = copy_real_infobase("config-read") else {
            return;
        };
        let text = configuration_text_from_cd1(&source).unwrap();
        assert!(text.starts_with(CONFIG_BUNDLE_BANNER));
        let files = decode_config_bundle(&text).unwrap();
        assert!(files.len() >= 2);
        assert!(files.iter().any(|(n, _)| n == "root"));
        let version = bundle_section(&text, "version");
        assert!(
            version.trim_start().starts_with('{'),
            "version text {:?}",
            version
        );
    }

    #[test]
    fn saves_configuration_copy_with_identical_text() {
        let Some((_dir, source)) = copy_real_infobase("config-same") else {
            return;
        };
        let target = source.with_file_name("target.1CD");
        let before = std::fs::read(&source).unwrap();
        let text = configuration_text_from_cd1(&source).unwrap();
        let config_before = load_configuration(&Cd1File::open(&source).unwrap()).unwrap();

        save_configuration_to_copy(&source, &target, &text).unwrap();

        assert_eq!(std::fs::read(&source).unwrap(), before, "source was modified");
        let saved = Cd1File::open(&target).unwrap();
        let config_after = load_configuration(&saved).unwrap();
        assert_eq!(config_after.name, config_before.name);
        assert_eq!(config_after.objects.len(), config_before.objects.len());
        for obj in &config_before.objects {
            let other = config_after
                .object(&obj.name)
                .unwrap_or_else(|| panic!("object {:?} disappeared", obj.name));
            assert_eq!(other.attributes.len(), obj.attributes.len());
            for attr in &obj.attributes {
                assert_eq!(other.attribute(&attr.name), Some(attr));
            }
        }
        assert_eq!(config_after, config_before);
    }

    #[test]
    fn saves_changed_configuration_text_and_reload_shows_it() {
        let Some((_dir, source)) = copy_real_infobase("config-changed") else {
            return;
        };
        let target = source.with_file_name("target.1CD");
        let text = configuration_text_from_cd1(&source).unwrap();
        assert_ne!(bundle_section(&text, "version"), "{2,424242}");
        let changed = with_bundle_section(&text, "version", "{2,424242}");

        save_configuration_to_copy(&source, &target, &changed).unwrap();

        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        assert_eq!(config.version, "424242");
    }

    #[test]
    fn refuses_to_write_configuration_over_source() {
        let Some((dir, source)) = copy_real_infobase("config-refuse") else {
            return;
        };
        let before = std::fs::read(&source).unwrap();
        let text = configuration_text_from_cd1(&source).unwrap();
        assert!(save_configuration_to_copy(&source, &source, &text).is_err());
        // Same file through a non-normalized path is refused too.
        let alias = dir.0.join(".").join("source.1CD");
        assert!(save_configuration_to_copy(&source, &alias, &text).is_err());
        assert_eq!(std::fs::read(&source).unwrap(), before);
    }

    #[test]
    fn failed_configuration_save_leaves_no_partial_target() {
        let Some((_dir, source)) = copy_real_infobase("config-partial") else {
            return;
        };
        let target = source.with_file_name("target.1CD");
        let text = configuration_text_from_cd1(&source).unwrap();
        let unknown = format!("{}#FILE no-such-file\n#DATA x\n", text);
        assert!(save_configuration_to_copy(&source, &target, &unknown).is_err());
        assert!(!target.exists(), "target left behind after unknown file");
        assert!(save_configuration_to_copy(&source, &target, "not a bundle").is_err());
        assert!(!target.exists(), "target left behind after bad bundle");
    }

    #[test]
    fn replaces_an_existing_target_file() {
        let Some((_dir, source)) = copy_real_infobase("config-replace") else {
            return;
        };
        let target = source.with_file_name("target.1CD");
        std::fs::write(&target, b"old contents").unwrap();
        let text = configuration_text_from_cd1(&source).unwrap();
        save_configuration_to_copy(&source, &target, &text).unwrap();
        assert_ne!(std::fs::read(&target).unwrap(), b"old contents");
        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        assert!(!config.objects.is_empty());
    }

    // ---- Register tables --------------------------------------------------

    use crate::core::db::PostingRule;
    use crate::storage::cd1::{Cd1Field, FieldType};

    fn field_size(ftype: FieldType, length: u32) -> usize {
        match ftype {
            FieldType::Binary => length as usize,
            FieldType::Bool => 1,
            FieldType::Numeric => length as usize / 2 + 1,
            FieldType::TextFixed => length as usize * 2,
            FieldType::TextVar => length as usize * 2 + 2,
            FieldType::Version => 16,
            FieldType::Number64 | FieldType::Integer64 => 8,
            FieldType::DateTime => 7,
        }
    }

    fn test_table(name: &str, specs: &[(&str, FieldType, u32, u32)]) -> Cd1Table {
        let mut offset = 1usize;
        let mut fields = Vec::new();
        for (field_name, ftype, length, precision) in specs {
            let data_length = field_size(*ftype, *length);
            fields.push(Cd1Field {
                name: (*field_name).into(),
                ftype: *ftype,
                null_exists: false,
                length: *length,
                precision: *precision,
                case_sensitive: true,
                data_offset: offset,
                data_length,
            });
            offset += data_length;
        }
        Cd1Table {
            name: name.into(),
            fields,
            data_page: 0,
            blob_page: 0,
            index_page: 0,
            row_length: offset.max(5),
        }
    }

    fn type_code(ftype: FieldType) -> &'static str {
        match ftype {
            FieldType::Binary => "B",
            FieldType::Bool => "L",
            FieldType::Numeric => "N",
            FieldType::TextFixed => "NC",
            FieldType::TextVar => "NVC",
            FieldType::Version => "RV",
            FieldType::Number64 => "NT",
            FieldType::Integer64 => "I",
            FieldType::DateTime => "DT",
        }
    }

    fn describe_table(table: &Cd1Table) -> String {
        let fields: Vec<String> = table
            .fields
            .iter()
            .map(|f| {
                format!(
                    "{{\"{}\",\"{}\",0,{},{},\"CS\"}}",
                    f.name,
                    type_code(f.ftype),
                    f.length,
                    f.precision
                )
            })
            .collect();
        format!(
            "{{\"{}\",0,\n{{\"Fields\",\n{}}},\n{{\"Indexes\",\n}},\n{{\"Recordlock\",\"0\"}},\n{{\"Files\",{},0,0}}\n}}",
            table.name,
            fields.join(",\n"),
            table.data_page
        )
    }

    fn write_object_header(data: &mut [u8], page_size: usize, page: u32, length: usize, pages: &[u32]) {
        let base = page as usize * page_size;
        data[base] = 0x1C;
        data[base + 1] = 0xFD;
        data[base + 2..base + 4].copy_from_slice(&0u16.to_le_bytes());
        data[base + 16..base + 24].copy_from_slice(&(length as u64).to_le_bytes());
        for (i, p) in pages.iter().enumerate() {
            let o = base + 24 + i * 4;
            data[o..o + 4].copy_from_slice(&p.to_le_bytes());
        }
    }

    /// Minimal valid `1Cv8.1CD` containing the given (initially empty) tables.
    fn build_test_cd1(mut tables: Vec<Cd1Table>) -> Vec<u8> {
        const PAGE: usize = 4096;
        let mut next = 3u32; // 0 header, 1 unused, 2 root object header
        for table in &mut tables {
            table.data_page = next;
            next += 1;
        }
        let descriptions: Vec<String> = tables.iter().map(describe_table).collect();
        let dir_len = 36 + tables.len() * 4;
        let dir_chunks = dir_len.div_ceil(250);
        let mut offsets = Vec::new();
        let mut chunk = 1 + dir_chunks;
        for desc in &descriptions {
            offsets.push(chunk as i32);
            chunk += desc.len().div_ceil(250);
        }
        let mut directory = vec![0u8; dir_len];
        directory[32..36].copy_from_slice(&(tables.len() as i32).to_le_bytes());
        for (i, off) in offsets.iter().enumerate() {
            directory[36 + i * 4..40 + i * 4].copy_from_slice(&off.to_le_bytes());
        }
        let mut root = vec![0u8; 256]; // chunk 0 is unused: the directory starts at chunk 1
        root.resize(256 + dir_chunks * 256, 0);
        for c in 0..dir_chunks {
            let base = (1 + c) * 256;
            let next_chunk = if c + 1 < dir_chunks {
                (1 + c + 1) as u32
            } else {
                0
            };
            root[base..base + 4].copy_from_slice(&next_chunk.to_le_bytes());
            let part = &directory[c * 250..((c + 1) * 250).min(directory.len())];
            root[base + 4..base + 6].copy_from_slice(&(part.len() as i16).to_le_bytes());
            root[base + 6..base + 6 + part.len()].copy_from_slice(part);
        }
        for desc in &descriptions {
            let bytes = desc.as_bytes();
            let chunks = bytes.len().div_ceil(250);
            let start_chunk = root.len() / 256;
            root.resize(root.len() + chunks * 256, 0);
            for c in 0..chunks {
                let base = (start_chunk + c) * 256;
                let next_chunk = if c + 1 < chunks {
                    (start_chunk + c + 1) as u32
                } else {
                    0
                };
                root[base..base + 4].copy_from_slice(&next_chunk.to_le_bytes());
                let part = &bytes[c * 250..((c + 1) * 250).min(bytes.len())];
                root[base + 4..base + 6].copy_from_slice(&(part.len() as i16).to_le_bytes());
                root[base + 6..base + 6 + part.len()].copy_from_slice(part);
            }
        }
        let root_pages = root.len().div_ceil(PAGE);
        let root_data_pages: Vec<u32> =
            (0..root_pages).map(|i| next + i as u32).collect();
        next += root_pages as u32;
        let total = next as usize;
        let mut data = vec![0u8; total * PAGE];
        data[0..8].copy_from_slice(b"1CDBMSV8");
        data[8..12].copy_from_slice(&[8, 3, 8, 0]);
        data[12..16].copy_from_slice(&(total as u32).to_le_bytes());
        data[20..24].copy_from_slice(&(PAGE as u32).to_le_bytes());
        write_object_header(&mut data, PAGE, 2, root.len(), &root_data_pages);
        for (i, page) in root_data_pages.iter().enumerate() {
            let start = i * PAGE;
            let end = (start + PAGE).min(root.len());
            let base = *page as usize * PAGE;
            data[base..base + end - start].copy_from_slice(&root[start..end]);
        }
        for table in &tables {
            write_object_header(&mut data, PAGE, table.data_page, 0, &[]);
        }
        data
    }

    fn open_test_file(tables: Vec<Cd1Table>) -> (TempDir, std::path::PathBuf, Cd1File) {
        let dir = TempDir::new("register");
        let path = dir.0.join("source.1CD");
        std::fs::write(&path, build_test_cd1(tables)).unwrap();
        let file = Cd1File::open(&path).unwrap();
        (dir, path, file)
    }

    fn non_empty_rows_of(file: &Cd1File, table_name: &str) -> Vec<Cd1Row> {
        let table = file.table(table_name).unwrap();
        file.table_rows(table)
            .unwrap()
            .into_iter()
            .filter(|r| !r.is_empty())
            .collect()
    }

    fn register_mapping() -> RegisterMapping {
        let columns = vec![
            RegisterColumnMapping {
                attribute_name: "Номенклатура".into(),
                physical_column: "_FLD1RREF".into(),
                ty: TypeDef::Ref {
                    object: "Номенклатура".into(),
                },
                is_dimension: true,
            },
            RegisterColumnMapping {
                attribute_name: "Количество".into(),
                physical_column: "_FLD2".into(),
                ty: TypeDef::Number {
                    length: 15,
                    precision: 0,
                },
                is_dimension: false,
            },
        ];
        RegisterMapping {
            object_name: "ОстаткиТоваров".into(),
            kind: ObjectKind::AccumulationRegister,
            physical_table: "_AccumRg1".into(),
            period_column: Some("_PERIOD".into()),
            recorder_column: Some("_RECORDER".into()),
            line_no_column: Some("_LINENO".into()),
            active_column: Some("_ACTIVE".into()),
            record_kind_column: Some("_RECORDKIND".into()),
            columns: columns.clone(),
            totals: Some(RegisterTotalsMapping {
                physical_table: "_AccumRgT1".into(),
                period_column: Some("_PERIOD".into()),
                columns,
            }),
            turnovers: None,
            create_schema: None,
        }
    }

    fn accumulation_tables() -> Vec<Cd1Table> {
        vec![
            test_table(
                "_AccumRg1",
                &[
                    ("_PERIOD", FieldType::DateTime, 0, 0),
                    ("_RECORDER", FieldType::Binary, 16, 0),
                    ("_LINENO", FieldType::Numeric, 9, 0),
                    ("_ACTIVE", FieldType::Bool, 0, 0),
                    ("_RECORDKIND", FieldType::Numeric, 1, 0),
                    ("_FLD1RREF", FieldType::Binary, 16, 0),
                    ("_FLD2", FieldType::Numeric, 15, 0),
                ],
            ),
            test_table(
                "_AccumRgT1",
                &[
                    ("_PERIOD", FieldType::DateTime, 0, 0),
                    ("_FLD1RREF", FieldType::Binary, 16, 0),
                    ("_FLD2", FieldType::Numeric, 15, 0),
                ],
            ),
        ]
    }

    /// Posted document with one movement, plus raw id maps for its catalog
    /// item and document.
    fn posted_db() -> (Db, Ref, String, Vec<u8>, Vec<u8>) {
        let mut db = Db::new(crate::meta::demo::demo_configuration());
        let item = db
            .create_catalog_item("Номенклатура", "", "Товар")
            .unwrap();
        let mut doc = db.new_document("Заказы").unwrap();
        doc.date = "15.12.2026 13:19:13".into();
        let mut row = TabularRow::new();
        row.insert("Номенклатура".into(), Value::Ref(item.clone()));
        row.insert("Количество".into(), Value::Number(2.0));
        doc.tabular_rows_mut("Товары").push(row);
        let number = db.save_document("Заказы", doc).unwrap();
        db.add_posting_rule(PostingRule {
            document: "Заказы".into(),
            tabular_section: "Товары".into(),
            register: "ОстаткиТоваров".into(),
            dim_map: vec![("Номенклатура".into(), "Номенклатура".into())],
            resource_map: vec![("Количество".into(), "Количество".into())],
        });
        db.post_document("Заказы", &number).unwrap();
        let doc_id = vec![0x11u8; 16];
        let item_id = vec![0x22u8; 16];
        (db, item, number, doc_id, item_id)
    }

    fn ref_ids_for(item: &Ref, number: &str, doc_id: &[u8], item_id: &[u8]) -> HashMap<String, HashMap<String, Vec<u8>>> {
        let mut out = HashMap::new();
        out.insert(
            "заказы".to_string(),
            HashMap::from([(number.to_string(), doc_id.to_vec())]),
        );
        out.insert(
            "номенклатура".to_string(),
            HashMap::from([(item.key.clone(), item_id.to_vec())]),
        );
        out
    }

    fn ref_maps_for(item: &Ref, item_id: &[u8]) -> HashMap<String, HashMap<Vec<u8>, String>> {
        HashMap::from([(
            "номенклатура".to_string(),
            HashMap::from([(item_id.to_vec(), item.key.clone())]),
        )])
    }

    fn save_registers_to(db: &Db, file: &Cd1File, target: &std::path::Path, mapping: &RegisterMapping, ref_ids: &HashMap<String, HashMap<String, Vec<u8>>>) {
        let mut writer = Cd1Writer::new(file);
        save_registers(file, &mut writer, db, std::slice::from_ref(mapping), ref_ids).unwrap();
        writer.save(target).unwrap();
    }

    #[test]
    fn register_movement_round_trips_through_cd1() {
        let (_dir, _source_path, file) = open_test_file(accumulation_tables());
        let target_dir = TempDir::new("register-target");
        let target = target_dir.0.join("target.1CD");
        let (db, item, number, doc_id, item_id) = posted_db();
        let mapping = register_mapping();
        let ref_ids = ref_ids_for(&item, &number, &doc_id, &item_id);
        save_registers_to(&db, &file, &target, &mapping, &ref_ids);

        let saved = Cd1File::open(&target).unwrap();
        let mut reloaded = Db::new(crate::meta::demo::demo_configuration());
        let ref_by_id = HashMap::from([
            (doc_id.clone(), Ref::new("Заказы", &number)),
            (item_id.clone(), item.clone()),
        ]);
        load_registers(&saved, &mut reloaded, &[mapping], &ref_by_id, &ref_maps_for(&item, &item_id), &HashMap::new(), &HashMap::new()).unwrap();

        let movements = reloaded.register_movements("ОстаткиТоваров");
        assert_eq!(movements.len(), 1);
        assert_eq!(movements[0].registrar, Ref::new("Заказы", &number));
        assert_eq!(movements[0].dims.get("Номенклатура"), Some(&Value::Ref(item)));
        assert_eq!(movements[0].resources.get("Количество"), Some(&2.0));
    }

    #[test]
    fn register_period_registrar_and_balance_totals_are_written() {
        let (_dir, _source_path, file) = open_test_file(accumulation_tables());
        let target_dir = TempDir::new("register-period");
        let target = target_dir.0.join("target.1CD");
        let (db, item, number, doc_id, item_id) = posted_db();
        let mapping = register_mapping();
        save_registers_to(&db, &file, &target, &mapping, &ref_ids_for(&item, &number, &doc_id, &item_id));

        let saved = Cd1File::open(&target).unwrap();
        let table = saved.table("_AccumRg1").unwrap();
        let rows = non_empty_rows_of(&saved, "_AccumRg1");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            saved.value(table, &rows[0], "_PERIOD").unwrap(),
            Cd1Value::DateTime(parse_date_text("15.12.2026 13:19:13").unwrap().unwrap())
        );
        assert_eq!(
            saved.value(table, &rows[0], "_RECORDER").unwrap(),
            Cd1Value::Binary(doc_id)
        );
        assert_eq!(
            saved.value(table, &rows[0], "_FLD1RREF").unwrap(),
            Cd1Value::Binary(item_id)
        );
        assert_eq!(
            saved.value(table, &rows[0], "_FLD2").unwrap(),
            Cd1Value::Number(2.0)
        );

        let totals = saved.table("_AccumRgT1").unwrap();
        let total_rows = non_empty_rows_of(&saved, "_AccumRgT1");
        assert_eq!(total_rows.len(), 1, "one balance row per dimension set");
        assert_eq!(
            saved.value(totals, &total_rows[0], "_FLD2").unwrap(),
            Cd1Value::Number(2.0)
        );
        assert_eq!(
            saved.value(totals, &total_rows[0], "_PERIOD").unwrap(),
            Cd1Value::DateTime(parse_date_text("15.12.2026 13:19:13").unwrap().unwrap())
        );
    }

    #[test]
    fn register_record_kind_round_trips_and_signed_totals() {
        let (_dir, _source_path, file) = open_test_file(accumulation_tables());
        let target_dir = TempDir::new("register-kind");
        let target = target_dir.0.join("target.1CD");
        let (mut db, item, number, doc_id, item_id) = posted_db();
        db.registers
            .get_mut("ОстаткиТоваров")
            .unwrap()
            .push(Movement {
                registrar: Ref::new("Заказы", &number),
                dims: BTreeMap::from([("Номенклатура".into(), Value::Ref(item.clone()))]),
                resources: BTreeMap::from([("Количество".into(), 1.0)]),
                record_kind: 1.0,
            });
        let mapping = register_mapping();
        let ref_ids = ref_ids_for(&item, &number, &doc_id, &item_id);
        save_registers_to(&db, &file, &target, &mapping, &ref_ids);

        let saved = Cd1File::open(&target).unwrap();
        let table = saved.table("_AccumRg1").unwrap();
        let rows = non_empty_rows_of(&saved, "_AccumRg1");
        assert_eq!(rows.len(), 2);
        assert_eq!(
            saved.value(table, &rows[0], "_RECORDKIND").unwrap(),
            Cd1Value::Number(0.0)
        );
        assert_eq!(
            saved.value(table, &rows[1], "_RECORDKIND").unwrap(),
            Cd1Value::Number(1.0)
        );
        // Totals are signed: 2 (приход) - 1 (расход) = 1.
        let totals = saved.table("_AccumRgT1").unwrap();
        let total_rows = non_empty_rows_of(&saved, "_AccumRgT1");
        assert_eq!(total_rows.len(), 1);
        assert_eq!(
            saved.value(totals, &total_rows[0], "_FLD2").unwrap(),
            Cd1Value::Number(1.0)
        );

        let mut reloaded = Db::new(crate::meta::demo::demo_configuration());
        let ref_by_id = HashMap::from([
            (doc_id, Ref::new("Заказы", &number)),
            (item_id.clone(), item.clone()),
        ]);
        load_registers(
            &saved,
            &mut reloaded,
            &[mapping],
            &ref_by_id,
            &ref_maps_for(&item, &item_id),
            &HashMap::new(),
            &HashMap::new(),
        )
        .unwrap();
        let movements = reloaded.register_movements("ОстаткиТоваров");
        assert_eq!(movements.len(), 2);
        assert_eq!(movements[0].record_kind, 0.0);
        assert_eq!(movements[1].record_kind, 1.0);
    }

    #[test]
    fn register_totals_sum_movements_of_the_same_dimension() {
        let (_dir, _source_path, file) = open_test_file(accumulation_tables());
        let target_dir = TempDir::new("register-sum");
        let target = target_dir.0.join("target.1CD");
        let (mut db, item, number, doc_id, item_id) = posted_db();
        // A second movement for the same item (another document).
        let mut doc = db.new_document("Заказы").unwrap();
        doc.date = "16.12.2026 10:00:00".into();
        let second = db.save_document("Заказы", doc).unwrap();
        db.registers
            .entry("ОстаткиТоваров".into())
            .or_default()
            .push(Movement {
                registrar: Ref::new("Заказы", &second),
                dims: BTreeMap::from([("Номенклатура".into(), Value::Ref(item.clone()))]),
                resources: BTreeMap::from([("Количество".into(), 3.0)]),
                record_kind: 0.0,
            });
        let mapping = register_mapping();
        let mut ref_ids = ref_ids_for(&item, &number, &doc_id, &item_id);
        ref_ids
            .get_mut("заказы")
            .unwrap()
            .insert(second.clone(), vec![0x33u8; 16]);
        save_registers_to(&db, &file, &target, &mapping, &ref_ids);

        let saved = Cd1File::open(&target).unwrap();
        let totals = saved.table("_AccumRgT1").unwrap();
        let rows = non_empty_rows_of(&saved, "_AccumRgT1");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            saved.value(totals, &rows[0], "_FLD2").unwrap(),
            Cd1Value::Number(5.0)
        );
        // The totals period is the latest movement period.
        assert_eq!(
            saved.value(totals, &rows[0], "_PERIOD").unwrap(),
            Cd1Value::DateTime(parse_date_text("16.12.2026 10:00:00").unwrap().unwrap())
        );
        // Both movement rows are kept in the main table.
        assert_eq!(non_empty_rows_of(&saved, "_AccumRg1").len(), 2);
    }

    #[test]
    fn information_register_rows_round_trip() {
        let table = test_table(
            "_InfoRg1",
            &[
                ("_PERIOD", FieldType::DateTime, 0, 0),
                ("_ACTIVE", FieldType::Bool, 0, 0),
                ("_FLD1", FieldType::TextVar, 10, 0),
                ("_FLD2", FieldType::Numeric, 10, 4),
            ],
        );
        let (_dir, _source_path, file) = open_test_file(vec![table]);
        let target_dir = TempDir::new("info-register");
        let target = target_dir.0.join("target.1CD");
        let mut config = crate::meta::demo::demo_configuration();
        config.objects.push(crate::meta::demo::demo_information_register());
        let mut db = Db::new(config.clone());
        db.write_information_record(
            "КурсыВалют",
            InformationRecord {
                period: Some("01.02.2026 12:30:00".into()),
                dims: BTreeMap::from([("Валюта".into(), Value::String("USD".into()))]),
                resources: BTreeMap::from([("Курс".into(), Value::Number(90.5))]),
            },
        )
        .unwrap();
        let mapping = RegisterMapping {
            object_name: "КурсыВалют".into(),
            kind: ObjectKind::InformationRegister,
            physical_table: "_InfoRg1".into(),
            period_column: Some("_PERIOD".into()),
            recorder_column: None,
            line_no_column: None,
            active_column: Some("_ACTIVE".into()),
            record_kind_column: None,
            columns: vec![
                RegisterColumnMapping {
                    attribute_name: "Валюта".into(),
                    physical_column: "_FLD1".into(),
                    ty: TypeDef::String { length: 10 },
                    is_dimension: true,
                },
                RegisterColumnMapping {
                    attribute_name: "Курс".into(),
                    physical_column: "_FLD2".into(),
                    ty: TypeDef::Number {
                        length: 10,
                        precision: 4,
                    },
                    is_dimension: false,
                },
            ],
            totals: None,
            turnovers: None,
            create_schema: None,
        };
        let mut writer = Cd1Writer::new(&file);
        save_registers(&file, &mut writer, &db, std::slice::from_ref(&mapping), &HashMap::new()).unwrap();
        writer.save(&target).unwrap();

        let saved = Cd1File::open(&target).unwrap();
        let mut reloaded = Db::new(config);
        load_registers(&saved, &mut reloaded, &[mapping], &HashMap::new(), &HashMap::new(), &HashMap::new(), &HashMap::new()).unwrap();
        let records = reloaded.information_records("КурсыВалют");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].period.as_deref(), Some("01.02.2026 12:30:00"));
        assert_eq!(records[0].dims.get("Валюта"), Some(&Value::String("USD".into())));
        assert_eq!(records[0].resources.get("Курс"), Some(&Value::Number(90.5)));
    }

    #[test]
    fn empty_register_writes_no_rows() {
        let (_dir, _source_path, file) = open_test_file(accumulation_tables());
        let target_dir = TempDir::new("register-empty");
        let target = target_dir.0.join("target.1CD");
        let db = Db::new(crate::meta::demo::demo_configuration());
        assert!(db.register_movements("ОстаткиТоваров").is_empty());
        save_registers_to(&db, &file, &target, &register_mapping(), &HashMap::new());
        let saved = Cd1File::open(&target).unwrap();
        assert!(non_empty_rows_of(&saved, "_AccumRg1").is_empty());
        assert!(non_empty_rows_of(&saved, "_AccumRgT1").is_empty());
    }

    #[test]
    fn saving_registers_does_not_modify_the_source_file() {
        let (_dir, source_path, file) = open_test_file(accumulation_tables());
        let before = std::fs::read(&source_path).unwrap();
        let target_dir = TempDir::new("register-source");
        let target = target_dir.0.join("target.1CD");
        let (db, item, number, doc_id, item_id) = posted_db();
        save_registers_to(&db, &file, &target, &register_mapping(), &ref_ids_for(&item, &number, &doc_id, &item_id));
        assert_eq!(std::fs::read(&source_path).unwrap(), before);
        assert_ne!(std::fs::read(&target).unwrap(), before);
    }

    #[test]
    fn save_reload_save_is_idempotent() {
        let (_dir, _source_path, file) = open_test_file(accumulation_tables());
        let dir = TempDir::new("register-idempotent");
        let first = dir.0.join("first.1CD");
        let second = dir.0.join("second.1CD");
        let (db, item, number, doc_id, item_id) = posted_db();
        let mapping = register_mapping();
        let ref_ids = ref_ids_for(&item, &number, &doc_id, &item_id);
        save_registers_to(&db, &file, &first, &mapping, &ref_ids);

        let first_file = Cd1File::open(&first).unwrap();
        let mut reloaded = Db::new(crate::meta::demo::demo_configuration());
        let ref_by_id = HashMap::from([
            (doc_id.clone(), Ref::new("Заказы", &number)),
            (item_id.clone(), item.clone()),
        ]);
        load_registers(&first_file, &mut reloaded, &[mapping.clone()], &ref_by_id, &ref_maps_for(&item, &item_id), &HashMap::new(), &HashMap::new()).unwrap();
        // A full reload also restores document headers; the movement period is
        // derived from the registrar date, so add it before saving again.
        reloaded
            .save_document(
                "Заказы",
                DocumentObject {
                    number: number.clone(),
                    date: "15.12.2026 13:19:13".into(),
                    posted: true,
                    written: true,
                    marked: false,
                    attrs: BTreeMap::new(),
                    tabular: BTreeMap::new(),
                },
            )
            .unwrap();
        save_registers_to(&reloaded, &first_file, &second, &mapping, &ref_ids);

        let second_file = Cd1File::open(&second).unwrap();
        let first_rows: Vec<Cd1Row> = non_empty_rows_of(&first_file, "_AccumRg1");
        let second_rows: Vec<Cd1Row> = non_empty_rows_of(&second_file, "_AccumRg1");
        assert_eq!(first_rows.len(), second_rows.len());
        for (a, b) in first_rows.iter().zip(second_rows.iter()) {
            assert_eq!(a.bytes, b.bytes);
        }
        let mut reloaded_again = Db::new(crate::meta::demo::demo_configuration());
        load_registers(&second_file, &mut reloaded_again, &[mapping], &ref_by_id, &ref_maps_for(&item, &item_id), &HashMap::new(), &HashMap::new()).unwrap();
        assert_eq!(
            reloaded_again.register_movements("ОстаткиТоваров").len(),
            reloaded.register_movements("ОстаткиТоваров").len()
        );
    }

    #[test]
    fn save_to_cd1_skips_registers_without_physical_tables() {
        let Some((_dir, source)) = copy_real_infobase("register-absent") else {
            return;
        };
        let target = source.with_file_name("target.1CD");
        let file = Cd1File::open(&source).unwrap();
        let (_config, mut db) = load_from_cd1(&file).unwrap();
        // The InfoBaseClone has no register tables; movements in Db must not
        // make the save fail (the register is simply not persisted).
        db.registers
            .entry("ОстаткиТоваров".into())
            .or_default()
            .push(Movement {
                registrar: Ref::new("Заказы", "000000001"),
                dims: BTreeMap::from([("Номенклатура".into(), Value::Undefined)]),
                resources: BTreeMap::from([("Количество".into(), 1.0)]),
                record_kind: 0.0,
            });
        save_to_cd1(&db, &file, &target).unwrap();
        assert!(Cd1File::open(&target).is_ok());
    }

    #[test]
    fn missing_register_table_is_created_and_movements_reload() {
        let Some((_dir, source_path)) = copy_real_infobase("register-create") else {
            return;
        };
        let target = source_path.with_file_name("target.1CD");
        let file = Cd1File::open(&source_path).unwrap();
        let (db, item, number, _doc_id, _item_id) = posted_db();
        assert!(file.table("_AccumRg1").is_none(), "source has no register table");

        save_to_cd1(&db, &file, &target).unwrap();

        let saved = Cd1File::open(&target).unwrap();
        let table = saved.table("_AccumRg1").expect("register table was created");
        // Standard columns the reader expects plus Fld<id> attribute columns.
        for column in [
            "_PERIOD",
            "_RECORDER",
            "_LINENO",
            "_ACTIVE",
            "_RECORDKIND",
            "_FLD1RREF",
            "_FLD2",
        ] {
            assert!(table.field(column).is_some(), "missing column {}", column);
        }
        let rows = non_empty_rows_of(&saved, "_AccumRg1");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            saved.value(table, &rows[0], "_FLD2").unwrap(),
            Cd1Value::Number(2.0)
        );
        match saved.value(table, &rows[0], "_FLD1RREF").unwrap() {
            Cd1Value::Binary(bytes) => {
                assert_eq!(bytes.len(), 16);
                assert!(bytes.iter().any(|&b| b != 0), "dimension reference is empty");
            }
            other => panic!("expected binary dimension, got {:?}", other),
        }

        // The base's own CONFIG has no register, but it still loads.
        let (_config, reloaded) = load_from_cd1(&saved).unwrap();
        assert!(reloaded.document("Заказы", &number).is_some());

        // The demo configuration knows the register: the same saved file
        // reloads it with the movement (registrar, dimension, resource).
        let demo = crate::meta::demo::demo_configuration();
        let reloaded = load_demo(&saved, &demo).unwrap();
        let movements = reloaded.register_movements("ОстаткиТоваров");
        assert_eq!(movements.len(), 1);
        assert_eq!(movements[0].registrar, Ref::new("Заказы", &number));
        assert_eq!(
            movements[0].dims.get("Номенклатура"),
            Some(&Value::Ref(item))
        );
        assert_eq!(movements[0].resources.get("Количество"), Some(&2.0));
    }

    #[test]
    fn creating_a_register_table_twice_does_not_duplicate_it() {
        let Some((_dir, source_path)) = copy_real_infobase("register-idempotent-create") else {
            return;
        };
        let first = source_path.with_file_name("first.1CD");
        let second = source_path.with_file_name("second.1CD");
        let file = Cd1File::open(&source_path).unwrap();
        let (db, _item, _number, _doc_id, _item_id) = posted_db();
        save_to_cd1(&db, &file, &first).unwrap();

        let first_file = Cd1File::open(&first).unwrap();
        save_to_cd1(&db, &first_file, &second).unwrap();
        let second_file = Cd1File::open(&second).unwrap();

        assert_eq!(
            second_file
                .tables
                .iter()
                .filter(|t| t.name.eq_ignore_ascii_case("_AccumRg1"))
                .count(),
            1,
            "the second save must reuse the created table"
        );
        let first_rows = non_empty_rows_of(&first_file, "_AccumRg1");
        let second_rows = non_empty_rows_of(&second_file, "_AccumRg1");
        assert_eq!(first_rows.len(), second_rows.len());
        for (a, b) in first_rows.iter().zip(second_rows.iter()) {
            assert_eq!(a.bytes, b.bytes);
        }
    }

    #[test]
    fn existing_register_table_is_reused_and_other_tables_are_untouched() {
        let (_dir, _source_path, file) = open_test_file(accumulation_tables());
        let target_dir = TempDir::new("register-existing");
        let target = target_dir.0.join("target.1CD");
        let (db, item, number, doc_id, item_id) = posted_db();
        save_registers_to(
            &db,
            &file,
            &target,
            &register_mapping(),
            &ref_ids_for(&item, &number, &doc_id, &item_id),
        );

        let saved = Cd1File::open(&target).unwrap();
        assert_eq!(saved.tables.len(), file.tables.len());
        assert_eq!(
            saved
                .tables
                .iter()
                .filter(|t| t.name == "_AccumRg1")
                .count(),
            1
        );
        assert!(saved.table("_AccumRgT1").is_some());
    }

    #[test]
    fn creating_a_register_table_does_not_modify_the_source_file() {
        let Some((_dir, source_path)) = copy_real_infobase("register-create-source") else {
            return;
        };
        let before = std::fs::read(&source_path).unwrap();
        let target = source_path.with_file_name("target.1CD");
        let file = Cd1File::open(&source_path).unwrap();
        let (db, _item, _number, _doc_id, _item_id) = posted_db();
        save_to_cd1(&db, &file, &target).unwrap();
        assert_eq!(std::fs::read(&source_path).unwrap(), before);
        assert!(Cd1File::open(&target).unwrap().table("_AccumRg1").is_some());
    }

    #[test]
    fn posted_document_and_created_movements_both_survive() {
        let Some((_dir, source_path)) = copy_real_infobase("register-posted") else {
            return;
        };
        let target = source_path.with_file_name("target.1CD");
        let file = Cd1File::open(&source_path).unwrap();
        let (db, _item, number, _doc_id, _item_id) = posted_db();
        assert!(db.document("Заказы", &number).unwrap().posted);
        save_to_cd1(&db, &file, &target).unwrap();

        let saved = Cd1File::open(&target).unwrap();
        let (_config, reloaded) = load_from_cd1(&saved).unwrap();
        assert!(reloaded.document("Заказы", &number).unwrap().posted);
        let demo_reload =
            load_demo(&saved, &crate::meta::demo::demo_configuration()).unwrap();
        assert_eq!(demo_reload.register_movements("ОстаткиТоваров").len(), 1);
    }

    #[test]
    fn register_without_movements_gets_an_empty_table() {
        let Some((_dir, source_path)) = copy_real_infobase("register-empty-create") else {
            return;
        };
        let target = source_path.with_file_name("target.1CD");
        let file = Cd1File::open(&source_path).unwrap();
        let db = Db::new(crate::meta::demo::demo_configuration());
        assert!(db.register_movements("ОстаткиТоваров").is_empty());
        save_to_cd1(&db, &file, &target).unwrap();

        let saved = Cd1File::open(&target).unwrap();
        let table = saved.table("_AccumRg1").expect("empty register table");
        assert!(saved.table_rows(table).unwrap().iter().all(|r| r.is_empty()));
    }

    #[test]
    fn information_register_table_is_created_and_reloads() {
        let Some((_dir, source_path)) = copy_real_infobase("info-register-create") else {
            return;
        };
        let target = source_path.with_file_name("target.1CD");
        let file = Cd1File::open(&source_path).unwrap();
        let mut config = crate::meta::demo::demo_configuration();
        config.objects.push(crate::meta::demo::demo_information_register());
        let mut db = Db::new(config.clone());
        db.write_information_record(
            "КурсыВалют",
            InformationRecord {
                period: Some("01.02.2026 12:30:00".into()),
                dims: BTreeMap::from([("Валюта".into(), Value::String("USD".into()))]),
                resources: BTreeMap::from([("Курс".into(), Value::Number(90.5))]),
            },
        )
        .unwrap();
        save_to_cd1(&db, &file, &target).unwrap();

        let saved = Cd1File::open(&target).unwrap();
        let table = saved.table("_InfoRg1").expect("information register table");
        assert!(table.field("_PERIOD").is_some());
        assert!(table.field("_FLD1").is_some());
        assert!(table.field("_FLD2").is_some());
        let reloaded = load_demo(&saved, &config).unwrap();
        let records = reloaded.information_records("КурсыВалют");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].period.as_deref(), Some("01.02.2026 12:30:00"));
        assert_eq!(
            records[0].dims.get("Валюта"),
            Some(&Value::String("USD".into()))
        );
        assert_eq!(records[0].resources.get("Курс"), Some(&Value::Number(90.5)));
    }

    #[test]
    fn totals_tables_are_not_created_for_a_missing_register() {
        let Some((_dir, source_path)) = copy_real_infobase("register-no-totals") else {
            return;
        };
        let target = source_path.with_file_name("target.1CD");
        let file = Cd1File::open(&source_path).unwrap();
        let (db, _item, _number, _doc_id, _item_id) = posted_db();
        save_to_cd1(&db, &file, &target).unwrap();

        let saved = Cd1File::open(&target).unwrap();
        assert!(saved.table("_AccumRg1").is_some());
        // Modeled limitation: totals/turnover tables are derived data and are
        // only rewritten when they already exist in the infobase.
        assert!(saved.table("_AccumRgT1").is_none());
        assert!(saved.table("_AccumRgTn1").is_none());
    }

    #[test]
    fn register_attribute_roles_classify_dimensions_and_resources() {
        let object = crate::meta::demo::demo_configuration()
            .object("ОстаткиТоваров")
            .unwrap()
            .clone();
        let schema_table = SchemaTable {
            name: "AccumRg1".into(),
            kind: "N".into(),
            id: 1,
            owner: String::new(),
            fields: vec![
                SchemaField {
                    name: "Fld1".into(),
                    nullable: false,
                    types: vec![crate::meta::loader::SchemaType {
                        code: "R".into(),
                        size_raw: 0,
                        length: 0,
                        precision: 0,
                        ref_table: "Reference53".into(),
                        ref_kind: 2,
                    }],
                    default_value: String::new(),
                    extra: 0,
                },
                SchemaField {
                    name: "Fld2".into(),
                    nullable: false,
                    types: vec![],
                    default_value: String::new(),
                    extra: 0,
                },
            ],
            sub_tables: vec![],
            indexes: vec![],
            category: "R".into(),
            flags: 1,
        };
        let file_table = test_table(
            "_AccumRg1",
            &[
                ("_FLD1RREF", FieldType::Binary, 16, 0),
                ("_FLD2", FieldType::Numeric, 15, 0),
            ],
        );
        let columns = map_register_columns(&file_table, &schema_table, &object, None, &[]);
        assert_eq!(columns.len(), 2);
        assert!(columns[0].is_dimension, "Номенклатура is a dimension");
        assert!(!columns[1].is_dimension, "Количество is a resource");
    }

    // ---- Schema-aware save ------------------------------------------------

    #[test]
    fn schema_save_creates_new_tables_and_columns_with_values() {
        let Some((_dir, source_path)) = copy_real_infobase("schema-save") else {
            return;
        };
        let target = source_path.with_file_name("target.1CD");
        let file = Cd1File::open(&source_path).unwrap();
        let (config, mut db) = load_from_cd1(&file).unwrap();

        // A new attribute on an existing catalog, with a stored value.
        let catalog = config
            .objects
            .iter()
            .find(|o| o.kind == ObjectKind::Catalog)
            .unwrap()
            .name
            .clone();
        let code = db.catalog_items(&catalog)[0].code.clone();
        db.config
            .objects
            .iter_mut()
            .find(|o| o.name == catalog)
            .unwrap()
            .attributes
            .push(Attribute {
                name: "Артикул".into(),
                synonym: "Артикул".into(),
                ty: TypeDef::String { length: 20 },
                required: false,
                role: AttributeRole::Attribute,
            });
        db.catalog_item_mut(&catalog, &code)
            .unwrap()
            .attrs
            .insert("Артикул".into(), Value::String("A-1".into()));

        // A whole catalog the infobase does not describe, with one row.
        db.config.objects.push(MetadataObject {
            name: "Валюты".into(),
            synonym: "Валюты".into(),
            kind: ObjectKind::Catalog,
            attributes: vec![Attribute {
                name: "Курс".into(),
                synonym: "Курс".into(),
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
        });
        db.catalogs.insert("Валюты".into(), Vec::new());
        db.create_catalog_item("Валюты", "", "Доллар").unwrap();
        db.catalog_item_mut("Валюты", "000000001")
            .unwrap()
            .attrs
            .insert("Курс".into(), Value::Number(91.5));

        save_to_cd1_with_schema(&db, &file, &target).unwrap();

        let saved = Cd1File::open(&target).unwrap();
        // The existing table got exactly one new column and kept the value.
        let source_table = file.table("_Reference53").unwrap();
        let saved_table = saved.table("_Reference53").unwrap();
        assert_eq!(saved_table.fields.len(), source_table.fields.len() + 1);
        let column = saved_table
            .fields
            .iter()
            .find(|f| source_table.field(&f.name).is_none())
            .unwrap()
            .name
            .clone();
        let row = non_empty_rows_of(&saved, "_Reference53")
            .into_iter()
            .find(|r| {
                saved.value(saved_table, r, "_CODE").unwrap() == Cd1Value::Text(code.clone())
            })
            .expect("existing catalog row");
        assert_eq!(
            saved.value(saved_table, &row, &column).unwrap(),
            Cd1Value::Text("A-1".into())
        );

        // The new catalog table exists with its row.
        let new_table = saved
            .tables
            .iter()
            .find(|t| t.name.starts_with("_Reference") && t.name != "_Reference53")
            .expect("new catalog table")
            .clone();
        let rows = non_empty_rows_of(&saved, &new_table.name);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            saved.value(&new_table, &rows[0], "_CODE").unwrap(),
            Cd1Value::Text("000000001".into())
        );
        assert_eq!(
            saved.value(&new_table, &rows[0], "_FLD1").unwrap(),
            Cd1Value::Number(91.5)
        );

        // Reloading through the same planned mapping shows the new object and
        // attribute with their values.
        let mut writer = Cd1Writer::new(&saved);
        let (mapping, _register_maps) = prepare_schema(&db, &saved, &mut writer).unwrap();
        let reloaded = load_with_mapping(&saved, &db.config, &mapping).unwrap();
        assert_eq!(
            reloaded
                .catalog_item(&catalog, &code)
                .unwrap()
                .attrs
                .get("Артикул"),
            Some(&Value::String("A-1".into()))
        );
        assert_eq!(
            reloaded
                .catalog_item("Валюты", "000000001")
                .unwrap()
                .attrs
                .get("Курс"),
            Some(&Value::Number(91.5))
        );
    }

    fn raw_field(name: &str, code: &str, ref_table: &str) -> SchemaField {
        SchemaField {
            name: name.into(),
            nullable: true,
            types: vec![crate::meta::loader::SchemaType {
                code: code.into(),
                size_raw: 0,
                length: 0,
                precision: 0,
                ref_table: ref_table.into(),
                ref_kind: 0,
            }],
            default_value: String::new(),
            extra: 0,
        }
    }

    fn raw_table_schema(name: &str, id: u32, fields: Vec<SchemaField>) -> SchemaTable {
        SchemaTable {
            name: name.into(),
            kind: "N".into(),
            id,
            owner: String::new(),
            fields,
            sub_tables: Vec::new(),
            indexes: Vec::new(),
            category: "R".into(),
            flags: 1,
        }
    }

    fn raw_cd1_schema() -> DbSchema {
        let mut document = raw_table_schema(
            "Document2",
            2,
            vec![
                raw_field("ID", "R", "Document2"),
                raw_field("Number", "S", ""),
                raw_field("Date", "T", ""),
                raw_field("Posted", "L", ""),
                raw_field("Marked", "L", ""),
            ],
        );
        document.sub_tables.push(SchemaTable {
            name: "VT3".into(),
            kind: "I".into(),
            id: 0,
            owner: "Document2".into(),
            fields: vec![
                raw_field("LineNo3", "N", ""),
                raw_field("Fld10", "R", "Reference1"),
                raw_field("Fld11", "N", ""),
            ],
            sub_tables: Vec::new(),
            indexes: Vec::new(),
            category: "R".into(),
            flags: 1,
        });
        DbSchema {
            version: 0,
            tables: vec![
                raw_table_schema(
                    "Reference1",
                    1,
                    vec![
                        raw_field("ID", "R", "Reference1"),
                        raw_field("Code", "S", ""),
                        raw_field("Description", "S", ""),
                        raw_field("Marked", "L", ""),
                        raw_field("Fld5", "N", ""),
                        raw_field("Version", "V", ""),
                    ],
                ),
                document,
                raw_table_schema("Reference6", 6, vec![raw_field("ID", "R", "Reference6")]),
            ],
        }
    }

    #[test]
    fn raw_store_for_cd1_decodes_schema_tables_and_sub_table_prefixes() {
        use crate::core::raw_store::{raw_tables_from_cd1, RawRef, RawValue};

        let item_id = vec![0x11u8; 16];
        let doc_id = vec![0x22u8; 16];
        let tables = vec![
            test_table(
                "_Reference1",
                &[
                    ("_IDRREF", FieldType::Binary, 16, 0),
                    ("_CODE", FieldType::TextVar, 9, 0),
                    ("_DESCRIPTION", FieldType::TextFixed, 25, 0),
                    ("_MARKED", FieldType::Bool, 1, 0),
                    ("_FLD5", FieldType::Numeric, 10, 2),
                    ("_VERSION", FieldType::Version, 16, 0),
                    ("_SERVICE", FieldType::TextVar, 10, 0),
                ],
            ),
            test_table(
                "_Document2",
                &[
                    ("_IDRREF", FieldType::Binary, 16, 0),
                    ("_NUMBER", FieldType::TextVar, 10, 0),
                    ("_DATE", FieldType::DateTime, 0, 0),
                    ("_POSTED", FieldType::Bool, 1, 0),
                    ("_MARKED", FieldType::Bool, 1, 0),
                ],
            ),
            test_table(
                "_Document2_VT3",
                &[
                    ("_DOCUMENT2_IDRREF", FieldType::Binary, 16, 0),
                    ("_LINENO3", FieldType::Numeric, 10, 0),
                    ("_FLD10RREF", FieldType::Binary, 16, 0),
                    ("_FLD11", FieldType::Numeric, 10, 2),
                ],
            ),
            test_table("_Reference6", &[("_IDRREF", FieldType::Binary, 16, 0)]),
        ];
        let (_dir, _path, file) = open_test_file(tables);
        let target_dir = TempDir::new("raw-cd1");
        let target = target_dir.0.join("with-rows.1CD");
        {
            let mut writer = Cd1Writer::new(&file);
            let catalog = file.table("_Reference1").unwrap();
            writer
                .write_row(
                    catalog,
                    &[
                        ("_IDRREF", Cd1Value::Binary(item_id.clone())),
                        ("_CODE", Cd1Value::Text("001".into())),
                        ("_DESCRIPTION", Cd1Value::Text("Товар".into())),
                        ("_MARKED", Cd1Value::Bool(true)),
                        ("_FLD5", Cd1Value::Number(12.5)),
                        ("_VERSION", Cd1Value::Version("1.2.3.4".into())),
                        ("_SERVICE", Cd1Value::Text("служ".into())),
                    ],
                )
                .unwrap();
            let document = file.table("_Document2").unwrap();
            writer
                .write_row(
                    document,
                    &[
                        ("_IDRREF", Cd1Value::Binary(doc_id.clone())),
                        ("_NUMBER", Cd1Value::Text("0001".into())),
                        (
                            "_DATE",
                            Cd1Value::DateTime(DateTime {
                                year: 2026,
                                month: 12,
                                day: 15,
                                hour: 13,
                                minute: 19,
                                second: 13,
                            }),
                        ),
                        ("_POSTED", Cd1Value::Bool(true)),
                        ("_MARKED", Cd1Value::Bool(false)),
                    ],
                )
                .unwrap();
            let vt = file.table("_Document2_VT3").unwrap();
            writer
                .write_row(
                    vt,
                    &[
                        ("_DOCUMENT2_IDRREF", Cd1Value::Binary(doc_id.clone())),
                        ("_LINENO3", Cd1Value::Number(1.0)),
                        ("_FLD10RREF", Cd1Value::Binary(item_id.clone())),
                        ("_FLD11", Cd1Value::Number(3.0)),
                    ],
                )
                .unwrap();
            writer.save(&target).unwrap();
        }
        let saved = Cd1File::open(&target).unwrap();
        let store = raw_tables_from_cd1(&saved, &raw_cd1_schema());

        assert_eq!(
            store.table_names(),
            vec!["Document2", "Document2_VT3", "Reference1"],
            "empty Reference6 is not materialized"
        );

        let reference = store.table("Reference1").unwrap();
        assert_eq!(
            reference.fields,
            vec!["ID", "Code", "Description", "Marked", "Fld5", "Version"]
        );
        assert_eq!(reference.row_count(), 1);
        assert!(reference.prefixes.is_empty(), "top-level service columns are ignored");
        assert_eq!(
            reference.field_value(0, "ID"),
            Some(&RawValue::Ref(Box::new(RawRef {
                table: "Reference1".into(),
                id: item_id.clone(),
            })))
        );
        assert_eq!(
            reference.field_value(0, "Code"),
            Some(&RawValue::String("001".into()))
        );
        assert_eq!(
            reference.field_value(0, "Description"),
            Some(&RawValue::String("Товар".into()))
        );
        assert_eq!(reference.field_value(0, "Marked"), Some(&RawValue::Bool(true)));
        assert_eq!(
            reference.field_value(0, "Fld5"),
            Some(&RawValue::Number(12.5))
        );
        assert_eq!(
            reference.field_value(0, "Version"),
            Some(&RawValue::Bytes(b"1.2.3.4".as_slice().into()))
        );

        let document = store.table("Document2").unwrap();
        assert_eq!(
            document.field_value(0, "Date"),
            Some(&RawValue::Date("15.12.2026 13:19:13".into()))
        );
        assert_eq!(
            document.field_value(0, "Number"),
            Some(&RawValue::String("0001".into()))
        );
        assert_eq!(document.field_value(0, "Posted"), Some(&RawValue::Bool(true)));
        assert_eq!(document.field_value(0, "Marked"), Some(&RawValue::Bool(false)));

        let vt = store.table("Document2_VT3").unwrap();
        assert_eq!(vt.row_count(), 1);
        assert_eq!(
            vt.prefix(0),
            &[RawValue::Ref(Box::new(RawRef {
                table: "Document2".into(),
                id: doc_id.clone(),
            }))]
        );
        assert_eq!(vt.field_value(0, "LineNo3"), Some(&RawValue::Number(1.0)));
        assert_eq!(
            vt.field_value(0, "Fld10"),
            Some(&RawValue::Ref(Box::new(RawRef {
                table: "Reference1".into(),
                id: item_id,
            })))
        );
        assert_eq!(vt.field_value(0, "Fld11"), Some(&RawValue::Number(3.0)));
    }

    #[test]
    fn raw_store_for_cd1_is_empty_without_matching_schema_tables() {
        use crate::core::raw_store::raw_tables_from_cd1;

        let (_dir, _path, file) = open_test_file(vec![test_table(
            "_Other7",
            &[("_IDRREF", FieldType::Binary, 16, 0)],
        )]);
        let store = raw_tables_from_cd1(&file, &raw_cd1_schema());
        assert!(store.is_empty());
        assert_eq!(store.total_rows(), 0);
    }

    #[test]
    fn writes_text_and_numeric_code_columns_by_physical_type() {
        let table = Cd1Table::from_schema(
            "_Document57",
            &[
                FieldSpec::new("_NUMBER", FieldType::Numeric, 5, 0),
                FieldSpec::new("_CODE", FieldType::TextFixed, 9, 0),
            ],
        )
        .unwrap();
        assert_eq!(
            text_or_number_cd1(&table, "_NUMBER", "2").unwrap(),
            Cd1Value::Number(2.0)
        );
        assert!(text_or_number_cd1(&table, "_NUMBER", "abc").is_err());
        assert_eq!(
            text_or_number_cd1(&table, "_CODE", "0007").unwrap(),
            Cd1Value::Text("0007".into())
        );
    }

    #[test]
    fn resolves_raw_catalog_columns_and_composite_suffixes() {
        let table = Cd1Table::from_schema(
            "_Reference36_VT38",
            &[
                FieldSpec::new("_REFERENCE36_IDRREF", FieldType::Binary, 16, 0),
                FieldSpec::new("_LINENO39", FieldType::Numeric, 3, 0),
                FieldSpec::new("_FLD40", FieldType::TextVar, 100, 0),
                FieldSpec::new("_FLD81RREF", FieldType::Binary, 16, 0),
                FieldSpec::new("_FLD88_RRREF", FieldType::Binary, 16, 0),
            ],
        )
        .unwrap();
        assert_eq!(resolve_raw_column(&table, "Fld40").as_deref(), Some("_FLD40"));
        assert_eq!(
            resolve_raw_column(&table, "Fld81").as_deref(),
            Some("_FLD81RREF")
        );
        assert_eq!(
            resolve_raw_column(&table, "Fld88").as_deref(),
            Some("_FLD88_RRREF")
        );
        assert_eq!(resolve_raw_column(&table, "Missing"), None);
    }

    #[test]
    fn register_composite_columns_resolve_rrref() {
        let table = Cd1Table::from_schema(
            "_InfoRg84",
            &[
                FieldSpec::new("_FLD88_TYPE", FieldType::Binary, 1, 0),
                FieldSpec::new("_FLD88_RTREF", FieldType::Binary, 4, 0),
                FieldSpec::new("_FLD88_RRREF", FieldType::Binary, 16, 0),
                FieldSpec::new("_FLD89RREF", FieldType::Binary, 16, 0),
                FieldSpec::new("_FLD87", FieldType::Numeric, 2, 0),
            ],
        )
        .unwrap();
        let field = |name: &str, code: &str| SchemaField {
            name: name.into(),
            nullable: false,
            types: vec![crate::meta::loader::SchemaType {
                code: code.into(),
                size_raw: 0,
                length: 0,
                precision: 0,
                ref_table: String::new(),
                ref_kind: 0,
            }],
            default_value: String::new(),
            extra: 0,
        };
        // Composite enum/reference field stored as TYPE/RTREF/RRREF.
        assert_eq!(
            resolve_register_column(&table, &field("Fld88", "E")).as_deref(),
            Some("_FLD88_RRREF")
        );
        // Plain reference column keeps using the RREF suffix.
        assert_eq!(
            resolve_register_column(&table, &field("Fld89", "R")).as_deref(),
            Some("_FLD89RREF")
        );
        // Plain scalar column.
        assert_eq!(
            resolve_register_column(&table, &field("Fld87", "N")).as_deref(),
            Some("_FLD87")
        );
    }

    #[test]
    fn expect_text_formats_numeric_codes_and_numbers() {
        // Some real 1CD infobases store document numbers / codes in numeric
        // physical columns (`_NUMBER` decoded as Number(2.0)).
        assert!(expect_text(&Cd1Value::Number(2.0), "_NUMBER").is_err());
        assert_eq!(
            expect_text_or_number(&Cd1Value::Number(2.0), "_NUMBER").unwrap(),
            "2"
        );
        assert_eq!(
            expect_text_or_number(&Cd1Value::Number(12.5), "_NUMBER").unwrap(),
            "12.5"
        );
        assert_eq!(
            expect_text_or_number(&Cd1Value::Text("0007".into()), "_CODE").unwrap(),
            "0007"
        );
        assert_eq!(expect_text_or_number(&Cd1Value::Null, "_CODE").unwrap(), "");
    }

    fn ref_test_ids() -> RefIds {
        RefIds {
            ids: HashMap::from([
                (
                    "днинедели".to_string(),
                    HashMap::from([("Среда".to_string(), vec![0xAAu8; 16])]),
                ),
                (
                    "группы".to_string(),
                    HashMap::from([("000000001".to_string(), vec![0xBBu8; 16])]),
                ),
            ]),
            targets: HashMap::from([
                (
                    "днинедели".to_string(),
                    RefTarget {
                        table_id: Some(55),
                        is_enum: true,
                    },
                ),
                (
                    "группы".to_string(),
                    RefTarget {
                        table_id: Some(77),
                        is_enum: false,
                    },
                ),
            ]),
        }
    }

    #[test]
    fn value_to_cd1_encodes_enum_composite_refs_and_nulls() {
        let refs = ref_test_ids();
        let enum_ty = TypeDef::Ref {
            object: "ДниНедели".into(),
        };
        assert_eq!(
            value_to_cd1(
                &Value::Ref(Ref::new("ДниНедели", "Среда")),
                &enum_ty,
                &refs
            )
            .unwrap(),
            Cd1Value::Binary(vec![0xAAu8; 16])
        );
        assert_eq!(
            value_to_cd1(&Value::Ref(Ref::new("ДниНедели", "")), &enum_ty, &refs).unwrap(),
            Cd1Value::Binary(vec![0u8; 16])
        );
        assert_eq!(
            value_to_cd1(&Value::Null, &enum_ty, &refs).unwrap(),
            Cd1Value::Null
        );
        let err = value_to_cd1(
            &Value::Ref(Ref::new("ДниНедели", "Пятница")),
            &enum_ty,
            &refs,
        )
        .unwrap_err();
        assert!(err.to_string().contains("Пятница"), "error was: {err}");

        // Composite/Any reference values resolve through the same map; Null
        // and Undefined become an unset (NULL) cell, unknown refs fail.
        assert_eq!(
            value_to_cd1(
                &Value::Ref(Ref::new("ДниНедели", "Среда")),
                &TypeDef::Any,
                &refs
            )
            .unwrap(),
            Cd1Value::Binary(vec![0xAAu8; 16])
        );
        assert_eq!(
            value_to_cd1(&Value::Null, &TypeDef::Any, &refs).unwrap(),
            Cd1Value::Null
        );
        assert_eq!(
            value_to_cd1(&Value::Undefined, &TypeDef::Any, &refs).unwrap(),
            Cd1Value::Null
        );
        assert!(value_to_cd1(
            &Value::Ref(Ref::new("ДниНедели", "Пятница")),
            &TypeDef::Any,
            &refs
        )
        .is_err());
    }

    #[test]
    fn set_typed_writes_composite_type_and_rtref_siblings_and_null_round_trips() {
        let table = Cd1Table::from_schema(
            "_InfoRg84",
            &[
                FieldSpec::new("_FLD1RREF", FieldType::Binary, 16, 0),
                FieldSpec::new("_FLD2_TYPE", FieldType::Binary, 1, 0),
                FieldSpec::new("_FLD2_RTREF", FieldType::Binary, 4, 0),
                FieldSpec::new("_FLD2_RRREF", FieldType::Binary, 16, 0),
                FieldSpec::new("_FLD3RREF", FieldType::Binary, 16, 0).nullable(true),
            ],
        )
        .unwrap();
        let (_dir, _path, file) = open_test_file(vec![table.clone()]);
        let refs = ref_test_ids();
        let writer = Cd1Writer::new(&file);
        let mut row = Cd1Row {
            bytes: vec![0u8; table.row_length],
        };
        let enum_ty = TypeDef::Ref {
            object: "ДниНедели".into(),
        };
        let group_ty = TypeDef::Ref {
            object: "Группы".into(),
        };

        set_typed(
            &writer,
            &table,
            &mut row,
            "_FLD1RREF",
            &Value::Ref(Ref::new("ДниНедели", "Среда")),
            &enum_ty,
            &refs,
        )
        .unwrap();
        set_typed(
            &writer,
            &table,
            &mut row,
            "_FLD2_RRREF",
            &Value::Ref(Ref::new("Группы", "000000001")),
            &TypeDef::Any,
            &refs,
        )
        .unwrap();
        // SQL NULL is preserved in a nullable reference column.
        set_typed(
            &writer,
            &table,
            &mut row,
            "_FLD3RREF",
            &Value::Null,
            &group_ty,
            &refs,
        )
        .unwrap();

        assert_eq!(
            file.value(&table, &row, "_FLD1RREF").unwrap(),
            Cd1Value::Binary(vec![0xAAu8; 16])
        );
        assert_eq!(
            file.value(&table, &row, "_FLD2_TYPE").unwrap(),
            Cd1Value::Binary(vec![CD1_COMPOSITE_REF_TYPE])
        );
        assert_eq!(
            file.value(&table, &row, "_FLD2_RTREF").unwrap(),
            Cd1Value::Binary(77u32.to_le_bytes().to_vec())
        );
        assert_eq!(
            file.value(&table, &row, "_FLD2_RRREF").unwrap(),
            Cd1Value::Binary(vec![0xBBu8; 16])
        );
        assert_eq!(
            file.value(&table, &row, "_FLD3RREF").unwrap(),
            Cd1Value::Null
        );

        // Null resets all composite parts; a zero type reads back as Null
        // even in non-nullable columns (where it is stored as zero bytes).
        set_typed(
            &writer,
            &table,
            &mut row,
            "_FLD2_RRREF",
            &Value::Null,
            &TypeDef::Any,
            &refs,
        )
        .unwrap();
        assert_eq!(
            file.value(&table, &row, "_FLD2_TYPE").unwrap(),
            Cd1Value::Binary(vec![0])
        );
        assert_eq!(
            file.value(&table, &row, "_FLD2_RTREF").unwrap(),
            Cd1Value::Binary(vec![0; 4])
        );
        assert_eq!(
            file.value(&table, &row, "_FLD2_RRREF").unwrap(),
            Cd1Value::Binary(vec![0; 16])
        );
        let table_objects = HashMap::from([(55u32, "ДниНедели".to_string())]);
        let reloaded = read_typed_value(
            &file,
            &table,
            &row,
            "_FLD2_RRREF",
            &TypeDef::Any,
            &HashMap::new(),
            &HashMap::new(),
            &table_objects,
        )
        .unwrap();
        assert_eq!(reloaded, Value::Null);

        // An empty enumeration reference keeps its type/table id with a zero
        // id and reloads as the typed empty reference.
        set_typed(
            &writer,
            &table,
            &mut row,
            "_FLD2_RRREF",
            &Value::Ref(Ref::new("ДниНедели", "")),
            &TypeDef::Any,
            &refs,
        )
        .unwrap();
        assert_eq!(
            file.value(&table, &row, "_FLD2_TYPE").unwrap(),
            Cd1Value::Binary(vec![CD1_COMPOSITE_REF_TYPE])
        );
        let reloaded = read_typed_value(
            &file,
            &table,
            &row,
            "_FLD2_RRREF",
            &TypeDef::Any,
            &HashMap::new(),
            &HashMap::new(),
            &table_objects,
        )
        .unwrap();
        assert_eq!(reloaded, Value::Ref(Ref::new("ДниНедели", "")));
    }

    #[test]
    fn build_ref_ids_maps_enumerations_and_mapped_objects() {
        let enum_table = test_table(
            "_Enum55",
            &[
                ("_IDRREF", FieldType::Binary, 16, 0),
                ("_ENUMORDER", FieldType::Numeric, 2, 0),
            ],
        );
        let chrc_table = test_table(
            "_Chrc60",
            &[
                ("_IDRREF", FieldType::Binary, 16, 0),
                ("_CODE", FieldType::TextVar, 20, 0),
            ],
        );
        let dir = TempDir::new("ref-ids");
        let target = dir.0.join("filled.1CD");
        let (_d2, _src, file) = open_test_file(vec![enum_table, chrc_table]);
        let mut writer = Cd1Writer::new(&file);
        {
            let t = file.table("_Enum55").unwrap();
            writer
                .write_row(
                    t,
                    &[
                        ("_IDRREF", Cd1Value::Binary(vec![0x11; 16])),
                        ("_ENUMORDER", Cd1Value::Number(1.0)),
                    ],
                )
                .unwrap();
            writer
                .write_row(
                    t,
                    &[
                        ("_IDRREF", Cd1Value::Binary(vec![0x22; 16])),
                        ("_ENUMORDER", Cd1Value::Number(0.0)),
                    ],
                )
                .unwrap();
        }
        {
            let t = file.table("_Chrc60").unwrap();
            writer
                .write_row(
                    t,
                    &[
                        ("_IDRREF", Cd1Value::Binary(vec![0x33; 16])),
                        ("_CODE", Cd1Value::Text("000000001".into())),
                    ],
                )
                .unwrap();
        }
        writer.save(&target).unwrap();
        let filled = Cd1File::open(&target).unwrap();

        let mut config = crate::meta::demo::demo_configuration();
        config.objects.push(crate::meta::MetadataObject {
            name: "ДниНедели".into(),
            synonym: String::new(),
            kind: ObjectKind::Enumeration,
            attributes: vec![
                Attribute {
                    name: "Понедельник".into(),
                    synonym: String::new(),
                    ty: TypeDef::String { length: 0 },
                    required: false,
                    role: AttributeRole::Attribute,
                },
                Attribute {
                    name: "Среда".into(),
                    synonym: String::new(),
                    ty: TypeDef::String { length: 0 },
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
        });
        config.object_tables.push(ObjectTableMapping {
            object: "ДниНедели".into(),
            kind: ObjectKind::Enumeration,
            table: "Enum55".into(),
            id_field: Some("ID".into()),
            code_field: None,
            description_field: None,
            marked_field: None,
            number_field: None,
            date_field: None,
            posted_field: None,
            period_field: None,
            recorder_field: None,
            active_field: None,
            fields: BTreeMap::new(),
            tabular: Vec::new(),
            change_table: None,
        });
        config.object_tables.push(ObjectTableMapping {
            object: "СвойстваТура".into(),
            kind: ObjectKind::ChartOfCharacteristicTypes,
            table: "Chrc60".into(),
            id_field: Some("ID".into()),
            code_field: Some("Code".into()),
            description_field: None,
            marked_field: None,
            number_field: None,
            date_field: None,
            posted_field: None,
            period_field: None,
            recorder_field: None,
            active_field: None,
            fields: BTreeMap::new(),
            tabular: Vec::new(),
            change_table: None,
        });
        let refs = build_ref_ids(&filled, &config, &PhysicalMapping::default()).unwrap();
        assert!(refs.is_enum("ДниНедели"));
        assert!(!refs.is_enum("СвойстваТура"));
        assert_eq!(refs.table_id("ДниНедели"), Some(55));
        assert_eq!(refs.table_id("СвойстваТура"), Some(60));
        assert_eq!(
            refs.lookup(&Ref::new("ДниНедели", "Понедельник")),
            Some(&vec![0x22u8; 16])
        );
        assert_eq!(
            refs.lookup(&Ref::new("ДниНедели", "Среда")),
            Some(&vec![0x11u8; 16])
        );
        assert_eq!(
            refs.lookup(&Ref::new("СвойстваТура", "000000001")),
            Some(&vec![0x33u8; 16])
        );
    }

    fn educational_base() -> Option<std::path::PathBuf> {
        let path = std::path::PathBuf::from(
            r"C:\Users\victor\Desktop\Projects\1с\configs\1C-configuration-for-educational-center\1Cv8.1CD",
        );
        path.exists().then_some(path)
    }

    fn tur_base() -> Option<std::path::PathBuf> {
        let path = std::path::PathBuf::from(
            r"C:\Users\victor\Desktop\Projects\1с\configs\1C-tur\1Cv8.1CD",
        );
        path.exists().then_some(path)
    }

    #[test]
    fn educational_base_enum_composite_and_tabular_round_trip_when_available() {
        let Some(base) = educational_base() else {
            return;
        };
        let dir = TempDir::new("edu-roundtrip");
        let target = dir.0.join("target.1CD");
        let file = Cd1File::open(&base).unwrap();
        let (_config, mut db) = load_from_cd1(&file).unwrap();

        // Catalog tabular section enum attributes (update + untouched row +
        // appended row).
        {
            let item = db.catalog_item_mut("Группы", "000000001").unwrap();
            let rows = item.tabular.get_mut("Расписание").unwrap();
            rows[0].insert(
                "ДеньНедели".into(),
                Value::Ref(Ref::new("ДниНедели", "Среда")),
            );
            rows[0].insert(
                "ВремяНачала".into(),
                Value::Ref(Ref::new("ВремяНачалаУроков", "Ч15М00")),
            );
            let mut extra = TabularRow::new();
            extra.insert(
                "ДеньНедели".into(),
                Value::Ref(Ref::new("ДниНедели", "Пятница")),
            );
            extra.insert(
                "ВремяНачала".into(),
                Value::Ref(Ref::new("ВремяНачалаУроков", "Ч16М30")),
            );
            rows.push(extra);
        }
        // Information register enum reference.
        {
            let recs = db.information_registers.get_mut("УченикиВГруппах").unwrap();
            recs[0]
                .dims
                .insert("СтатусУченика".into(), Value::Ref(Ref::new("СтатусУченикаВГруппе", "Учится")));
        }
        // Composite/Any enum reference, Null and empty reference.
        {
            let recs = db.information_registers.get_mut("РасписаниеЗанятий").unwrap();
            recs[0]
                .dims
                .insert("ДеньНедели".into(), Value::Ref(Ref::new("ДниНедели", "Четверг")));
            recs[1].dims.insert("ДеньНедели".into(), Value::Null);
            recs[2]
                .dims
                .insert("ДеньНедели".into(), Value::Ref(Ref::new("ДниНедели", "")));
        }
        // Catalog reference attribute + document tabular reference.
        {
            let item = db.catalog_item_mut("Ученики", "000000001").unwrap();
            item.attrs.insert(
                "Школа".into(),
                Value::Ref(Ref::new("Школы", "000000001")),
            );
        }
        {
            let docs = db.documents.get_mut("ЗаписьУченикаВГруппу").unwrap();
            let rows = docs[0].tabular.get_mut("Группы").unwrap();
            rows[0]
                .insert("Группа".into(), Value::Ref(Ref::new("Группы", "000000002")));
            let mut extra = TabularRow::new();
            extra.insert("Группа".into(), Value::Ref(Ref::new("Группы", "000000004")));
            rows.push(extra);
        }

        save_database_copy(&db, &base, &target).unwrap();
        let saved = Cd1File::open(&target).unwrap();
        let (_config2, db2) = load_from_cd1(&saved).unwrap();

        let item = db2.catalog_item("Группы", "000000001").unwrap();
        let rows = item.tabular.get("Расписание").unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows[0].get("ДеньНедели"),
            Some(&Value::Ref(Ref::new("ДниНедели", "Среда")))
        );
        assert_eq!(
            rows[0].get("ВремяНачала"),
            Some(&Value::Ref(Ref::new("ВремяНачалаУроков", "Ч15М00")))
        );
        // Untouched row keeps its enum values.
        assert_eq!(
            rows[1].get("ДеньНедели"),
            Some(&Value::Ref(Ref::new("ДниНедели", "Понедельник")))
        );
        assert_eq!(
            rows[1].get("ВремяНачала"),
            Some(&Value::Ref(Ref::new("ВремяНачалаУроков", "Ч11М30")))
        );
        assert_eq!(
            rows[2].get("ДеньНедели"),
            Some(&Value::Ref(Ref::new("ДниНедели", "Пятница")))
        );

        let recs = db2.information_registers.get("УченикиВГруппах").unwrap();
        assert_eq!(
            recs[0].dims.get("СтатусУченика"),
            Some(&Value::Ref(Ref::new("СтатусУченикаВГруппе", "Учится")))
        );
        assert_eq!(
            recs[1].dims.get("СтатусУченика"),
            Some(&Value::Ref(Ref::new("СтатусУченикаВГруппе", "Учится")))
        );

        let recs = db2.information_registers.get("РасписаниеЗанятий").unwrap();
        assert_eq!(
            recs[0].dims.get("ДеньНедели"),
            Some(&Value::Ref(Ref::new("ДниНедели", "Четверг")))
        );
        assert_eq!(recs[1].dims.get("ДеньНедели"), Some(&Value::Null));
        assert_eq!(
            recs[2].dims.get("ДеньНедели"),
            Some(&Value::Ref(Ref::new("ДниНедели", "")))
        );
        assert_eq!(
            recs[3].dims.get("ДеньНедели"),
            Some(&Value::Ref(Ref::new("ДниНедели", "Понедельник")))
        );

        let item = db2.catalog_item("Ученики", "000000001").unwrap();
        assert_eq!(
            item.attrs.get("Школа"),
            Some(&Value::Ref(Ref::new("Школы", "000000001")))
        );
        let docs = db2.documents.get("ЗаписьУченикаВГруппу").unwrap();
        let rows = docs[0].tabular.get("Группы").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].get("Группа"),
            Some(&Value::Ref(Ref::new("Группы", "000000002")))
        );
        assert_eq!(
            rows[1].get("Группа"),
            Some(&Value::Ref(Ref::new("Группы", "000000004")))
        );
    }

    #[test]
    fn tur_base_enum_mapped_refs_and_record_kind_round_trip_when_available() {
        let Some(base) = tur_base() else {
            return;
        };
        let dir = TempDir::new("tur-roundtrip");
        let target = dir.0.join("target.1CD");
        let file = Cd1File::open(&base).unwrap();
        let (_config, mut db) = load_from_cd1(&file).unwrap();

        // Catalog enum attribute: replace Null with a value and change another.
        db.catalog_item_mut("Туры", "000000001")
            .unwrap()
            .attrs
            .insert("ВидТура".into(), Value::Ref(Ref::new("ВидыТуров", "Собственные")));
        db.catalog_item_mut("Туры", "000000002")
            .unwrap()
            .attrs
            .insert("ВидТура".into(), Value::Ref(Ref::new("ВидыТуров", "Чужие")));

        // Document tabular section referencing a ChartOfCalculationTypes item.
        {
            let docs = db.documents.get_mut("НачисленияСотрудникам").unwrap();
            let rows = docs[0].tabular.get_mut("Начисления").unwrap();
            rows[0].insert(
                "ВидРасчета".into(),
                Value::Ref(Ref::new("ОсновныеНачисления", "Невыход")),
            );
        }
        // Information register referencing a ChartOfCharacteristicTypes item.
        {
            let recs = db.information_registers.get_mut("ЗначенияСвойствТура").unwrap();
            recs[0]
                .dims
                .insert("ВидСвойства".into(), Value::Ref(Ref::new("СвойстваТура", "000000001")));
        }
        // Accumulation register record kind.
        let rk_before = {
            let movs = db.registers.get_mut("СтоимостьТуров").unwrap();
            let before = movs[0].record_kind;
            movs[0].record_kind = if before == 0.0 { 1.0 } else { 0.0 };
            before
        };

        save_database_copy(&db, &base, &target).unwrap();
        let saved = Cd1File::open(&target).unwrap();
        let (_config2, db2) = load_from_cd1(&saved).unwrap();

        assert_eq!(
            db2.catalog_item("Туры", "000000001")
                .unwrap()
                .attrs
                .get("ВидТура"),
            Some(&Value::Ref(Ref::new("ВидыТуров", "Собственные")))
        );
        assert_eq!(
            db2.catalog_item("Туры", "000000002")
                .unwrap()
                .attrs
                .get("ВидТура"),
            Some(&Value::Ref(Ref::new("ВидыТуров", "Чужие")))
        );
        let docs = db2.documents.get("НачисленияСотрудникам").unwrap();
        assert_eq!(
            docs[0].tabular.get("Начисления").unwrap()[0].get("ВидРасчета"),
            Some(&Value::Ref(Ref::new("ОсновныеНачисления", "Невыход")))
        );
        let recs = db2.information_registers.get("ЗначенияСвойствТура").unwrap();
        assert_eq!(
            recs[0].dims.get("ВидСвойства"),
            Some(&Value::Ref(Ref::new("СвойстваТура", "000000001")))
        );
        let movs = db2.registers.get("СтоимостьТуров").unwrap();
        assert_eq!(
            movs[0].record_kind,
            if rk_before == 0.0 { 1.0 } else { 0.0 }
        );
        if movs.len() > 1 {
            assert_eq!(movs[1].record_kind, db.registers["СтоимостьТуров"][1].record_kind);
        }
    }
}
