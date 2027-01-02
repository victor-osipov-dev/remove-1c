//! Query execution over `core::Db` (joins INNER/LEFT/RIGHT/FULL/CROSS,
//! aggregates, grouping, IN/BETWEEN/LIKE/IS NULL).

use super::parser::{
    AggFunc, BinOp, Expr, JoinClause, JoinKind, OrderItem, Query, SelectItem, SourceRef, Statement,
    UnOp, SELECT_WITHOUT_FROM,
};
use super::{QueryError, QueryResult};
use crate::core::raw_store::{hex_bytes, RawTable, RawValue};
use crate::core::{AccountingEntry, Db, InformationRecord, Movement, Ref, Value};
use crate::meta::rights::CompiledRestriction;
use crate::meta::{
    AttributeRole, MetadataObject, ObjectKind, ObjectTableMapping, TabularSection,
    TabularTableMapping, TypeDef,
};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

fn qtrace(line: &str) {
    if let Some(path) = std::env::var_os("REMOVE1C_QUERY_TRACE") {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{}", line);
        }
    }
}

#[derive(Debug, Clone, Default)]
struct SourceSchema {
    /// lowercase field name -> canonical field name
    bare: BTreeMap<String, String>,
    /// lowercase namespace -> (lowercase field -> canonical field)
    namespaces: BTreeMap<String, BTreeMap<String, String>>,
}

impl SourceSchema {
    fn add_bare_name(&mut self, name: &str) {
        self.bare
            .entry(name.to_lowercase())
            .or_insert_with(|| name.to_string());
    }

    fn add_ns_names(&mut self, ns: &str, names: &[String]) {
        let entry = self.namespaces.entry(ns.to_lowercase()).or_default();
        for n in names {
            entry
                .entry(n.to_lowercase())
                .or_insert_with(|| n.clone());
        }
    }

    fn absorb(&mut self, fields: &[(String, Value)], namespaces: &[String]) {
        for (name, _) in fields {
            self.add_bare_name(name);
        }
        for ns in namespaces {
            let entry = self.namespaces.entry(ns.to_lowercase()).or_default();
            for (name, _) in fields {
                entry
                    .entry(name.to_lowercase())
                    .or_insert_with(|| name.clone());
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
struct RowData {
    /// lowercase field name -> value for unqualified lookup
    bare: BTreeMap<String, Value>,
    /// lowercase namespace -> (lowercase field -> value)
    namespaces: BTreeMap<String, BTreeMap<String, Value>>,
}

struct SourceData {
    schema: SourceSchema,
    columns: Vec<String>,
    rows: Vec<RowData>,
}

struct Projection {
    expr: Expr,
    output: String,
}

enum OrderKey {
    Output(usize),
    Expr(Expr),
}

struct ResolvedOrder {
    key: OrderKey,
    desc: bool,
}

enum RowContext {
    Row(usize),
    Group(Vec<usize>),
}

/// Evaluation context: database (for subquery execution), query parameters
/// and pre-evaluated IN-subquery result lists keyed by `Query` node address.
struct EvalEnv<'a> {
    db: &'a Db,
    params: &'a BTreeMap<String, Value>,
    subqueries: HashMap<usize, Vec<Vec<Value>>>,
    /// Temporary tables of the current query package (lowercase name ->
    /// materialized result).
    temps: &'a BTreeMap<String, QueryResult>,
}

fn subquery_key(q: &Query) -> usize {
    q as *const Query as usize
}

struct ProjectedRow {
    context: RowContext,
    values: Vec<Value>,
}

/// Unicode-aware case-insensitive identifier equality (1C identifiers are
/// Russian, so ASCII-only `eq_ignore_ascii_case` is not enough).
fn names_eq(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    a.chars()
        .flat_map(char::to_lowercase)
        .eq(b.chars().flat_map(char::to_lowercase))
}

fn find_object<'a>(db: &'a Db, name: &str) -> Option<&'a MetadataObject> {
    db.config
        .objects
        .iter()
        .find(|o| names_eq(&o.name, name))
}

fn find_object_of_kind<'a>(
    db: &'a Db,
    name: &str,
    kind: &ObjectKind,
) -> Option<&'a MetadataObject> {
    db.config
        .objects
        .iter()
        .find(|o| &o.kind == kind && names_eq(&o.name, name))
}

fn push_unique(names: &mut Vec<String>, name: &str) {
    if !names.iter().any(|n| names_eq(n, name)) {
        names.push(name.to_string());
    }
}

fn push_field(out: &mut Vec<(String, Value)>, name: &str, value: Value) {
    if !out.iter().any(|(k, _)| names_eq(k, name)) {
        out.push((name.to_string(), value));
    }
}

fn add_columns(columns: &mut Vec<String>, fields: &[(String, Value)]) {
    for (name, _) in fields {
        push_unique(columns, name);
    }
}

fn field_map(fields: &[(String, Value)]) -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    for (name, value) in fields {
        map.insert(name.to_lowercase(), value.clone());
    }
    map
}

fn namespaces_for(object_name: &str, alias: Option<&str>) -> Vec<String> {
    let mut names = vec![object_name.to_lowercase()];
    if let Some(a) = alias {
        let lower = a.to_lowercase();
        if !names.contains(&lower) {
            names.push(lower);
        }
    }
    names
}

fn catalog_hierarchical(db: &Db, obj: &MetadataObject) -> bool {
    db.config
        .object_extras_for(&obj.name)
        .and_then(|extras| extras.hierarchical)
        .unwrap_or(false)
}

fn catalog_has_owners(db: &Db, obj: &MetadataObject) -> bool {
    db.config
        .object_extras_for(&obj.name)
        .map(|extras| !extras.owners.is_empty())
        .unwrap_or(false)
}

fn catalog_names(db: &Db, obj: &MetadataObject) -> Vec<String> {
    let mut names = Vec::new();
    push_unique(&mut names, "Код");
    push_unique(&mut names, "Наименование");
    push_unique(&mut names, "ПометкаУдаления");
    push_unique(&mut names, "Представление");
    push_unique(&mut names, "Предопределенный");
    push_unique(&mut names, "ИмяПредопределенныхДанных");
    if catalog_hierarchical(db, obj) {
        push_unique(&mut names, "Родитель");
        push_unique(&mut names, "ЭтоГруппа");
    }
    if catalog_has_owners(db, obj) {
        push_unique(&mut names, "Владелец");
    }
    for a in &obj.attributes {
        push_unique(&mut names, &a.name);
    }
    for ts in &obj.tabular_sections {
        push_unique(&mut names, &format!("{}.НомерСтроки", ts.name));
        push_unique(&mut names, &format!("{}.Ссылка", ts.name));
        for attr in &ts.attributes {
            push_unique(&mut names, &format!("{}.{}", ts.name, attr.name));
        }
    }
    push_unique(&mut names, "Ссылка");
    names
}

fn document_names(obj: &MetadataObject) -> Vec<String> {
    let mut names = Vec::new();
    push_unique(&mut names, "Номер");
    push_unique(&mut names, "Дата");
    push_unique(&mut names, "Проведен");
    push_unique(&mut names, "ПометкаУдаления");
    for a in &obj.attributes {
        push_unique(&mut names, &a.name);
    }
    push_unique(&mut names, "Ссылка");
    names
}

/// Columns of a direct query over a typed accumulation register. Standard
/// record fields `Период`, `Регистратор`, `НомерСтроки`, `Активность`,
/// `ВидДвижения` come first, then dimensions and resources in metadata order.
fn register_names(obj: &MetadataObject) -> Vec<String> {
    let mut names = Vec::new();
    for n in ["Период", "Регистратор", "НомерСтроки", "Активность", "ВидДвижения"] {
        push_unique(&mut names, n);
    }
    let (dims, resources) = register_layout(obj);
    for n in dims.iter().chain(resources.iter()) {
        push_unique(&mut names, n);
    }
    names
}

/// Split register attributes into dimensions and resources. Explicit
/// [`AttributeRole::Dimension`]/[`AttributeRole::Resource`] roles win; when
/// none are specified (modeled loader/demo fallback) non-numeric attributes
/// are dimensions and numeric ones are resources.
fn register_layout(obj: &MetadataObject) -> (Vec<String>, Vec<String>) {
    let explicit = obj
        .attributes
        .iter()
        .any(|a| matches!(a.role, AttributeRole::Dimension | AttributeRole::Resource));
    let mut dims = Vec::new();
    let mut resources = Vec::new();
    for a in &obj.attributes {
        let is_resource = if explicit {
            a.role == AttributeRole::Resource
        } else {
            matches!(a.ty, TypeDef::Number { .. })
        };
        if is_resource {
            push_unique(&mut resources, &a.name);
        } else {
            push_unique(&mut dims, &a.name);
        }
    }
    (dims, resources)
}

// ---- Information registers -----------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InfoSliceKind {
    Last,
    First,
}

fn info_slice_kind(name: &str) -> Option<InfoSliceKind> {
    match name.to_lowercase().as_str() {
        "срезпоследних" | "slicelast" => Some(InfoSliceKind::Last),
        "срезпервых" | "slicefirst" => Some(InfoSliceKind::First),
        _ => None,
    }
}

fn info_direct_namespaces(register_name: &str, alias: Option<&str>) -> Vec<String> {
    let lower = register_name.to_lowercase();
    let mut names = vec![
        lower.clone(),
        format!("информационныйрегистр.{}", lower),
        format!("informationregister.{}", lower),
    ];
    if let Some(a) = alias {
        let a_lower = a.to_lowercase();
        if !names.contains(&a_lower) {
            names.push(a_lower);
        }
    }
    names
}

fn info_slice_namespaces(
    register_name: &str,
    alias: Option<&str>,
    kind: InfoSliceKind,
) -> Vec<String> {
    let lower_reg = register_name.to_lowercase();
    let (ru, en) = match kind {
        InfoSliceKind::Last => ("срезпоследних", "slicelast"),
        InfoSliceKind::First => ("срезпервых", "slicefirst"),
    };
    let mut names = vec![
        lower_reg.clone(),
        ru.to_string(),
        en.to_string(),
        format!("{}.{}", lower_reg, ru),
        format!("{}.{}", lower_reg, en),
        format!("информационныйрегистр.{}.{}", lower_reg, ru),
        format!("informationregister.{}.{}", lower_reg, en),
    ];
    if let Some(a) = alias {
        let lower = a.to_lowercase();
        if !names.contains(&lower) {
            names.push(lower);
        }
    }
    names
}

/// Columns exposed by a direct information register read: the standard
/// `Период` field first for periodic registers, then all attributes.
fn info_register_columns(obj: &MetadataObject, subordinate: bool) -> Vec<String> {
    let mut names = Vec::new();
    if obj.periodic {
        push_unique(&mut names, "Период");
    }
    if subordinate {
        push_unique(&mut names, "Регистратор");
    }
    // 1C virtual tables expose dimensions before resources.
    let (dims, resources) = register_layout(obj);
    for n in dims.iter().chain(resources.iter()) {
        push_unique(&mut names, n);
    }
    names
}

fn info_register_subordinate(db: &Db, obj: &MetadataObject) -> bool {
    if db
        .config
        .object_table_of_kind(&obj.name, &obj.kind)
        .and_then(|m| m.recorder_field.as_ref())
        .is_some()
    {
        return true;
    }
    db.information_records(&obj.name)
        .iter()
        .any(|r| r.recorder.is_some())
}

fn info_record_fields(
    obj: &MetadataObject,
    rec: &InformationRecord,
    subordinate: bool,
) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    if obj.periodic {
        push_field(
            &mut out,
            "Период",
            Value::Date(rec.period.clone().unwrap_or_default()),
        );
    }
    if subordinate {
        push_field(
            &mut out,
            "Регистратор",
            rec.recorder
                .as_ref()
                .map(|r| Value::Ref(r.clone()))
                .unwrap_or(Value::Undefined),
        );
    }
    let (dims, resources) = register_layout(obj);
    for name in dims.iter().chain(resources.iter()) {
        let Some(a) = obj.attribute(name) else {
            continue;
        };
        let value = if let Some((_, v)) = rec
            .dims
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&a.name))
        {
            v.clone()
        } else if let Some((_, v)) = rec
            .resources
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&a.name))
        {
            v.clone()
        } else {
            a.ty.default_value()
        };
        push_field(&mut out, &a.name, value);
    }
    for (k, v) in &rec.dims {
        if !out.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
            out.push((k.to_string(), v.clone()));
        }
    }
    for (k, v) in &rec.resources {
        if !out.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
            out.push((k.to_string(), v.clone()));
        }
    }
    out
}

fn info_period_key(rec: &InformationRecord) -> i64 {
    rec.period
        .as_deref()
        .and_then(parse_date_key)
        .unwrap_or(i64::MIN / 2)
}

/// Modeled slice semantics: group periodic records by dimension values and
/// pick, per group, the record with the maximum period `<= bound`
/// (`СрезПоследних`) or the minimum period `>= bound` (`СрезПервых`);
/// bounds are inclusive and optional. Non-periodic registers return their
/// records (already unique by dimensions) in insertion order.
fn select_info_slice<'a>(
    obj: &MetadataObject,
    records: &'a [InformationRecord],
    bound: Option<i64>,
    kind: InfoSliceKind,
) -> Vec<&'a InformationRecord> {
    if !obj.periodic {
        return records.iter().collect();
    }
    let mut groups: Vec<(BTreeMap<String, Value>, &'a InformationRecord, i64)> = Vec::new();
    for rec in records {
        let key = info_period_key(rec);
        let dims: BTreeMap<String, Value> = rec.dims.to_btree_map();
        let ok = match bound {
            Some(b) => match kind {
                InfoSliceKind::Last => key <= b,
                InfoSliceKind::First => key >= b,
            },
            None => true,
        };
        if !ok {
            continue;
        }
        match groups.iter_mut().find(|(k, _, _)| *k == dims) {
            Some((_, chosen, chosen_key)) => {
                let better = match kind {
                    InfoSliceKind::Last => key > *chosen_key,
                    InfoSliceKind::First => key < *chosen_key,
                };
                if better {
                    *chosen = rec;
                    *chosen_key = key;
                }
            }
            None => groups.push((dims, rec, key)),
        }
    }
    groups.into_iter().map(|(_, rec, _)| rec).collect()
}

/// Pushdown filter for a direct information register source:
/// `WHERE <field> = &Param`.
#[derive(Debug, Clone)]
struct InfoPrefilter {
    table: String,
    conditions: Vec<(String, Value)>,
}

/// Value of one information-register field for prefilter evaluation without
/// building the full field list.
fn info_record_filter_value(
    obj: &MetadataObject,
    rec: &InformationRecord,
    subordinate: bool,
    field: &str,
) -> Option<Value> {
    if obj.periodic && names_eq(field, "Период") {
        return Some(Value::Date(rec.period.clone().unwrap_or_default()));
    }
    if subordinate && names_eq(field, "Регистратор") {
        return Some(
            rec.recorder
                .as_ref()
                .map(|r| Value::Ref(r.clone()))
                .unwrap_or(Value::Undefined),
        );
    }
    let attr = obj.attributes.iter().find(|a| names_eq(&a.name, field))?;
    if let Some((_, v)) = rec.dims.iter().find(|(k, _)| names_eq(k, &attr.name)) {
        return Some(v.clone());
    }
    if let Some((_, v)) = rec.resources.iter().find(|(k, _)| names_eq(k, &attr.name)) {
        return Some(v.clone());
    }
    Some(attr.ty.default_value())
}

fn build_info_record_source(
    db: &Db,
    obj: &MetadataObject,
    alias: Option<&str>,
    info_filter: Option<&InfoPrefilter>,
) -> SourceData {
    let ns_names = info_direct_namespaces(&obj.name, alias);
    let subordinate = info_register_subordinate(db, obj);
    let base_names = info_register_columns(obj, subordinate);
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    let active_filter = info_filter.filter(|f| names_eq(&f.table, &obj.name));
    for rec in db.information_records(&obj.name) {
        if let Some(filter) = active_filter {
            let mut matches = true;
            for (field, expected) in &filter.conditions {
                let Some(value) = info_record_filter_value(obj, rec, subordinate, field) else {
                    matches = false;
                    break;
                };
                if !values_equal(&value, expected) {
                    matches = false;
                    break;
                }
            }
            if !matches {
                continue;
            }
        }
        let fields = info_record_fields(obj, rec, subordinate);
        build_normal_row(&mut source, fields, &ns_names);
    }
    source
}

fn build_info_slice_source(
    db: &Db,
    obj: &MetadataObject,
    alias: Option<&str>,
    args: &[Option<Expr>],
    env: &EvalEnv,
    kind: InfoSliceKind,
) -> Result<SourceData, QueryError> {
    if args.len() > 2 {
        return Err(QueryError::Unsupported(
            "virtual slice table accepts at most two arguments (period, condition)".into(),
        ));
    }
    let bound = if obj.periodic {
        optional_period_arg(args, 0, env)?
    } else {
        if matches!(args.first(), Some(Some(_))) {
            return Err(QueryError::Unsupported(
                "slice period argument is not supported for non-periodic information register"
                    .into(),
            ));
        }
        None
    };
    let condition = args.get(1).and_then(|a| a.as_ref());

    let ns_names = info_slice_namespaces(&obj.name, alias, kind);
    let subordinate = info_register_subordinate(db, obj);
    let base_names = info_register_columns(obj, subordinate);
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    let records = select_info_slice(obj, db.information_records(&obj.name), bound, kind);
    for rec in records {
        let fields = info_record_fields(obj, rec, subordinate);
        build_normal_row(&mut source, fields, &ns_names);
    }
    apply_virtual_condition(source, condition, env)
}

fn tabular_names(ts: &TabularSection) -> Vec<String> {
    let mut names = vec!["НомерСтроки".to_string()];
    for a in &ts.attributes {
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&a.name)) {
            names.push(a.name.clone());
        }
    }
    names
}

fn catalog_fields(
    obj: &MetadataObject,
    item: &crate::core::CatalogItem,
    hierarchical: bool,
    has_owners: bool,
) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    push_field(&mut out, "Код", Value::String(item.code.clone()));
    push_field(
        &mut out,
        "Наименование",
        Value::String(item.description.clone()),
    );
    let presentation = if item.description.trim().is_empty() {
        item.code.clone()
    } else {
        item.description.clone()
    };
    push_field(&mut out, "Представление", Value::String(presentation));
    let predefined_name = item
        .attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("ИмяПредопределенныхДанных"))
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| Value::String(String::new()));
    let is_predefined = item
        .attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Предопределенный"))
        .map(|(_, v)| v.truthy())
        .unwrap_or_else(|| match &predefined_name {
            Value::String(s) => !s.is_empty(),
            _ => false,
        });
    push_field(&mut out, "Предопределенный", Value::Bool(is_predefined));
    push_field(&mut out, "ИмяПредопределенныхДанных", predefined_name);
    push_field(&mut out, "ПометкаУдаления", Value::Bool(item.marked));
    if hierarchical {
        let parent = item
            .attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("Родитель"))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| Value::Ref(Ref::new(&obj.name, "")));
        let is_folder = item
            .attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("ЭтоГруппа"))
            .map(|(_, v)| v.truthy())
            .unwrap_or(false);
        push_field(&mut out, "Родитель", parent);
        push_field(&mut out, "ЭтоГруппа", Value::Bool(is_folder));
    }
    if has_owners {
        let owner = item
            .attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("Владелец"))
            .map(|(_, v)| v.clone())
            .unwrap_or(Value::Undefined);
        push_field(&mut out, "Владелец", owner);
    }
    for a in &obj.attributes {
        if out.iter().any(|(k, _)| k.eq_ignore_ascii_case(&a.name)) {
            continue;
        }
        let value = item
            .attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&a.name))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| a.ty.default_value());
        push_field(&mut out, &a.name, value);
    }
    for (k, v) in &item.attrs {
        if !out.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
            out.push((k.to_string(), v.clone()));
        }
    }
    let reference = Value::Ref(Ref::new(&obj.name, &item.code));
    for ts in &obj.tabular_sections {
        let rows = item.tabular_rows(&ts.name);
        let first = rows.first();
        let row_no = if rows.is_empty() {
            Value::Undefined
        } else {
            Value::Number(1.0)
        };
        push_field(
            &mut out,
            &format!("{}.НомерСтроки", ts.name),
            row_no,
        );
        push_field(
            &mut out,
            &format!("{}.Ссылка", ts.name),
            reference.clone(),
        );
        for attr in &ts.attributes {
            let value = first
                .and_then(|row| {
                    row.iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(&attr.name))
                        .map(|(_, v)| v.clone())
                })
                .unwrap_or(Value::Undefined);
            push_field(&mut out, &format!("{}.{}", ts.name, attr.name), value);
        }
    }
    push_field(&mut out, "Ссылка", reference);
    out
}

fn document_fields(obj: &MetadataObject, doc: &crate::core::DocumentObject) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    push_field(&mut out, "Номер", Value::String(doc.number.clone()));
    push_field(&mut out, "Дата", Value::Date(doc.date.clone()));
    push_field(&mut out, "Проведен", Value::Bool(doc.posted));
    push_field(&mut out, "ПометкаУдаления", Value::Bool(doc.marked));
    for a in &obj.attributes {
        if out.iter().any(|(k, _)| k.eq_ignore_ascii_case(&a.name)) {
            continue;
        }
        let value = doc
            .attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&a.name))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| a.ty.default_value());
        push_field(&mut out, &a.name, value);
    }
    for (k, v) in &doc.attrs {
        if !out.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
            out.push((k.to_string(), v.clone()));
        }
    }
    let reference = Value::Ref(Ref::new(&obj.name, &doc.number));
    push_field(&mut out, "Ссылка", reference);
    out
}

fn register_fields(
    db: &Db,
    obj: &MetadataObject,
    m: &Movement,
    line_no: usize,
) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    let period = movement_period_key(db, m)
        .map(|key| Value::Date(format_date_key(key)))
        .unwrap_or(Value::Null);
    push_field(&mut out, "Период", period);
    push_field(&mut out, "Регистратор", Value::Ref(m.registrar.clone()));
    push_field(&mut out, "НомерСтроки", Value::Number(line_no as f64));
    push_field(&mut out, "Активность", Value::Bool(true));
    push_field(
        &mut out,
        "ВидДвижения",
        Value::Ref(Ref::new(
            "ВидДвиженияНакопления",
            if m.is_expense() { "Расход" } else { "Приход" },
        )),
    );
    let (dims, resources) = register_layout(obj);
    for name in dims.iter().chain(resources.iter()) {
        let value = if let Some((_, v)) = m
            .dims
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
        {
            v.clone()
        } else if let Some((_, n)) = m
            .resources
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
        {
            Value::Number(*n)
        } else if let Some(a) = obj
            .attributes
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(name))
        {
            a.ty.default_value()
        } else {
            Value::Undefined
        };
        push_field(&mut out, name, value);
    }
    for (k, v) in &m.dims {
        if !out.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
            out.push((k.to_string(), v.clone()));
        }
    }
    for (k, n) in &m.resources {
        if !out.iter().any(|(name, _)| name.eq_ignore_ascii_case(k)) {
            out.push((k.to_string(), Value::Number(*n)));
        }
    }
    out
}

// ---- Accounting registers (typed storage) ---------------------------------

/// Columns of a direct query over a typed accounting register: standard 1C
/// accounting record fields followed by metadata dimensions/resources.
fn accounting_register_names(obj: &MetadataObject) -> Vec<String> {
    let mut names = Vec::new();
    for n in [
        "Период",
        "Регистратор",
        "НомерСтроки",
        "СчетДт",
        "СчетКт",
        "СубконтоДт",
        "СубконтоКт",
    ] {
        push_unique(&mut names, n);
    }
    for a in &obj.attributes {
        push_unique(&mut names, &a.name);
    }
    names
}

fn accounting_entry_fields(obj: &MetadataObject, e: &AccountingEntry) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    push_field(
        &mut out,
        "Период",
        e.period
            .as_ref()
            .map(|p| Value::Date(p.clone()))
            .unwrap_or(Value::Null),
    );
    push_field(
        &mut out,
        "Регистратор",
        e.recorder
            .as_ref()
            .map(|r| Value::Ref(r.clone()))
            .unwrap_or(Value::Null),
    );
    push_field(&mut out, "НомерСтроки", Value::Number(e.line_no as f64));
    push_field(&mut out, "СчетДт", e.debit_account.clone());
    push_field(&mut out, "СчетКт", e.credit_account.clone());
    let subconto = |items: &[Value]| {
        if items.is_empty() {
            Value::Null
        } else {
            Value::Array(items.to_vec())
        }
    };
    push_field(&mut out, "СубконтоДт", subconto(&e.debit_subconto));
    push_field(&mut out, "СубконтоКт", subconto(&e.credit_subconto));
    for a in &obj.attributes {
        let value = if let Some((_, v)) = e
            .dims
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&a.name))
        {
            v.clone()
        } else if let Some((_, v)) = e
            .resources
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&a.name))
        {
            v.clone()
        } else {
            a.ty.default_value()
        };
        push_field(&mut out, &a.name, value);
    }
    for (k, v) in &e.dims {
        if !out.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
            out.push((k.to_string(), v.clone()));
        }
    }
    for (k, v) in &e.resources {
        if !out.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
            out.push((k.to_string(), v.clone()));
        }
    }
    out
}

fn build_accounting_source(db: &Db, obj: &MetadataObject, alias: Option<&str>) -> SourceData {
    let ns_names = namespaces_for(&obj.name, alias);
    let base_names = accounting_register_names(obj);
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    for entry in db.accounting_entries(&obj.name) {
        let fields = accounting_entry_fields(obj, entry);
        build_normal_row(&mut source, fields, &ns_names);
    }
    source
}

fn tabular_fields(ts: &TabularSection, row: &crate::core::TabularRow) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for a in &ts.attributes {
        let value = row
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&a.name))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| a.ty.default_value());
        push_field(&mut out, &a.name, value);
    }
    for (k, v) in row {
        if !out.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
            out.push((k.to_string(), v.clone()));
        }
    }
    out
}

fn build_normal_row(
    source: &mut SourceData,
    fields: Vec<(String, Value)>,
    ns_names: &[String],
) {
    source.schema.absorb(&fields, ns_names);
    add_columns(&mut source.columns, &fields);
    let map = field_map(&fields);
    let mut namespaces = BTreeMap::new();
    for ns in ns_names {
        namespaces.insert(ns.clone(), map.clone());
    }
    source.rows.push(RowData {
        bare: map,
        namespaces,
    });
}

#[derive(Debug, Clone)]
struct RefPrefilter {
    table: String,
    keys: HashSet<String>,
}

fn build_catalog_source(
    db: &Db,
    obj: &MetadataObject,
    alias: Option<&str>,
    ref_filter: Option<&RefPrefilter>,
) -> SourceData {
    let ns_names = namespaces_for(&obj.name, alias);
    let base_names = catalog_names(db, obj);
    let hierarchical = catalog_hierarchical(db, obj);
    let has_owners = catalog_has_owners(db, obj);
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    for item in db.catalog_items(&obj.name) {
        if let Some(filter) = ref_filter {
            if !filter.keys.contains(&item.code) {
                continue;
            }
        }
        let fields = catalog_fields(obj, item, hierarchical, has_owners);
        build_normal_row(&mut source, fields, &ns_names);
    }
    source
}

fn mapped_object_hierarchical(db: &Db, obj: &MetadataObject) -> bool {
    if let Some(flag) = db
        .config
        .object_extras_for(&obj.name)
        .and_then(|extras| extras.hierarchical)
    {
        return flag;
    }
    matches!(
        obj.kind,
        ObjectKind::ChartOfAccounts
            | ObjectKind::ChartOfCharacteristicTypes
            | ObjectKind::ChartOfCalculationTypes
    )
}

const TASK_QUERY_FIELDS: &[&str] = &[
    "Дата",
    "Автор",
    "Завершена",
    "Выполнена",
    "БизнесПроцесс",
    "Исполнитель",
    "РольИсполнителя",
    "ДатаИсполнения",
    "РезультатВыполнения",
    "СрокИсполнения",
    "Важность",
    "ТочкаМаршрута",
];

const BUSINESS_PROCESS_QUERY_FIELDS: &[&str] = &[
    "Дата",
    "Автор",
    "Завершен",
    "Стартован",
    "ВедущаяЗадача",
    "ВедущийУзел",
];

fn mapped_object_names(db: &Db, obj: &MetadataObject) -> Vec<String> {
    let mut names = Vec::new();
    push_unique(&mut names, "Ссылка");
    push_unique(&mut names, "Код");
    push_unique(&mut names, "Наименование");
    push_unique(&mut names, "ПометкаУдаления");
    push_unique(&mut names, "Представление");
    push_unique(&mut names, "Предопределенный");
    push_unique(&mut names, "ИмяПредопределенныхДанных");
    if obj.kind == ObjectKind::Task {
        for n in TASK_QUERY_FIELDS {
            push_unique(&mut names, n);
        }
    }
    if obj.kind == ObjectKind::BusinessProcess {
        for n in BUSINESS_PROCESS_QUERY_FIELDS {
            push_unique(&mut names, n);
        }
    }
    if obj.kind == ObjectKind::ChartOfCharacteristicTypes {
        push_unique(&mut names, "ТипЗначения");
    }
    if obj.kind == ObjectKind::ChartOfCalculationTypes {
        // Platform standard Boolean attribute of calculation-type charts.
        push_unique(&mut names, "ПериодДействияБазовый");
    }
    if mapped_object_hierarchical(db, obj) {
        push_unique(&mut names, "Родитель");
        push_unique(&mut names, "ЭтоГруппа");
    }
    for a in &obj.attributes {
        push_unique(&mut names, &a.name);
    }
    names
}

fn mapped_object_fields(
    obj: &MetadataObject,
    item: &crate::core::db::ObjectItem,
    hierarchical: bool,
) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    let reference = Value::Ref(Ref::new(&obj.name, &item.code));
    push_field(&mut out, "Ссылка", reference);
    push_field(&mut out, "Код", Value::String(item.code.clone()));
    push_field(
        &mut out,
        "Наименование",
        Value::String(item.description.clone()),
    );
    let presentation = if item.description.trim().is_empty() {
        item.code.clone()
    } else {
        item.description.clone()
    };
    push_field(&mut out, "Представление", Value::String(presentation));
    push_field(&mut out, "Предопределенный", Value::Bool(false));
    let predefined_name = item
        .attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("ИмяПредопределенныхДанных"))
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| Value::String(String::new()));
    push_field(&mut out, "ИмяПредопределенныхДанных", predefined_name);
    if obj.kind == ObjectKind::Task || obj.kind == ObjectKind::BusinessProcess {
        for (name, value) in &item.attrs {
            if !name.starts_with('\u{1}') {
                push_field(&mut out, name, value.clone());
            }
        }
        let standard = if obj.kind == ObjectKind::Task {
            TASK_QUERY_FIELDS
        } else {
            BUSINESS_PROCESS_QUERY_FIELDS
        };
        for name in standard {
            if !out.iter().any(|(k, _)| k.eq_ignore_ascii_case(name)) {
                let default = match *name {
                    "Дата" => Value::Date(String::new()),
                    "Завершена" | "Выполнена" | "Завершен" | "Стартован" => Value::Bool(false),
                    _ => Value::Undefined,
                };
                out.push(((*name).to_string(), default));
            }
        }
    }
    if obj.kind == ObjectKind::ChartOfCharacteristicTypes {
        let type_value = item
            .attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("ТипЗначения"))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| Value::String(String::new()));
        push_field(&mut out, "ТипЗначения", type_value);
    }
    if obj.kind == ObjectKind::ChartOfCalculationTypes {
        let base_period = item
            .attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("ПериодДействияБазовый"))
            .map(|(_, v)| v.clone())
            .unwrap_or(Value::Bool(false));
        push_field(&mut out, "ПериодДействияБазовый", base_period);
    }
    push_field(&mut out, "ПометкаУдаления", Value::Bool(item.marked));
    if hierarchical {
        let parent = item
            .attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("Родитель"))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| Value::Ref(Ref::new(&obj.name, "")));
        let is_folder = item
            .attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("ЭтоГруппа"))
            .map(|(_, v)| v.truthy())
            .unwrap_or(false);
        push_field(&mut out, "Родитель", parent);
        push_field(&mut out, "ЭтоГруппа", Value::Bool(is_folder));
    }
    for a in &obj.attributes {
        if out.iter().any(|(k, _)| k.eq_ignore_ascii_case(&a.name)) {
            continue;
        }
        let value = item
            .attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&a.name))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| a.ty.default_value());
        push_field(&mut out, &a.name, value);
    }
    for (k, v) in &item.attrs {
        if !out.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)) {
            out.push((k.to_string(), v.clone()));
        }
    }
    out
}

fn build_mapped_object_source(
    db: &Db,
    obj: &MetadataObject,
    alias: Option<&str>,
) -> SourceData {
    let ns_names = namespaces_for(&obj.name, alias);
    let base_names = mapped_object_names(db, obj);
    let hierarchical = mapped_object_hierarchical(db, obj);
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    for item in db.object_items(&obj.name) {
        let fields = mapped_object_fields(obj, item, hierarchical);
        build_normal_row(&mut source, fields, &ns_names);
    }
    source
}

fn build_enumeration_source(
    db: &Db,
    obj: &MetadataObject,
    alias: Option<&str>,
) -> SourceData {
    let ns_names = namespaces_for(&obj.name, alias);
    let base_names = vec!["Ссылка".to_string(), "Порядок".to_string()];
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    let values = db
        .enumerations
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(&obj.name))
        .map(|(_, v)| v)
        .cloned()
        .unwrap_or_default();
    for (idx, value) in values.into_iter().enumerate() {
        let reference = match value {
            Value::Ref(r) => r,
            other => Ref::new(&obj.name, &other.to_1c_string()),
        };
        let fields = vec![
            ("Ссылка".to_string(), Value::Ref(reference)),
            ("Порядок".to_string(), Value::Number(idx as f64)),
        ];
        build_normal_row(&mut source, fields, &ns_names);
    }
    source
}

fn build_document_source(
    db: &Db,
    obj: &MetadataObject,
    alias: Option<&str>,
    ref_filter: Option<&RefPrefilter>,
) -> SourceData {
    let ns_names = namespaces_for(&obj.name, alias);
    let base_names = document_names(obj);
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    for doc in db.documents(&obj.name) {
        if let Some(filter) = ref_filter {
            if !filter.keys.contains(&doc.number) {
                continue;
            }
        }
        let fields = document_fields(obj, doc);
        build_normal_row(&mut source, fields, &ns_names);
    }
    source
}

fn build_register_source(
    db: &Db,
    obj: &MetadataObject,
    alias: Option<&str>,
) -> SourceData {
    let ns_names = namespaces_for(&obj.name, alias);
    let base_names = register_names(obj);
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    let mut line_numbers: HashMap<(String, String), usize> = HashMap::new();
    for movement in db.register_movements(&obj.name) {
        let counter = line_numbers
            .entry((movement.registrar.object.clone(), movement.registrar.key.clone()))
            .or_insert(0);
        *counter += 1;
        let fields = register_fields(db, obj, movement, *counter);
        build_normal_row(&mut source, fields, &ns_names);
    }
    source
}

fn binary_source_parent_fields(
    db: &Db,
    obj: &MetadataObject,
    item: &crate::core::CatalogItem,
) -> Vec<(String, Value)> {
    match obj.kind {
        ObjectKind::Catalog => catalog_fields(
            obj,
            item,
            catalog_hierarchical(db, obj),
            catalog_has_owners(db, obj),
        ),
        _ => document_fields(obj, &crate::core::DocumentObject::default()),
    }
}

fn build_tabular_source(
    db: &Db,
    doc: &MetadataObject,
    ts: &TabularSection,
    alias: Option<&str>,
    ref_filter: Option<&RefPrefilter>,
) -> SourceData {
    let parent_names = match doc.kind {
        ObjectKind::Catalog => catalog_names(db, doc),
        ObjectKind::Document => document_names(doc),
        _ => mapped_object_names(db, doc),
    };
    let row_names = tabular_names(ts);
    let mut combined_names = row_names.clone();
    for n in &parent_names {
        push_unique(&mut combined_names, n);
    }
    let object_ns = doc.name.to_lowercase();
    let section_ns = ts.name.to_lowercase();
    let full_ns = format!("{}.{}", doc.name, ts.name).to_lowercase();
    let mut combined_ns = vec![section_ns.clone(), full_ns.clone()];
    if let Some(a) = alias {
        let lower = a.to_lowercase();
        if !combined_ns.contains(&lower) {
            combined_ns.push(lower);
        }
    }

    let mut schema = SourceSchema::default();
    for n in &combined_names {
        schema.add_bare_name(n);
    }
    schema.add_ns_names(&object_ns, &parent_names);
    for ns in &combined_ns {
        schema.add_ns_names(ns, &combined_names);
    }
    let mut source = SourceData {
        schema,
        columns: combined_names,
        rows: Vec::new(),
    };

    let hierarchical = mapped_object_hierarchical(db, doc);
    let filter = ref_filter.filter(|f| names_eq(&f.table, &doc.name));
    let code_allowed = |code: &str| filter.map_or(true, |f| f.keys.contains(code));
    let (parent_rows, item_tabular): (Vec<Vec<(String, Value)>>, Vec<&[crate::core::TabularRow]>) =
        match doc.kind {
            ObjectKind::Catalog => {
                let items: Vec<_> = db
                    .catalog_items(&doc.name)
                    .iter()
                    .filter(|item| code_allowed(&item.code))
                    .collect();
                (
                    items
                        .iter()
                        .map(|item| binary_source_parent_fields(db, doc, item))
                        .collect(),
                    items
                        .iter()
                        .map(|item| item.tabular_rows(&ts.name))
                        .collect(),
                )
            }
            ObjectKind::Document => {
                let items: Vec<_> = db
                    .documents(&doc.name)
                    .iter()
                    .filter(|document| code_allowed(&document.number))
                    .collect();
                (
                    items
                        .iter()
                        .map(|document| document_fields(doc, document))
                        .collect(),
                    items
                        .iter()
                        .map(|document| document.tabular_rows(&ts.name))
                        .collect(),
                )
            }
            _ => {
                let items: Vec<_> = db
                    .object_items(&doc.name)
                    .iter()
                    .filter(|item| code_allowed(&item.code))
                    .collect();
                (
                    items
                        .iter()
                        .map(|item| mapped_object_fields(doc, item, hierarchical))
                        .collect(),
                    items
                        .iter()
                        .map(|item| item.tabular_rows(&ts.name))
                        .collect(),
                )
            }
        };
    for (parent_fields, tab_rows) in parent_rows.into_iter().zip(item_tabular.into_iter()) {
        for (row_no, tab_row) in tab_rows.iter().enumerate() {
            let row_fields = tabular_fields(ts, tab_row);
            let mut combined_fields = vec![(
                "НомерСтроки".to_string(),
                Value::Number((row_no + 1) as f64),
            )];
            for (name, value) in row_fields {
                if !combined_fields
                    .iter()
                    .any(|(n, _)| n.eq_ignore_ascii_case(&name))
                {
                    combined_fields.push((name, value));
                }
            }
            for (name, value) in &parent_fields {
                if !combined_fields
                    .iter()
                    .any(|(n, _)| n.eq_ignore_ascii_case(name))
                {
                    combined_fields.push((name.clone(), value.clone()));
                }
            }
            source.schema.absorb(&parent_fields, std::slice::from_ref(&object_ns));
            source
                .schema
                .absorb(&combined_fields, &combined_ns);
            add_columns(&mut source.columns, &combined_fields);

            let parent_map = field_map(&parent_fields);
            let combined_map = field_map(&combined_fields);
            let mut namespaces = BTreeMap::new();
            namespaces.insert(object_ns.clone(), parent_map);
            for ns in &combined_ns {
                namespaces.insert(ns.clone(), combined_map.clone());
            }
            source.rows.push(RowData {
                bare: combined_map,
                namespaces,
            });
        }
    }
    source
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VirtualTableKind {
    Balance,
    Turnover,
    BalanceAndTurnover,
}

fn virtual_table_kind(name: &str) -> Option<VirtualTableKind> {
    match name.to_lowercase().as_str() {
        "остатки" | "balances" => Some(VirtualTableKind::Balance),
        "обороты" | "turnovers" => Some(VirtualTableKind::Turnover),
        "остаткииобороты" | "balancesandturnovers" | "balanceandturnovers" => {
            Some(VirtualTableKind::BalanceAndTurnover)
        }
        _ => None,
    }
}

fn virtual_namespaces(
    register_name: &str,
    alias: Option<&str>,
    kind: VirtualTableKind,
) -> Vec<String> {
    let lower_reg = register_name.to_lowercase();
    let (ru, en) = match kind {
        VirtualTableKind::Balance => ("остатки", "balances"),
        VirtualTableKind::Turnover => ("обороты", "turnovers"),
        VirtualTableKind::BalanceAndTurnover => ("остаткииобороты", "balancesandturnovers"),
    };
    let mut names = vec![
        lower_reg.clone(),
        ru.to_string(),
        en.to_string(),
        format!("{}.{}", lower_reg, ru),
        format!("{}.{}", lower_reg, en),
        format!("регистрнакопления.{}.{}", lower_reg, ru),
        format!("accumulationregister.{}.{}", lower_reg, en),
    ];
    if let Some(a) = alias {
        let lower = a.to_lowercase();
        if !names.contains(&lower) {
            names.push(lower);
        }
    }
    names
}

fn period_key_from_value(value: &Value) -> Result<i64, QueryError> {
    match value {
        Value::Undefined | Value::Null => Ok(0),
        Value::Date(s) | Value::String(s) => parse_date_key(s).ok_or_else(|| {
            QueryError::Unsupported(format!("invalid period date: {}", s))
        }),
        Value::Structure(m) => {
            let kind = m.get("\u{1}1c_kind").and_then(|v| if let Value::String(s)=v { Some(s.as_str()) } else { None }).unwrap_or("");
            if kind.eq_ignore_ascii_case("МоментВремени") || kind.eq_ignore_ascii_case("PointInTime") {
                if let Some(v) = m.get("Дата").or_else(|| m.get("Date")) {
                    return period_key_from_value(v);
                }
            }
            if kind.eq_ignore_ascii_case("Граница") || kind.eq_ignore_ascii_case("Boundary") {
                // Граница(МоментВремени/Дата, ВидГраницы)
                if let Some(Value::Array(args)) = m.get("\u{1}1c_args") {
                    if let Some(v) = args.first() {
                        return period_key_from_value(v);
                    }
                }
            }
            // Fallback: any structure with a Дата/Date field
            if let Some(v) = m.get("Дата").or_else(|| m.get("Date")) {
                if !matches!(v, Value::Undefined | Value::Null) {
                    return period_key_from_value(v);
                }
            }
            Err(QueryError::Unsupported(format!("period must be a date or string, got {}", value)))
        }
        Value::Number(_) => Err(QueryError::Unsupported(
            "numeric period is not supported; use a date or string".into(),
        )),
        other => Err(QueryError::Unsupported(format!(
            "period must be a date or string, got {}",
            other
        ))),
    }
}

fn period_key_from_expr(expr: &Expr, env: &EvalEnv) -> Result<i64, QueryError> {
    let empty = RowData::default();
    let value = eval_expr(expr, &empty, env)?;
    period_key_from_value(&value)
}

fn optional_period_arg(
    args: &[Option<Expr>],
    index: usize,
    env: &EvalEnv,
) -> Result<Option<i64>, QueryError> {
    match args.get(index) {
        Some(Some(e)) => {
            let empty = RowData::default();
            let value = eval_expr(e, &empty, env)?;
            if matches!(value, Value::Undefined | Value::Null) {
                return Ok(None);
            }
            Ok(Some(period_key_from_value(&value)?))
        }
        _ => Ok(None),
    }
}

fn movement_period_key(db: &Db, movement: &Movement) -> Option<i64> {
    let doc = db.document(&movement.registrar.object, &movement.registrar.key)?;
    if doc.date.trim().is_empty() {
        return None;
    }
    parse_date_key(&doc.date)
}

fn build_virtual_source(
    db: &Db,
    register: &MetadataObject,
    alias: Option<&str>,
    args: &[Option<Expr>],
    env: &EvalEnv,
    kind: VirtualTableKind,
) -> Result<SourceData, QueryError> {
    let (balance_period, start_key, end_key, periodicity, condition) = match kind {
        VirtualTableKind::Balance => {
            if args.len() > 2 {
                return Err(QueryError::Unsupported(
                    "virtual balance table accepts at most two arguments (period, condition)"
                        .into(),
                ));
            }
            (
                optional_period_arg(args, 0, env)?,
                None,
                None,
                None,
                args.get(1).and_then(|a| a.as_ref()),
            )
        }
        VirtualTableKind::Turnover => {
            if args.len() > 4 {
                return Err(QueryError::Unsupported(
                    "virtual turnover table accepts at most four arguments (start, end, periodicity, condition)"
                        .into(),
                ));
            }
            let periodicity = match args.get(2) {
                Some(Some(expr)) => Some(periodicity_from_expr(expr, env)?),
                _ => None,
            };
            (
                None,
                optional_period_arg(args, 0, env)?,
                optional_period_arg(args, 1, env)?,
                periodicity,
                args.get(3).and_then(|a| a.as_ref()),
            )
        }
        VirtualTableKind::BalanceAndTurnover => {
            if args.len() > 5 {
                return Err(QueryError::Unsupported(
                    "virtual balances-and-turnovers table accepts at most five arguments (start, end, periodicity, addition method, condition)"
                        .into(),
                ));
            }
            let periodicity = match args.get(2) {
                Some(Some(expr)) => {
                    let is_plain_auto = match expr {
                        Expr::Field(path) if path.len() == 1 => {
                            matches!(path[0].to_lowercase().as_str(), "авто" | "auto")
                        }
                        Expr::Str(s) => {
                            matches!(s.trim().to_lowercase().as_str(), "авто" | "auto")
                        }
                        _ => false,
                    };
                    if is_plain_auto {
                        // `Авто` is accepted as a modeled no-op (the model
                        // has no register periodicity metadata).
                        None
                    } else {
                        let parsed = periodicity_from_expr(expr, env)?;
                        if parsed == Periodicity::Registrar {
                            return Err(QueryError::Unsupported(
                                "accumulation register balances-and-turnovers: periodicity Регистратор is not supported (modeled limitation)"
                                    .into(),
                            ));
                        }
                        Some(parsed)
                    }
                }
                _ => None,
            };
            let condition = if args.len() >= 5 {
                args.get(4).and_then(|a| a.as_ref())
            } else {
                args.get(3).and_then(|a| a.as_ref())
            };
            (
                None,
                optional_period_arg(args, 0, env)?,
                optional_period_arg(args, 1, env)?,
                periodicity,
                condition,
            )
        }
    };

    let (dim_names, resource_names) = register_layout(register);
    let period_column: Option<&str> = match periodicity {
        Some(Periodicity::Registrar) => Some("Регистратор"),
        Some(_) => Some("Период"),
        None => None,
    };
    let mut base_names = Vec::new();
    if let Some(c) = period_column {
        push_unique(&mut base_names, c);
    }
    for d in &dim_names {
        push_unique(&mut base_names, d);
    }
    for r in &resource_names {
        match kind {
            VirtualTableKind::Balance => {
                push_unique(&mut base_names, r);
            }
            VirtualTableKind::Turnover => {
                // The legacy resource column carries the net turnover
                // (`<res>Оборот` is exposed as an alias); 1C also returns the
                // receipt/expense components as separate columns.
                push_unique(&mut base_names, r);
                push_unique(&mut base_names, &format!("{}Приход", r));
                push_unique(&mut base_names, &format!("{}Расход", r));
            }
            VirtualTableKind::BalanceAndTurnover => {
                push_unique(&mut base_names, &format!("{}НачальныйОстаток", r));
                push_unique(&mut base_names, &format!("{}КонечныйОстаток", r));
                push_unique(&mut base_names, &format!("{}Приход", r));
                push_unique(&mut base_names, &format!("{}Расход", r));
                push_unique(&mut base_names, &format!("{}Оборот", r));
            }
        }
    }
    let ns_names = virtual_namespaces(&register.name, alias, kind);
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };

    // Modeled: all groups with at least one movement are returned, even when
    // every summed resource is zero (1C itself hides zeros only via report
    // composition). Groups preserve first-seen movement order.
    struct VirtualGroup {
        period: Option<Value>,
        /// Start key (seconds) of the periodicity bucket for periodic
        /// balances-and-turnovers rows.
        bucket_start: Option<i64>,
        registrar: Option<Value>,
        dims: Vec<Value>,
        /// Net signed sum: приход (`record_kind = 0`) adds, расход
        /// (`record_kind = 1`) subtracts.
        sums: Vec<f64>,
        /// Receipt component (positive resource value, no sign).
        incomes: Vec<f64>,
        /// Expense component (positive resource value, no sign).
        expenses: Vec<f64>,
        /// Balance before the start of the balances-and-turnovers range.
        start: Vec<f64>,
        /// Balance at the end of the range.
        end: Vec<f64>,
    }
    let mut groups: Vec<VirtualGroup> = Vec::new();
    let balance_turnover_periodicity = if matches!(kind, VirtualTableKind::BalanceAndTurnover) {
        match periodicity {
            Some(Periodicity::Registrar) => None,
            other => other,
        }
    } else {
        None
    };
    if let (VirtualTableKind::BalanceAndTurnover, Some(p)) =
        (kind, balance_turnover_periodicity)
    {
        // Periodic `ОстаткиИОбороты`: one row per (bucket, dimensions) with
        // the balance at the bucket start, its receipt/expense turnover and
        // the balance at the bucket end. The initial balance of the first
        // bucket includes every movement before the bucket/range start, even
        // though movements before the range start do not create rows.
        let range_start = start_key.unwrap_or(i64::MIN / 2);
        let range_end = end_key.unwrap_or(i64::MAX / 2);
        let mut mvs: Vec<(&Movement, i64, Vec<Value>)> = Vec::new();
        for movement in db.register_movements(&register.name) {
            let Some(doc_key) = movement_period_key(db, movement) else {
                continue;
            };
            if doc_key > range_end {
                continue;
            }
            let dim_values: Vec<Value> = dim_names
                .iter()
                .map(|d| {
                    movement
                        .dims
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(d))
                        .map(|(_, v)| v.clone())
                        .unwrap_or(Value::Undefined)
                })
                .collect();
            mvs.push((movement, doc_key, dim_values));
        }
        for (movement, doc_key, dims) in &mvs {
            if *doc_key < range_start || *doc_key > range_end {
                continue;
            }
            let bucket = period_bucket_start(*doc_key, p);
            let period_value = Value::Date(format_date_key(bucket));
            let exists = groups.iter().any(|g| {
                g.period.as_ref() == Some(&period_value) && g.dims == *dims
            });
            if !exists {
                let len = resource_names.len();
                groups.push(VirtualGroup {
                    period: Some(period_value),
                    bucket_start: Some(bucket),
                    registrar: None,
                    dims: dims.clone(),
                    sums: vec![0.0; len],
                    incomes: vec![0.0; len],
                    expenses: vec![0.0; len],
                    start: vec![0.0; len],
                    end: vec![0.0; len],
                });
            }
            let _ = movement;
        }
        for (movement, doc_key, dims) in &mvs {
            let sign = movement.sign();
            let is_expense = movement.is_expense();
            for group in groups.iter_mut() {
                if group.dims != *dims {
                    continue;
                }
                let bucket = group.bucket_start.expect("periodic group has bucket");
                let bucket_end = next_period_bucket_start(bucket, p) - 1;
                let threshold = range_start.max(bucket);
                let in_turnover =
                    *doc_key >= threshold && *doc_key <= bucket_end.min(range_end);
                if *doc_key >= threshold && !in_turnover {
                    continue;
                }
                for (i, rname) in resource_names.iter().enumerate() {
                    let Some((_, value)) = movement
                        .resources
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(rname))
                    else {
                        continue;
                    };
                    let value = *value;
                    let signed = value * sign;
                    if !in_turnover {
                        // Movement before the bucket/range start.
                        group.start[i] += signed;
                        group.end[i] += signed;
                    } else {
                        group.sums[i] += signed;
                        if is_expense {
                            group.expenses[i] += value;
                        } else {
                            group.incomes[i] += value;
                        }
                        group.end[i] += signed;
                    }
                }
            }
        }
    } else {
    for movement in db.register_movements(&register.name) {
        match kind {
            VirtualTableKind::Balance => {
                if let Some(period_key) = balance_period {
                    let Some(doc_key) = movement_period_key(db, movement) else {
                        continue;
                    };
                    if doc_key > period_key {
                        continue;
                    }
                }
            }
            VirtualTableKind::Turnover => {
                if start_key.is_some() || end_key.is_some() {
                    let Some(doc_key) = movement_period_key(db, movement) else {
                        continue;
                    };
                    if let Some(start) = start_key {
                        if doc_key < start {
                            continue;
                        }
                    }
                    if let Some(end) = end_key {
                        if doc_key > end {
                            continue;
                        }
                    }
                }
            }
            VirtualTableKind::BalanceAndTurnover => {
                if start_key.is_some() || end_key.is_some() {
                    let Some(doc_key) = movement_period_key(db, movement) else {
                        continue;
                    };
                    if let Some(end) = end_key {
                        if doc_key > end {
                            continue;
                        }
                    }
                }
            }
        }
        let mut period_value = None;
        let mut registrar_value = None;
        match periodicity {
            Some(Periodicity::Registrar) => {
                registrar_value = Some(Value::Ref(movement.registrar.clone()));
            }
            Some(p) => {
                let Some(doc_key) = movement_period_key(db, movement) else {
                    continue;
                };
                period_value = Some(Value::Date(format_date_key(period_bucket_start(
                    doc_key, p,
                ))));
            }
            None => {}
        }
        let dim_values: Vec<Value> = dim_names
            .iter()
            .map(|d| {
                movement
                    .dims
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(d))
                    .map(|(_, v)| v.clone())
                    .unwrap_or(Value::Undefined)
            })
            .collect();
        let group_idx = match groups.iter().position(|g| {
            g.period == period_value && g.registrar == registrar_value && g.dims == dim_values
        }) {
            Some(i) => i,
            None => {
                let len = resource_names.len();
                groups.push(VirtualGroup {
                    period: period_value,
                    bucket_start: None,
                    registrar: registrar_value,
                    dims: dim_values,
                    sums: vec![0.0; len],
                    incomes: vec![0.0; len],
                    expenses: vec![0.0; len],
                    start: vec![0.0; len],
                    end: vec![0.0; len],
                });
                groups.len() - 1
            }
        };
        let sign = movement.sign();
        let is_expense = movement.is_expense();
        let before_start = if matches!(kind, VirtualTableKind::BalanceAndTurnover) {
            match (start_key, movement_period_key(db, movement)) {
                (Some(start), Some(doc_key)) => doc_key < start,
                _ => false,
            }
        } else {
            false
        };
        for (i, rname) in resource_names.iter().enumerate() {
            if let Some((_, value)) = movement
                .resources
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(rname))
            {
                let value = *value;
                let signed = value * sign;
                match kind {
                    VirtualTableKind::Balance => {
                        groups[group_idx].sums[i] += signed;
                    }
                    VirtualTableKind::Turnover => {
                        groups[group_idx].sums[i] += signed;
                        if is_expense {
                            groups[group_idx].expenses[i] += value;
                        } else {
                            groups[group_idx].incomes[i] += value;
                        }
                    }
                    VirtualTableKind::BalanceAndTurnover => {
                        if before_start {
                            groups[group_idx].start[i] += signed;
                        } else {
                            groups[group_idx].sums[i] += signed;
                            if is_expense {
                                groups[group_idx].expenses[i] += value;
                            } else {
                                groups[group_idx].incomes[i] += value;
                            }
                        }
                        groups[group_idx].end[i] += signed;
                    }
                }
            }
        }
    }
    }

    for group in groups {
        let mut fields = Vec::new();
        if let Some(c) = period_column {
            let value = if c == "Регистратор" {
                group.registrar.unwrap_or(Value::Undefined)
            } else {
                group.period.unwrap_or(Value::Undefined)
            };
            push_field(&mut fields, c, value);
        }
        for (name, value) in dim_names.iter().zip(group.dims.into_iter()) {
            push_field(&mut fields, name, value);
        }
        match kind {
            VirtualTableKind::Balance => {
                for (name, sum) in resource_names.iter().zip(group.sums.into_iter()) {
                    push_field(&mut fields, name, Value::Number(sum));
                }
            }
            VirtualTableKind::Turnover => {
                for (i, name) in resource_names.iter().enumerate() {
                    push_field(&mut fields, name, Value::Number(group.sums[i]));
                    push_field(
                        &mut fields,
                        &format!("{}Приход", name),
                        Value::Number(group.incomes[i]),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}Расход", name),
                        Value::Number(group.expenses[i]),
                    );
                }
            }
            VirtualTableKind::BalanceAndTurnover => {
                for (i, name) in resource_names.iter().enumerate() {
                    push_field(
                        &mut fields,
                        &format!("{}НачальныйОстаток", name),
                        Value::Number(group.start[i]),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}КонечныйОстаток", name),
                        Value::Number(group.end[i]),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}Приход", name),
                        Value::Number(group.incomes[i]),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}Расход", name),
                        Value::Number(group.expenses[i]),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}Оборот", name),
                        Value::Number(group.sums[i]),
                    );
                }
            }
        }
        build_normal_row(&mut source, fields, &ns_names);
    }
    // Real 1C field-name aliases for the modeled legacy resource columns
    // (`Количество` in balance/turnover tables).
    let mut real_aliases: Vec<(String, String)> = Vec::new();
    for r in &resource_names {
        match kind {
            VirtualTableKind::Balance => {
                real_aliases.push((format!("{}Остаток", r), r.clone()));
            }
            VirtualTableKind::Turnover => {
                real_aliases.push((format!("{}Оборот", r), r.clone()));
            }
            VirtualTableKind::BalanceAndTurnover => {}
        }
    }
    let alias_refs: Vec<(&str, &str)> = real_aliases
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    apply_field_aliases(&mut source, &alias_refs);
    apply_virtual_condition(source, condition, env)
}

fn build_param_table_source(
    env: &EvalEnv,
    name: &str,
    alias: Option<&str>,
) -> Result<SourceData, QueryError> {
    let param = lookup_param(env.params, name).ok_or_else(|| {
        QueryError::Unsupported(format!("table parameter not found: &{}", name))
    })?;
    match param {
        Value::String(table_name) => {
            if let Some(result) = env.temps.get(&table_name.to_lowercase()) {
                return Ok(build_temp_source(result, table_name, alias));
            }
            if let Some(table) = lookup_raw_table(env.db, table_name) {
                let mut source = build_raw_source(table, alias);
                apply_rls_filter(
                    env.db,
                    &mut source,
                    &[table.name.clone(), table.schema_name.clone()],
                );
                return Ok(source);
            }
            Err(QueryError::Unsupported(format!(
                "table parameter &{}: table '{}' is not loaded",
                name, table_name
            )))
        }
        Value::Structure(map) if is_param_table_descriptor(map) => {
            let columns = match map.get(PARAM_TABLE_COLUMNS_KEY) {
                Some(Value::Array(items)) => {
                    let mut columns = Vec::with_capacity(items.len());
                    for item in items {
                        let Value::String(column) = item else {
                            return Err(QueryError::Unsupported(format!(
                                "table parameter &{}: descriptor columns must be strings",
                                name
                            )));
                        };
                        columns.push(column.clone());
                    }
                    columns
                }
                _ => {
                    return Err(QueryError::Unsupported(format!(
                        "table parameter &{}: table descriptor has no columns array",
                        name
                    )))
                }
            };
            let rows = match map.get(PARAM_TABLE_ROWS_KEY) {
                Some(Value::Array(rows)) => rows.as_slice(),
                _ => {
                    return Err(QueryError::Unsupported(format!(
                        "table parameter &{}: table descriptor has no rows array",
                        name
                    )))
                }
            };
            build_param_rows_source(name, alias, rows, Some(&columns))
        }
        Value::Array(rows) => build_param_rows_source(name, alias, rows, None),
        other => Err(QueryError::Unsupported(format!(
            "table parameter &{}: expected an array of row structures or a table name, got {}",
            name, other
        ))),
    }
}

/// Marker keys of the table-parameter descriptor produced by the BSL runtime
/// (`lang/interp.rs::query_param_table_descriptor`). The descriptor keeps the
/// declared columns of a `ТаблицаЗначений` even when it has zero rows, so
/// `&Таблица.Поле` resolves against an empty table without inventing a row.
const PARAM_TABLE_MARKER_KEY: &str = "\u{1}1c_query_table";
const PARAM_TABLE_COLUMNS_KEY: &str = "\u{1}1c_query_columns";
const PARAM_TABLE_ROWS_KEY: &str = "\u{1}1c_query_rows";

fn is_param_table_descriptor(map: &BTreeMap<String, Value>) -> bool {
    matches!(map.get(PARAM_TABLE_MARKER_KEY), Some(Value::Bool(true)))
}

/// Builds a table source from parameter rows (structures or maps). Declared
/// columns (when present, from a `ТаблицаЗначений` descriptor) seed the schema
/// so an empty table still has a known field list; row keys are added on top.
fn build_param_rows_source(
    name: &str,
    alias: Option<&str>,
    rows: &[Value],
    declared_columns: Option<&[String]>,
) -> Result<SourceData, QueryError> {
    let mut columns: Vec<String> = Vec::new();
    if let Some(declared) = declared_columns {
        for column in declared {
            push_unique(&mut columns, column);
        }
    }
    for row in rows {
        match row {
            Value::Structure(map) => {
                for k in map.keys() {
                    push_unique(&mut columns, k);
                }
            }
            Value::Map(pairs) => {
                for (k, _) in pairs {
                    if let Value::String(s) = k {
                        push_unique(&mut columns, s);
                    }
                }
            }
            _ => {
                return Err(QueryError::Unsupported(format!(
                    "table parameter &{}: rows must be structures or maps",
                    name
                )))
            }
        }
    }
    let ns_names: Vec<String> = alias
        .map(|a| vec![a.to_lowercase()])
        .unwrap_or_default();
    let mut schema = SourceSchema::default();
    for c in &columns {
        schema.add_bare_name(c);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &columns);
    }
    let mut source = SourceData {
        schema,
        columns: columns.clone(),
        rows: Vec::with_capacity(rows.len()),
    };
    for row in rows {
        let mut fields: Vec<(String, Value)> = Vec::with_capacity(columns.len());
        match row {
            Value::Structure(map) => {
                for c in &columns {
                    let value = map
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(c))
                        .map(|(_, v)| v.clone())
                        .unwrap_or(Value::Undefined);
                    fields.push((c.clone(), value));
                }
            }
            Value::Map(pairs) => {
                for c in &columns {
                    let value = pairs
                        .iter()
                        .find_map(|(k, v)| match k {
                            Value::String(s) if s.eq_ignore_ascii_case(c) => Some(v.clone()),
                            _ => None,
                        })
                        .unwrap_or(Value::Undefined);
                    fields.push((c.clone(), value));
                }
            }
            _ => unreachable!(),
        }
        build_normal_row(&mut source, fields, &ns_names);
    }
    Ok(source)
}

fn build_temp_source(result: &QueryResult, table_name: &str, alias: Option<&str>) -> SourceData {
    let mut ns_names = vec![table_name.to_lowercase()];
    if let Some(a) = alias {
        let lower = a.to_lowercase();
        if !ns_names.contains(&lower) {
            ns_names.push(lower);
        }
    }
    let mut schema = SourceSchema::default();
    for c in &result.columns {
        schema.add_bare_name(c);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &result.columns);
    }
    let mut source = SourceData {
        schema,
        columns: result.columns.clone(),
        rows: Vec::with_capacity(result.rows.len()),
    };
    for values in &result.rows {
        let fields: Vec<(String, Value)> = result
            .columns
            .iter()
            .cloned()
            .zip(values.iter().cloned())
            .collect();
        build_normal_row(&mut source, fields, &ns_names);
    }
    source
}

fn build_subquery_source(result: QueryResult, alias: Option<&str>) -> SourceData {
    let QueryResult { columns, rows } = result;
    let mut schema = SourceSchema::default();
    for c in &columns {
        schema.add_bare_name(c);
    }
    let mut ns_names = Vec::new();
    if let Some(a) = alias {
        let lower = a.to_lowercase();
        if !ns_names.contains(&lower) {
            ns_names.push(lower);
        }
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &columns);
    }
    let mut source = SourceData {
        schema,
        columns: columns.clone(),
        rows: Vec::new(),
    };
    for values in rows {
        let fields: Vec<(String, Value)> = columns
            .iter()
            .cloned()
            .zip(values.into_iter())
            .collect();
        build_normal_row(&mut source, fields, &ns_names);
    }
    source
}

/// Explicit prefix for raw table sources: `raw.Reference53`,
/// `сырые.Document56_VT57`.
fn is_raw_prefix(name: &str) -> bool {
    name.eq_ignore_ascii_case("raw")
        || name.eq_ignore_ascii_case("сырые")
        || name.eq_ignore_ascii_case("сырая")
}

/// Looks up a raw table by exact name (like [`Db::raw_table`]) and then
/// case-insensitively over all stored table names.
fn lookup_raw_table<'a>(db: &'a Db, name: &str) -> Option<&'a RawTable> {
    if let Some(table) = db.raw_table(name) {
        return Some(table);
    }
    db.raw_tables()
        .iter()
        .find(|(_, table)| table.name.eq_ignore_ascii_case(name))
        .map(|(_, table)| table)
}

/// Resolves a source path to a raw table:
/// `<Table>`, `raw.<Table>`, `сырые.<Table>`, `<Owner>.<VT>` -> `<Owner>_<VT>`,
/// `raw.<Owner>.<VT>` -> `<Owner>_<VT>`.
fn resolve_raw_table<'a>(db: &'a Db, path: &[String]) -> Option<&'a RawTable> {
    if path.is_empty() {
        return None;
    }
    if is_raw_prefix(&path[0]) {
        if path.len() < 2 {
            return None;
        }
        let name = path[1..].join("_");
        return lookup_raw_table(db, &name);
    }
    if path.len() == 1 {
        return lookup_raw_table(db, &path[0]);
    }
    if path.len() == 2 {
        return lookup_raw_table(db, &format!("{}_{}", path[0], path[1]));
    }
    None
}

/// Converts a raw table cell into a query value.
///
/// * `Null` -> `Value::Null`, so `ЕСТЬ NULL` / `IS NULL` work as expected;
/// * scalars (`Bool`, `Number`, `String`, `Date`) map directly;
/// * `Guid` and `Bytes` become lowercase hex strings (`hex_bytes`);
/// * `Ref { table, id }` becomes `Value::Ref(Ref::new(table, hex(id)))`; an
///   empty id (raw zero reference) becomes `Value::Undefined`;
/// * `List` (composite multi-type or generic reference fields): a single
///   non-null item is unwrapped; `[tag, GUID|bytes]` (a generic reference
///   without a target table) becomes `Value::Ref(Ref::new("", hex(id)))`;
///   otherwise the non-null items are joined with `", "` into a string.
fn raw_value_to_value(raw: &RawValue) -> Value {
    raw_value_to_value_with(raw, None)
}

/// Converts a raw cell using the configuration's object-table mappings so a
/// reference hint like `Reference36` becomes the metadata name `Сотрудники`
/// (a 1C query exposes references as `Справочник.Сотрудники`, not the
/// physical table name).
fn raw_value_to_value_named(db: &Db, raw: &RawValue) -> Value {
    raw_value_to_value_with(raw, Some(db))
}

/// Maps a physical raw table name (`Reference36`, `_Acc49`, ...) used in a
/// reference value hint to the configuration object name when known.
fn ref_object_name(db: &Db, raw_table: &str) -> String {
    let want = raw_table.trim_start_matches('_');
    if want.is_empty() {
        return String::new();
    }
    if let Some(mapping) = db
        .config
        .object_tables
        .iter()
        .find(|m| m.table.trim_start_matches('_').eq_ignore_ascii_case(want))
    {
        return mapping.object.clone();
    }
    raw_table.to_string()
}

fn raw_value_to_value_with(raw: &RawValue, db: Option<&Db>) -> Value {
    match raw {
        RawValue::Null => Value::Null,
        RawValue::Bool(b) => Value::Bool(*b),
        RawValue::Number(n) => Value::Number(*n),
        RawValue::String(s) => Value::String(s.to_string()),
        RawValue::Date(s) => Value::Date(s.to_string()),
        RawValue::Guid(g) => Value::String(hex_bytes(g)),
        RawValue::Bytes(b) => Value::String(hex_bytes(b)),
        RawValue::Ref(r) => {
            if r.id.is_empty() {
                Value::Undefined
            } else {
                let name = db
                    .map(|d| ref_object_name(d, &r.table))
                    .unwrap_or_else(|| r.table.to_string());
                Value::Ref(Ref::new(&name, &hex_bytes(&r.id)))
            }
        }
        RawValue::List(items) => raw_list_to_value(items, db),
    }
}

fn raw_list_to_value(items: &[RawValue], db: Option<&Db>) -> Value {
    let present: Vec<&RawValue> = items
        .iter()
        .filter(|item| !matches!(item, RawValue::Null))
        .collect();
    match present.as_slice() {
        [] => Value::Null,
        [one] => raw_value_to_value_with(one, db),
        [RawValue::Number(_), RawValue::Guid(g)] => Value::Ref(Ref::new("", &hex_bytes(g))),
        [RawValue::Number(_), RawValue::Bytes(b)] if !b.is_empty() => {
            Value::Ref(Ref::new("", &hex_bytes(b)))
        }
        many => Value::String(
            many.iter()
                .map(|item| item.to_string())
                .collect::<Vec<_>>()
                .join(", "),
        ),
    }
}

/// Builds a query source from a raw `.dt` table. Field names are the schema
/// field names (`RawTable::fields`); leading sub-table prefix values (parent
/// reference and service columns of `VT*` tables) are exposed as extra
/// columns `_Prefix1`, `_Prefix2`, ... when present. Fields are addressable
/// bare, via the table name, its schema name or the query alias.
fn build_raw_source(table: &RawTable, alias: Option<&str>) -> SourceData {
    let mut field_names = table.fields.clone();
    let max_prefix = table.prefixes.iter().map(Vec::len).max().unwrap_or(0);
    let mut prefix_cols: Vec<String> = Vec::new();
    for index in 0..max_prefix {
        let mut name = format!("_Prefix{}", index + 1);
        while field_names
            .iter()
            .any(|f| f.eq_ignore_ascii_case(&name))
        {
            name.push('_');
        }
        prefix_cols.push(name.clone());
        field_names.push(name);
    }
    let mut ns_names: Vec<String> = Vec::new();
    let push_ns = |name: &str, out: &mut Vec<String>| {
        let lower = name.to_lowercase();
        if !lower.is_empty() && !out.contains(&lower) {
            out.push(lower);
        }
    };
    push_ns(&table.name, &mut ns_names);
    if table.schema_name != table.name {
        push_ns(&table.schema_name, &mut ns_names);
    }
    if !table.owner.is_empty() {
        push_ns(&format!("{}.{}", table.owner, table.schema_name), &mut ns_names);
    }
    if let Some(alias) = alias {
        push_ns(alias, &mut ns_names);
    }

    let mut schema = SourceSchema::default();
    for n in &field_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &field_names);
    }
    let mut source = SourceData {
        schema,
        columns: field_names.clone(),
        rows: Vec::with_capacity(table.rows.len()),
    };
    for (row_index, row) in table.rows.iter().enumerate() {
        let mut fields: Vec<(String, Value)> =
            Vec::with_capacity(field_names.len());
        for (col_index, field_name) in table.fields.iter().enumerate() {
            let value = row
                .get(col_index)
                .map(raw_value_to_value)
                .unwrap_or(Value::Null);
            fields.push((field_name.clone(), value));
        }
        for (p_index, p_name) in prefix_cols.iter().enumerate() {
            let value = table
                .prefix(row_index)
                .get(p_index)
                .map(raw_value_to_value)
                .unwrap_or(Value::Null);
            fields.push((p_name.clone(), value));
        }
        let map = field_map(&fields);
        let mut namespaces = BTreeMap::new();
        for ns in &ns_names {
            namespaces.insert(ns.clone(), map.clone());
        }
        source.rows.push(RowData {
            bare: map,
            namespaces,
        });
    }
    source
}

// ---- Metadata object -> raw table mapping sources -------------------------

/// Recognizes a 1C query object-kind prefix (`Справочник`/`Catalog`,
/// `РегистрБухгалтерии`/`AccountingRegister`, ...).
/// Splits a reference object name into an explicit metadata kind prefix
/// (`Перечисление.ВидыТуров`) and the bare object name.
fn ref_object_parts(object: &str) -> (Option<ObjectKind>, &str) {
    if let Some((prefix, rest)) = object.split_once('.') {
        if let Some(kind) = kind_prefix_kind(prefix) {
            return (Some(kind), rest);
        }
    }
    (None, object)
}

fn kind_prefix_kind(name: &str) -> Option<ObjectKind> {
    match name.to_lowercase().as_str() {
        "справочник" | "справочникссылка" | "catalog" | "catalogref" => {
            Some(ObjectKind::Catalog)
        }
        "документ" | "документссылка" | "document" | "documentref" => {
            Some(ObjectKind::Document)
        }
        "журналдокументов" | "журналдокументовссылка" | "documentjournal" => {
            Some(ObjectKind::DocumentJournal)
        }
        "бизнеспроцесс" | "бизнеспроцессссылка" | "businessprocess" => {
            Some(ObjectKind::BusinessProcess)
        }
        "задача" | "задачассылка" | "task" => Some(ObjectKind::Task),
        "перечисление" | "перечислениессылка" | "enumeration" | "enum" => {
            Some(ObjectKind::Enumeration)
        }
        "регистрнакопления" | "accumulationregister" => Some(ObjectKind::AccumulationRegister),
        "регистрсведений" | "информационныйрегистр" | "informationregister" => {
            Some(ObjectKind::InformationRegister)
        }
        "константа" | "constant" => Some(ObjectKind::Constant),
        "плансчетов" | "плансчетовссылка" | "chartofaccounts" => {
            Some(ObjectKind::ChartOfAccounts)
        }
        "планвидовхарактеристик" | "планвидовхарактеристикссылка" | "chartofcharacteristictypes" => {
            Some(ObjectKind::ChartOfCharacteristicTypes)
        }
        "планвидоврасчета" | "планвидоврасчетассылка" | "chartofcalculationtypes" => {
            Some(ObjectKind::ChartOfCalculationTypes)
        }
        "регистрбухгалтерии" | "accountingregister" => Some(ObjectKind::AccountingRegister),
        "регистррасчета" | "calculationregister" => Some(ObjectKind::CalculationRegister),
        "планобмена" | "планобменассылка" | "exchangeplan" => Some(ObjectKind::ExchangePlan),
        "критерийотбора" | "filtercriterion" => Some(ObjectKind::FilterCriterion),
        "последовательность" | "sequence" => Some(ObjectKind::Sequence),
        "внешнийисточник" | "externaldatasource" => Some(ObjectKind::ExternalDataSource),
        "отчет" | "report" => Some(ObjectKind::Report),
        "обработка" | "dataprocessor" => Some(ObjectKind::DataProcessor),
        _ => None,
    }
}

/// Canonical Russian and English query prefixes of a metadata kind.
fn kind_query_prefixes(kind: &ObjectKind) -> (&'static str, &'static str) {
    match kind {
        ObjectKind::Catalog => ("Справочник", "Catalog"),
        ObjectKind::Document => ("Документ", "Document"),
        ObjectKind::DocumentJournal => ("ЖурналДокументов", "DocumentJournal"),
        ObjectKind::BusinessProcess => ("БизнесПроцесс", "BusinessProcess"),
        ObjectKind::Task => ("Задача", "Task"),
        ObjectKind::Enumeration => ("Перечисление", "Enumeration"),
        ObjectKind::AccumulationRegister => ("РегистрНакопления", "AccumulationRegister"),
        ObjectKind::InformationRegister => ("РегистрСведений", "InformationRegister"),
        ObjectKind::Report => ("Отчет", "Report"),
        ObjectKind::DataProcessor => ("Обработка", "DataProcessor"),
        ObjectKind::Constant => ("Константа", "Constant"),
        ObjectKind::ChartOfAccounts => ("ПланСчетов", "ChartOfAccounts"),
        ObjectKind::ChartOfCharacteristicTypes => {
            ("ПланВидовХарактеристик", "ChartOfCharacteristicTypes")
        }
        ObjectKind::ChartOfCalculationTypes => ("ПланВидовРасчета", "ChartOfCalculationTypes"),
        ObjectKind::AccountingRegister => ("РегистрБухгалтерии", "AccountingRegister"),
        ObjectKind::CalculationRegister => ("РегистрРасчета", "CalculationRegister"),
        ObjectKind::ExchangePlan => ("ПланОбмена", "ExchangePlan"),
        ObjectKind::FilterCriterion => ("КритерийОтбора", "FilterCriterion"),
        ObjectKind::Sequence => ("Последовательность", "Sequence"),
        ObjectKind::ExternalDataSource => ("ВнешнийИсточник", "ExternalDataSource"),
    }
}

/// Full namespaces of an object or virtual table in the 1C style:
/// `Справочник.X`/`Catalog.X` (plus the exact prefix the query used).
fn kind_qualified_namespaces(
    kind: &ObjectKind,
    object_name: &str,
    actual_prefix: Option<&str>,
) -> Vec<String> {
    let lower = object_name.to_lowercase();
    let mut out = Vec::new();
    let (ru, en) = kind_query_prefixes(kind);
    for prefix in [actual_prefix.unwrap_or(""), ru, en] {
        if prefix.is_empty() {
            continue;
        }
        let ns = format!("{}.{}", prefix.to_lowercase(), lower);
        if !out.contains(&ns) {
            out.push(ns);
        }
    }
    out
}

fn virtual_qualified_namespaces(
    kind: &ObjectKind,
    object_name: &str,
    actual_prefix: Option<&str>,
    virtual_ru: &str,
    virtual_en: &str,
) -> Vec<String> {
    let lower = object_name.to_lowercase();
    let (ru_p, en_p) = kind_query_prefixes(kind);
    let vru = virtual_ru.to_lowercase();
    let ven = virtual_en.to_lowercase();
    let mut out = Vec::new();
    for prefix in [actual_prefix.unwrap_or(""), ru_p, en_p] {
        if prefix.is_empty() {
            continue;
        }
        for v in [&vru, &ven] {
            out.push(format!("{}.{}.{}", prefix.to_lowercase(), lower, v));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Adds a namespace (`Справочник.X`, alias, `X.Товары`, ...) covering all
/// fields of `source` (for typed sources, whose namespaces were built before
/// the caller knew the prefix used in the query).
fn add_source_namespace(source: &mut SourceData, ns: &str) {
    let lower = ns.to_lowercase();
    if lower.is_empty() {
        return;
    }
    let columns = source.columns.clone();
    source.schema.add_ns_names(&lower, &columns);
    for row in &mut source.rows {
        row.namespaces.insert(lower.clone(), row.bare.clone());
    }
}

fn push_ns_name(name: &str, out: &mut Vec<String>) {
    let lower = name.to_lowercase();
    if !lower.is_empty() && !out.contains(&lower) {
        out.push(lower);
    }
}

fn add_plan_translation(
    translations: &mut Vec<(String, String)>,
    field: &Option<String>,
    canonical: &str,
) {
    if let Some(field) = field {
        translations.push((field.clone(), canonical.to_string()));
    }
}

/// Computes raw-field -> metadata-column translation and the ordered column
/// list for a mapped table. Standard field translations come first, then
/// attribute mappings; raw fields without a mapping keep their raw name.
fn mapped_plan(
    raw_fields: &[String],
    translations: &[(String, String)],
) -> (HashMap<String, String>, Vec<String>) {
    let mut translate: HashMap<String, String> = HashMap::new();
    for (raw, canonical) in translations {
        translate
            .entry(raw.to_lowercase())
            .or_insert_with(|| canonical.clone());
    }
    let mut columns: Vec<String> = Vec::new();
    if raw_fields.is_empty() {
        for (_, canonical) in translations {
            push_unique(&mut columns, canonical);
        }
    } else {
        for field in raw_fields {
            let canonical = translate
                .get(&field.to_lowercase())
                .cloned()
                .unwrap_or_else(|| field.clone());
            push_unique(&mut columns, &canonical);
        }
    }
    (translate, columns)
}

/// Adds schema/row aliases (e.g. `Recorder` -> `Регистратор`) without making
/// them separate output columns.
fn apply_field_aliases(source: &mut SourceData, aliases: &[(&str, &str)]) {
    for (alias, canonical) in aliases {
        let alias_lower = alias.to_lowercase();
        let canon_lower = canonical.to_lowercase();
        source
            .schema
            .bare
            .entry(alias_lower.clone())
            .or_insert_with(|| canonical.to_string());
        for fields in source.schema.namespaces.values_mut() {
            fields
                .entry(alias_lower.clone())
                .or_insert_with(|| canonical.to_string());
        }
        for row in &mut source.rows {
            if let Some(value) = row.bare.get(&canon_lower).cloned() {
                row.bare.entry(alias_lower.clone()).or_insert(value);
            }
            for fields in row.namespaces.values_mut() {
                if let Some(value) = fields.get(&canon_lower).cloned() {
                    fields.entry(alias_lower.clone()).or_insert(value);
                }
            }
        }
    }
}

/// Index of raw document id (hex) -> typed document reference. Used to turn
/// register `Регистратор` cells decoded from 1CD as bare GUID strings (or raw
/// table hints) into the same document reference a 1C query returns.
fn build_registrar_ref_index(db: &Db) -> HashMap<String, Value> {
    let mut out = HashMap::new();
    for m in &db.config.object_tables {
        if m.kind != ObjectKind::Document {
            continue;
        }
        let (Some(id_field), Some(number_field)) =
            (m.id_field.as_deref(), m.number_field.as_deref())
        else {
            continue;
        };
        let Some(table) = lookup_raw_table(db, &m.table) else {
            continue;
        };
        for ri in 0..table.rows.len() {
            let Some(id_raw) = row_raw_value(table, ri, id_field) else {
                continue;
            };
            let Some(id_hex) = raw_ref_hex_key(&id_raw) else {
                continue;
            };
            let Some(num_raw) = row_raw_value(table, ri, number_field) else {
                continue;
            };
            let key = match raw_value_to_value(&num_raw) {
                Value::Number(n) if n.fract() == 0.0 && n.abs() < 1e15 => {
                    format!("{}", n as i64)
                }
                Value::Number(n) => format!("{}", n),
                Value::String(s) => s,
                _ => continue,
            };
            out.entry(id_hex.to_lowercase())
                .or_insert_with(|| Value::Ref(Ref::new(&m.object, &key)));
        }
    }
    out
}

fn resolve_registrar_value(value: Value, index: &HashMap<String, Value>) -> Value {
    let key = match &value {
        Value::String(s)
            if s.len() == 32 && s.chars().all(|c| c.is_ascii_hexdigit()) =>
        {
            s.to_lowercase()
        }
        Value::Ref(r)
            if r.key.len() == 32 && r.key.chars().all(|c| c.is_ascii_hexdigit()) =>
        {
            r.key.to_lowercase()
        }
        _ => return value,
    };
    index.get(&key).cloned().unwrap_or(value)
}

/// Builds a query source for a metadata object from its raw table mapping:
/// raw columns are exposed under metadata names (`Code` -> `Код`,
/// `Description` -> `Наименование`, `Period` -> `Период`, `Recorder` ->
/// `Регистратор`, `Fld123` -> attribute name, ...). Unmapped raw fields keep
/// their raw names. A mapped table missing from `RawTableStore` (an empty
/// table in a dump) still yields a zero-row source with the mapped columns.
fn build_mapped_source(
    db: &Db,
    mapping: &ObjectTableMapping,
    alias: Option<&str>,
    extra_ns: &[String],
) -> SourceData {
    let table = lookup_raw_table(db, &mapping.table);
    let raw_fields: Vec<String> = table.map(|t| t.fields.clone()).unwrap_or_default();
    let mut translations: Vec<(String, String)> = Vec::new();
    add_plan_translation(&mut translations, &mapping.id_field, "Ссылка");
    add_plan_translation(&mut translations, &mapping.code_field, "Код");
    add_plan_translation(&mut translations, &mapping.description_field, "Наименование");
    add_plan_translation(&mut translations, &mapping.marked_field, "ПометкаУдаления");
    add_plan_translation(&mut translations, &mapping.number_field, "Номер");
    add_plan_translation(&mut translations, &mapping.date_field, "Дата");
    add_plan_translation(&mut translations, &mapping.posted_field, "Проведен");
    add_plan_translation(&mut translations, &mapping.period_field, "Период");
    add_plan_translation(&mut translations, &mapping.recorder_field, "Регистратор");
    add_plan_translation(&mut translations, &mapping.active_field, "Активность");
    for (attr, field) in &mapping.fields {
        translations.push((field.clone(), attr.clone()));
    }
    // Standard 1C field names for mapped registers: raw CD1/.dt schema names
    // (`LineNo`, `AccountDt`, `CalcKind`, ...) are exposed under the names the
    // 1C query language uses (`НомерСтроки`, `СчетДт`, `ВидРасчета`, ...).
    // The raw names stay addressable as aliases for backwards compatibility.
    let mut standard: Vec<(String, String)> = vec![("LineNo".into(), "НомерСтроки".into())];
    match mapping.kind {
        ObjectKind::AccountingRegister => {
            standard.push(("AccountDt".into(), "СчетДт".into()));
            standard.push(("AccountCt".into(), "СчетКт".into()));
            for i in 1..=6 {
                standard.push((format!("ValueDt{}", i), format!("СубконтоДт{}", i)));
                standard.push((format!("ValueCt{}", i), format!("СубконтоКт{}", i)));
            }
        }
        ObjectKind::CalculationRegister => {
            for (raw, canon) in [
                ("CalcKind", "ВидРасчета"),
                ("ActionPeriod", "ПериодДействия"),
                ("APDateFrom", "ПериодДействияНачало"),
                ("APDateTill", "ПериодДействияКонец"),
                ("BPDateFrom", "БазовыйПериодНачало"),
                ("BPDateTill", "БазовыйПериодКонец"),
                ("Storno", "Сторно"),
            ] {
                standard.push((raw.into(), canon.into()));
            }
        }
        _ => {}
    }
    let mut aliases: Vec<(String, String)> = vec![
        ("Recorder".into(), "Регистратор".into()),
        ("Registrar".into(), "Регистратор".into()),
        ("Active".into(), "Активность".into()),
    ];
    for (raw, canon) in &standard {
        if raw_fields.is_empty()
            || raw_fields
                .iter()
                .any(|f| f.eq_ignore_ascii_case(raw))
        {
            translations.push((raw.clone(), canon.clone()));
            aliases.push((raw.clone(), canon.clone()));
        }
    }
    let (translate, mut columns) = mapped_plan(&raw_fields, &translations);
    let max_prefix = table.map(|t| t.prefixes.iter().map(Vec::len).max().unwrap_or(0)).unwrap_or(0);
    let registrar_index = if matches!(
        mapping.kind,
        ObjectKind::AccumulationRegister
            | ObjectKind::AccountingRegister
            | ObjectKind::CalculationRegister
            | ObjectKind::InformationRegister
    ) {
        Some(build_registrar_ref_index(db))
    } else {
        None
    };
    let mut prefix_cols: Vec<String> = Vec::new();
    for index in 0..max_prefix {
        let mut name = format!("_Prefix{}", index + 1);
        while columns.iter().any(|f| f.eq_ignore_ascii_case(&name)) {
            name.push('_');
        }
        prefix_cols.push(name.clone());
        columns.push(name);
    }
    let mut ns_names: Vec<String> = Vec::new();
    push_ns_name(&mapping.object, &mut ns_names);
    if let Some(table) = table {
        push_ns_name(&table.name, &mut ns_names);
        if table.schema_name != table.name {
            push_ns_name(&table.schema_name, &mut ns_names);
        }
        if !table.owner.is_empty() {
            push_ns_name(&format!("{}.{}", table.owner, table.schema_name), &mut ns_names);
        }
    }
    for ns in extra_ns {
        push_ns_name(ns, &mut ns_names);
    }
    if let Some(alias) = alias {
        push_ns_name(alias, &mut ns_names);
    }
    let mut schema = SourceSchema::default();
    for name in &columns {
        schema.add_bare_name(name);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &columns);
    }
    let mut source = SourceData {
        schema,
        columns: columns.clone(),
        rows: Vec::new(),
    };
    if let Some(table) = table {
        source.rows.reserve(table.rows.len());
        for (row_index, row) in table.rows.iter().enumerate() {
            let mut fields: Vec<(String, Value)> = Vec::new();
            for (i, fname) in table.fields.iter().enumerate() {
                let canonical = translate
                    .get(&fname.to_lowercase())
                    .cloned()
                    .unwrap_or_else(|| fname.clone());
                let mut value = if mapping.kind == ObjectKind::AccountingRegister {
                    if let Some(kind_field) = subconto_kind_field_for(table, fname) {
                        let value_raw = row.get(i).cloned().unwrap_or(RawValue::Null);
                        let kind_raw = row_raw_value(table, row_index, &kind_field);
                        subconto_value_from_raw(db, &value_raw, kind_raw.as_ref())
                    } else {
                        row.get(i)
                            .map(|v| raw_value_to_value_named(db, v))
                            .unwrap_or(Value::Null)
                    }
                } else {
                    row.get(i)
                        .map(|v| raw_value_to_value_named(db, v))
                        .unwrap_or(Value::Null)
                };
                if canonical.eq_ignore_ascii_case("Регистратор")
                    || canonical.eq_ignore_ascii_case("Recorder")
                    || canonical.eq_ignore_ascii_case("Registrar")
                {
                    if let Some(index) = &registrar_index {
                        value = resolve_registrar_value(value, index);
                    }
                }
                push_field(&mut fields, &canonical, value);
            }
            for (pi, pname) in prefix_cols.iter().enumerate() {
                let value = table
                    .prefix(row_index)
                    .get(pi)
                    .map(|v| raw_value_to_value_named(db, v))
                    .unwrap_or(Value::Null);
                push_field(&mut fields, pname, value);
            }
            build_normal_row(&mut source, fields, &ns_names);
        }
    }
    let alias_refs: Vec<(&str, &str)> = aliases
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    apply_field_aliases(&mut source, &alias_refs);
    source
}

/// Builds a query source for a tabular section from its mapped raw sub-table
/// (`Document56_VT57`): section attributes use metadata names, `LineNo*`
/// becomes `НомерСтроки`, and the owner reference prefix becomes `Ссылка`.
fn build_mapped_tabular_source(
    db: &Db,
    mapping: &ObjectTableMapping,
    tm: &TabularTableMapping,
    alias: Option<&str>,
    extra_ns: &[String],
) -> SourceData {
    let table = lookup_raw_table(db, &tm.table);
    let raw_fields: Vec<String> = table.map(|t| t.fields.clone()).unwrap_or_default();
    let mut translations: Vec<(String, String)> = Vec::new();
    add_plan_translation(&mut translations, &tm.line_no_field, "НомерСтроки");
    add_plan_translation(&mut translations, &tm.parent_field, "Ссылка");
    for (attr, field) in &tm.fields {
        translations.push((field.clone(), attr.clone()));
    }
    let (translate, mut columns) = mapped_plan(&raw_fields, &translations);
    let have_parent_column = columns.iter().any(|c| c.eq_ignore_ascii_case("Ссылка"));
    let max_prefix = table.map(|t| t.prefixes.iter().map(Vec::len).max().unwrap_or(0)).unwrap_or(0);
    let prefix_parent = !have_parent_column && max_prefix > 0;
    if prefix_parent {
        let mut name = "Ссылка".to_string();
        while columns.iter().any(|f| f.eq_ignore_ascii_case(&name)) {
            name.push('_');
        }
        columns.push(name);
    }
    let mut prefix_cols: Vec<String> = Vec::new();
    let first_extra_prefix = if prefix_parent { 1 } else { 0 };
    for index in first_extra_prefix..max_prefix {
        let mut name = format!("_Prefix{}", index + 1);
        while columns.iter().any(|f| f.eq_ignore_ascii_case(&name)) {
            name.push('_');
        }
        prefix_cols.push(name.clone());
        columns.push(name);
    }
    let mut ns_names: Vec<String> = Vec::new();
    push_ns_name(&tm.section, &mut ns_names);
    push_ns_name(&format!("{}.{}", mapping.object, tm.section), &mut ns_names);
    push_ns_name(&mapping.object, &mut ns_names);
    if let Some(table) = table {
        push_ns_name(&table.name, &mut ns_names);
        if table.schema_name != table.name {
            push_ns_name(&table.schema_name, &mut ns_names);
        }
    }
    for ns in extra_ns {
        push_ns_name(ns, &mut ns_names);
    }
    if let Some(alias) = alias {
        push_ns_name(alias, &mut ns_names);
    }
    let mut schema = SourceSchema::default();
    for name in &columns {
        schema.add_bare_name(name);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &columns);
    }
    let mut source = SourceData {
        schema,
        columns,
        rows: Vec::new(),
    };
    if let Some(table) = table {
        source.rows.reserve(table.rows.len());
        for (row_index, row) in table.rows.iter().enumerate() {
            let mut fields: Vec<(String, Value)> = Vec::new();
            for (i, fname) in table.fields.iter().enumerate() {
                let canonical = translate
                    .get(&fname.to_lowercase())
                    .cloned()
                    .unwrap_or_else(|| fname.clone());
                let value = row
                    .get(i)
                    .map(|v| raw_value_to_value_named(db, v))
                    .unwrap_or(Value::Null);
                push_field(&mut fields, &canonical, value);
            }
            let prefix = table.prefix(row_index);
            if prefix_parent {
                let value = prefix
                    .first()
                    .map(|v| raw_value_to_value_named(db, v))
                    .unwrap_or(Value::Null);
                push_field(&mut fields, "Ссылка", value);
            }
            for (pi, pname) in prefix_cols.iter().enumerate() {
                let value = prefix
                    .get(first_extra_prefix + pi)
                    .map(|v| raw_value_to_value_named(db, v))
                    .unwrap_or(Value::Null);
                push_field(&mut fields, pname, value);
            }
            build_normal_row(&mut source, fields, &ns_names);
        }
    }
    apply_field_aliases(&mut source, &[("LineNo", "НомерСтроки"), ("Owner", "Ссылка")]);
    source
}

/// Raw table cell as a date key (display date or string), if it is a date.
fn raw_date_key(value: &RawValue) -> Option<i64> {
    match value {
        RawValue::Date(s) | RawValue::String(s) => parse_date_key(s),
        _ => None,
    }
}

fn raw_number(value: &RawValue) -> f64 {
    match value {
        RawValue::Number(n) => *n,
        RawValue::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        RawValue::String(s) => s.trim().replace(',', ".").parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

fn raw_field_is_numeric(table: &RawTable, field: &str) -> bool {
    let Some(index) = table.field_index(field) else {
        return false;
    };
    table
        .field_types
        .get(index)
        .map(|types| types.iter().any(|t| t == "N" || t == "N->"))
        .unwrap_or(false)
}

fn find_raw_field(table: &RawTable, name: &str) -> Option<String> {
    table
        .fields
        .iter()
        .find(|f| f.eq_ignore_ascii_case(name))
        .cloned()
}

fn normalize_nullish(value: Value) -> Value {
    match value {
        Value::Undefined | Value::Null => Value::Null,
        other => other,
    }
}

fn row_raw_value(table: &RawTable, row: usize, field: &str) -> Option<RawValue> {
    let col = table.field_index(field)?;
    table.rows.get(row)?.get(col).cloned()
}

fn row_value_normalized(db: &Db, table: &RawTable, row: usize, field: &str) -> Value {
    row_raw_value(table, row, field)
        .map(|v| normalize_nullish(raw_value_to_value_named(db, &v)))
        .unwrap_or(Value::Null)
}

// ---- Accounting register virtual tables ----------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccountingVirtualKind {
    Balances,
    Turnovers,
    BalancesAndTurnovers,
    TurnoversDtCt,
    MovementsWithSubconto,
}

fn accounting_virtual_kind(name: &str) -> Option<AccountingVirtualKind> {
    match name.to_lowercase().as_str() {
        "остатки" | "balances" => Some(AccountingVirtualKind::Balances),
        "обороты" | "turnovers" => Some(AccountingVirtualKind::Turnovers),
        "остаткииобороты" | "balancesandturnovers" | "balanceandturnovers" => {
            Some(AccountingVirtualKind::BalancesAndTurnovers)
        }
        "оборотыдткт" | "turnoverdtct" | "turnoversdtct" => {
            Some(AccountingVirtualKind::TurnoversDtCt)
        }
        "движенияссубконто" | "motionswithsubconto" | "movementswithsubconto" => {
            Some(AccountingVirtualKind::MovementsWithSubconto)
        }
        _ => None,
    }
}

fn expr_is_auto_periodicity(expr: &Expr) -> bool {
    match expr {
        Expr::Field(path) if path.len() == 1 => matches!(
            path[0].to_lowercase().as_str(),
            "авто" | "auto" | "регистратор" | "recorder"
        ),
        Expr::Str(s) => matches!(
            s.trim().to_lowercase().as_str(),
            "авто" | "auto" | "регистратор" | "recorder"
        ),
        _ => false,
    }
}

/// Trailing omitted arguments (`(, )`) are allowed for 1C virtual tables;
/// any supplied extra argument other than the supported optional
/// periodicity (`Авто`, accepted as a no-op) is an explicit limitation.
fn check_virtual_extra_args(
    args: &[Option<Expr>],
    from: usize,
    what: &str,
    allow_auto_periodicity: bool,
) -> Result<(), QueryError> {
    if allow_auto_periodicity && from == 2 {
        if let Some(Some(expr)) = args.get(2) {
            if !expr_is_auto_periodicity(expr) {
                return Err(QueryError::Unsupported(format!(
                    "{}: turnover periodicity is not supported (only Авто); explicit periodicity needs period grouping",
                    what
                )));
            }
        }
    }
    let skip = if allow_auto_periodicity && from == 2 { 3 } else { from };
    for (index, arg) in args.iter().enumerate().skip(skip) {
        if arg.is_some() {
            return Err(QueryError::Unsupported(format!(
                "{}: argument {} is not supported (modeled restriction)",
                what,
                index + 1
            )));
        }
    }
    Ok(())
}

/// Filters a virtual-table result by its condition argument (the last
/// argument of 1C virtual tables, e.g. `Остатки(, Счет = &Счет)`). The
/// condition expression is validated against the virtual table's own columns.
fn apply_virtual_condition(
    mut source: SourceData,
    condition: Option<&Expr>,
    env: &EvalEnv,
) -> Result<SourceData, QueryError> {
    let Some(condition) = condition else {
        return Ok(source);
    };
    reject_aggregate(Some(condition), "virtual table condition")?;
    validate_expr(condition, &source.schema)?;
    let mut rows = Vec::with_capacity(source.rows.len());
    for row in source.rows.into_iter() {
        if Truth::from_value(&eval_expr(condition, &row, env)?).is_true() {
            rows.push(row);
        }
    }
    source.rows = rows;
    Ok(source)
}

fn subconto_kind_field_for(table: &RawTable, field: &str) -> Option<String> {
    let lower = field.to_ascii_lowercase();
    let (prefix, suffix) = if let Some(rest) = lower.strip_prefix("valuedt") {
        ("KindDt", rest)
    } else if let Some(rest) = lower.strip_prefix("valuect") {
        ("KindCt", rest)
    } else {
        return None;
    };
    if suffix.is_empty() || !suffix.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    find_raw_field(table, &format!("{}{}", prefix, suffix))
}

struct AccountingResource {
    name: String,
    dt_field: String,
    ct_field: String,
}

#[derive(Clone, Debug)]
struct SubcontoField {
    value: Option<String>,
    kind: Option<String>,
}

struct AccountingLayout {
    account_dt: String,
    account_ct: String,
    sub_dt: Vec<SubcontoField>,
    sub_ct: Vec<SubcontoField>,
    resources: Vec<AccountingResource>,
    period_field: Option<String>,
    active_field: Option<String>,
}

/// Non-empty UUID bytes of a raw cell (`Ref`, 16-byte `Bytes`/`Guid` or the
/// matching item of a composite `List`).
fn raw_cell_uuid_bytes(v: &RawValue) -> Option<Vec<u8>> {
    match v {
        RawValue::Ref(r) if !r.id.is_empty() && r.id.iter().any(|&b| b != 0) => {
            Some(r.id.clone())
        }
        RawValue::Bytes(b) if b.len() == 16 && b.iter().any(|&x| x != 0) => Some(b.to_vec()),
        RawValue::Guid(g) if g.len() == 16 && g.iter().any(|&x| x != 0) => Some(g.to_vec()),
        RawValue::List(items) => items.iter().find_map(raw_cell_uuid_bytes),
        _ => None,
    }
}

fn raw_key_text(v: &RawValue) -> Option<String> {
    match v {
        RawValue::String(s) => Some(s.to_string()),
        RawValue::Number(n) => {
            if n.fract() == 0.0 && n.is_finite() && n.abs() < 1e15 {
                Some(format!("{}", *n as i64))
            } else {
                Some(format!("{}", n))
            }
        }
        RawValue::Date(s) => Some(s.to_string()),
        RawValue::Bool(b) => Some(if *b { "Истина" } else { "Ложь" }.to_string()),
        _ => None,
    }
}

fn mapping_by_raw_table<'a>(
    db: &'a Db,
    raw_table: &str,
) -> Option<&'a ObjectTableMapping> {
    let want = raw_table.trim_start_matches('_').to_ascii_lowercase();
    db.config.object_tables.iter().find(|m| {
        m.table.trim_start_matches('_').to_ascii_lowercase() == want
    })
}

fn find_raw_row_by_id(table: &RawTable, id_field: &str, id: &[u8]) -> Option<usize> {
    let want = hex_bytes(id).to_lowercase();
    (0..table.rows.len()).find(|&ri| {
        row_raw_value(table, ri, id_field)
            .and_then(|v| raw_ref_hex_key(&v))
            .map(|key| key.eq_ignore_ascii_case(&want))
            .unwrap_or(false)
    })
}

/// Maps a raw object-table id to the typed reference of `mapping.object`
/// (catalogs/documents key by code/number, other objects by raw id hex).
fn resolve_id_in_mapping(
    db: &Db,
    mapping: &ObjectTableMapping,
    id: &[u8],
) -> Option<Value> {
    let table = lookup_raw_table(db, &mapping.table)?;
    let id_field = mapping.id_field.as_deref().unwrap_or("ID");
    let row_idx = find_raw_row_by_id(table, id_field, id)?;
    let key = match mapping.kind {
        ObjectKind::Catalog => mapping
            .code_field
            .as_deref()
            .and_then(|f| row_raw_value(table, row_idx, f))
            .and_then(|v| raw_key_text(&v))?,
        ObjectKind::Document => mapping
            .number_field
            .as_deref()
            .and_then(|f| row_raw_value(table, row_idx, f))
            .and_then(|v| raw_key_text(&v))?,
        _ => hex_bytes(id),
    };
    Some(Value::Ref(Ref::new(&mapping.object, &key)))
}

/// Description (or code) of the chart-of-characteristic-types row referenced
/// by a subconto `Kind` cell (e.g. `Chrc61` row "Клиенты" / "Туры").
fn raw_kind_description(db: &Db, kind_raw: &RawValue) -> Option<String> {
    let RawValue::Ref(kind_ref) = kind_raw else {
        return None;
    };
    if kind_ref.id.is_empty() || kind_ref.id.iter().all(|&b| b == 0) {
        return None;
    }
    let mapping = mapping_by_raw_table(db, &kind_ref.table)?;
    let table = lookup_raw_table(db, &mapping.table)?;
    let id_field = mapping.id_field.as_deref().unwrap_or("ID");
    let row_idx = find_raw_row_by_id(table, id_field, &kind_ref.id)?;
    let desc = mapping
        .description_field
        .as_deref()
        .and_then(|f| row_raw_value(table, row_idx, f))
        .and_then(|v| raw_key_text(&v));
    if desc.as_deref().map(|s| !s.is_empty()).unwrap_or(false) {
        return desc;
    }
    mapping
        .code_field
        .as_deref()
        .and_then(|f| row_raw_value(table, row_idx, f))
        .and_then(|v| raw_key_text(&v))
}

/// Decodes a composite accounting-register subconto cell pair
/// (`ValueDt1`/`KindDt1`, `ValueCt1`/`KindCt1`, ...): empty cells become SQL
/// `NULL`, otherwise the raw binary id is resolved to the reference in the
/// target object table selected by the `Kind` cell.
fn subconto_value_from_raw(
    db: &Db,
    value_raw: &RawValue,
    kind_raw: Option<&RawValue>,
) -> Value {
    match value_raw {
        RawValue::Null => return Value::Null,
        RawValue::Ref(r) if r.id.is_empty() || r.id.iter().all(|&b| b == 0) => {
            return Value::Null
        }
        RawValue::Bytes(b) if b.is_empty() || b.iter().all(|&x| x == 0) => return Value::Null,
        RawValue::Guid(g) if g.is_empty() || g.iter().all(|&x| x == 0) => return Value::Null,
        RawValue::List(items) => {
            if let Some(item) = items
                .iter()
                .find(|i| !matches!(i, RawValue::Null) && raw_cell_uuid_bytes(i).is_some())
            {
                return subconto_value_from_raw(db, item, kind_raw);
            }
            return Value::Null;
        }
        _ => {}
    }
    let Some(id) = raw_cell_uuid_bytes(value_raw) else {
        return normalize_nullish(raw_value_to_value_named(db, value_raw));
    };
    let kind_name = kind_raw.and_then(|k| raw_kind_description(db, k));
    if let Some(name) = &kind_name {
        if let Some(mapping) = db
            .config
            .object_tables
            .iter()
            .find(|m| m.object.eq_ignore_ascii_case(name))
        {
            if let Some(v) = resolve_id_in_mapping(db, mapping, &id) {
                return v;
            }
        }
    }
    // Fallback: object ids are unique in an infobase; locate the owning
    // mapped object table.
    for mapping in &db.config.object_tables {
        if mapping.id_field.is_none() {
            continue;
        }
        if matches!(
            mapping.kind,
            ObjectKind::AccumulationRegister
                | ObjectKind::InformationRegister
                | ObjectKind::AccountingRegister
                | ObjectKind::CalculationRegister
        ) {
            continue;
        }
        if let Some(v) = resolve_id_in_mapping(db, mapping, &id) {
            return v;
        }
    }
    if let Some(name) = kind_name {
        return Value::Ref(Ref::new(&name, &hex_bytes(&id)));
    }
    normalize_nullish(raw_value_to_value_named(db, value_raw))
}

fn accounting_subconto_value(
    db: &Db,
    table: &RawTable,
    row_index: usize,
    field: &SubcontoField,
) -> Value {
    let Some(value_field) = field.value.as_deref() else {
        return Value::Null;
    };
    let Some(value_raw) = row_raw_value(table, row_index, value_field) else {
        return Value::Null;
    };
    let kind_raw = field
        .kind
        .as_deref()
        .and_then(|f| row_raw_value(table, row_index, f));
    subconto_value_from_raw(db, &value_raw, kind_raw.as_ref())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccountBalanceKind {
    /// `Kind = 0`: active account, balance is shown in the debit column even
    /// when negative (`КонечныйОстатокДт = -N`, `Кт = 0`).
    Active,
    /// `Kind = 1`: passive account, balance is shown in the credit column.
    Passive,
    /// `Kind = 2` (or unknown): active-passive account, balance is split by
    /// sign between debit and credit.
    ActivePassive,
}

fn account_balance_kind(db: &Db, account: &Value) -> AccountBalanceKind {
    let Value::Ref(r) = account else {
        return AccountBalanceKind::ActivePassive;
    };
    let Some(mapping) = db
        .config
        .object_tables
        .iter()
        .find(|m| {
            m.kind == ObjectKind::ChartOfAccounts
                && (m.object.eq_ignore_ascii_case(&r.object)
                    || m.table
                        .trim_start_matches('_')
                        .eq_ignore_ascii_case(r.object.trim_start_matches('_')))
        })
        .or_else(|| {
            db.config
                .object_tables
                .iter()
                .find(|m| m.kind == ObjectKind::ChartOfAccounts)
        })
    else {
        return AccountBalanceKind::ActivePassive;
    };
    let Some(table) = lookup_raw_table(db, &mapping.table) else {
        return AccountBalanceKind::ActivePassive;
    };
    let id_field = mapping.id_field.as_deref().unwrap_or("ID");
    let key = r.key.to_lowercase();
    let row_idx = (0..table.rows.len()).find(|&ri| {
        row_raw_value(table, ri, id_field)
            .and_then(|v| raw_ref_hex_key(&v))
            .map(|h| h.eq_ignore_ascii_case(&key))
            .unwrap_or(false)
    });
    let Some(row_idx) = row_idx else {
        return AccountBalanceKind::ActivePassive;
    };
    let Some(kind_field) =
        find_raw_field(table, "Kind").or_else(|| find_raw_field(table, "ВидБаланса"))
    else {
        return AccountBalanceKind::ActivePassive;
    };
    let kind = row_raw_value(table, row_idx, &kind_field)
        .map(|v| raw_number(&v))
        .unwrap_or(2.0);
    match kind.round() as i64 {
        0 => AccountBalanceKind::Active,
        1 => AccountBalanceKind::Passive,
        _ => AccountBalanceKind::ActivePassive,
    }
}

/// Splits a signed account balance into the debit/credit presentation
/// columns according to the chart-of-accounts balance kind.
fn split_account_balance(net: f64, kind: AccountBalanceKind) -> (f64, f64) {
    match kind {
        AccountBalanceKind::Active => (net, 0.0),
        AccountBalanceKind::Passive => (0.0, net),
        AccountBalanceKind::ActivePassive => {
            if net >= 0.0 {
                (net, 0.0)
            } else {
                (0.0, -net)
            }
        }
    }
}

fn accounting_layout(table: &RawTable, mapping: &ObjectTableMapping) -> Option<AccountingLayout> {
    let account_dt = ["AccountDt", "СчетДт"]
        .iter()
        .find_map(|n| find_raw_field(table, n))?;
    let account_ct = ["AccountCt", "СчетКт"]
        .iter()
        .find_map(|n| find_raw_field(table, n))?;
    let mut sub_count = 0usize;
    for i in 1..=6 {
        let dt = find_raw_field(table, &format!("ValueDt{}", i));
        let ct = find_raw_field(table, &format!("ValueCt{}", i));
        if dt.is_some() || ct.is_some() {
            sub_count = i;
        }
    }
    let mut sub_dt = Vec::with_capacity(sub_count);
    let mut sub_ct = Vec::with_capacity(sub_count);
    for i in 1..=sub_count {
        sub_dt.push(SubcontoField {
            value: find_raw_field(table, &format!("ValueDt{}", i)),
            kind: find_raw_field(table, &format!("KindDt{}", i)),
        });
        sub_ct.push(SubcontoField {
            value: find_raw_field(table, &format!("ValueCt{}", i)),
            kind: find_raw_field(table, &format!("KindCt{}", i)),
        });
    }
    let mut resources = Vec::new();
    for (attr, field) in &mapping.fields {
        if !raw_field_is_numeric(table, field) {
            continue;
        }
        let lower = field.to_ascii_lowercase();
        let (dt_field, ct_field) = if let Some(base) = lower.strip_suffix("dt") {
            let ct_candidate = format!("{}ct", &field[..base.len()]);
            let ct_actual = table
                .fields
                .iter()
                .find(|f| f.eq_ignore_ascii_case(&ct_candidate))
                .cloned()
                .unwrap_or_else(|| field.clone());
            (field.clone(), ct_actual)
        } else if let Some(base) = lower.strip_suffix("ct") {
            let dt_candidate = format!("{}dt", &field[..base.len()]);
            let dt_actual = table
                .fields
                .iter()
                .find(|f| f.eq_ignore_ascii_case(&dt_candidate))
                .cloned()
                .unwrap_or_else(|| field.clone());
            (dt_actual, field.clone())
        } else {
            (field.clone(), field.clone())
        };
        resources.push(AccountingResource {
            name: attr.clone(),
            dt_field,
            ct_field,
        });
    }
    let period_field = mapping
        .period_field
        .clone()
        .or_else(|| find_raw_field(table, "Period"));
    let active_field = mapping
        .active_field
        .clone()
        .or_else(|| find_raw_field(table, "Active"));
    Some(AccountingLayout {
        account_dt,
        account_ct,
        sub_dt,
        sub_ct,
        resources,
        period_field,
        active_field,
    })
}

struct AccMove {
    period: i64,
    account: Value,
    sub: Vec<Value>,
    debit: bool,
    amounts: Vec<f64>,
}

fn accounting_movements(db: &Db, table: &RawTable, layout: &AccountingLayout) -> Vec<AccMove> {
    let mut moves = Vec::new();
    let min_key = i64::MIN / 2;
    for (row_index, _) in table.rows.iter().enumerate() {
        if let Some(active) = &layout.active_field {
            if let Some(RawValue::Bool(false)) = row_raw_value(table, row_index, active) {
                continue;
            }
        }
        let period = layout
            .period_field
            .as_deref()
            .and_then(|f| row_raw_value(table, row_index, f))
            .and_then(|v| raw_date_key(&v))
            .unwrap_or(min_key);
        let account_dt = row_value_normalized(db, table, row_index, &layout.account_dt);
        if !matches!(account_dt, Value::Null) {
            let sub: Vec<Value> = layout
                .sub_dt
                .iter()
                .map(|f| accounting_subconto_value(db, table, row_index, f))
                .collect();
            let amounts = layout
                .resources
                .iter()
                .map(|r| {
                    row_raw_value(table, row_index, &r.dt_field)
                        .map(|v| raw_number(&v))
                        .unwrap_or(0.0)
                })
                .collect();
            moves.push(AccMove {
                period,
                account: account_dt,
                sub,
                debit: true,
                amounts,
            });
        }
        let account_ct = row_value_normalized(db, table, row_index, &layout.account_ct);
        if !matches!(account_ct, Value::Null) {
            let sub: Vec<Value> = layout
                .sub_ct
                .iter()
                .map(|f| accounting_subconto_value(db, table, row_index, f))
                .collect();
            let amounts = layout
                .resources
                .iter()
                .map(|r| {
                    row_raw_value(table, row_index, &r.ct_field)
                        .map(|v| raw_number(&v))
                        .unwrap_or(0.0)
                })
                .collect();
            moves.push(AccMove {
                period,
                account: account_ct,
                sub,
                debit: false,
                amounts,
            });
        }
    }
    moves
}

struct AccGroup {
    account: Value,
    sub: Vec<Value>,
    start: Vec<f64>,
    end: Vec<f64>,
    dt: Vec<f64>,
    ct: Vec<f64>,
}

/// Builds `ОборотыДтКт` (one row per debit/credit account correspondence)
/// and `ДвиженияССубконто` (turnovers with account + subconto detail).
fn build_accounting_pair_source(
    table: &RawTable,
    layout: &AccountingLayout,
    register_name: &str,
    alias: Option<&str>,
    actual_prefix: Option<&str>,
    kind: AccountingVirtualKind,
    start_key: Option<i64>,
    end_key: Option<i64>,
    condition: Option<&Expr>,
    env: &EvalEnv,
) -> Result<SourceData, QueryError> {
    let min_key = i64::MIN / 2;
    let start = start_key.unwrap_or(min_key);
    let end = end_key.unwrap_or(i64::MAX / 2);
    let sub_count = layout.sub_dt.len();
    let res_count = layout.resources.len();
    let (virtual_ru, virtual_en) = match kind {
        AccountingVirtualKind::TurnoversDtCt => ("оборотыдткт", "turnoversdtct"),
        _ => ("движенияссубконто", "motionswithsubconto"),
    };
    let ns_names = virtual_namespaces_ext(
        register_name,
        alias,
        &ObjectKind::AccountingRegister,
        actual_prefix,
        virtual_ru,
        virtual_en,
    );
    let mut base_names: Vec<String> = Vec::new();
    if kind == AccountingVirtualKind::TurnoversDtCt {
        push_unique(&mut base_names, "СчетДт");
        push_unique(&mut base_names, "СчетКт");
        for i in 1..=sub_count {
            push_unique(&mut base_names, &format!("СубконтоДт{}", i));
            push_unique(&mut base_names, &format!("СубконтоКт{}", i));
        }
    } else {
        push_unique(&mut base_names, "Счет");
        for i in 1..=sub_count {
            push_unique(&mut base_names, &format!("Субконто{}", i));
        }
    }
    for r in &layout.resources {
        push_unique(&mut base_names, &format!("{}Оборот", r.name));
        push_unique(&mut base_names, &format!("{}ОборотДт", r.name));
        push_unique(&mut base_names, &format!("{}ОборотКт", r.name));
    }
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    if kind == AccountingVirtualKind::TurnoversDtCt {
        struct DtCtGroup {
            account_dt: Value,
            account_ct: Value,
            sub_dt: Vec<Value>,
            sub_ct: Vec<Value>,
            dt: Vec<f64>,
            ct: Vec<f64>,
        }
        let mut groups: Vec<DtCtGroup> = Vec::new();
        for row_index in 0..table.rows.len() {
            if let Some(active) = &layout.active_field {
                if let Some(RawValue::Bool(false)) = row_raw_value(table, row_index, active) {
                    continue;
                }
            }
            let period = layout
                .period_field
                .as_deref()
                .and_then(|f| row_raw_value(table, row_index, f))
                .and_then(|v| raw_date_key(&v))
                .unwrap_or(min_key);
            if period < start || period > end {
                continue;
            }
            let account_dt = row_value_normalized(env.db, table, row_index, &layout.account_dt);
            let account_ct = row_value_normalized(env.db, table, row_index, &layout.account_ct);
            if matches!(account_dt, Value::Null) && matches!(account_ct, Value::Null) {
                continue;
            }
            let sub_dt: Vec<Value> = layout
                .sub_dt
                .iter()
                .map(|f| accounting_subconto_value(env.db, table, row_index, f))
                .collect();
            let sub_ct: Vec<Value> = layout
                .sub_ct
                .iter()
                .map(|f| accounting_subconto_value(env.db, table, row_index, f))
                .collect();
            let dt_amounts: Vec<f64> = layout
                .resources
                .iter()
                .map(|r| {
                    row_raw_value(table, row_index, &r.dt_field)
                        .map(|v| raw_number(&v))
                        .unwrap_or(0.0)
                })
                .collect();
            let ct_amounts: Vec<f64> = layout
                .resources
                .iter()
                .map(|r| {
                    row_raw_value(table, row_index, &r.ct_field)
                        .map(|v| raw_number(&v))
                        .unwrap_or(0.0)
                })
                .collect();
            let idx = match groups.iter().position(|g| {
                g.account_dt == account_dt
                    && g.account_ct == account_ct
                    && g.sub_dt == sub_dt
                    && g.sub_ct == sub_ct
            }) {
                Some(i) => i,
                None => {
                    groups.push(DtCtGroup {
                        account_dt,
                        account_ct,
                        sub_dt,
                        sub_ct,
                        dt: vec![0.0; res_count],
                        ct: vec![0.0; res_count],
                    });
                    groups.len() - 1
                }
            };
            for i in 0..res_count {
                groups[idx].dt[i] += dt_amounts[i];
                groups[idx].ct[i] += ct_amounts[i];
            }
        }
        for g in groups {
            let mut fields: Vec<(String, Value)> = Vec::new();
            push_field(&mut fields, "СчетДт", g.account_dt);
            push_field(&mut fields, "СчетКт", g.account_ct);
            for (i, v) in g.sub_dt.into_iter().enumerate() {
                push_field(&mut fields, &format!("СубконтоДт{}", i + 1), v);
            }
            for (i, v) in g.sub_ct.into_iter().enumerate() {
                push_field(&mut fields, &format!("СубконтоКт{}", i + 1), v);
            }
            for (i, r) in layout.resources.iter().enumerate() {
                let dt = g.dt[i];
                let ct = g.ct[i];
                push_field(
                    &mut fields,
                    &format!("{}Оборот", r.name),
                    Value::Number(dt - ct),
                );
                push_field(
                    &mut fields,
                    &format!("{}ОборотДт", r.name),
                    Value::Number(dt),
                );
                push_field(
                    &mut fields,
                    &format!("{}ОборотКт", r.name),
                    Value::Number(ct),
                );
            }
            build_normal_row(&mut source, fields, &ns_names);
        }
    } else {
        struct SubGroup {
            account: Value,
            sub: Vec<Value>,
            dt: Vec<f64>,
            ct: Vec<f64>,
        }
        let mut groups: Vec<SubGroup> = Vec::new();
        for mv in accounting_movements(env.db, table, layout) {
            if mv.period < start || mv.period > end {
                continue;
            }
            let idx = match groups
                .iter()
                .position(|g| g.account == mv.account && g.sub == mv.sub)
            {
                Some(i) => i,
                None => {
                    groups.push(SubGroup {
                        account: mv.account.clone(),
                        sub: mv.sub.clone(),
                        dt: vec![0.0; res_count],
                        ct: vec![0.0; res_count],
                    });
                    groups.len() - 1
                }
            };
            for i in 0..res_count {
                if mv.debit {
                    groups[idx].dt[i] += mv.amounts[i];
                } else {
                    groups[idx].ct[i] += mv.amounts[i];
                }
            }
        }
        for g in groups {
            let mut fields: Vec<(String, Value)> = Vec::new();
            push_field(&mut fields, "Счет", g.account);
            for (i, v) in g.sub.into_iter().enumerate() {
                push_field(&mut fields, &format!("Субконто{}", i + 1), v);
            }
            for (i, r) in layout.resources.iter().enumerate() {
                let dt = g.dt[i];
                let ct = g.ct[i];
                push_field(
                    &mut fields,
                    &format!("{}Оборот", r.name),
                    Value::Number(dt - ct),
                );
                push_field(
                    &mut fields,
                    &format!("{}ОборотДт", r.name),
                    Value::Number(dt),
                );
                push_field(
                    &mut fields,
                    &format!("{}ОборотКт", r.name),
                    Value::Number(ct),
                );
            }
            build_normal_row(&mut source, fields, &ns_names);
        }
    }
    apply_virtual_condition(source, condition, env)
}

fn build_accounting_virtual_source(
    db: &Db,
    register_name: &str,
    mapping: &ObjectTableMapping,
    alias: Option<&str>,
    args: &[Option<Expr>],
    env: &EvalEnv,
    kind: AccountingVirtualKind,
    actual_prefix: Option<&str>,
) -> Result<SourceData, QueryError> {
    let table = lookup_raw_table(db, &mapping.table);
    let (what, virtual_ru, virtual_en) = match kind {
        AccountingVirtualKind::Balances => ("Остатки", "остатки", "balances"),
        AccountingVirtualKind::Turnovers => ("Обороты", "обороты", "turnovers"),
        AccountingVirtualKind::BalancesAndTurnovers => {
            ("ОстаткиИОбороты", "остаткииобороты", "balancesandturnovers")
        }
        AccountingVirtualKind::TurnoversDtCt => ("ОборотыДтКт", "оборотыдткт", "turnoversdtct"),
        AccountingVirtualKind::MovementsWithSubconto => {
            ("ДвиженияССубконто", "движенияссубконто", "motionswithsubconto")
        }
    };
    let full = format!("РегистрБухгалтерии.{}.{}", register_name, what);
    let reject_periodicity = |expr: &Expr| -> Result<(), QueryError> {
        if expr_is_auto_periodicity(expr) {
            Ok(())
        } else {
            Err(QueryError::Unsupported(format!(
                "{}: explicit periodicity other than Авто is not supported (modeled limitation)",
                full
            )))
        }
    };
    let (start_key, end_key, balance_period, condition): (
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<&Expr>,
    ) = match kind {
        AccountingVirtualKind::Balances => {
            if args.len() > 2 {
                return Err(QueryError::Unsupported(format!(
                    "{}: balance table accepts at most two arguments (period, condition)",
                    full
                )));
            }
            (
                None,
                None,
                optional_period_arg(args, 0, env)?,
                args.get(1).and_then(|a| a.as_ref()),
            )
        }
        AccountingVirtualKind::Turnovers | AccountingVirtualKind::MovementsWithSubconto => {
            if args.len() > 4 {
                return Err(QueryError::Unsupported(format!(
                    "{}: turnover table accepts at most four arguments (start, end, periodicity, condition)",
                    full
                )));
            }
            if let Some(Some(expr)) = args.get(2) {
                reject_periodicity(expr)?;
            }
            (
                optional_period_arg(args, 0, env)?,
                optional_period_arg(args, 1, env)?,
                None,
                args.get(3).and_then(|a| a.as_ref()),
            )
        }
        AccountingVirtualKind::BalancesAndTurnovers => {
            if args.len() > 5 {
                return Err(QueryError::Unsupported(format!(
                    "{}: table accepts at most five arguments (start, end, periodicity, addition method, condition)",
                    full
                )));
            }
            if let Some(Some(expr)) = args.get(2) {
                reject_periodicity(expr)?;
            }
            // The 4th argument is the modeled "addition method" no-op; when
            // only four arguments are given it may also carry the condition.
            let condition = if args.len() >= 5 {
                args.get(4).and_then(|a| a.as_ref())
            } else {
                args.get(3).and_then(|a| a.as_ref())
            };
            (
                optional_period_arg(args, 0, env)?,
                optional_period_arg(args, 1, env)?,
                None,
                condition,
            )
        }
        AccountingVirtualKind::TurnoversDtCt => {
            if args.len() > 4 {
                return Err(QueryError::Unsupported(format!(
                    "{}: table accepts at most four arguments (start, end, periodicity, condition)",
                    full
                )));
            }
            let mut condition = args.get(3).and_then(|a| a.as_ref());
            if let Some(Some(expr)) = args.get(2) {
                if args.len() == 3 && !expr_is_auto_periodicity(expr) {
                    // Third argument is the condition when periodicity is omitted.
                    condition = Some(expr);
                } else {
                    reject_periodicity(expr)?;
                }
            }
            (
                optional_period_arg(args, 0, env)?,
                optional_period_arg(args, 1, env)?,
                None,
                condition,
            )
        }
    };
    let minimal_layout = |columns: Vec<String>| -> SourceData {
        let ns_names = virtual_namespaces_ext(
            register_name,
            alias,
            &ObjectKind::AccountingRegister,
            actual_prefix,
            virtual_ru,
            virtual_en,
        );
        let mut schema = SourceSchema::default();
        for n in &columns {
            schema.add_bare_name(n);
        }
        for ns in &ns_names {
            schema.add_ns_names(ns, &columns);
        }
        SourceData {
            schema,
            columns,
            rows: Vec::new(),
        }
    };
    let Some(table) = table else {
        // Mapped but empty/absent table: expose the standard account columns
        // with no rows (subconto/resource columns are unknown without schema).
        let columns = match kind {
            AccountingVirtualKind::TurnoversDtCt => {
                vec!["СчетДт".to_string(), "СчетКт".to_string()]
            }
            _ => vec!["Счет".to_string()],
        };
        return apply_virtual_condition(minimal_layout(columns), condition, env);
    };
    let Some(layout) = accounting_layout(table, mapping) else {
        return Err(QueryError::Unsupported(format!(
            "accounting register '{}': table '{}' has no AccountDt/AccountCt fields",
            register_name, mapping.table
        )));
    };
    if matches!(
        kind,
        AccountingVirtualKind::TurnoversDtCt | AccountingVirtualKind::MovementsWithSubconto
    ) {
        return build_accounting_pair_source(
            table,
            &layout,
            register_name,
            alias,
            actual_prefix,
            kind,
            start_key,
            end_key,
            condition,
            env,
        );
    }
    let sub_count = layout.sub_dt.len();
    let res_count = layout.resources.len();
    let min_key = i64::MIN / 2;
    let mut groups: Vec<AccGroup> = Vec::new();
    let mut group_index: HashMap<String, usize> = HashMap::new();
    let moves = accounting_movements(db, table, &layout);
    for mv in moves {
        let group_key = format!("{:?}|{:?}", mv.account, mv.sub);
        let need = match kind {
            AccountingVirtualKind::Balances => {
                let bound = balance_period.unwrap_or(i64::MAX / 2);
                mv.period <= bound
            }
            AccountingVirtualKind::Turnovers => {
                let start = start_key.unwrap_or(min_key);
                let end = end_key.unwrap_or(i64::MAX / 2);
                mv.period >= start && mv.period <= end
            }
            AccountingVirtualKind::BalancesAndTurnovers => {
                let end = end_key.unwrap_or(i64::MAX / 2);
                mv.period <= end
            }
            AccountingVirtualKind::TurnoversDtCt
            | AccountingVirtualKind::MovementsWithSubconto => unreachable!(),
        };
        if !need {
            continue;
        }
        let idx = match group_index.get(&group_key) {
            Some(&i) => i,
            None => {
                groups.push(AccGroup {
                    account: mv.account.clone(),
                    sub: mv.sub.clone(),
                    start: vec![0.0; res_count],
                    end: vec![0.0; res_count],
                    dt: vec![0.0; res_count],
                    ct: vec![0.0; res_count],
                });
                group_index.insert(group_key, groups.len() - 1);
                groups.len() - 1
            }
        };
        let group = &mut groups[idx];
        match kind {
            AccountingVirtualKind::Balances => {
                for i in 0..res_count {
                    let amount = mv.amounts[i];
                    if mv.debit {
                        group.end[i] += amount;
                    } else {
                        group.end[i] -= amount;
                    }
                }
            }
            AccountingVirtualKind::Turnovers => {
                for i in 0..res_count {
                    if mv.debit {
                        group.dt[i] += mv.amounts[i];
                    } else {
                        group.ct[i] += mv.amounts[i];
                    }
                }
            }
            AccountingVirtualKind::BalancesAndTurnovers => {
                let start = start_key.unwrap_or(min_key);
                let before_start = mv.period < start;
                for i in 0..res_count {
                    let amount = mv.amounts[i];
                    let signed = if mv.debit { amount } else { -amount };
                    if before_start {
                        group.start[i] += signed;
                    } else if mv.debit {
                        group.dt[i] += amount;
                    } else {
                        group.ct[i] += amount;
                    }
                    group.end[i] += signed;
                }
            }
            AccountingVirtualKind::TurnoversDtCt
            | AccountingVirtualKind::MovementsWithSubconto => unreachable!(),
        }
    }

    let mut base_names: Vec<String> = vec!["Счет".to_string()];
    for i in 1..=sub_count {
        push_unique(&mut base_names, &format!("Субконто{}", i));
    }
    match kind {
        AccountingVirtualKind::Balances => {
            for r in &layout.resources {
                push_unique(&mut base_names, &format!("{}Остаток", r.name));
                push_unique(&mut base_names, &format!("{}ОстатокДт", r.name));
                push_unique(&mut base_names, &format!("{}ОстатокКт", r.name));
            }
        }
        AccountingVirtualKind::Turnovers => {
            for r in &layout.resources {
                push_unique(&mut base_names, &format!("{}Оборот", r.name));
                push_unique(&mut base_names, &format!("{}ОборотДт", r.name));
                push_unique(&mut base_names, &format!("{}ОборотКт", r.name));
            }
        }
        AccountingVirtualKind::BalancesAndTurnovers => {
            for r in &layout.resources {
                // Real 1C 8.3 field names.
                push_unique(&mut base_names, &format!("{}НачальныйОстаток", r.name));
                push_unique(&mut base_names, &format!("{}НачальныйОстатокДт", r.name));
                push_unique(&mut base_names, &format!("{}НачальныйОстатокКт", r.name));
                push_unique(&mut base_names, &format!("{}КонечныйОстаток", r.name));
                push_unique(&mut base_names, &format!("{}КонечныйОстатокДт", r.name));
                push_unique(&mut base_names, &format!("{}КонечныйОстатокКт", r.name));
                push_unique(&mut base_names, &format!("{}Оборот", r.name));
                push_unique(&mut base_names, &format!("{}ОборотДт", r.name));
                push_unique(&mut base_names, &format!("{}ОборотКт", r.name));
                // Legacy modeled aliases kept for compatibility.
                push_unique(&mut base_names, &format!("{}ОстатокНачало", r.name));
                push_unique(&mut base_names, &format!("{}ОстатокКонец", r.name));
                push_unique(&mut base_names, &format!("{}Остаток", r.name));
            }
        }
        AccountingVirtualKind::TurnoversDtCt
        | AccountingVirtualKind::MovementsWithSubconto => unreachable!(),
    }
    let ns_names = virtual_namespaces_ext(
        register_name,
        alias,
        &ObjectKind::AccountingRegister,
        actual_prefix,
        virtual_ru,
        virtual_en,
    );
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    for group in groups {
        let mut fields: Vec<(String, Value)> = Vec::new();
        let balance_kind = account_balance_kind(db, &group.account);
        push_field(&mut fields, "Счет", group.account);
        for (i, value) in group.sub.into_iter().enumerate() {
            push_field(&mut fields, &format!("Субконто{}", i + 1), value);
        }
        match kind {
            AccountingVirtualKind::Balances => {
                for (i, r) in layout.resources.iter().enumerate() {
                    let net = group.end[i];
                    let (dt, ct) = split_account_balance(net, balance_kind);
                    push_field(
                        &mut fields,
                        &format!("{}Остаток", r.name),
                        Value::Number(net),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}ОстатокДт", r.name),
                        Value::Number(dt),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}ОстатокКт", r.name),
                        Value::Number(ct),
                    );
                }
            }
            AccountingVirtualKind::Turnovers => {
                for (i, r) in layout.resources.iter().enumerate() {
                    let dt = group.dt[i];
                    let ct = group.ct[i];
                    // 1C `Оборот` is the net turnover (debit - credit).
                    push_field(
                        &mut fields,
                        &format!("{}Оборот", r.name),
                        Value::Number(dt - ct),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}ОборотДт", r.name),
                        Value::Number(dt),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}ОборотКт", r.name),
                        Value::Number(ct),
                    );
                }
            }
            AccountingVirtualKind::BalancesAndTurnovers => {
                for (i, r) in layout.resources.iter().enumerate() {
                    let dt = group.dt[i];
                    let ct = group.ct[i];
                    let start = group.start[i];
                    let end = group.end[i];
                    let (start_dt, start_ct) = split_account_balance(start, balance_kind);
                    let (end_dt, end_ct) = split_account_balance(end, balance_kind);
                    let net_turnover = dt - ct;
                    push_field(
                        &mut fields,
                        &format!("{}НачальныйОстаток", r.name),
                        Value::Number(start),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}НачальныйОстатокДт", r.name),
                        Value::Number(start_dt),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}НачальныйОстатокКт", r.name),
                        Value::Number(start_ct),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}КонечныйОстаток", r.name),
                        Value::Number(end),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}КонечныйОстатокДт", r.name),
                        Value::Number(end_dt),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}КонечныйОстатокКт", r.name),
                        Value::Number(end_ct),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}Оборот", r.name),
                        Value::Number(net_turnover),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}ОборотДт", r.name),
                        Value::Number(dt),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}ОборотКт", r.name),
                        Value::Number(ct),
                    );
                    // Legacy aliases.
                    push_field(
                        &mut fields,
                        &format!("{}ОстатокНачало", r.name),
                        Value::Number(start),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}ОстатокКонец", r.name),
                        Value::Number(end),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}Остаток", r.name),
                        Value::Number(end),
                    );
                }
            }
            AccountingVirtualKind::TurnoversDtCt
            | AccountingVirtualKind::MovementsWithSubconto => unreachable!(),
        }
        build_normal_row(&mut source, fields, &ns_names);
    }
    apply_virtual_condition(source, condition, env)
}

/// Virtual-table namespaces: register name, virtual RU/EN name,
/// `reg.virtual`, `kind_prefix.reg.virtual` (RU and EN), plus alias.
fn virtual_namespaces_ext(
    register_name: &str,
    alias: Option<&str>,
    kind: &ObjectKind,
    actual_prefix: Option<&str>,
    virtual_ru: &str,
    virtual_en: &str,
) -> Vec<String> {
    let reg = register_name.to_lowercase();
    let vru = virtual_ru.to_lowercase();
    let ven = virtual_en.to_lowercase();
    let mut names = vec![
        reg.clone(),
        vru.clone(),
        ven.clone(),
        format!("{}.{}", reg, vru),
        format!("{}.{}", reg, ven),
    ];
    for ns in virtual_qualified_namespaces(kind, register_name, actual_prefix, virtual_ru, virtual_en)
    {
        if !names.contains(&ns) {
            names.push(ns);
        }
    }
    if let Some(a) = alias {
        let lower = a.to_lowercase();
        if !names.contains(&lower) {
            names.push(lower);
        }
    }
    names
}

// ---- Calculation register virtual tables ---------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CalcVirtualKind {
    Balances,
    Turnovers,
    BalancesAndTurnovers,
}

fn calc_virtual_kind(name: &str) -> Option<CalcVirtualKind> {
    match name.to_lowercase().as_str() {
        "остатки" | "balances" => Some(CalcVirtualKind::Balances),
        "обороты" | "turnovers" => Some(CalcVirtualKind::Turnovers),
        "остаткииобороты" | "balancesandturnovers" | "balanceandturnovers" => {
            Some(CalcVirtualKind::BalancesAndTurnovers)
        }
        _ => None,
    }
}

fn is_unsupported_calc_virtual(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "данныеграфика"
            | "scheduledata"
            | "график"
            | "базовыеданные"
            | "basedata"
            | "база"
    )
}

struct CalcGroup {
    dims: Vec<Value>,
    start: Vec<f64>,
    end: Vec<f64>,
    turnover: Vec<f64>,
}


fn calc_date_key(s: &str) -> Option<i64> {
    // expects dd.MM.yyyy... or yyyyMMdd...
    let t = s.trim();
    if t.is_empty() { return None; }
    // try dd.MM.yyyy
    let parts: Vec<&str> = t.split(['.', ' ', ':', 'T']).filter(|x| !x.is_empty()).collect();
    if parts.len() >= 3 && parts[0].len() <= 2 && parts[2].len() == 4 {
        let d = parts[0].parse::<i64>().ok()?;
        let m = parts[1].parse::<i64>().ok()?;
        let y = parts[2].parse::<i64>().ok()?;
        return Some(y*10000 + m*100 + d);
    }
    // try yyyy-MM-dd
    if parts.len() >= 3 && parts[0].len() == 4 {
        let y = parts[0].parse::<i64>().ok()?;
        let m = parts[1].parse::<i64>().ok()?;
        let d = parts[2].parse::<i64>().ok()?;
        return Some(y*10000 + m*100 + d);
    }
    None
}

fn calc_date_in_range(date: &str, from: Option<&str>, till: Option<&str>) -> bool {
    let Some(d) = calc_date_key(date) else { return false; };
    if let Some(f) = from.and_then(calc_date_key) { if d < f { return false; } }
    if let Some(t) = till.and_then(calc_date_key) { if d > t { return false; } }
    true
}

fn value_eq_loose(a: &Value, b: &Value) -> bool {
    if a == b || a.to_1c_string() == b.to_1c_string() { return true; }
    match (a, b) {
        (Value::Ref(ra), Value::Ref(rb)) if ra.object.eq_ignore_ascii_case(&rb.object) => {
            ra.key.eq_ignore_ascii_case(&rb.key)
        }
        _ => false,
    }
}

fn ref_matches_calc_kind(db: &Db, record_kind: &Value, wanted: &Value) -> bool {
    if value_eq_loose(record_kind, wanted) { return true; }
    let (Value::Ref(rk), Value::Ref(rw)) = (record_kind, wanted) else { return false; };
    if !rk.object.eq_ignore_ascii_case(&rw.object) { return false; }
    let resolve = |key: &str| -> Option<String> {
        if key.len() >= 16 && key.chars().all(|c| c.is_ascii_hexdigit()) {
            if let Some(mapping) = db.config.object_tables.iter().find(|m| m.object.eq_ignore_ascii_case(&rk.object)) {
                if let Some(table) = db.raw_table(&mapping.table) {
                    let id_field = mapping.id_field.as_deref().unwrap_or("ID");
                    let code_field = mapping.code_field.as_deref();
                    let desc_field = mapping.description_field.as_deref();
                    for row in &table.rows {
                        let mut row_hex = None;
                        let mut row_code = None;
                        let mut row_desc = None;
                        for (i,fname) in table.fields.iter().enumerate() {
                            let Some(val) = row.get(i) else { continue; };
                            if fname.eq_ignore_ascii_case(id_field) {
                                row_hex = match val { crate::core::raw_store::RawValue::Ref(r) => Some(r.id.iter().map(|b| format!("{:02x}",b)).collect::<String>()), _ => None };
                            }
                            if code_field.map(|cf| fname.eq_ignore_ascii_case(cf)).unwrap_or(false) { row_code = raw_key_text_simple(val); }
                            if desc_field.map(|df| fname.eq_ignore_ascii_case(df)).unwrap_or(false) { row_desc = raw_key_text_simple(val); }
                        }
                        if row_hex.as_deref().map(|h| h.eq_ignore_ascii_case(key)).unwrap_or(false) {
                            return row_desc.or(row_code);
                        }
                    }
                }
            }
        }
        Some(key.to_string())
    };
    let nk = resolve(&rk.key);
    let nw = resolve(&rw.key);
    match (nk, nw) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(&b) || a.replace(' ',"").eq_ignore_ascii_case(&b.replace(' ',"")),
        _ => false,
    }
}

fn raw_key_text_simple(v: &crate::core::raw_store::RawValue) -> Option<String> {
    match v {
        crate::core::raw_store::RawValue::String(s) => Some(s.to_string()),
        crate::core::raw_store::RawValue::Number(n) => Some(if n.fract()==0.0 { format!("{}", *n as i64) } else { n.to_string() }),
        _ => None,
    }
}


fn build_calculation_recalc_source(
    _db: &Db,
    register_name: &str,
    alias: Option<&str>,
) -> Result<SourceData, QueryError> {
    let ns_names = namespaces_for(register_name, alias);
    let base_names: Vec<String> = vec!["ОбъектПерерасчета".into(), "Сотрудник".into(), "ВидРасчета".into(), "Регистратор".into()];
    let mut schema = SourceSchema::default();
    for n in &base_names { schema.add_bare_name(n); }
    for ns in &ns_names { schema.add_ns_names(ns, &base_names); }
    let source = SourceData { schema, columns: base_names.clone(), rows: Vec::new() };
    Ok(source)
}
fn build_calculation_schedule_data_source(
    db: &Db,
    register_name: &str,
    alias: Option<&str>,
    env: &EvalEnv,
) -> Result<SourceData, QueryError> {
    let ns_names = namespaces_for(register_name, alias);
    let base_names: Vec<String> = vec![
        "Регистратор".into(),
        "ВидРасчета".into(),
        "Сотрудник".into(),
        "НомерСтроки".into(),
        "ЗначениеПериодДействия".into(),
        "ЗначениеФактическийПериодДействия".into(),
    ];
    let mut schema = SourceSchema::default();
    for n in &base_names { schema.add_bare_name(n); }
    for ns in &ns_names { schema.add_ns_names(ns, &base_names); }
    let mut source = SourceData { schema, columns: base_names.clone(), rows: Vec::new() };

    let records = db.calculation_records(register_name);
    // gather schedule info registers (ГрафикиРаботы) generically
    let schedule_regs: Vec<crate::core::InformationRecord> = db
        .information_registers
        .iter()
        .flat_map(|(_, v)| v.iter().cloned())
        .collect();
    let p_registrar = env.params.get("Регистратор").cloned();
    let p_kind = env.params.get("ВидРасчета").cloned();
    let p_employees: Option<Vec<Value>> = env.params.get("СписокСотрудников").and_then(|v| match v { Value::Array(a)=>Some(a.clone()), _=>None });

    for rec in records {
        if let Some(ref want) = p_registrar {
            match &rec.recorder { Some(r) => if !value_eq_loose(&Value::Ref(r.clone()), want) { continue; }, None => continue }
        }
        if let Some(ref want) = p_kind {
            if !ref_matches_calc_kind(db, &rec.calc_kind, want) { continue; }
        }
        let employee = rec.dims.get("Сотрудник").cloned().or_else(|| rec.dims.iter().find(|(k,_)| k.eq_ignore_ascii_case("Сотрудник")).map(|(_,v)| v.clone())).unwrap_or(Value::Null);
        if let Some(ref list) = p_employees {
            if !list.iter().any(|v| value_eq_loose(v, &employee)) { continue; }
        }
        let schedule_ref = rec.dims.get("ГрафикРаботы").cloned().or_else(|| rec.dims.iter().find(|(k,_)| k.eq_ignore_ascii_case("ГрафикРаботы")).map(|(_,v)| v.clone())).unwrap_or(Value::Null);
        let from = rec.action_period_from.as_deref().or(rec.action_period.as_deref());
        let till = rec.action_period_till.as_deref().or(rec.action_period.as_deref());
        let mut norm_sum = 0.0f64;
        let mut fact_sum = 0.0f64;
        for sr in &schedule_regs {
            let sched = sr.dims.get("ГрафикРаботы").or_else(|| sr.dims.iter().find(|(k,_)| k.eq_ignore_ascii_case("ГрафикРаботы")).map(|(_,v)| v));
            if let Some(sv) = sched {
                if !value_eq_loose(sv, &schedule_ref) { continue; }
            } else {
                continue;
            }
            let date = sr.dims.get("Дата").or_else(|| sr.dims.iter().find(|(k,_)| k.eq_ignore_ascii_case("Дата")).map(|(_,v)| v));
            let date_str = match date { Some(Value::Date(s)) => s.as_str(), Some(Value::String(s)) => s.as_str(), _ => "" };
            if !calc_date_in_range(date_str, from, till) { continue; }
            let val = sr.resources.get("Значение").or_else(|| sr.resources.iter().find(|(k,_)| k.eq_ignore_ascii_case("Значение")).map(|(_,v)| v));
            let n = match val { Some(Value::Number(n)) => *n, Some(v) => v.as_number().unwrap_or(0.0), None => 0.0 };
            norm_sum += n;
            fact_sum += n;
        }
        let mut fields: Vec<(String, Value)> = Vec::new();
        push_field(&mut fields, "Регистратор", rec.recorder.as_ref().map(|r| Value::Ref(r.clone())).unwrap_or(Value::Null));
        push_field(&mut fields, "ВидРасчета", rec.calc_kind.clone());
        push_field(&mut fields, "Сотрудник", employee);
        push_field(&mut fields, "НомерСтроки", Value::Number(rec.line_no as f64));
        push_field(&mut fields, "ЗначениеПериодДействия", Value::Number(norm_sum));
        push_field(&mut fields, "ЗначениеФактическийПериодДействия", Value::Number(fact_sum));
        build_normal_row(&mut source, fields, &ns_names);
    }
    Ok(source)
}

/// Calculation register virtual table `ФактическийПериодДействия`: active
/// register records with their action period (`ПериодДействия*`) exposed as
/// query fields. The optional condition argument is applied by the caller.
/// Full displacement of action periods by competing records (1C's actual
/// action-period recalculation) is not modeled yet; records are returned with
/// the action period stored in the register.
fn build_calculation_actual_period_source(
    db: &Db,
    register_name: &str,
    alias: Option<&str>,
    actual_prefix: Option<&str>,
) -> Result<SourceData, QueryError> {
    let ns_names = virtual_namespaces_ext(
        register_name,
        alias,
        &ObjectKind::CalculationRegister,
        actual_prefix,
        "фактическийпериоддействия",
        "actualactionperiod",
    );
    let meta = db
        .config
        .object_of_kind(register_name, ObjectKind::CalculationRegister);
    let mut attr_names: Vec<String> = Vec::new();
    if let Some(meta) = meta {
        for a in &meta.attributes {
            push_unique(&mut attr_names, &a.name);
        }
    }
    let mut base_names: Vec<String> = vec![
        "Период".into(),
        "ПериодРегистрации".into(),
        "ПериодДействия".into(),
        "ПериодДействияНачало".into(),
        "ПериодДействияКонец".into(),
        "БазовыйПериодНачало".into(),
        "БазовыйПериодКонец".into(),
        "ВидРасчета".into(),
        "Регистратор".into(),
        "НомерСтроки".into(),
        "Активность".into(),
        "Сторно".into(),
    ];
    for n in &attr_names {
        push_unique(&mut base_names, n);
    }
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names.clone(),
        rows: Vec::new(),
    };
    let date_or_undef = |s: Option<&str>| -> Value {
        match s {
            Some(v) if !v.trim().is_empty() => Value::Date(v.to_string()),
            _ => Value::Undefined,
        }
    };
    let records = db.calculation_records(register_name);
    for rec in records {
        if !rec.active {
            continue;
        }
        let mut fields: Vec<(String, Value)> = Vec::new();
        let period = date_or_undef(rec.period.as_deref());
        push_field(&mut fields, "Период", period.clone());
        push_field(&mut fields, "ПериодРегистрации", period);
        push_field(
            &mut fields,
            "ПериодДействия",
            date_or_undef(
                rec.action_period
                    .as_deref()
                    .or(rec.action_period_from.as_deref()),
            ),
        );
        push_field(
            &mut fields,
            "ПериодДействияНачало",
            date_or_undef(
                rec.action_period_from
                    .as_deref()
                    .or(rec.action_period.as_deref()),
            ),
        );
        push_field(
            &mut fields,
            "ПериодДействияКонец",
            date_or_undef(
                rec.action_period_till
                    .as_deref()
                    .or(rec.action_period.as_deref()),
            ),
        );
        push_field(
            &mut fields,
            "БазовыйПериодНачало",
            date_or_undef(rec.base_period_from.as_deref()),
        );
        push_field(
            &mut fields,
            "БазовыйПериодКонец",
            date_or_undef(rec.base_period_till.as_deref()),
        );
        push_field(&mut fields, "ВидРасчета", rec.calc_kind.clone());
        push_field(
            &mut fields,
            "Регистратор",
            rec.recorder
                .as_ref()
                .map(|r| Value::Ref(r.clone()))
                .unwrap_or(Value::Undefined),
        );
        push_field(&mut fields, "НомерСтроки", Value::Number(rec.line_no as f64));
        push_field(&mut fields, "Активность", Value::Bool(rec.active));
        push_field(&mut fields, "Сторно", Value::Bool(rec.storno));
        for name in &attr_names {
            let value = rec
                .dims
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .or_else(|| {
                    rec.resources
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(name))
                })
                .map(|(_, v)| v.clone())
                .unwrap_or(Value::Undefined);
            push_field(&mut fields, name, value);
        }
        build_normal_row(&mut source, fields, &ns_names);
    }
    Ok(source)
}

fn build_calculation_base_source(
    db: &Db,
    register_name: &str,
    alias: Option<&str>,
    env: &EvalEnv,
) -> Result<SourceData, QueryError> {
    let ns_names = namespaces_for(register_name, alias);
    let base_names: Vec<String> = vec![
        "Регистратор".into(),
        "ВидРасчета".into(),
        "Сотрудник".into(),
        "НомерСтроки".into(),
        "РезультатБаза".into(),
    ];
    let mut schema = SourceSchema::default();
    for n in &base_names { schema.add_bare_name(n); }
    for ns in &ns_names { schema.add_ns_names(ns, &base_names); }
    let mut source = SourceData { schema, columns: base_names.clone(), rows: Vec::new() };

    let records = db.calculation_records(register_name);
    let p_registrar = env.params.get("Регистратор").cloned();
    let p_kind = env.params.get("ВидРасчета").cloned();
    let p_employees: Option<Vec<Value>> = env.params.get("СписокСотрудников").and_then(|v| match v { Value::Array(a)=>Some(a.clone()), _=>None });
    for rec in records {
        if let Some(ref want) = p_registrar {
            match &rec.recorder { Some(r) => if !value_eq_loose(&Value::Ref(r.clone()), want) { continue; }, None => continue }
        }
        if let Some(ref want) = p_kind {
            if !ref_matches_calc_kind(db, &rec.calc_kind, want) { continue; }
        }
        let employee = rec.dims.get("Сотрудник").cloned().or_else(|| rec.dims.iter().find(|(k,_)| k.eq_ignore_ascii_case("Сотрудник")).map(|(_,v)| v.clone())).unwrap_or(Value::Null);
        if let Some(ref list) = p_employees {
            if !list.iter().any(|v| value_eq_loose(v, &employee)) { continue; }
        }
        // Pragmatic base: sum Result of other records in same registrar for same employee with different calc kind.
        let mut base_sum = 0.0f64;
        for other in records {
            if other.recorder != rec.recorder { continue; }
            let other_emp = other.dims.get("Сотрудник").or_else(|| other.dims.iter().find(|(k,_)| k.eq_ignore_ascii_case("Сотрудник")).map(|(_,v)| v));
            if let Some(oe) = other_emp { if !value_eq_loose(oe, &employee) { continue; } }
            if ref_matches_calc_kind(db, &other.calc_kind, &rec.calc_kind) { continue; }
            let res = other.resources.get("Результат").or_else(|| other.resources.iter().find(|(k,_)| k.eq_ignore_ascii_case("Результат")).map(|(_,v)| v));
            if let Some(v) = res { base_sum += v.as_number().unwrap_or(0.0); }
        }
        let mut fields: Vec<(String, Value)> = Vec::new();
        push_field(&mut fields, "Регистратор", rec.recorder.as_ref().map(|r| Value::Ref(r.clone())).unwrap_or(Value::Null));
        push_field(&mut fields, "ВидРасчета", rec.calc_kind.clone());
        push_field(&mut fields, "Сотрудник", employee);
        push_field(&mut fields, "НомерСтроки", Value::Number(rec.line_no as f64));
        push_field(&mut fields, "РезультатБаза", Value::Number(base_sum));
        build_normal_row(&mut source, fields, &ns_names);
    }
    Ok(source)
}
fn build_calculation_virtual_source(
    db: &Db,
    register_name: &str,
    mapping: &ObjectTableMapping,
    alias: Option<&str>,
    args: &[Option<Expr>],
    env: &EvalEnv,
    kind: CalcVirtualKind,
    actual_prefix: Option<&str>,
) -> Result<SourceData, QueryError> {
    let (what, virtual_ru, virtual_en) = match kind {
        CalcVirtualKind::Balances => ("Остатки", "остатки", "balances"),
        CalcVirtualKind::Turnovers => ("Обороты", "обороты", "turnovers"),
        CalcVirtualKind::BalancesAndTurnovers => {
            ("ОстаткиИОбороты", "остаткииобороты", "balancesandturnovers")
        }
    };
    let full = format!("РегистрРасчета.{}.{}", register_name, what);
    let (start_key, end_key, balance_period) = match kind {
        CalcVirtualKind::Balances => {
            check_virtual_extra_args(args, 1, &full, false)?;
            (None, None, optional_period_arg(args, 0, env)?)
        }
        CalcVirtualKind::Turnovers => {
            check_virtual_extra_args(args, 2, &full, true)?;
            (
                optional_period_arg(args, 0, env)?,
                optional_period_arg(args, 1, env)?,
                None,
            )
        }
        CalcVirtualKind::BalancesAndTurnovers => {
            check_virtual_extra_args(args, 2, &full, true)?;
            (
                optional_period_arg(args, 0, env)?,
                optional_period_arg(args, 1, env)?,
                None,
            )
        }
    };
    let Some(table) = lookup_raw_table(db, &mapping.table) else {
        return Err(QueryError::UnknownTable(format!(
            "{} (table '{}' is not loaded)",
            full, mapping.table
        )));
    };
    let mut dims_plan: Vec<(String, String)> = Vec::new();
    let mut res_plan: Vec<(String, String)> = Vec::new();
    for (attr, field) in &mapping.fields {
        if raw_field_is_numeric(table, field) {
            res_plan.push((attr.clone(), field.clone()));
        } else {
            dims_plan.push((attr.clone(), field.clone()));
        }
    }
    let period_field = mapping
        .period_field
        .clone()
        .or_else(|| find_raw_field(table, "Period"));
    let active_field = mapping
        .active_field
        .clone()
        .or_else(|| find_raw_field(table, "Active"));
    let storno_field = find_raw_field(table, "Storno");
    let min_key = i64::MIN / 2;
    let res_count = res_plan.len();
    let mut groups: Vec<CalcGroup> = Vec::new();
    let mut group_index: HashMap<String, usize> = HashMap::new();
    for row_index in 0..table.rows.len() {
        if let Some(active) = &active_field {
            if let Some(RawValue::Bool(false)) = row_raw_value(table, row_index, active) {
                continue;
            }
        }
        let period = period_field
            .as_deref()
            .and_then(|f| row_raw_value(table, row_index, f))
            .and_then(|v| raw_date_key(&v))
            .unwrap_or(min_key);
        let sign = match storno_field
            .as_deref()
            .and_then(|f| row_raw_value(table, row_index, f))
        {
            Some(RawValue::Bool(true)) => -1.0,
            Some(RawValue::Number(n)) if n != 0.0 => -1.0,
            _ => 1.0,
        };
        let include = match kind {
            CalcVirtualKind::Balances => {
                let bound = balance_period.unwrap_or(i64::MAX / 2);
                period <= bound
            }
            CalcVirtualKind::Turnovers => {
                let start = start_key.unwrap_or(min_key);
                let end = end_key.unwrap_or(i64::MAX / 2);
                period >= start && period <= end
            }
            CalcVirtualKind::BalancesAndTurnovers => {
                period <= end_key.unwrap_or(i64::MAX / 2)
            }
        };
        if !include {
            continue;
        }
        let dim_values: Vec<Value> = dims_plan
            .iter()
            .map(|(_, field)| row_value_normalized(db, table, row_index, field))
            .collect();
        let group_key = format!("{:?}", dim_values);
        let idx = match group_index.get(&group_key) {
            Some(&i) => i,
            None => {
                groups.push(CalcGroup {
                    dims: dim_values.clone(),
                    start: vec![0.0; res_count],
                    end: vec![0.0; res_count],
                    turnover: vec![0.0; res_count],
                });
                group_index.insert(group_key, groups.len() - 1);
                groups.len() - 1
            }
        };
        let group = &mut groups[idx];
        let start = start_key.unwrap_or(min_key);
        for (i, (_, field)) in res_plan.iter().enumerate() {
            let amount = row_raw_value(table, row_index, field)
                .map(|v| raw_number(&v))
                .unwrap_or(0.0)
                * sign;
            match kind {
                CalcVirtualKind::Balances => group.end[i] += amount,
                CalcVirtualKind::Turnovers => group.turnover[i] += amount,
                CalcVirtualKind::BalancesAndTurnovers => {
                    if period < start {
                        group.start[i] += amount;
                    } else {
                        group.turnover[i] += amount;
                    }
                    group.end[i] += amount;
                }
            }
        }
    }
    let mut base_names: Vec<String> = Vec::new();
    for (attr, _) in &dims_plan {
        push_unique(&mut base_names, attr);
    }
    match kind {
        CalcVirtualKind::Balances => {
            for (attr, _) in &res_plan {
                push_unique(&mut base_names, &format!("{}Остаток", attr));
            }
        }
        CalcVirtualKind::Turnovers => {
            for (attr, _) in &res_plan {
                push_unique(&mut base_names, &format!("{}Оборот", attr));
            }
        }
        CalcVirtualKind::BalancesAndTurnovers => {
            for (attr, _) in &res_plan {
                push_unique(&mut base_names, &format!("{}ОстатокНачало", attr));
                push_unique(&mut base_names, &format!("{}ОстатокКонец", attr));
                push_unique(&mut base_names, &format!("{}Остаток", attr));
                push_unique(&mut base_names, &format!("{}Оборот", attr));
            }
        }
    }
    let ns_names = virtual_namespaces_ext(
        register_name,
        alias,
        &ObjectKind::CalculationRegister,
        actual_prefix,
        virtual_ru,
        virtual_en,
    );
    let mut schema = SourceSchema::default();
    for n in &base_names {
        schema.add_bare_name(n);
    }
    for ns in &ns_names {
        schema.add_ns_names(ns, &base_names);
    }
    let mut source = SourceData {
        schema,
        columns: base_names,
        rows: Vec::new(),
    };
    for group in groups {
        let mut fields: Vec<(String, Value)> = Vec::new();
        for ((attr, _), value) in dims_plan.iter().zip(group.dims.into_iter()) {
            push_field(&mut fields, attr, value);
        }
        match kind {
            CalcVirtualKind::Balances => {
                for (i, (attr, _)) in res_plan.iter().enumerate() {
                    push_field(
                        &mut fields,
                        &format!("{}Остаток", attr),
                        Value::Number(group.end[i]),
                    );
                }
            }
            CalcVirtualKind::Turnovers => {
                for (i, (attr, _)) in res_plan.iter().enumerate() {
                    push_field(
                        &mut fields,
                        &format!("{}Оборот", attr),
                        Value::Number(group.turnover[i]),
                    );
                }
            }
            CalcVirtualKind::BalancesAndTurnovers => {
                for (i, (attr, _)) in res_plan.iter().enumerate() {
                    push_field(
                        &mut fields,
                        &format!("{}ОстатокНачало", attr),
                        Value::Number(group.start[i]),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}ОстатокКонец", attr),
                        Value::Number(group.end[i]),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}Остаток", attr),
                        Value::Number(group.end[i]),
                    );
                    push_field(
                        &mut fields,
                        &format!("{}Оборот", attr),
                        Value::Number(group.turnover[i]),
                    );
                }
            }
        }
        build_normal_row(&mut source, fields, &ns_names);
    }
    Ok(source)
}

// ---- Sequence virtual table ----------------------------------------------

fn is_sequence_boundaries(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "границыпоследовательности" | "boundaries" | "sequenceboundaries"
    )
}

fn build_sequence_boundaries_source(
    db: &Db,
    mapping: &ObjectTableMapping,
    alias: Option<&str>,
    args: &[Option<Expr>],
    env: &EvalEnv,
    extra_ns: &[String],
) -> Result<SourceData, QueryError> {
    let full = format!("Последовательность.{}.ГраницыПоследовательности", mapping.object);
    check_virtual_extra_args(args, 1, &full, false)?;
    let bound = optional_period_arg(args, 0, env)?;
    let extra = virtual_qualified_namespaces(
        &ObjectKind::Sequence,
        &mapping.object,
        None,
        "границыпоследовательности",
        "boundaries",
    );
    let mut all_ns = extra_ns.to_vec();
    for ns in extra {
        if !all_ns.contains(&ns) {
            all_ns.push(ns);
        }
    }
    let mut source = build_mapped_source(db, mapping, alias, &all_ns);
    if let Some(bound) = bound {
        let period_key = source
            .schema
            .bare
            .get("период")
            .cloned()
            .or_else(|| source.schema.bare.get("period").cloned());
        let Some(period_key) = period_key else {
            return Err(QueryError::Unsupported(format!(
                "{}: the sequence table '{}' has no period field",
                full, mapping.table
            )));
        };
        let key = period_key.to_lowercase();
        source.rows.retain(|row| match row.bare.get(&key) {
            Some(Value::Date(s)) | Some(Value::String(s)) => {
                parse_date_key(s).map(|k| k <= bound).unwrap_or(true)
            }
            _ => true,
        });
    }
    Ok(source)
}

/// Resolves a direct (non-virtual) source by object name, optionally with an
/// expected metadata kind from a 1C prefix (`Справочник.Номенклатура`).
fn build_direct_source(
    db: &Db,
    kind_hint: Option<&ObjectKind>,
    name: &str,
    alias: Option<&str>,
    actual_prefix: Option<&str>,
    ref_filter: Option<&RefPrefilter>,
    info_filter: Option<&InfoPrefilter>,
) -> Result<SourceData, QueryError> {
    let full = match actual_prefix {
        Some(p) => format!("{}.{}", p, name),
        None => name.to_string(),
    };
    let typed_build = |db: &Db,
                       kind: &ObjectKind,
                       obj: &MetadataObject,
                       alias: Option<&str>|
     -> Option<SourceData> {
        match kind {
            ObjectKind::Catalog => Some(build_catalog_source(db, obj, alias, ref_filter)),
            ObjectKind::Document => Some(build_document_source(db, obj, alias, ref_filter)),
            ObjectKind::Enumeration
                if db
                    .enumerations
                    .keys()
                    .any(|k| k.eq_ignore_ascii_case(&obj.name)) =>
            {
                Some(build_enumeration_source(db, obj, alias))
            }
            ObjectKind::AccumulationRegister => Some(build_register_source(db, obj, alias)),
            ObjectKind::InformationRegister => {
                Some(build_info_record_source(db, obj, alias, info_filter))
            }
            ObjectKind::AccountingRegister if !db.accounting_entries(&obj.name).is_empty() => {
                Some(build_accounting_source(db, obj, alias))
            }
            ObjectKind::ChartOfAccounts
            | ObjectKind::ChartOfCharacteristicTypes
            | ObjectKind::ChartOfCalculationTypes
            | ObjectKind::ExchangePlan
                if db.config.object_table_of_kind(&obj.name, kind).is_none()
                    || !db.object_items(&obj.name).is_empty() =>
            {
                Some(build_mapped_object_source(db, obj, alias))
            }
            ObjectKind::BusinessProcess | ObjectKind::Task => {
                Some(build_mapped_object_source(db, obj, alias))
            }
            _ => None,
        }
    };
    if let Some(kind) = kind_hint {
        let obj = find_object_of_kind(db, name, kind);
        if let Some(obj) = obj {
            if let Some(mut source) = typed_build(db, kind, obj, alias) {
                for ns in kind_qualified_namespaces(kind, &obj.name, actual_prefix) {
                    add_source_namespace(&mut source, &ns);
                }
                return Ok(source);
            }
        }
        if let Some(mapping) = db.config.object_table_of_kind(name, kind) {
            let extra = kind_qualified_namespaces(kind, &mapping.object, actual_prefix);
            return Ok(build_mapped_source(db, mapping, alias, &extra));
        }
        return Err(QueryError::UnknownTable(full));
    }
    if let Some(obj) = find_object(db, name) {
        if let Some(mut source) = typed_build(db, &obj.kind, obj, alias) {
            for ns in kind_qualified_namespaces(&obj.kind, &obj.name, None) {
                add_source_namespace(&mut source, &ns);
            }
            return Ok(source);
        }
        if let Some(mapping) = db.config.object_table_of_kind(name, &obj.kind) {
            let extra = kind_qualified_namespaces(&obj.kind, &obj.name, None);
            return Ok(build_mapped_source(db, mapping, alias, &extra));
        }
        if let Some(table) = resolve_raw_table(db, std::slice::from_ref(&name.to_string())) {
            return Ok(build_raw_source(table, alias));
        }
        return Err(QueryError::UnknownTable(name.to_string()));
    }
    if let Some(mapping) = db.config.object_table(name) {
        let extra = kind_qualified_namespaces(&mapping.kind, &mapping.object, None);
        return Ok(build_mapped_source(db, mapping, alias, &extra));
    }
    if let Some(table) = resolve_raw_table(db, std::slice::from_ref(&name.to_string())) {
        return Ok(build_raw_source(table, alias));
    }
    Err(QueryError::UnknownTable(name.to_string()))
}

fn tabular_extra_namespaces(
    kind: &ObjectKind,
    mapping: &ObjectTableMapping,
    tm: &TabularTableMapping,
    actual_prefix: Option<&str>,
) -> Vec<String> {
    let mut extra = kind_qualified_namespaces(kind, &mapping.object, actual_prefix);
    let (ru, en) = kind_query_prefixes(kind);
    for prefix in [actual_prefix.unwrap_or(""), ru, en] {
        if !prefix.is_empty() {
            extra.push(format!(
                "{}.{}.{}",
                prefix.to_lowercase(),
                mapping.object.to_lowercase(),
                tm.section.to_lowercase()
            ));
        }
    }
    extra
}

fn reject_source_args(src: &SourceRef, full: &str) -> Result<(), QueryError> {
    if !src.args.is_empty() {
        return Err(QueryError::Unsupported(format!(
            "arguments are not supported for source {}",
            full
        )));
    }
    Ok(())
}

fn build_source(env: &EvalEnv, src: &SourceRef) -> Result<SourceData, QueryError> {
    build_source_filtered(env, src, None, None)
}

fn build_source_filtered(
    env: &EvalEnv,
    src: &SourceRef,
    ref_filter: Option<&RefPrefilter>,
    info_filter: Option<&InfoPrefilter>,
) -> Result<SourceData, QueryError> {
    let names = source_rls_names(env, src);
    let mut source = build_source_inner(env, src, ref_filter, info_filter)?;
    if !names.is_empty() {
        apply_rls_filter(env.db, &mut source, &names);
    }
    Ok(source)
}

/// Candidate logical object names of a query source for matching RLS
/// restrictions: the source path, metadata object name, mapped raw table names
/// and tabular table names (all checked case-insensitively).
fn source_rls_names(env: &EvalEnv, src: &SourceRef) -> Vec<String> {
    let db = env.db;
    if src.subquery.is_some() || src.param.is_some() || src.path.is_empty() {
        return Vec::new();
    }
    if src.path.len() == 1 && src.path[0].eq_ignore_ascii_case(SELECT_WITHOUT_FROM) {
        return Vec::new();
    }
    if src.path.len() == 1
        && src.args.is_empty()
        && env.temps.contains_key(&src.path[0].to_lowercase())
    {
        return Vec::new();
    }
    let mut names: Vec<String> = Vec::new();
    let mut push = |name: &str| {
        let name = name.trim();
        if !name.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            names.push(name.to_string());
        }
    };
    push(&src.path.join("."));
    if is_raw_prefix(&src.path[0]) {
        if src.path.len() >= 2 {
            push(&src.path[1..].join("_"));
            push(&src.path[1..].join("."));
            if src.path.len() == 2 {
                push(&src.path[1]);
            }
        }
        if let Some(table) = resolve_raw_table(db, &src.path) {
            push(&table.name);
            push(&table.schema_name);
        }
        return names;
    }
    let parsed_prefix = if src.path.len() >= 2 {
        kind_prefix_kind(&src.path[0])
    } else {
        None
    };
    let (object_name, tail): (&str, &[String]) = if parsed_prefix.is_some() {
        (src.path[1].as_str(), &src.path[2..])
    } else {
        (src.path[0].as_str(), &src.path[1..])
    };
    push(object_name);
    if !tail.is_empty() {
        push(&tail.join("."));
        push(&format!("{}_{}", object_name, tail.join("_")));
    }
    if let Some(obj) = find_object(db, object_name) {
        push(&obj.name);
    }
    let target_obj = match &parsed_prefix {
        Some(kind) => find_object_of_kind(db, object_name, kind),
        None => find_object(db, object_name),
    };
    let target_mapping = match &parsed_prefix {
        Some(kind) => db.config.object_table_of_kind(object_name, kind),
        None => target_obj
            .and_then(|o| db.config.object_table_of_kind(object_name, &o.kind))
            .or_else(|| db.config.object_table(object_name)),
    };
    if let Some(mapping) = target_mapping {
        push(&mapping.object);
        push(&mapping.table);
        if let Some(tail0) = tail.first() {
            if let Some(tm) = mapping.tabular_section(tail0) {
                push(&tm.table);
                push(&tm.section);
            }
        }
    }
    if let Some(mapping) = db.config.object_table(object_name) {
        push(&mapping.object);
        push(&mapping.table);
    }
    let raw_name = if tail.is_empty() {
        object_name.to_string()
    } else {
        format!("{}_{}", object_name, tail.join("_"))
    };
    if let Some(table) = lookup_raw_table(db, &raw_name) {
        push(&table.name);
        push(&table.schema_name);
    }
    if let Some(table) = resolve_raw_table(db, &src.path) {
        push(&table.name);
        push(&table.schema_name);
    }
    names
}

/// Applies row-level security restrictions of the current session user to a
/// query source: rows for which no restriction expression returns `true` are
/// removed (fail-closed). Without registered users or for administrators the
/// source is unchanged; with users configured and no logged-in user all rows
/// are removed.
fn apply_rls_filter(db: &Db, source: &mut SourceData, names: &[String]) {
    if !db.rights.has_users() {
        return;
    }
    if db.row_access_denied() {
        source.rows.clear();
        return;
    }
    if db.is_admin_session() {
        return;
    }
    let Some(user) = db.current_user() else {
        source.rows.clear();
        return;
    };
    let mut expressions: Vec<(String, String)> = Vec::new();
    for name in names {
        for expression in db.rights.row_restrictions_for(user, name) {
            if !expressions
                .iter()
                .any(|(existing_name, existing)| existing_name == name && existing == &expression)
            {
                expressions.push((name.clone(), expression));
            }
        }
    }
    if expressions.is_empty() {
        return;
    }
    let session_params = db.session_parameters();
    let templates = db.rls_templates();
    let compiled: Vec<CompiledRestriction> = expressions
        .iter()
        .filter_map(|(name, expression)| {
            let context =
                crate::meta::rights::RlsExpansionContext::with_table_name(name.as_str());
            CompiledRestriction::parse_with_context_names(
                expression,
                session_params,
                templates,
                &context,
            )
            .ok()
        })
        .collect();
    if compiled.is_empty() {
        source.rows.clear();
        return;
    }
    source.rows.retain(|row| {
        compiled
            .iter()
            .any(|restriction| restriction.matches_with_params(&row.bare, session_params))
    });
}

fn ref_keys_from_value(value: &Value) -> Option<HashSet<String>> {
    match value {
        Value::Ref(r) => {
            let mut keys = HashSet::new();
            keys.insert(r.key.clone());
            Some(keys)
        }
        Value::Array(items) => {
            let mut keys = HashSet::new();
            for item in items {
                match item {
                    Value::Ref(r) => {
                        keys.insert(r.key.clone());
                    }
                    _ => return None,
                }
            }
            Some(keys)
        }
        _ => None,
    }
}

fn is_source_ref_path(path: &[String], src: &SourceRef, object_name: &str) -> bool {
    let Some(last) = path.last() else {
        return false;
    };
    if !names_eq(last, "ссылка") && !names_eq(last, "ref") {
        return false;
    }
    if path.len() == 1 {
        return true;
    }
    if path.len() == 2 {
        if let Some(alias) = src.alias.as_deref() {
            if names_eq(alias, &path[0]) {
                return true;
            }
        }
        return names_eq(&path[0], object_name);
    }
    if path.len() == 3 && names_eq(&path[1], object_name) {
        return matches!(
            path[0].to_lowercase().as_str(),
            "справочник" | "catalog" | "документ" | "document"
        );
    }
    false
}

fn collect_and_conjuncts<'a>(expr: &'a Expr, out: &mut Vec<&'a Expr>) {
    match expr {
        Expr::Binary {
            op: BinOp::And,
            left,
            right,
        } => {
            collect_and_conjuncts(left, out);
            collect_and_conjuncts(right, out);
        }
        other => out.push(other),
    }
}

fn param_ref_filter(
    expr: &Expr,
    path: &[String],
    src: &SourceRef,
    object_name: &str,
    env: &EvalEnv,
) -> Option<HashSet<String>> {
    if !is_source_ref_path(path, src, object_name) {
        return None;
    }
    let Expr::Param(param) = expr else {
        return None;
    };
    let value = lookup_param(env.params, param)?;
    ref_keys_from_value(value)
}

/// Extracts a sound superset filter for a simple direct-catalog query
/// `WHERE <Ссылка> = &Refs` / `WHERE <Ссылка> В (&Refs)` so large catalogs
/// don't have to build every row for frequent reference lookups.
fn extract_ref_prefilter(query: &Query, env: &EvalEnv) -> Option<RefPrefilter> {
    let src = &query.source;
    if src.subquery.is_some() || src.param.is_some() || !src.args.is_empty() {
        return None;
    }
    if src.path.is_empty() {
        return None;
    }
    if src.path.len() == 1
        && (src.path[0].eq_ignore_ascii_case(SELECT_WITHOUT_FROM)
            || env.temps.contains_key(&src.path[0].to_lowercase())
            || is_raw_prefix(&src.path[0]))
    {
        return None;
    }
    let parsed_prefix = if src.path.len() >= 2 {
        kind_prefix_kind(&src.path[0])
    } else {
        None
    };
    let (object_name, tail) = match &parsed_prefix {
        Some(_) => {
            if src.path.len() < 2 {
                return None;
            }
            (src.path[1].as_str(), &src.path[2..])
        }
        None => (src.path[0].as_str(), &src.path[1..]),
    };
    if !tail.is_empty() {
        return None;
    }
    let obj = match &parsed_prefix {
        Some(kind) => find_object_of_kind(env.db, object_name, kind)?,
        None => find_object(env.db, object_name)?,
    };
    if obj.kind != ObjectKind::Catalog {
        return None;
    }
    let where_expr = query.where_expr.as_ref()?;
    let mut conjuncts = Vec::new();
    collect_and_conjuncts(where_expr, &mut conjuncts);
    for conjunct in conjuncts {
        match conjunct {
            Expr::Binary {
                op: BinOp::Eq,
                left,
                right,
            } => {
                if let Expr::Field(path) = left.as_ref() {
                    if query.joins.is_empty() || path.len() > 1 {
                        if let Some(keys) =
                            param_ref_filter(right, path, src, &obj.name, env)
                        {
                            return Some(RefPrefilter {
                                table: obj.name.clone(),
                                keys,
                            });
                        }
                    }
                }
                if let Expr::Field(path) = right.as_ref() {
                    if query.joins.is_empty() || path.len() > 1 {
                        if let Some(keys) =
                            param_ref_filter(left, path, src, &obj.name, env)
                        {
                            return Some(RefPrefilter {
                                table: obj.name.clone(),
                                keys,
                            });
                        }
                    }
                }
            }
            Expr::InList { expr, list } => {
                if let Expr::Field(path) = expr.as_ref() {
                    if !is_source_ref_path(path, src, &obj.name)
                        || (!query.joins.is_empty() && path.len() == 1)
                    {
                        continue;
                    }
                    let mut keys = HashSet::new();
                    let mut all_params = true;
                    for item in list {
                        let Expr::Param(param) = item else {
                            all_params = false;
                            break;
                        };
                        let Some(value) = lookup_param(env.params, param) else {
                            all_params = false;
                            break;
                        };
                        let Some(found) = ref_keys_from_value(value) else {
                            all_params = false;
                            break;
                        };
                        keys.extend(found);
                    }
                    if all_params {
                        return Some(RefPrefilter {
                            table: obj.name.clone(),
                            keys,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn source_field_path_name(path: &[String], src: &SourceRef, object_name: &str) -> Option<String> {
    match path {
        [field] => Some(field.clone()),
        [ns, field] => {
            let alias_matches = src.alias.as_deref().is_some_and(|a| names_eq(a, ns));
            if alias_matches || names_eq(ns, object_name) {
                Some(field.clone())
            } else {
                None
            }
        }
        [prefix, object, field] if names_eq(object, object_name) => {
            let p = prefix.to_lowercase();
            if p == "регистрсведений" || p == "informationregister" {
                Some(field.clone())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Extracts a sound pushdown filter for a direct information-register query
/// `WHERE <dimension> = &Param` so repeated point lookups do not build rows
/// for every record of the register.
fn extract_info_prefilter(query: &Query, env: &EvalEnv) -> Option<InfoPrefilter> {
    if !query.joins.is_empty() {
        return None;
    }
    let src = &query.source;
    if src.subquery.is_some() || src.param.is_some() || !src.args.is_empty() || src.path.is_empty()
    {
        return None;
    }
    let parsed_prefix = if src.path.len() >= 2 {
        kind_prefix_kind(&src.path[0])
    } else {
        None
    };
    let (object_name, tail) = match &parsed_prefix {
        Some(_) => (src.path[1].as_str(), &src.path[2..]),
        None => (src.path[0].as_str(), &src.path[1..]),
    };
    if !tail.is_empty() {
        return None;
    }
    let obj = match &parsed_prefix {
        Some(kind) => find_object_of_kind(env.db, object_name, kind)?,
        None => find_object(env.db, object_name)?,
    };
    if obj.kind != ObjectKind::InformationRegister {
        return None;
    }
    let where_expr = query.where_expr.as_ref()?;
    let mut conjuncts = Vec::new();
    collect_and_conjuncts(where_expr, &mut conjuncts);
    let mut conditions = Vec::new();
    for conjunct in conjuncts {
        let Expr::Binary {
            op: BinOp::Eq,
            left,
            right,
        } = conjunct
        else {
            continue;
        };
        let (path, param) = match (left.as_ref(), right.as_ref()) {
            (Expr::Field(path), Expr::Param(param)) => (path, param),
            (Expr::Param(param), Expr::Field(path)) => (path, param),
            _ => continue,
        };
        let Some(field) = source_field_path_name(path, src, &obj.name) else {
            continue;
        };
        let canonical = if names_eq(&field, "Период") || names_eq(&field, "Регистратор") {
            field
        } else if let Some(attr) = obj.attributes.iter().find(|a| names_eq(&a.name, &field)) {
            attr.name.clone()
        } else {
            continue;
        };
        let Some(value) = lookup_param(env.params, param) else {
            continue;
        };
        // Only push down plain scalar equality; Null/Undefined and collection
        // parameters keep the generic WHERE evaluation path.
        if !matches!(
            value,
            Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Ref(_) | Value::Date(_)
        ) {
            continue;
        }
        conditions.push((canonical, value.clone()));
    }
    if conditions.is_empty() {
        None
    } else {
        Some(InfoPrefilter {
            table: obj.name.clone(),
            conditions,
        })
    }
}
fn build_source_inner(
    env: &EvalEnv,
    src: &SourceRef,
    ref_filter: Option<&RefPrefilter>,
    info_filter: Option<&InfoPrefilter>,
) -> Result<SourceData, QueryError> {
    if src.path.len() == 1
        && src.path[0].eq_ignore_ascii_case(SELECT_WITHOUT_FROM)
        && src.args.is_empty()
        && src.subquery.is_none()
        && src.param.is_none()
    {
        // `ВЫБРАТЬ ...` without FROM: one row with no columns.
        return Ok(SourceData {
            schema: SourceSchema::default(),
            columns: Vec::new(),
            rows: vec![RowData::default()],
        });
    }
    if let Some(sub) = &src.subquery {
        let result = execute_query_ctx(env.db, sub, env.params, env.temps)?;
        return Ok(build_subquery_source(result, src.alias.as_deref()));
    }
    if let Some(param) = &src.param {
        return build_param_table_source(env, param, src.alias.as_deref());
    }
    // Temporary table from the current package.
    if src.path.len() == 1 && src.args.is_empty() {
        if let Some(result) = env.temps.get(&src.path[0].to_lowercase()) {
            return Ok(build_temp_source(
                result,
                &src.path[0],
                src.alias.as_deref(),
            ));
        }
    }
    let db = env.db;
    let full = src.path.join(".");
    // Explicit raw table source: `raw.Reference53`, `сырые.Document56_VT57`,
    // `raw.Document56.VT57`.
    if is_raw_prefix(&src.path[0]) {
        reject_source_args(src, &full)?;
        return resolve_raw_table(db, &src.path)
            .map(|table| build_raw_source(table, src.alias.as_deref()))
            .ok_or(QueryError::UnknownTable(full));
    }
    // Split `[KindPrefix, Object, Tail...]` / `[Object, Tail...]`.
    let parsed_prefix = if src.path.len() >= 2 {
        kind_prefix_kind(&src.path[0])
    } else {
        None
    };
    let (prefix_kind, object_name, tail, actual_prefix): (
        Option<ObjectKind>,
        &str,
        &[String],
        Option<&str>,
    ) = if let Some(kind) = parsed_prefix {
        (
            Some(kind),
            src.path[1].as_str(),
            &src.path[2..],
            Some(src.path[0].as_str()),
        )
    } else {
        (
            None,
            src.path[0].as_str(),
            &src.path[1..],
            None,
        )
    };
    let target_obj = match &prefix_kind {
        Some(kind) => find_object_of_kind(db, object_name, kind),
        None => find_object(db, object_name),
    };
    let target_mapping = match &prefix_kind {
        Some(kind) => db.config.object_table_of_kind(object_name, kind),
        None => target_obj
            .and_then(|o| db.config.object_table_of_kind(object_name, &o.kind))
            .or_else(|| db.config.object_table(object_name)),
    };
    if let Some(_kind) = &prefix_kind {
        let valid_kind = target_obj.is_some() || target_mapping.is_some();
        if !valid_kind {
            return Err(QueryError::UnknownTable(full));
        }
    }
    let target_kind: Option<ObjectKind> = prefix_kind
        .clone()
        .or_else(|| target_obj.map(|o| o.kind.clone()))
        .or_else(|| target_mapping.map(|m| m.kind.clone()));

    if tail.is_empty() {
        reject_source_args(src, &full)?;
        return build_direct_source(
            db,
            prefix_kind.as_ref(),
            object_name,
            src.alias.as_deref(),
            actual_prefix,
            ref_filter,
            info_filter,
        );
    }
    if tail.len() > 1 {
        return Err(QueryError::UnknownTable(full));
    }
    let tail0 = &tail[0];
    let kind_for_virtual = target_kind.clone();
    if let Some(kind) = &kind_for_virtual {
        match kind {
            ObjectKind::AccumulationRegister => {
                if let Some(vkind) = virtual_table_kind(tail0) {
                    let obj = target_obj
                        .filter(|o| o.kind == ObjectKind::AccumulationRegister)
                        .ok_or_else(|| QueryError::UnknownTable(full.clone()))?;
                    return build_virtual_source(
                        db,
                        obj,
                        src.alias.as_deref(),
                        &src.args,
                        env,
                        vkind,
                    );
                }
            }
            ObjectKind::InformationRegister => {
                if let Some(slice) = info_slice_kind(tail0) {
                    let obj = target_obj
                        .filter(|o| o.kind == ObjectKind::InformationRegister)
                        .ok_or_else(|| QueryError::UnknownTable(full.clone()))?;
                    let mut source = build_info_slice_source(
                        db,
                        obj,
                        src.alias.as_deref(),
                        &src.args,
                        env,
                        slice,
                    )?;
                    let (vru, ven) = match slice {
                        InfoSliceKind::Last => ("срезпоследних", "slicelast"),
                        InfoSliceKind::First => ("срезпервых", "slicefirst"),
                    };
                    for ns in virtual_qualified_namespaces(
                        &ObjectKind::InformationRegister,
                        &obj.name,
                        actual_prefix,
                        vru,
                        ven,
                    ) {
                        add_source_namespace(&mut source, &ns);
                    }
                    return Ok(source);
                }
            }
            ObjectKind::AccountingRegister => {
                let supported =
                    "Остатки, Обороты, ОстаткиИОбороты, ОборотыДтКт, ДвиженияССубконто";
                if let Some(vkind) = accounting_virtual_kind(tail0) {
                    let Some(mapping) = target_mapping else {
                        return Err(QueryError::Unsupported(format!(
                            "accounting register '{}' has no table mapping (load a .dt dump or query the raw table directly); supported virtual tables: {}",
                            object_name, supported
                        )));
                    };
                    return build_accounting_virtual_source(
                        db,
                        object_name,
                        mapping,
                        src.alias.as_deref(),
                        &src.args,
                        env,
                        vkind,
                        actual_prefix,
                    );
                }
                return Err(QueryError::Unsupported(format!(
                    "unknown virtual table '{}' of accounting register '{}' (supported: {})",
                    tail0, object_name, supported
                )));
            }
            ObjectKind::CalculationRegister => {
                let supported = "Остатки, Обороты, ОстаткиИОбороты, ДанныеГрафика, БазаНачисления";
                if let Some(vkind) = calc_virtual_kind(tail0) {
                    let Some(mapping) = target_mapping else {
                        return Err(QueryError::Unsupported(format!(
                            "calculation register '{}' has no table mapping (load a .dt dump); supported virtual tables: {}",
                            object_name, supported
                        )));
                    };
                    return build_calculation_virtual_source(
                        db,
                        object_name,
                        mapping,
                        src.alias.as_deref(),
                        &src.args,
                        env,
                        vkind,
                        actual_prefix,
                    );
                }
                if tail0.eq_ignore_ascii_case("ДанныеГрафика") || tail0.eq_ignore_ascii_case("ScheduleData") {
                    return build_calculation_schedule_data_source(db, object_name, src.alias.as_deref(), env);
                }
                if tail0.eq_ignore_ascii_case("ФактическийПериодДействия")
                    || tail0.eq_ignore_ascii_case("ActualActionPeriod")
                {
                    let source = build_calculation_actual_period_source(
                        db,
                        object_name,
                        src.alias.as_deref(),
                        actual_prefix,
                    )?;
                    let condition = src.args.get(0).and_then(|a| a.as_ref());
                    return apply_virtual_condition(source, condition, env);
                }
                if tail0.eq_ignore_ascii_case("БазаНачисления") || tail0.eq_ignore_ascii_case("BaseCalculation") {
                    return build_calculation_base_source(db, object_name, src.alias.as_deref(), env);
                }
                if tail0.eq_ignore_ascii_case("Перерасчет") || tail0.eq_ignore_ascii_case("Recalculation") {
                    return build_calculation_recalc_source(db, object_name, src.alias.as_deref());
                }
                if is_unsupported_calc_virtual(tail0) {
                    return Err(QueryError::Unsupported(format!(
                        "virtual table '{}' of calculation register '{}' is not modeled (supported aggregates: {})",
                        tail0, object_name, supported
                    )));
                }
                return Err(QueryError::Unsupported(format!(
                    "unknown virtual table '{}' of calculation register '{}' (supported: {})",
                    tail0, object_name, supported
                )));
            }
            ObjectKind::Sequence => {
                if is_sequence_boundaries(tail0) {
                    let Some(mapping) = target_mapping else {
                        return Err(QueryError::Unsupported(format!(
                            "sequence '{}' has no table mapping (load a .dt dump); query the raw table directly",
                            object_name
                        )));
                    };
                    let extra = kind_qualified_namespaces(
                        &ObjectKind::Sequence,
                        object_name,
                        actual_prefix,
                    );
                    return build_sequence_boundaries_source(
                        db,
                        mapping,
                        src.alias.as_deref(),
                        &src.args,
                        env,
                        &extra,
                    );
                }
                return Err(QueryError::Unsupported(format!(
                    "unknown virtual table '{}' of sequence '{}' (supported: ГраницыПоследовательности)",
                    tail0, object_name
                )));
            }
            _ => {}
        }
        // Tabular section of a typed document (priority when it has rows) or
        // a mapped object/raw sub-table.
        if let Some(obj) = target_obj {
            if matches!(
                obj.kind,
                ObjectKind::Document
                    | ObjectKind::Catalog
                    | ObjectKind::BusinessProcess
                    | ObjectKind::Task
                    | ObjectKind::ChartOfAccounts
                    | ObjectKind::ChartOfCharacteristicTypes
                    | ObjectKind::ChartOfCalculationTypes
                    | ObjectKind::ExchangePlan
                    | ObjectKind::FilterCriterion
            ) {
                if let Some(ts) = obj
                    .tabular_sections
                    .iter()
                    .find(|t| t.name.eq_ignore_ascii_case(tail0))
                {
                    // If the typed storage has no tabular rows (for example a
                    // .cf metadata configuration used with raw tables), fall
                    // back to the mapped raw sub-table when it is loaded.
                    let typed_has_rows = match obj.kind {
                        ObjectKind::Catalog => db
                            .catalog_items(&obj.name)
                            .iter()
                            .any(|c| !c.tabular_rows(&ts.name).is_empty()),
                        ObjectKind::Document => db
                            .documents(&obj.name)
                            .iter()
                            .any(|d| !d.tabular_rows(&ts.name).is_empty()),
                        _ => db
                            .object_items(&obj.name)
                            .iter()
                            .any(|i| !i.tabular_rows(&ts.name).is_empty()),
                    };
                    if !typed_has_rows {
                        if let Some(mapping) = target_mapping {
                            if let Some(tm) = mapping.tabular_section(tail0) {
                                if lookup_raw_table(db, &tm.table).is_some() {
                                    reject_source_args(src, &full)?;
                                    let extra = tabular_extra_namespaces(
                                        kind,
                                        mapping,
                                        tm,
                                        actual_prefix,
                                    );
                                    return Ok(build_mapped_tabular_source(
                                        db,
                                        mapping,
                                        tm,
                                        src.alias.as_deref(),
                                        &extra,
                                    ));
                                }
                            }
                        }
                    }
                    reject_source_args(src, &full)?;
                    let mut source = build_tabular_source(
                        db,
                        obj,
                        ts,
                        src.alias.as_deref(),
                        ref_filter,
                    );
                    for ns in kind_qualified_namespaces(kind, &obj.name, actual_prefix) {
                        add_source_namespace(&mut source, &ns);
                    }
                    let (ru, en) = kind_query_prefixes(kind);
                    for prefix in [actual_prefix.unwrap_or(""), ru, en] {
                        if !prefix.is_empty() {
                            let ns = format!(
                                "{}.{}.{}",
                                prefix.to_lowercase(),
                                obj.name.to_lowercase(),
                                ts.name.to_lowercase()
                            );
                            add_source_namespace(&mut source, &ns);
                        }
                    }
                    return Ok(source);
                }
            }
        }
        if let Some(mapping) = target_mapping {
            if let Some(tm) = mapping.tabular_section(tail0) {
                reject_source_args(src, &full)?;
                let extra = tabular_extra_namespaces(kind, mapping, tm, actual_prefix);
                return Ok(build_mapped_tabular_source(
                    db,
                    mapping,
                    tm,
                    src.alias.as_deref(),
                    &extra,
                ));
            }
        }
    }
    // Raw table fallback: `Document56.VT57`, `Owner.SubTable`, ...
    if let Some(table) = resolve_raw_table(db, &src.path) {
        reject_source_args(src, &full)?;
        return Ok(build_raw_source(table, src.alias.as_deref()));
    }
    Err(QueryError::UnknownTable(full))
}

fn resolve_field_canonical(
    schema: &SourceSchema,
    path: &[String],
) -> Result<String, QueryError> {
    if path.is_empty() {
        return Err(QueryError::Syntax("empty field reference".into()));
    }
    if path.len() == 1 {
        schema
            .bare
            .get(&path[0].to_lowercase())
            .cloned()
            .ok_or_else(|| QueryError::UnknownField(path[0].clone()))
    } else {
        let full = path
            .iter()
            .map(|s| s.to_lowercase())
            .collect::<Vec<_>>()
            .join(".");
        if let Some(canonical) = schema.bare.get(&full) {
            return Ok(canonical.clone());
        }
        let ns = path[..path.len() - 1]
            .iter()
            .map(|s| s.to_lowercase())
            .collect::<Vec<_>>()
            .join(".");
        let field = path[path.len() - 1].to_lowercase();
        if let Some(canonical) = schema.namespaces.get(&ns).and_then(|m| m.get(&field)) {
            return Ok(canonical.clone());
        }
        for split in 1..path.len() {
            let ns = path[..split]
                .iter()
                .map(|s| s.to_lowercase())
                .collect::<Vec<_>>()
                .join(".");
            let field = path[split..]
                .iter()
                .map(|s| s.to_lowercase())
                .collect::<Vec<_>>()
                .join(".");
            if let Some(canonical) = schema.namespaces.get(&ns).and_then(|m| m.get(&field)) {
                return Ok(canonical.clone());
            }
        }
        // Dotted reference field (`Клиент.Наименование`) or alias-qualified
        // reference field (`Т.Клиент.Наименование`): the prefix is a known
        // column, the rest is resolved at run time against the referenced
        // object.
        if schema.bare.contains_key(&path[0].to_lowercase()) {
            return Ok(path[path.len() - 1].clone());
        }
        if path.len() >= 3 {
            let first_ns = path[0].to_lowercase();
            let second = path[1].to_lowercase();
            if schema
                .namespaces
                .get(&first_ns)
                .map(|m| m.contains_key(&second))
                .unwrap_or(false)
            {
                return Ok(path[path.len() - 1].clone());
            }
        }
        Err(QueryError::UnknownField(path.join(".")))
    }
}

fn validate_expr(expr: &Expr, schema: &SourceSchema) -> Result<(), QueryError> {
    validate_expr_full(expr, schema, None)
}

fn validate_expr_full(
    expr: &Expr,
    schema: &SourceSchema,
    aliases: Option<&[String]>,
) -> Result<(), QueryError> {
    match expr {
        Expr::Field(path) => {
            if let Some(aliases) = aliases {
                if path.len() == 1 {
                    let want = path[0].to_lowercase();
                    if aliases.iter().any(|a| a.to_lowercase() == want) {
                        return Ok(());
                    }
                }
            }
            resolve_field_canonical(schema, path)?;
            Ok(())
        }
        Expr::Unary { expr, .. } => validate_expr_full(expr, schema, aliases),
        Expr::IsNull { expr, .. } => validate_expr_full(expr, schema, aliases),
        Expr::Cast { expr, .. } | Expr::Deref { expr, .. } => {
            validate_expr_full(expr, schema, aliases)
        }
        Expr::ValueRef(_) => Ok(()),
        Expr::Case {
            operand,
            whens,
            else_expr,
        } => {
            if let Some(op) = operand {
                validate_expr_full(op, schema, aliases)?;
            }
            for (cond, value) in whens {
                validate_expr_full(cond, schema, aliases)?;
                validate_expr_full(value, schema, aliases)?;
            }
            if let Some(e) = else_expr {
                validate_expr_full(e, schema, aliases)?;
            }
            Ok(())
        }
        Expr::Func { name, args } => {
            let lower = name.to_lowercase();
            if matches!(lower.as_str(), "типзначения" | "valuetype" | "type") {
                // `ТИПЗНАЧЕНИЯ(Справочник.X)` takes a type reference, not a
                // dataset field: accept multi-part paths without validation.
                for (i, arg) in args.iter().enumerate() {
                    if i == 0 {
                        match arg {
                            Expr::Field(path) if path.len() > 1 => {}
                            Expr::Field(path)
                                if matches!(
                                    path[0].to_lowercase().as_str(),
                                    "строка"
                                        | "string"
                                        | "число"
                                        | "number"
                                        | "дата"
                                        | "date"
                                        | "булево"
                                        | "boolean"
                                ) => {}
                            other => validate_expr_full(other, schema, aliases)?,
                        }
                    } else {
                        validate_expr_full(arg, schema, aliases)?;
                    }
                }
                return Ok(());
            }
            let period_arg_index = match lower.as_str() {
                "добавитькдате"
                | "adddate"
                | "началопериода"
                | "beginofperiod"
                | "конецпериода"
                | "endofperiod" => Some(1),
                "разностьдат" | "datediff" => Some(2),
                _ => None,
            };
            for (i, arg) in args.iter().enumerate() {
                if Some(i) == period_arg_index {
                    let is_keyword = match arg {
                        Expr::Str(_) => true,
                        Expr::Field(path) if path.len() == 1 => {
                            is_period_unit_keyword(&path[0])
                        }
                        _ => false,
                    };
                    if is_keyword {
                        continue;
                    }
                }
                validate_expr_full(arg, schema, aliases)?;
            }
            Ok(())
        }
        Expr::Tuple(items) => {
            for item in items {
                validate_expr_full(item, schema, aliases)?;
            }
            Ok(())
        }
        Expr::Binary { op, left, right } => {
            validate_expr_full(left, schema, aliases)?;
            if *op != BinOp::Refs {
                validate_expr_full(right, schema, aliases)?;
            }
            Ok(())
        }
        Expr::InList { expr, list } => {
            validate_expr_full(expr, schema, aliases)?;
            for item in list {
                validate_expr_full(item, schema, aliases)?;
            }
            Ok(())
        }
        Expr::InSubquery { expr, .. } => {
            validate_expr_full(expr, schema, aliases)
        }
        Expr::Between { expr, low, high } => {
            validate_expr_full(expr, schema, aliases)?;
            validate_expr_full(low, schema, aliases)?;
            validate_expr_full(high, schema, aliases)
        }
        Expr::Like { expr, pattern, escape } => {
            validate_expr_full(expr, schema, aliases)?;
            validate_expr_full(pattern, schema, aliases)?;
            if let Some(escape) = escape {
                validate_expr_full(escape, schema, aliases)?;
            }
            Ok(())
        }
        Expr::Aggregate { arg, .. } => {
            if let Some(a) = arg {
                if has_aggregate(a) {
                    return Err(QueryError::Unsupported(
                        "nested aggregate functions are not supported".into(),
                    ));
                }
                validate_expr_full(a, schema, aliases)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn has_aggregate(expr: &Expr) -> bool {
    match expr {
        Expr::Aggregate { .. } => true,
        Expr::Unary { expr, .. }
        | Expr::IsNull { expr, .. }
        | Expr::Cast { expr, .. }
        | Expr::Deref { expr, .. } => has_aggregate(expr),
        Expr::Case {
            operand,
            whens,
            else_expr,
        } => {
            operand.as_deref().map(has_aggregate).unwrap_or(false)
                || whens
                    .iter()
                    .any(|(c, v)| has_aggregate(c) || has_aggregate(v))
                || else_expr.as_deref().map(has_aggregate).unwrap_or(false)
        }
        Expr::Func { args, .. } => args.iter().any(has_aggregate),
        Expr::Binary { op, left, right } => {
            has_aggregate(left) || (*op != BinOp::Refs && has_aggregate(right))
        }
        Expr::Tuple(items) => items.iter().any(has_aggregate),
        Expr::InList { expr, list } => {
            has_aggregate(expr) || list.iter().any(has_aggregate)
        }
        Expr::InSubquery { expr, .. } => has_aggregate(expr),
        Expr::Between { expr, low, high } => {
            has_aggregate(expr) || has_aggregate(low) || has_aggregate(high)
        }
        Expr::Like { expr, pattern, escape } => {
            has_aggregate(expr)
                || has_aggregate(pattern)
                || escape.as_deref().map(has_aggregate).unwrap_or(false)
        }
        _ => false,
    }
}

fn reject_aggregate(expr: Option<&Expr>, place: &str) -> Result<(), QueryError> {
    if let Some(e) = expr {
        if has_aggregate(e) {
            return Err(QueryError::Unsupported(format!(
                "aggregate functions are not allowed in {}",
                place
            )));
        }
    }
    Ok(())
}

fn combine_schemas(left: &SourceSchema, right: &SourceSchema) -> SourceSchema {
    let mut out = left.clone();
    for (k, v) in &right.bare {
        out.bare.entry(k.clone()).or_insert_with(|| v.clone());
    }
    for (ns, fields) in &right.namespaces {
        let entry = out.namespaces.entry(ns.clone()).or_default();
        for (k, v) in fields {
            entry.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    out
}

/// Unmatched outer-join side: every column is SQL NULL (1C shows NULL for
/// missing right/left fields, not Undefined).
fn empty_row(schema: &SourceSchema) -> RowData {
    let mut bare = BTreeMap::new();
    for k in schema.bare.keys() {
        bare.insert(k.clone(), Value::Null);
    }
    let mut namespaces = BTreeMap::new();
    for (ns, fields) in &schema.namespaces {
        let mut map = BTreeMap::new();
        for k in fields.keys() {
            map.insert(k.clone(), Value::Null);
        }
        namespaces.insert(ns.clone(), map);
    }
    RowData { bare, namespaces }
}

fn combine_rows(left: &RowData, right: &RowData) -> RowData {
    let mut bare = left.bare.clone();
    for (k, v) in &right.bare {
        bare.entry(k.clone()).or_insert_with(|| v.clone());
    }
    let mut namespaces = left.namespaces.clone();
    for (ns, map) in &right.namespaces {
        let entry = namespaces.entry(ns.clone()).or_default();
        for (k, v) in map {
            entry.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    RowData { bare, namespaces }
}

/// Combine an all-Undefined left row with a real right row for RIGHT JOIN;
/// right values take precedence while left aliases remain addressable as
/// Undefined.
fn combine_rows_right_unmatched(empty_left: &RowData, right: &RowData) -> RowData {
    let mut bare = right.bare.clone();
    for (k, v) in &empty_left.bare {
        bare.entry(k.clone()).or_insert_with(|| v.clone());
    }
    let mut namespaces = right.namespaces.clone();
    for (ns, map) in &empty_left.namespaces {
        let entry = namespaces.entry(ns.clone()).or_default();
        for (k, v) in map {
            entry.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    RowData { bare, namespaces }
}

fn schema_has_field(schema: &SourceSchema, path: &[String]) -> bool {
    match path {
        [name] => schema.bare.contains_key(&name.to_lowercase()),
        [ns, name] => schema
            .namespaces
            .get(&ns.to_lowercase())
            .map_or(false, |m| m.contains_key(&name.to_lowercase())),
        _ => false,
    }
}

fn is_join_right_ref_path(path: &[String], src: &SourceRef, object_name: &str) -> bool {
    let Some(last) = path.last() else {
        return false;
    };
    if !names_eq(last, "ссылка") && !names_eq(last, "ref") {
        return false;
    }
    match path.len() {
        2 => src
            .alias
            .as_deref()
            .map_or(false, |a| names_eq(a, &path[0]))
            || names_eq(&path[0], object_name),
        3 => names_eq(&path[1], object_name),
        _ => false,
    }
}

/// Resolves a joined catalog/document source (direct or tabular section) to
/// the metadata table whose item rows can be prefiltered by a join key.
fn join_right_catalog_table(env: &EvalEnv, src: &SourceRef) -> Option<String> {
    if src.subquery.is_some()
        || src.param.is_some()
        || !src.args.is_empty()
        || src.path.is_empty()
    {
        return None;
    }
    if src.path.len() == 1
        && (env.temps.contains_key(&src.path[0].to_lowercase()) || is_raw_prefix(&src.path[0]))
    {
        return None;
    }
    let parsed_prefix = if src.path.len() >= 2 {
        kind_prefix_kind(&src.path[0])
    } else {
        None
    };
    let (object_name, tail) = match &parsed_prefix {
        Some(_) => (src.path[1].as_str(), &src.path[2..]),
        None => (src.path[0].as_str(), &src.path[1..]),
    };
    if tail.len() > 1 {
        return None;
    }
    let obj = match &parsed_prefix {
        Some(kind) => find_object_of_kind(env.db, object_name, kind)?,
        None => find_object(env.db, object_name)?,
    };
    if obj.kind != ObjectKind::Catalog && obj.kind != ObjectKind::Document {
        return None;
    }
    if let Some(tail0) = tail.first() {
        if !obj
            .tabular_sections
            .iter()
            .any(|ts| names_eq(&ts.name, tail0))
        {
            return None;
        }
    }
    Some(obj.name.clone())
}

/// For INNER/LEFT joins with `ON right.Ссылка = left.<field>`, restrict the
/// right source to the reference keys present in the left rows. Such a
/// restriction is a sound superset for both inner and left joins.
fn extract_join_ref_filter(
    left: &SourceData,
    on: &Expr,
    right_table: &str,
    right_src: &SourceRef,
) -> Option<RefPrefilter> {
    let mut conjuncts = Vec::new();
    collect_and_conjuncts(on, &mut conjuncts);
    for conjunct in conjuncts {
        let Expr::Binary {
            op: BinOp::Eq,
            left: l,
            right: r,
        } = conjunct
        else {
            continue;
        };
        for (lp, rp) in [(l, r), (r, l)] {
            let (Expr::Field(lpath), Expr::Field(rpath)) = (lp.as_ref(), rp.as_ref()) else {
                continue;
            };
            if !schema_has_field(&left.schema, lpath)
                || !is_join_right_ref_path(rpath, right_src, right_table)
            {
                continue;
            }
            let mut keys = HashSet::new();
            for row in &left.rows {
                if let Value::Ref(r) = lookup_field(row, lpath) {
                    keys.insert(r.key.clone());
                }
            }
            return Some(RefPrefilter {
                table: right_table.to_string(),
                keys,
            });
        }
    }
    None
}

fn apply_join(
    env: &EvalEnv,
    left: SourceData,
    join: &JoinClause,
) -> Result<SourceData, QueryError> {
    let join_ref_filter = if matches!(join.kind, JoinKind::Inner | JoinKind::Left) {
        join.on.as_ref().and_then(|on| {
            let table = join_right_catalog_table(env, &join.source)?;
            extract_join_ref_filter(&left, on, &table, &join.source)
        })
    } else {
        None
    };
    let right = build_source_filtered(env, &join.source, join_ref_filter.as_ref(), None)?;
    let schema = combine_schemas(&left.schema, &right.schema);
    let mut columns = left.columns;
    for col in &right.columns {
        push_unique(&mut columns, col);
    }

    if join.kind == JoinKind::Cross {
        // Comma-separated sources: cartesian product, no ON condition.
        let mut rows = Vec::with_capacity(left.rows.len() * right.rows.len());
        for left_row in &left.rows {
            for right_row in &right.rows {
                rows.push(combine_rows(left_row, right_row));
            }
        }
        return Ok(SourceData {
            schema,
            columns,
            rows,
        });
    }

    let on = join.on.as_ref().ok_or_else(|| {
        QueryError::Syntax("JOIN requires ON/ПО condition".into())
    })?;
    reject_aggregate(Some(on), "ON")?;
    validate_expr(on, &schema)?;
    let trace_join = std::env::var_os("REMOVE1C_QUERY_TRACE").is_some();
    let join_started = std::time::Instant::now();
    let pair_count = left.rows.len().saturating_mul(right.rows.len());
    if trace_join && pair_count > 2_000 {
        eprintln!(
            "[join] kind={:?} left={} right={} pairs={} src={:?} on={:?}",
            join.kind,
            left.rows.len(),
            right.rows.len(),
            pair_count,
            join.source.path,
            on
        );
    }
    let empty_right = empty_row(&right.schema);
    let needs_empty_left = matches!(join.kind, JoinKind::Right | JoinKind::Full);
    let empty_left = if needs_empty_left {
        Some(empty_row(&left.schema))
    } else {
        None
    };
    let mut right_matched = vec![false; right.rows.len()];
    let mut rows = Vec::new();
    for left_row in &left.rows {
        let mut matched = false;
        for (ri, right_row) in right.rows.iter().enumerate() {
            let combined = combine_rows(left_row, right_row);
            if Truth::from_value(&eval_expr(on, &combined, env)?).is_true() {
                matched = true;
                if needs_empty_left {
                    right_matched[ri] = true;
                }
                rows.push(combined);
            }
        }
        if !matched && matches!(join.kind, JoinKind::Left | JoinKind::Full) {
            rows.push(combine_rows(left_row, &empty_right));
        }
    }
    if needs_empty_left {
        let empty_left = empty_left.as_ref().unwrap();
        for (ri, right_row) in right.rows.iter().enumerate() {
            if !right_matched[ri] {
                rows.push(combine_rows_right_unmatched(empty_left, right_row));
            }
        }
    }
    if trace_join && (join_started.elapsed().as_millis() >= 100 || pair_count > 2_000) {
        eprintln!(
            "[join done] elapsed_ms={} out_rows={} src={:?}",
            join_started.elapsed().as_millis(),
            rows.len(),
            join.source.path
        );
    }
    Ok(SourceData {
        schema,
        columns,
        rows,
    })
}

fn lookup_field(row: &RowData, path: &[String]) -> Value {
    if path.len() == 1 {
        row.bare
            .get(&path[0].to_lowercase())
            .cloned()
            .unwrap_or(Value::Undefined)
    } else {
        let full = path
            .iter()
            .map(|s| s.to_lowercase())
            .collect::<Vec<_>>()
            .join(".");
        if let Some(v) = row.bare.get(&full) {
            return v.clone();
        }
        let ns = path[..path.len() - 1]
            .iter()
            .map(|s| s.to_lowercase())
            .collect::<Vec<_>>()
            .join(".");
        let field = path[path.len() - 1].to_lowercase();
        if let Some(v) = row
            .namespaces
            .get(&ns)
            .and_then(|m| m.get(&field))
            .cloned()
        {
            return v;
        }
        for split in 1..path.len() {
            let ns = path[..split]
                .iter()
                .map(|s| s.to_lowercase())
                .collect::<Vec<_>>()
                .join(".");
            let field = path[split..]
                .iter()
                .map(|s| s.to_lowercase())
                .collect::<Vec<_>>()
                .join(".");
            if let Some(v) = row
                .namespaces
                .get(&ns)
                .and_then(|m| m.get(&field))
                .cloned()
            {
                return v;
            }
        }
        Value::Undefined
    }
}

/// Hex key of a raw reference/id cell, used to match raw table rows.
fn raw_ref_hex_key(raw: &RawValue) -> Option<String> {
    match raw {
        RawValue::Ref(r) if !r.id.is_empty() => Some(hex_bytes(&r.id)),
        RawValue::Bytes(b) if !b.is_empty() => Some(hex_bytes(b)),
        RawValue::Guid(g) => Some(hex_bytes(g)),
        RawValue::List(items) => items.iter().find_map(raw_ref_hex_key),
        _ => None,
    }
}

fn attr_value(map: &crate::core::RowMap<Value>, name: &str) -> Option<Value> {
    map.get(name).cloned().or_else(|| {
        map.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    })
}

fn raw_object_attribute(
    db: &Db,
    obj: &MetadataObject,
    reference: &Ref,
    want: &str,
) -> Option<Value> {
    let mapping = db.config.object_table_of_kind(&obj.name, &obj.kind)?;
    let table = lookup_raw_table(db, &mapping.table)?;
    let id_field = mapping.id_field.as_deref().unwrap_or("ID");
    let mut row_idx = (0..table.rows.len()).find(|&ri| {
        row_raw_value(table, ri, id_field)
            .and_then(|v| raw_ref_hex_key(&v))
            .map(|key| key.eq_ignore_ascii_case(&reference.key))
            .unwrap_or(false)
    });
    if row_idx.is_none() {
        // References loaded from `.dt` are keyed by code (or by a
        // disambiguated code), not by the raw row UUID; fall back to the
        // mapping code field.
        if let Some(code_field) = mapping.code_field.as_deref() {
            row_idx = (0..table.rows.len()).find(|&ri| {
                row_raw_value(table, ri, code_field)
                    .map(|v| raw_key_text(&v).as_deref() == Some(reference.key.as_str()))
                    .unwrap_or(false)
            });
        }
    }
    let row_idx = row_idx?;
    let raw_field = match want {
        "код" | "code" => mapping.code_field.clone(),
        "наименование" | "description" => mapping.description_field.clone(),
        "пометкаудаления" | "marked" => mapping.marked_field.clone(),
        "номер" | "number" => mapping.number_field.clone(),
        "дата" | "date" => mapping.date_field.clone(),
        "проведен" | "posted" => mapping.posted_field.clone(),
        "период" | "period" => mapping.period_field.clone(),
        "регистратор" | "recorder" | "registrar" => mapping.recorder_field.clone(),
        "активность" | "active" => mapping.active_field.clone(),
        "ссылка" | "ref" | "reference" => return Some(Value::Ref(reference.clone())),
        _ => mapping
            .fields
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(want))
            .map(|(_, f)| f.clone())
            .or_else(|| {
                if want == "родитель" || want == "parent" {
                    table
                        .field_index("ParentID")
                        .or_else(|| table.field_index("Parent"))
                        .map(|_| {
                            if table.field_index("ParentID").is_some() {
                                "ParentID".to_string()
                            } else {
                                "Parent".to_string()
                            }
                        })
                } else {
                    None
                }
            })
            .or_else(|| {
                table
                    .fields
                    .iter()
                    .find(|f| f.eq_ignore_ascii_case(want))
                    .cloned()
            }),
    }?;
    let raw = row_raw_value(table, row_idx, &raw_field)?;
    if raw.id_is_empty_ref() {
        return Some(Value::Undefined);
    }
    Some(normalize_nullish(raw_value_to_value_named(db, &raw)))
}

impl RawValue {
    fn id_is_empty_ref(&self) -> bool {
        match self {
            RawValue::Ref(r) => r.id.is_empty(),
            RawValue::List(items) => {
                items.iter().all(|i| matches!(i, RawValue::Null) || i.id_is_empty_ref())
            }
            _ => false,
        }
    }
}

/// Resolves one attribute of a reference value (`Ссылка.Код`,
/// `Клиент.Наименование`, ...) against typed storage first and then the
/// mapped raw table of the referenced object.
fn ref_attribute(db: &Db, reference: &Ref, attr: &str) -> Option<Value> {
    let want = attr.to_lowercase();
    let obj = db
        .config
        .objects
        .iter()
        .find(|o| o.name.eq_ignore_ascii_case(&reference.object))
        .or_else(|| {
            db.config
                .object_tables
                .iter()
                .find(|m| {
                    m.table
                        .trim_start_matches('_')
                        .eq_ignore_ascii_case(reference.object.trim_start_matches('_'))
                })
                .and_then(|m| {
                    db.config
                        .objects
                        .iter()
                        .find(|o| o.name.eq_ignore_ascii_case(&m.object))
                })
        });
    if let Some(obj) = obj {
        match obj.kind {
            ObjectKind::Catalog => {
                if let Some(items) = db.catalogs.get(&obj.name) {
                    if let Some(item) = items
                        .iter()
                        .find(|i| i.code.eq_ignore_ascii_case(&reference.key))
                    {
                        return Some(match want.as_str() {
                            "код" | "code" => Value::String(item.code.clone()),
                            "наименование" | "description" => {
                                Value::String(item.description.clone())
                            }
                            "пометкаудаления" | "marked" => Value::Bool(item.marked),
                            "ссылка" | "ref" | "reference" => Value::Ref(reference.clone()),
                            _ => attr_value(&item.attrs, attr).unwrap_or(Value::Undefined),
                        });
                    }
                }
            }
            ObjectKind::Document => {
                if let Some(docs) = db.documents.get(&obj.name) {
                    if let Some(doc) = docs
                        .iter()
                        .find(|d| d.number.eq_ignore_ascii_case(&reference.key))
                    {
                        return Some(match want.as_str() {
                            "номер" | "number" => Value::String(doc.number.clone()),
                            "дата" | "date" => Value::Date(doc.date.clone()),
                            "проведен" | "posted" => Value::Bool(doc.posted),
                            "пометкаудаления" | "marked" => Value::Bool(doc.marked),
                            "ссылка" | "ref" | "reference" => Value::Ref(reference.clone()),
                            _ => attr_value(&doc.attrs, attr).unwrap_or(Value::Undefined),
                        });
                    }
                }
            }
            ObjectKind::ChartOfAccounts
            | ObjectKind::ChartOfCharacteristicTypes
            | ObjectKind::ChartOfCalculationTypes
            | ObjectKind::ExchangePlan
            | ObjectKind::FilterCriterion => {
                if let Some(item) = db
                    .object_items(&obj.name)
                    .iter()
                    .find(|i| i.code.eq_ignore_ascii_case(&reference.key))
                {
                    return Some(match want.as_str() {
                        "код" | "code" => Value::String(item.code.clone()),
                        "наименование" | "description" => {
                            Value::String(item.description.clone())
                        }
                        "пометкаудаления" | "marked" => Value::Bool(item.marked),
                        "ссылка" | "ref" | "reference" => Value::Ref(reference.clone()),
                        _ => attr_value(&item.attrs, attr).unwrap_or(Value::Undefined),
                    });
                }
            }
            _ => {}
        }
        if let Some(v) = raw_object_attribute(db, obj, reference, &want) {
            return Some(v);
        }
    }
    None
}

/// Evaluates a field path, including 1C reference dereferencing
/// (`Клиент.Наименование`, `СчетДт.Код`, `Т.Клиент.Наименование`).
fn eval_field(path: &[String], row: &RowData, env: &EvalEnv) -> Result<Value, QueryError> {
    let direct = lookup_field(row, path);
    if !matches!(direct, Value::Undefined) || path.len() <= 1 {
        return Ok(direct);
    }
    let (mut base, rest): (Value, &[String]) =
        if let Some(v) = row.bare.get(&path[0].to_lowercase()) {
            (v.clone(), &path[1..])
        } else if path.len() >= 3 {
            let ns = path[0].to_lowercase();
            let field = path[1].to_lowercase();
            match row.namespaces.get(&ns).and_then(|m| m.get(&field)) {
                Some(v) => (v.clone(), &path[2..]),
                None => return Ok(Value::Undefined),
            }
        } else {
            return Ok(Value::Undefined);
        };
    for seg in rest {
        match base {
            Value::Ref(r) => {
                base = ref_attribute(env.db, &r, seg).unwrap_or(Value::Undefined);
            }
            _ => return Ok(Value::Undefined),
        }
    }
    Ok(base)
}

fn lookup_param<'a>(params: &'a BTreeMap<String, Value>, name: &str) -> Option<&'a Value> {
    params.get(name).or_else(|| {
        params
            .iter()
            .find(|(k, _)| names_eq(k, name))
            .map(|(_, v)| v)
    })
}

fn build_projections(
    query: &Query,
    source: &SourceData,
) -> Result<Vec<Projection>, QueryError> {
    let mut projections = Vec::new();
    let mut unnamed = 0usize;
    for item in &query.select {
        match item {
            SelectItem::Star => {
                for col in &source.columns {
                    projections.push(Projection {
                        expr: Expr::Field(vec![col.clone()]),
                        output: col.clone(),
                    });
                }
            }
            SelectItem::QualifiedStar(parts) => {
                let ns = parts
                    .iter()
                    .map(|s| s.to_lowercase())
                    .collect::<Vec<_>>()
                    .join(".");
                let ns_fields = source.schema.namespaces.get(&ns).ok_or_else(|| {
                    QueryError::UnknownField(parts.join("."))
                })?;
                let mut any = false;
                for col in &source.columns {
                    if ns_fields
                        .values()
                        .any(|v| v.eq_ignore_ascii_case(col))
                    {
                        let mut path = parts.clone();
                        path.push(col.clone());
                        projections.push(Projection {
                            expr: Expr::Field(path),
                            output: col.clone(),
                        });
                        any = true;
                    }
                }
                if !any {
                    return Err(QueryError::UnknownField(parts.join(".")));
                }
            }
            SelectItem::Expr { expr, alias } => {
                validate_expr(expr, &source.schema)?;
                let output = if let Some(a) = alias {
                    a.clone()
                } else if let Expr::Field(path) = expr {
                    resolve_field_canonical(&source.schema, path)?
                } else {
                    unnamed += 1;
                    format!("Поле{}", unnamed)
                };
                projections.push(Projection {
                    expr: expr.clone(),
                    output,
                });
            }
        }
    }
    Ok(projections)
}

fn resolve_orders(
    query: &Query,
    projections: &[Projection],
    source: &SourceData,
) -> Result<Vec<ResolvedOrder>, QueryError> {
    let columns: Vec<String> = projections.iter().map(|p| p.output.clone()).collect();
    let mut orders = Vec::new();
    for item in &query.order_by {
        let key = resolve_order_item(item, projections, source, &columns)?;
        orders.push(ResolvedOrder {
            key,
            desc: item.desc,
        });
    }
    Ok(orders)
}

fn resolve_order_item(
    item: &OrderItem,
    projections: &[Projection],
    source: &SourceData,
    columns: &[String],
) -> Result<OrderKey, QueryError> {
    if let Expr::Number(n) = item.expr {
        if n.fract() == 0.0 && n >= 1.0 && (n as usize) <= projections.len() {
            return Ok(OrderKey::Output(n as usize - 1));
        }
    }
    if let Expr::Field(path) = &item.expr {
        if path.len() == 1 {
            let lower = path[0].to_lowercase();
            if let Some(idx) = projections
                .iter()
                .position(|p| p.output.to_lowercase() == lower)
            {
                return Ok(OrderKey::Output(idx));
            }
        }
    }
    // Output aliases may also appear inside complex expressions.
    validate_expr_full(&item.expr, &source.schema, Some(columns))?;
    Ok(OrderKey::Expr(item.expr.clone()))
}

fn date_literal_value(digits: &str) -> Result<Value, QueryError> {
    if (digits.len() != 8 && digits.len() != 14)
        || !digits.chars().all(|c| c.is_ascii_digit())
    {
        return Err(QueryError::Syntax(format!(
            "bad date literal '{}'",
            digits
        )));
    }
    let num = |a: usize, b: usize| -> Result<i64, QueryError> {
        digits[a..b]
            .parse::<i64>()
            .map_err(|_| QueryError::Syntax(format!("bad date literal '{}'", digits)))
    };
    let y = num(0, 4)?;
    let mo = num(4, 6)?;
    let d = num(6, 8)?;
    let (h, mi, se) = if digits.len() == 14 {
        (num(8, 10)?, num(10, 12)?, num(12, 14)?)
    } else {
        (0, 0, 0)
    };
    Ok(Value::Date(format!(
        "{:02}.{:02}.{:04} {:02}:{:02}:{:02}",
        d, mo, y, h, mi, se
    )))
}

fn eval_expr(
    expr: &Expr,
    row: &RowData,
    env: &EvalEnv,
) -> Result<Value, QueryError> {
    match expr {
        Expr::Number(n) => Ok(Value::Number(*n)),
        Expr::Str(s) => Ok(Value::String(s.clone())),
        Expr::DateLit(d) => date_literal_value(d),
        Expr::Bool(b) => Ok(Value::Bool(*b)),
        Expr::Undefined => Ok(Value::Undefined),
        Expr::Null => Ok(Value::Null),
        Expr::Field(path) => eval_field(path, row, env),
        Expr::Tuple(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(eval_expr(item, row, env)?);
            }
            Ok(Value::Array(out))
        }
        Expr::Param(name) => lookup_param(env.params, name)
            .cloned()
            .ok_or_else(|| QueryError::Unsupported(format!("parameter not found: &{}", name))),
        Expr::Aggregate { .. } => Err(QueryError::Unsupported(
            "aggregate function outside aggregate context".into(),
        )),
        Expr::InList { expr, list } => {
            let v = eval_expr(expr, row, env)?;
            // 1C: `NULL IN (...)` is unknown, while for a non-NULL value NULL
            // items in the list are simply ignored (`2 IN (1, NULL)` is false).
            if is_null_value(&v) {
                return Ok(Value::Null);
            }
            let mut found = false;
            for item in list {
                let iv = eval_expr(item, row, env)?;
                // 1C expands array/collection parameters in `В (&Список)`.
                if let Value::Array(items) = &iv {
                    if items.iter().any(|x| values_equal(&v, x)) {
                        found = true;
                        break;
                    }
                } else if values_equal(&v, &iv) {
                    found = true;
                    break;
                }
            }
            Ok(Value::Bool(found))
        }
        Expr::InSubquery { expr, query } => {
            let cached = env.subqueries.get(&subquery_key(query)).cloned();
            let correlated_rows;
            let rows: &Vec<Vec<Value>> = match &cached {
                Some(rows) => rows,
                None => {
                    // Correlated subquery: substitute references to the outer
                    // query row (`OuterAlias.Field`) with private parameters
                    // and evaluate the subquery for this row.
                    let mut cloned = (**query).clone();
                    let mut extra = BTreeMap::new();
                    let mut counter = 0usize;
                    substitute_query_outer(
                        &mut cloned,
                        row,
                        env,
                        &mut extra,
                        &mut counter,
                    )?;
                    let mut params = env.params.clone();
                    params.extend(extra);
                    let result = execute_query_ctx(env.db, &cloned, &params, env.temps)?;
                    correlated_rows = result.rows;
                    &correlated_rows
                }
            };
            // 1C's `IN (subquery)` is definite (NULL operands/rows do not
            // match and yield false rather than unknown).
            if let Expr::Tuple(items) = expr.as_ref() {
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    vals.push(eval_expr(item, row, env)?);
                }
                Ok(Value::Bool(rows.iter().any(|r| {
                    r.len() == vals.len()
                        && r.iter().zip(vals.iter()).all(|(iv, v)| values_equal(iv, v))
                })))
            } else {
                let v = eval_expr(expr, row, env)?;
                Ok(Value::Bool(rows.iter().any(|r| {
                    r.first().map(|iv| values_equal(&v, iv)).unwrap_or(false)
                })))
            }
        }
        Expr::Between { expr, low, high } => {
            let v = eval_expr(expr, row, env)?;
            let lo = eval_expr(low, row, env)?;
            let hi = eval_expr(high, row, env)?;
            Ok(between_truth(&v, &lo, &hi).to_value())
        }
        Expr::Like { expr, pattern, escape } => {
            let v = eval_expr(expr, row, env)?;
            let p = eval_expr(pattern, row, env)?;
            let e = match escape {
                Some(escape) => Some(eval_expr(escape, row, env)?),
                None => None,
            };
            Ok(like_truth(&v, &p, e.as_ref()).to_value())
        }
        Expr::IsNull { expr, negated } => {
            let v = eval_expr(expr, row, env)?;
            let is_null = is_null_value(&v);
            Ok(Value::Bool(if *negated { !is_null } else { is_null }))
        }
        Expr::Case {
            operand,
            whens,
            else_expr,
        } => {
            let operand_val = match operand {
                Some(e) => Some(eval_expr(e, row, env)?),
                None => None,
            };
            for (cond, value) in whens {
                let matched = match &operand_val {
                    Some(ov) => {
                        let cv = eval_expr(cond, row, env)?;
                        truth_eq(ov, &cv).is_true()
                    }
                    None => Truth::from_value(&eval_expr(cond, row, env)?).is_true(),
                };
                if matched {
                    return eval_expr(value, row, env);
                }
            }
            match else_expr {
                Some(e) => eval_expr(e, row, env),
                None => Ok(Value::Null),
            }
        }
        Expr::Func { name, args } => eval_function(name, args, row, env),
        Expr::ValueRef(path) => Ok(value_ref_value(env.db, path)),
        Expr::Cast { expr, type_name } => {
            let v = eval_expr(expr, row, env)?;
            apply_cast(v, type_name)
        }
        Expr::Deref { expr, path } => {
            let v = eval_expr(expr, row, env)?;
            deref_value(v, path, env.db)
        }
        Expr::Unary { op, expr } => {
            let v = eval_expr(expr, row, env)?;
            apply_unary(*op, v)
        }
        Expr::Binary { op, left, right } => match op {
            BinOp::And => {
                let l = Truth::from_value(&eval_expr(left, row, env)?);
                if l == Truth::False {
                    Ok(Value::Bool(false))
                } else {
                    let r = Truth::from_value(&eval_expr(right, row, env)?);
                    Ok(l.and(r).to_value())
                }
            }
            BinOp::Or => {
                let l = Truth::from_value(&eval_expr(left, row, env)?);
                if l == Truth::True {
                    Ok(Value::Bool(true))
                } else {
                    let r = Truth::from_value(&eval_expr(right, row, env)?);
                    Ok(l.or(r).to_value())
                }
            }
            BinOp::Refs => {
                let l = eval_expr(left, row, env)?;
                Ok(Value::Bool(ref_matches_type(env.db, &l, right)))
            }
            _ => {
                let l = eval_expr(left, row, env)?;
                let r = eval_expr(right, row, env)?;
                eval_binary(*op, l, r)
            }
        },
    }
}

fn value_ref_value(db: &Db, path: &[String]) -> Value {
    let last = path.last().map(|s| s.as_str()).unwrap_or("");
    let lower = last.to_lowercase();
    // Built-in platform enumerations can be referenced in queries without the
    // `Перечисление.` prefix, e.g. `ЗНАЧЕНИЕ(ВидДвиженияНакопления.Приход)`.
    if path.len() == 2 {
        let head = path[0].to_lowercase();
        if head == "виддвижениянакопления" || head == "accumulationmovementkind" {
            return Value::Ref(Ref::new("ВидДвиженияНакопления", last));
        }
        if head == "виддвижениябухгалтерии" || head == "accountingmovementkind" {
            return Value::Ref(Ref::new("ВидДвиженияБухгалтерии", last));
        }
    }
    if path.len() >= 2 {
        let kind = kind_prefix_kind(&path[0]);
        // `ЗНАЧЕНИЕ(Справочник.X.Y)` carries the kind prefix, while
        // `ЗНАЧЕНИЕ(ДокументИсправляемыйВТекущемПериоде.ПустаяСсылка)` and
        // `ЗНАЧЕНИЕ(Начисления.ОКЛ)` name the metadata object directly.
        let (raw_object, item_start) = if kind.is_some() {
            (path[1].as_str(), 2usize)
        } else if find_object(db, &path[0]).is_some() {
            (path[0].as_str(), 1usize)
        } else {
            (path[1].as_str(), 2usize)
        };
        let obj = match &kind {
            Some(k) => find_object_of_kind(db, raw_object, k),
            None => find_object(db, raw_object),
        };
        let object_name = obj
            .map(|o| o.name.clone())
            .unwrap_or_else(|| raw_object.to_string());
        if lower.is_empty() || lower == "пустаяссылка" || lower == "emptyref" {
            return Value::Ref(Ref::new(&object_name, ""));
        }
        if matches!(&kind, Some(ObjectKind::Enumeration))
            || obj
                .map(|o| o.kind == ObjectKind::Enumeration)
                .unwrap_or(false)
        {
            let canonical = db
                .enumerations
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&object_name))
                .and_then(|(_, vals)| {
                    vals.iter().find_map(|v| match v {
                        Value::Ref(r) if r.key.eq_ignore_ascii_case(last) => {
                            Some(r.key.clone())
                        }
                        _ => None,
                    })
                })
                .unwrap_or_else(|| last.to_string());
            return Value::Ref(Ref::new(&object_name, &canonical));
        }
        // Metadata predefined/chart items referenced as
        // `ЗНАЧЕНИЕ(ПланВидовРасчета.X.Y)` / `ЗНАЧЕНИЕ(Справочник.X.Y)`: map
        // the source name to the loaded item's canonical code/key. Chart item
        // codes may carry significant trailing spaces (`ОКЛ  `), so compare
        // trimmed/normalized names against both code and description.
        if path.len() > item_start {
            let item_name = path[item_start..].join(".");
            let item_norm: String = item_name
                .chars()
                .filter(|c| !c.is_whitespace() && *c != '_')
                .collect::<String>()
                .to_lowercase();
            let match_item = |items: &[crate::core::db::ObjectItem]| -> Option<String> {
                items
                    .iter()
                    .find(|it| {
                        let code_norm: String = it
                            .code
                            .chars()
                            .filter(|c| !c.is_whitespace() && *c != '_')
                            .collect::<String>()
                            .to_lowercase();
                        let desc_norm: String = it
                            .description
                            .chars()
                            .filter(|c| !c.is_whitespace() && *c != '_')
                            .collect::<String>()
                            .to_lowercase();
                        code_norm == item_norm || desc_norm == item_norm
                    })
                    .map(|it| it.code.clone())
            };
            let chart_code = match &kind {
                Some(ObjectKind::ChartOfAccounts) => match_item(db.chart_of_account_items(&object_name)),
                Some(ObjectKind::ChartOfCharacteristicTypes) => {
                    match_item(db.chart_of_characteristic_type_items(&object_name))
                }
                Some(ObjectKind::ChartOfCalculationTypes) => {
                    match_item(db.chart_of_calculation_type_items(&object_name))
                }
                Some(ObjectKind::ExchangePlan) => match_item(db.exchange_plan_items(&object_name)),
                Some(ObjectKind::FilterCriterion) => {
                    match_item(db.filter_criterion_items(&object_name))
                }
                _ => {
                    if let Some(o) = obj {
                        match o.kind {
                            ObjectKind::ChartOfAccounts => match_item(db.chart_of_account_items(&object_name)),
                            ObjectKind::ChartOfCharacteristicTypes => {
                                match_item(db.chart_of_characteristic_type_items(&object_name))
                            }
                            ObjectKind::ChartOfCalculationTypes => {
                                match_item(db.chart_of_calculation_type_items(&object_name))
                            }
                            ObjectKind::ExchangePlan => match_item(db.exchange_plan_items(&object_name)),
                            ObjectKind::FilterCriterion => {
                                match_item(db.filter_criterion_items(&object_name))
                            }
                            ObjectKind::Catalog => {
                                let predefined = db
                                    .config
                                    .object_extras_for(&object_name)
                                    .and_then(|e| {
                                        e.predefined_catalog_items
                                            .iter()
                                            .find(|(k, _)| {
                                                k.eq_ignore_ascii_case(&item_name)
                                                    || k.trim().eq_ignore_ascii_case(item_name.trim())
                                            })
                                            .map(|(_, v)| v.clone())
                                    });
                                if let Some(code) = predefined {
                                    match db.catalogs.get(&object_name).and_then(|items| {
                                        items
                                            .iter()
                                            .find(|it| it.code.eq_ignore_ascii_case(&code))
                                            .or_else(|| {
                                                items.iter().find(|it| {
                                                    it.description.trim().eq_ignore_ascii_case(item_name.trim())
                                                })
                                            })
                                    }) {
                                        Some(it) => Some(it.code.clone()),
                                        None => Some(code),
                                    }
                                } else {
                                    db.catalogs.get(&object_name).and_then(|items| {
                                        match_item(
                                            &items
                                                .iter()
                                                .map(|it| crate::core::db::ObjectItem {
                                                    code: it.code.clone(),
                                                    description: it.description.clone(),
                                                    marked: it.marked,
                                                    attrs: Default::default(),
                                                    tabular: Default::default(),
                                                })
                                                .collect::<Vec<_>>(),
                                        )
                                    })
                                }
                            }
                            _ => None,
                        }
                    } else {
                        None
                    }
                }
            };
            if let Some(code) = chart_code {
                return Value::Ref(Ref::new(&object_name, &code));
            }
        }
        if matches!(&kind, Some(ObjectKind::Constant)) {
            if let Some(v) = db
                .constants
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&object_name))
                .map(|(_, v)| v.clone())
            {
                return v;
            }
        }
    }
    if lower.is_empty() || lower == "пустаяссылка" || lower == "emptyref" {
        return Value::Undefined;
    }
    // Modeled: unknown values are represented by their name.
    Value::String(last.to_string())
}

fn is_period_unit_keyword(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "год"
            | "year"
            | "квартал"
            | "quarter"
            | "месяц"
            | "month"
            | "неделя"
            | "week"
            | "декада"
            | "decade"
            | "день"
            | "day"
            | "час"
            | "hour"
            | "минута"
            | "minute"
            | "секунда"
            | "second"
            | "полугодие"
            | "halfyear"
    )
}

fn period_unit_from_expr(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Str(s) => Some(s.to_lowercase()),
        Expr::Field(path) if path.len() == 1 => Some(path[0].to_lowercase()),
        _ => None,
    }
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

fn add_months_to_key(key: i64, months: i64) -> i64 {
    let day = key.div_euclid(86400);
    let secs = key.rem_euclid(86400);
    let (y, m, d) = civil_from_days(day);
    let total = y * 12 + (m - 1) + months;
    let ny = total.div_euclid(12);
    let nm = total.rem_euclid(12) + 1;
    let nd = d.min(days_in_month(ny, nm));
    days_from_civil(ny, nm, nd) * 86400 + secs
}

fn add_date_key(key: i64, unit: &str, amount: i64) -> Result<i64, QueryError> {
    match unit {
        "секунда" | "second" => Ok(key + amount),
        "минута" | "minute" => Ok(key + amount * 60),
        "час" | "hour" => Ok(key + amount * 3600),
        "день" | "day" => Ok(key + amount * 86400),
        "неделя" | "week" => Ok(key + amount * 7 * 86400),
        "месяц" | "month" => Ok(add_months_to_key(key, amount)),
        "квартал" | "quarter" => Ok(add_months_to_key(key, amount * 3)),
        "полугодие" | "halfyear" => Ok(add_months_to_key(key, amount * 6)),
        "год" | "year" => Ok(add_months_to_key(key, amount * 12)),
        other => Err(QueryError::Unsupported(format!(
            "ДОБАВИТЬКДАТЕ: unsupported period '{}'",
            other
        ))),
    }
}

/// 1C-style `ПРЕДСТАВЛЕНИЕ(value)` used by query expressions.
fn presentation_of_value(db: &Db, v: &Value) -> String {
    match v {
        // Callers return SQL NULL for NULL before formatting; kept blank here.
        Value::Null => String::new(),
        Value::Undefined => String::new(),
        Value::Ref(r) => {
            if r.key.is_empty() {
                return String::new();
            }
            let Some(obj) = find_object(db, &r.object).or_else(|| {
                db.config
                    .object_tables
                    .iter()
                    .find(|m| {
                        m.table
                            .trim_start_matches('_')
                            .eq_ignore_ascii_case(r.object.trim_start_matches('_'))
                    })
                    .and_then(|m| find_object(db, &m.object))
            }) else {
                return r.key.clone();
            };
            match obj.kind {
                ObjectKind::Catalog => db
                    .catalogs
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&obj.name))
                    .and_then(|(_, items)| {
                        items
                            .iter()
                            .find(|it| it.code.eq_ignore_ascii_case(&r.key))
                    })
                    .map(|it| {
                        if it.description.is_empty() {
                            it.code.clone()
                        } else {
                            it.description.clone()
                        }
                    })
                    .unwrap_or_else(|| {
                        // Mapped raw reference keyed by physical id hex.
                        if let Some(v) = raw_object_attribute(db, obj, r, "description") {
                            let s = v.to_1c_string();
                            if !s.is_empty() {
                                return s;
                            }
                        }
                        if let Some(v) = raw_object_attribute(db, obj, r, "code") {
                            let s = v.to_1c_string();
                            if !s.is_empty() {
                                return s;
                            }
                        }
                        r.key.clone()
                    }),
                ObjectKind::Document => db
                    .documents
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&obj.name))
                    .and_then(|(_, docs)| {
                        docs.iter()
                            .find(|d| d.number.eq_ignore_ascii_case(&r.key))
                    })
                    .map(|d| {
                        let title = if obj.synonym.trim().is_empty() {
                            obj.name.clone()
                        } else {
                            obj.synonym.clone()
                        };
                        if d.date.trim().is_empty() {
                            format!("{} {}", title, d.number)
                        } else {
                            format!("{} {} от {}", title, d.number, d.date)
                        }
                    })
                    .unwrap_or_else(|| {
                        if let Some(v) = raw_object_attribute(db, obj, r, "number") {
                            let number = v.to_1c_string();
                            if !number.is_empty() {
                                let title = if obj.synonym.trim().is_empty() {
                                    obj.name.clone()
                                } else {
                                    obj.synonym.clone()
                                };
                                let date = raw_object_attribute(db, obj, r, "date")
                                    .map(|d| d.to_1c_string())
                                    .unwrap_or_default();
                                if date.trim().is_empty() {
                                    return format!("{} {}", title, number);
                                }
                                return format!("{} {} от {}", title, number, date);
                            }
                        }
                        r.key.clone()
                    }),
                ObjectKind::Enumeration => r.key.clone(),
                _ => {
                    // Raw-backed objects (charts of accounts/characteristic
                    // types, calculation types, ...): resolve presentation
                    // from their raw table description/code when available.
                    if let Some(v) = raw_object_attribute(db, obj, r, "description") {
                        let s = v.to_1c_string();
                        if !s.is_empty() {
                            return s;
                        }
                    }
                    if let Some(v) = raw_object_attribute(db, obj, r, "code") {
                        let s = v.to_1c_string();
                        if !s.is_empty() {
                            return s;
                        }
                    }
                    r.key.clone()
                }
            }
        }
        other => other.to_1c_string(),
    }
}

/// Dereferences a field path through a reference value
/// (`ВЫРАЗИТЬ(... КАК Справочник.X).Поле`).
fn deref_value(mut v: Value, path: &[String], db: &Db) -> Result<Value, QueryError> {
    for seg in path {
        v = match v {
            Value::Ref(r) => ref_attribute(db, &r, seg).unwrap_or(Value::Undefined),
            _ => return Ok(Value::Undefined),
        };
    }
    Ok(v)
}

fn apply_cast(value: Value, type_name: &str) -> Result<Value, QueryError> {
    let lower = type_name.trim().to_lowercase();
    if lower.starts_with("строка") || lower.starts_with("string") {
        if is_nullish(&value) {
            return Ok(Value::String(String::new()));
        }
        return Ok(Value::String(value.to_1c_string()));
    }
    if lower.starts_with("число") || lower.starts_with("number") {
        return match value {
            Value::Number(n) => Ok(Value::Number(n)),
            Value::String(s) => s
                .trim()
                .replace(',', ".")
                .parse::<f64>()
                .map(Value::Number)
                .map_err(|_| {
                    QueryError::Unsupported(format!("cannot cast '{}' to number", s))
                }),
            Value::Bool(b) => Ok(Value::Number(if b { 1.0 } else { 0.0 })),
            Value::Undefined | Value::Null => Ok(Value::Number(0.0)),
            other => Err(QueryError::Unsupported(format!(
                "cannot cast {} to number",
                other
            ))),
        };
    }
    if lower.starts_with("булево") || lower.starts_with("boolean") {
        return Ok(Value::Bool(value.truthy()));
    }
    Ok(value)
}

fn type_name_of_value(v: &Value) -> String {
    match v {
        Value::Undefined => "Неопределено".into(),
        Value::Null => "Null".into(),
        Value::Bool(_) => "Булево".into(),
        Value::Number(_) => "Число".into(),
        Value::String(_) => "Строка".into(),
        Value::Date(_) => "Дата".into(),
        Value::Ref(r) => format!("Ссылка.{}", r.object),
        _ => "Произвольный".into(),
    }
}

fn value_as_number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => Some(*n),
        Value::String(s) => s.trim().replace(',', ".").parse::<f64>().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn date_key_of_value(v: &Value) -> Option<i64> {
    match v {
        Value::Date(s) | Value::String(s) => parse_date_key(s),
        _ => None,
    }
}

fn eval_function(
    name: &str,
    args: &[Expr],
    row: &RowData,
    env: &EvalEnv,
) -> Result<Value, QueryError> {
    eval_function_with(name, args, row, env.db, |e| eval_expr(e, row, env))
}

fn eval_function_with(
    name: &str,
    args: &[Expr],
    row: &RowData,
    db: &Db,
    mut eval_arg: impl FnMut(&Expr) -> Result<Value, QueryError>,
) -> Result<Value, QueryError> {
    let lower = name.to_lowercase();
    match lower.as_str() {
        "естьnull" | "isnull" | "coalesce" | "nvl" | "естьнулл" => {
            for arg in args {
                let v = eval_arg(arg)?;
                if !is_null_value(&v) {
                    return Ok(v);
                }
            }
            Ok(Value::Null)
        }
        "датавремя" | "datetime" => {
            if !(3..=6).contains(&args.len()) {
                return Err(QueryError::Syntax(format!(
                    "ДАТАВРЕМЯ requires 3 to 6 arguments, got {}",
                    args.len()
                )));
            }
            let mut nums: Vec<i64> = Vec::with_capacity(6);
            for arg in args {
                let v = eval_arg(arg)?;
                if is_null_value(&v) {
                    return Ok(Value::Null);
                }
                let Some(n) = value_as_number(&v) else {
                    return Err(QueryError::Syntax(
                        "ДАТАВРЕМЯ arguments must be numbers".into(),
                    ));
                };
                if !n.is_finite() || n.fract() != 0.0 {
                    return Err(QueryError::Syntax(
                        "ДАТАВРЕМЯ arguments must be integers".into(),
                    ));
                }
                nums.push(n as i64);
            }
            let (y, mo, d) = (nums[0], nums[1], nums[2]);
            let h = *nums.get(3).unwrap_or(&0);
            let mi = *nums.get(4).unwrap_or(&0);
            let se = *nums.get(5).unwrap_or(&0);
            if !(1..=9999).contains(&y)
                || !(1..=12).contains(&mo)
                || !(1..=days_in_month(y, mo)).contains(&d)
                || !(0..=23).contains(&h)
                || !(0..=59).contains(&mi)
                || !(0..=59).contains(&se)
            {
                return Err(QueryError::Syntax(format!(
                    "ДАТАВРЕМЯ arguments out of range: {}-{}-{} {}:{}:{}",
                    y, mo, d, h, mi, se
                )));
            }
            let key = days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se;
            Ok(Value::Date(format_date_key(key)))
        }
        "типзначения" | "valuetype" | "type" => {
            if let Some(Expr::Field(path)) = args.first() {
                let known = if path.len() == 1 {
                    let key = path[0].to_lowercase();
                    row.bare.contains_key(&key)
                } else {
                    let ns = path[..path.len() - 1]
                        .iter()
                        .map(|s| s.to_lowercase())
                        .collect::<Vec<_>>()
                        .join(".");
                    row.namespaces.contains_key(&ns)
                };
                if !known {
                    return Ok(Value::String(path.join(".")));
                }
            }
            match args.first() {
                Some(first) => {
                    let v = eval_arg(first)?;
                    Ok(Value::String(type_name_of_value(&v)))
                }
                None => Ok(Value::String(String::new())),
            }
        }
        "представление" | "presentation" => {
            let v = eval_arg(args.first().ok_or_else(|| {
                QueryError::Syntax("ПРЕДСТАВЛЕНИЕ requires an argument".into())
            })?)?;
            // 1C: ПРЕДСТАВЛЕНИЕ(NULL) is NULL, not the string "NULL".
            if is_null_value(&v) {
                return Ok(Value::Null);
            }
            Ok(Value::String(presentation_of_value(db, &v)))
        }
        "подстрока" | "substring" => {
            if args.len() < 2 {
                return Err(QueryError::Syntax(
                    "ПОДСТРОКА requires a string and a start position".into(),
                ));
            }
            let first = eval_arg(&args[0])?;
            if is_null_value(&first) {
                return Ok(Value::Null);
            }
            let text = first.to_1c_string();
            let start_arg = eval_arg(&args[1])?;
            if is_null_value(&start_arg) {
                return Ok(Value::Null);
            }
            let start = value_as_number(&start_arg).unwrap_or(1.0);
            let chars: Vec<char> = text.chars().collect();
            let start_idx = if start < 1.0 {
                0usize
            } else {
                (start as usize).saturating_sub(1)
            };
            let result: String = if let Some(len_expr) = args.get(2) {
                let len_arg = eval_arg(len_expr)?;
                if is_null_value(&len_arg) {
                    return Ok(Value::Null);
                }
                let len = value_as_number(&len_arg).unwrap_or(0.0);
                if len <= 0.0 || start_idx >= chars.len() {
                    String::new()
                } else {
                    let end = start_idx.saturating_add(len as usize).min(chars.len());
                    chars[start_idx..end].iter().collect()
                }
            } else if start_idx >= chars.len() {
                String::new()
            } else {
                chars[start_idx..].iter().collect()
            };
            Ok(Value::String(result))
        }
        "длинастроки" | "strlen" | "length" | "длина" => {
            let v = eval_arg(args.first().ok_or_else(|| {
                QueryError::Syntax("ДЛИНАСТРОКИ requires an argument".into())
            })?)?;
            // 1C: a NULL argument yields NULL for string functions.
            if is_null_value(&v) {
                return Ok(Value::Null);
            }
            Ok(Value::Number(v.to_1c_string().chars().count() as f64))
        }
        "врег" | "upper" | "uppercase" => {
            let v = eval_arg(args.first().ok_or_else(|| {
                QueryError::Syntax("ВРЕГ requires an argument".into())
            })?)?;
            if is_null_value(&v) {
                return Ok(Value::Null);
            }
            Ok(Value::String(v.to_1c_string().to_uppercase()))
        }
        "нрег" | "lower" | "lowercase" => {
            let v = eval_arg(args.first().ok_or_else(|| {
                QueryError::Syntax("НРЕГ requires an argument".into())
            })?)?;
            if is_null_value(&v) {
                return Ok(Value::Null);
            }
            Ok(Value::String(v.to_1c_string().to_lowercase()))
        }
        "сокрл" | "ltrim" => {
            let v = eval_arg(args.first().ok_or_else(|| {
                QueryError::Syntax("СОКРЛ requires an argument".into())
            })?)?;
            if is_null_value(&v) {
                return Ok(Value::Null);
            }
            Ok(Value::String(v.to_1c_string().trim_start().to_string()))
        }
        "сокрп" | "rtrim" => {
            let v = eval_arg(args.first().ok_or_else(|| {
                QueryError::Syntax("СОКРП requires an argument".into())
            })?)?;
            if is_null_value(&v) {
                return Ok(Value::Null);
            }
            Ok(Value::String(v.to_1c_string().trim_end().to_string()))
        }
        "сокр" | "trim" => {
            let v = eval_arg(args.first().ok_or_else(|| {
                QueryError::Syntax("СОКР requires an argument".into())
            })?)?;
            if is_null_value(&v) {
                return Ok(Value::Null);
            }
            Ok(Value::String(v.to_1c_string().trim().to_string()))
        }
        "стрнайти" | "strfind" => {
            if args.len() < 2 {
                return Err(QueryError::Syntax(
                    "СТРНАЙТИ requires a string and a search value".into(),
                ));
            }
            let text_arg = eval_arg(&args[0])?;
            let needle_arg = eval_arg(&args[1])?;
            if is_null_value(&text_arg) || is_null_value(&needle_arg) {
                return Ok(Value::Null);
            }
            let text = text_arg.to_1c_string();
            let needle = needle_arg.to_1c_string();
            if let Some(pos) = text.find(&needle) {
                let chars = text[..pos].chars().count() as f64 + 1.0;
                Ok(Value::Number(chars))
            } else {
                Ok(Value::Number(0.0))
            }
        }
        "стрзаменить" | "strreplace" => {
            if args.len() < 3 {
                return Err(QueryError::Syntax(
                    "СТРЗАМЕНИТЬ requires a string, search and replacement".into(),
                ));
            }
            let text_arg = eval_arg(&args[0])?;
            let from_arg = eval_arg(&args[1])?;
            let to_arg = eval_arg(&args[2])?;
            if is_null_value(&text_arg) || is_null_value(&from_arg) || is_null_value(&to_arg) {
                return Ok(Value::Null);
            }
            let text = text_arg.to_1c_string();
            let from = from_arg.to_1c_string();
            let to = to_arg.to_1c_string();
            Ok(Value::String(text.replace(&from, &to)))
        }
        "строка" | "string" => {
            let v = eval_arg(args.first().ok_or_else(|| {
                QueryError::Syntax("СТРОКА requires an argument".into())
            })?)?;
            Ok(Value::String(v.to_1c_string()))
        }
        "число" | "number" => {
            let v = eval_arg(args.first().ok_or_else(|| {
                QueryError::Syntax("ЧИСЛО requires an argument".into())
            })?)?;
            match value_as_number(&v) {
                Some(n) => Ok(Value::Number(n)),
                None => Ok(Value::Undefined),
            }
        }
        "макс" | "max" | "мин" | "min" => {
            let mut best: Option<Value> = None;
            for arg in args {
                let v = eval_arg(arg)?;
                if is_nullish(&v) {
                    continue;
                }
                match &best {
                    None => best = Some(v),
                    Some(cur) => {
                        let ord = compare_non_null(&v, cur)
                            .unwrap_or_else(|| v.to_1c_string().cmp(&cur.to_1c_string()));
                        let take = if matches!(lower.as_str(), "мин" | "min") {
                            ord == Ordering::Less
                        } else {
                            ord == Ordering::Greater
                        };
                        if take {
                            best = Some(v);
                        }
                    }
                }
            }
            Ok(best.unwrap_or(Value::Undefined))
        }
        "окр" | "round" => {
            let value = eval_arg(args.first().ok_or_else(|| {
                QueryError::Syntax("ОКР requires an argument".into())
            })?)?;
            let Some(n) = value_as_number(&value) else {
                return Ok(Value::Undefined);
            };
            let digits = match args.get(1) {
                Some(e) => value_as_number(&eval_arg(e)?).unwrap_or(0.0) as i32,
                None => 0,
            };
            let factor = 10f64.powi(digits);
            Ok(Value::Number((n * factor).round() / factor))
        }
        "цел" | "int" | "trunc" => {
            let value = eval_arg(args.first().ok_or_else(|| {
                QueryError::Syntax("ЦЕЛ requires an argument".into())
            })?)?;
            let Some(n) = value_as_number(&value) else {
                return Ok(Value::Undefined);
            };
            Ok(Value::Number(n.trunc()))
        }
        "абс" | "abs" => {
            let value = eval_arg(args.first().ok_or_else(|| {
                QueryError::Syntax("АБС requires an argument".into())
            })?)?;
            let Some(n) = value_as_number(&value) else {
                return Ok(Value::Undefined);
            };
            Ok(Value::Number(n.abs()))
        }
        "год" | "year" | "месяц" | "month" | "день" | "day" | "квартал" | "quarter"
        | "час" | "hour" | "минута" | "minute" | "секунда" | "second" | "деньгода"
        | "dayofyear" => {
            let value = eval_arg(args.first().ok_or_else(|| {
                QueryError::Syntax("date part function requires an argument".into())
            })?)?;
            let Some(key) = date_key_of_value(&value) else {
                return Ok(Value::Undefined);
            };
            let day = key.div_euclid(86400);
            let secs = key.rem_euclid(86400);
            let (y, m, d) = civil_from_days(day);
            let part = match lower.as_str() {
                "год" | "year" => y as f64,
                "месяц" | "month" => m as f64,
                "день" | "day" => d as f64,
                "час" | "hour" => (secs / 3600) as f64,
                "минута" | "minute" => ((secs % 3600) / 60) as f64,
                "секунда" | "second" => (secs % 60) as f64,
                "деньгода" | "dayofyear" => {
                    (day - days_from_civil(y, 1, 1) + 1) as f64
                }
                _ => ((m - 1) / 3 + 1) as f64,
            };
            Ok(Value::Number(part))
        }
        "добавитькдате" | "adddate" => {
            if args.len() < 3 {
                return Err(QueryError::Syntax(
                    "ДОБАВИТЬКДАТЕ requires a date, a period and an amount".into(),
                ));
            }
            let value = eval_arg(&args[0])?;
            let Some(key) = date_key_of_value(&value) else {
                return Ok(Value::Null);
            };
            let Some(unit) = period_unit_from_expr(&args[1]) else {
                return Ok(Value::Null);
            };
            let amount_v = eval_arg(&args[2])?;
            let Some(amount) = value_as_number(&amount_v) else {
                return Ok(Value::Null);
            };
            let result = add_date_key(key, &unit, amount.trunc() as i64)?;
            Ok(Value::Date(format_date_key(result)))
        }
        "началопериода" | "beginofperiod" => {
            if args.len() < 2 {
                return Err(QueryError::Syntax(
                    "НАЧАЛОПЕРИОДА requires a date and a period".into(),
                ));
            }
            let value = eval_arg(&args[0])?;
            let Some(key) = date_key_of_value(&value) else {
                return Ok(Value::Undefined);
            };
            let period_name = match period_unit_from_expr(&args[1]) {
                Some(unit) => unit,
                None => eval_arg(&args[1])?.to_1c_string(),
            };
            let p = parse_periodicity(&period_name)?;
            Ok(Value::Date(format_date_key(period_bucket_start(key, p))))
        }
        "конецпериода" | "endofperiod" => {
            if args.len() < 2 {
                return Err(QueryError::Syntax(
                    "КОНЕЦПЕРИОДА requires a date and a period".into(),
                ));
            }
            let value = eval_arg(&args[0])?;
            let Some(key) = date_key_of_value(&value) else {
                return Ok(Value::Undefined);
            };
            let period_name = match period_unit_from_expr(&args[1]) {
                Some(unit) => unit,
                None => eval_arg(&args[1])?.to_1c_string(),
            };
            let p = parse_periodicity(&period_name)?;
            let start = period_bucket_start(key, p);
            let end = next_period_bucket_start(start, p) - 1;
            Ok(Value::Date(format_date_key(end)))
        }
        "разностьдат" | "datediff" => {
            if args.len() < 3 {
                return Err(QueryError::Syntax(
                    "РАЗНОСТЬДАТ requires two dates and a period".into(),
                ));
            }
            let first = eval_arg(&args[0])?;
            let second = eval_arg(&args[1])?;
            if is_null_value(&first) || is_null_value(&second) {
                return Ok(Value::Null);
            }
            let (Some(k1), Some(k2)) =
                (date_key_of_value(&first), date_key_of_value(&second))
            else {
                return Ok(Value::Null);
            };
            let Some(unit) = period_unit_from_expr(&args[2]) else {
                return Ok(Value::Null);
            };
            let day1 = k1.div_euclid(86400);
            let day2 = k2.div_euclid(86400);
            let secs1 = k1.rem_euclid(86400);
            let secs2 = k2.rem_euclid(86400);
            let diff = match unit.as_str() {
                "секунда" | "second" => (k2 - k1) as f64,
                "минута" | "minute" => (k2 - k1) as f64 / 60.0,
                "час" | "hour" => (k2 - k1) as f64 / 3600.0,
                "день" | "day" => (day2 - day1) as f64,
                "неделя" | "week" => ((day2 - day1) / 7) as f64,
                "месяц" | "month" | "квартал" | "quarter" | "год" | "year" => {
                    let (y1, m1, d1) = civil_from_days(day1);
                    let (y2, m2, d2) = civil_from_days(day2);
                    let mut months = (y2 - y1) * 12 + (m2 as i64 - m1 as i64);
                    // Complete months: a partial trailing month does not count.
                    if months > 0 && (d2, secs2) < (d1, secs1) {
                        months -= 1;
                    } else if months < 0 && (d2, secs2) > (d1, secs1) {
                        months += 1;
                    }
                    match unit.as_str() {
                        "квартал" | "quarter" => (months / 3) as f64,
                        "год" | "year" => (months / 12) as f64,
                        _ => months as f64,
                    }
                }
                _ => {
                    return Err(QueryError::Syntax(format!(
                        "РАЗНОСТЬДАТ: unsupported period '{}'",
                        unit
                    )))
                }
            };
            Ok(Value::Number(diff))
        }
        _ => Err(QueryError::Unsupported(format!(
            "query function '{}' is not supported",
            name
        ))),
    }
}

fn eval_group_expr(
    expr: &Expr,
    source: &SourceData,
    rows: &[usize],
    env: &EvalEnv,
    aliases: Option<&BTreeMap<String, Value>>,
) -> Result<Value, QueryError> {
    match expr {
        Expr::Aggregate {
            func,
            arg,
            distinct,
        } => eval_aggregate(*func, arg.as_deref(), *distinct, source, rows, env),
        Expr::Field(path) => {
            if let Some(aliases) = aliases {
                if path.len() == 1 {
                    if let Some(v) = aliases.get(&path[0].to_lowercase()) {
                        return Ok(v.clone());
                    }
                }
            }
            if let Some(&idx) = rows.first() {
                eval_field(path, &source.rows[idx], env)
            } else {
                Ok(Value::Undefined)
            }
        }
        Expr::Unary { op, expr } => {
            let v = eval_group_expr(expr, source, rows, env, aliases)?;
            apply_unary(*op, v)
        }
        Expr::IsNull { expr, negated } => {
            let v = eval_group_expr(expr, source, rows, env, aliases)?;
            let is_null = is_null_value(&v);
            Ok(Value::Bool(if *negated { !is_null } else { is_null }))
        }
        Expr::Case {
            operand,
            whens,
            else_expr,
        } => {
            let operand_val = match operand {
                Some(e) => Some(eval_group_expr(e, source, rows, env, aliases)?),
                None => None,
            };
            for (cond, value) in whens {
                let matched = match &operand_val {
                    Some(ov) => {
                        let cv = eval_group_expr(cond, source, rows, env, aliases)?;
                        truth_eq(ov, &cv).is_true()
                    }
                    None => Truth::from_value(&eval_group_expr(
                        cond, source, rows, env, aliases,
                    )?)
                    .is_true(),
                };
                if matched {
                    return eval_group_expr(value, source, rows, env, aliases);
                }
            }
            match else_expr {
                Some(e) => eval_group_expr(e, source, rows, env, aliases),
                None => Ok(Value::Null),
            }
        }
        Expr::Func { name, args } => {
            let empty = RowData::default();
            let rep = rows
                .first()
                .map(|&idx| &source.rows[idx])
                .unwrap_or(&empty);
            eval_function_with(name, args, rep, env.db, |e| {
                eval_group_expr(e, source, rows, env, aliases)
            })
        }
        Expr::ValueRef(path) => Ok(value_ref_value(env.db, path)),
        Expr::Cast { expr, type_name } => {
            let v = eval_group_expr(expr, source, rows, env, aliases)?;
            apply_cast(v, type_name)
        }
        Expr::Deref { expr, path } => {
            let v = eval_group_expr(expr, source, rows, env, aliases)?;
            deref_value(v, path, env.db)
        }
        Expr::Binary { op, left, right } => match op {
            BinOp::And => {
                let l = Truth::from_value(&eval_group_expr(
                    left, source, rows, env, aliases,
                )?);
                if l == Truth::False {
                    Ok(Value::Bool(false))
                } else {
                    let r =
                        Truth::from_value(&eval_group_expr(right, source, rows, env, aliases)?);
                    Ok(l.and(r).to_value())
                }
            }
            BinOp::Or => {
                let l = Truth::from_value(&eval_group_expr(
                    left, source, rows, env, aliases,
                )?);
                if l == Truth::True {
                    Ok(Value::Bool(true))
                } else {
                    let r =
                        Truth::from_value(&eval_group_expr(right, source, rows, env, aliases)?);
                    Ok(l.or(r).to_value())
                }
            }
            BinOp::Refs => {
                let l = eval_group_expr(left, source, rows, env, aliases)?;
                Ok(Value::Bool(ref_matches_type(env.db, &l, right)))
            }
            _ => {
                let l = eval_group_expr(left, source, rows, env, aliases)?;
                let r = eval_group_expr(right, source, rows, env, aliases)?;
                eval_binary(*op, l, r)
            }
        },
        Expr::InList { expr, list } => {
            let v = eval_group_expr(expr, source, rows, env, aliases)?;
            if is_null_value(&v) {
                return Ok(Value::Null);
            }
            let mut found = false;
            for item in list {
                let iv = eval_group_expr(item, source, rows, env, aliases)?;
                if let Value::Array(items) = &iv {
                    if items.iter().any(|x| values_equal(&v, x)) {
                        found = true;
                        break;
                    }
                } else if values_equal(&v, &iv) {
                    found = true;
                    break;
                }
            }
            Ok(Value::Bool(found))
        }
        Expr::InSubquery { expr, query } => {
            let sub_rows = env
                .subqueries
                .get(&subquery_key(query))
                .ok_or_else(|| {
                    QueryError::Unsupported("subquery was not evaluated".into())
                })?;
            if let Expr::Tuple(items) = expr.as_ref() {
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    vals.push(eval_group_expr(item, source, rows, env, aliases)?);
                }
                Ok(Value::Bool(sub_rows.iter().any(|r| {
                    r.len() == vals.len()
                        && r.iter().zip(vals.iter()).all(|(iv, v)| values_equal(iv, v))
                })))
            } else {
                let v = eval_group_expr(expr, source, rows, env, aliases)?;
                Ok(Value::Bool(sub_rows.iter().any(|r| {
                    r.first().map(|iv| values_equal(&v, iv)).unwrap_or(false)
                })))
            }
        }
        Expr::Between { expr, low, high } => {
            let v = eval_group_expr(expr, source, rows, env, aliases)?;
            let lo = eval_group_expr(low, source, rows, env, aliases)?;
            let hi = eval_group_expr(high, source, rows, env, aliases)?;
            Ok(between_truth(&v, &lo, &hi).to_value())
        }
        Expr::Like { expr, pattern, escape } => {
            let v = eval_group_expr(expr, source, rows, env, aliases)?;
            let p = eval_group_expr(pattern, source, rows, env, aliases)?;
            let e = match escape {
                Some(escape) => Some(eval_group_expr(escape, source, rows, env, aliases)?),
                None => None,
            };
            Ok(like_truth(&v, &p, e.as_ref()).to_value())
        }
        _ => {
            let empty = RowData::default();
            let rep = rows
                .first()
                .map(|&idx| &source.rows[idx])
                .unwrap_or(&empty);
            eval_expr(expr, rep, env)
        }
    }
}

fn eval_aggregate(
    func: AggFunc,
    arg: Option<&Expr>,
    distinct: bool,
    source: &SourceData,
    rows: &[usize],
    env: &EvalEnv,
) -> Result<Value, QueryError> {
    // COUNT(*) and COUNT() count rows, not argument values.
    if func == AggFunc::Count && !distinct && arg.is_none() {
        return Ok(Value::Number(rows.len() as f64));
    }
    let Some(e) = arg else {
        return Err(QueryError::Syntax(
            "aggregate function requires an expression".into(),
        ));
    };
    let mut values: Vec<Value> = Vec::new();
    for &idx in rows {
        let v = eval_expr(e, &source.rows[idx], env)?;
        if distinct {
            if is_null_value(&v) || values.contains(&v) {
                continue;
            }
        }
        values.push(v);
    }
    match func {
        AggFunc::Count => {
            // COUNT counts non-NULL values; `Неопределено` is a value in 1C.
            let count = values.iter().filter(|v| !is_null_value(v)).count();
            Ok(Value::Number(count as f64))
        }
        AggFunc::Sum | AggFunc::Avg => {
            let mut sum = 0.0f64;
            let mut count = 0usize;
            for v in &values {
                if let Value::Number(n) = v {
                    sum += *n;
                    count += 1;
                }
            }
            if count == 0 {
                // 1C aggregates over an empty/all-NULL set return NULL.
                Ok(Value::Null)
            } else if func == AggFunc::Avg {
                Ok(Value::Number(sum / count as f64))
            } else {
                Ok(Value::Number(sum))
            }
        }
        AggFunc::Max | AggFunc::Min => {
            let mut best: Option<Value> = None;
            for v in values {
                if is_nullish(&v) {
                    continue;
                }
                match &best {
                    None => best = Some(v),
                    Some(cur) => {
                        let ord = compare_non_null(&v, cur)
                            .unwrap_or_else(|| v.to_1c_string().cmp(&cur.to_1c_string()));
                        let take = match func {
                            AggFunc::Max => ord == Ordering::Greater,
                            AggFunc::Min => ord == Ordering::Less,
                            _ => false,
                        };
                        if take {
                            best = Some(v);
                        }
                    }
                }
            }
            Ok(best.unwrap_or(Value::Null))
        }
    }
}

/// Three-valued logic used by the 1C query language. SQL `NULL` is both the
/// null value and the result of an unknown boolean predicate; `Bool(false)`
/// is a definite false and never represents unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Truth {
    True,
    False,
    Unknown,
}

impl Truth {
    fn from_value(value: &Value) -> Truth {
        match value {
            Value::Null => Truth::Unknown,
            Value::Bool(true) => Truth::True,
            Value::Bool(false) => Truth::False,
            other => {
                if other.truthy() {
                    Truth::True
                } else {
                    Truth::False
                }
            }
        }
    }

    fn to_value(self) -> Value {
        match self {
            Truth::True => Value::Bool(true),
            Truth::False => Value::Bool(false),
            Truth::Unknown => Value::Null,
        }
    }

    fn is_true(self) -> bool {
        self == Truth::True
    }

    fn not(self) -> Truth {
        match self {
            Truth::True => Truth::False,
            Truth::False => Truth::True,
            Truth::Unknown => Truth::Unknown,
        }
    }

    fn and(self, other: Truth) -> Truth {
        match (self, other) {
            (Truth::False, _) | (_, Truth::False) => Truth::False,
            (Truth::True, Truth::True) => Truth::True,
            _ => Truth::Unknown,
        }
    }

    fn or(self, other: Truth) -> Truth {
        match (self, other) {
            (Truth::True, _) | (_, Truth::True) => Truth::True,
            (Truth::False, Truth::False) => Truth::False,
            _ => Truth::Unknown,
        }
    }
}

fn apply_unary(op: UnOp, v: Value) -> Result<Value, QueryError> {
    match op {
        UnOp::Not => Ok(Truth::from_value(&v).not().to_value()),
        UnOp::Neg => match v {
            Value::Number(n) => Ok(Value::Number(-n)),
            Value::Null => Ok(Value::Null),
            other => Err(QueryError::Unsupported(format!(
                "unary minus on non-number: {}",
                other
            ))),
        },
        UnOp::Pos => match v {
            Value::Number(n) => Ok(Value::Number(n)),
            other => Err(QueryError::Unsupported(format!(
                "unary plus on non-number: {}",
                other
            ))),
        },
    }
}

fn truth_eq(a: &Value, b: &Value) -> Truth {
    if is_null_value(a) || is_null_value(b) {
        Truth::Unknown
    } else if values_equal(a, b) {
        Truth::True
    } else {
        Truth::False
    }
}

fn truth_compare(op: BinOp, l: &Value, r: &Value) -> Truth {
    if is_null_value(l) || is_null_value(r) {
        return Truth::Unknown;
    }
    let Some(ord) = compare_non_null(l, r) else {
        return Truth::False;
    };
    let res = match op {
        BinOp::Lt => ord == Ordering::Less,
        BinOp::Gt => ord == Ordering::Greater,
        BinOp::Le => ord != Ordering::Greater,
        BinOp::Ge => ord != Ordering::Less,
        _ => false,
    };
    if res {
        Truth::True
    } else {
        Truth::False
    }
}

fn between_truth(v: &Value, low: &Value, high: &Value) -> Truth {
    // `v BETWEEN low AND high` is `v >= low AND v <= high` in three-valued
    // logic: `1 BETWEEN 2 AND NULL` is false, not unknown.
    truth_compare(BinOp::Ge, v, low).and(truth_compare(BinOp::Le, v, high))
}

fn like_match(text: &str, pattern: &str, escape: Option<char>) -> bool {
    // 1C LIKE/ПОДОБНО is case-insensitive (including Cyrillic).
    let text_lower = text.to_lowercase();
    let pattern_lower = pattern.to_lowercase();
    let escape_lower = escape.map(|c| c.to_lowercase().next().unwrap_or(c));
    let t: Vec<char> = text_lower.chars().collect();
    enum LikeToken {
        Percent,
        AnyChar,
        Literal(char),
    }
    let raw: Vec<char> = pattern_lower.chars().collect();
    let mut p = Vec::new();
    let mut i = 0usize;
    while i < raw.len() {
        let ch = raw[i];
        if Some(ch) == escape_lower && i + 1 < raw.len() {
            p.push(LikeToken::Literal(raw[i + 1]));
            i += 2;
            continue;
        }
        match ch {
            '%' => p.push(LikeToken::Percent),
            '_' => p.push(LikeToken::AnyChar),
            other => p.push(LikeToken::Literal(other)),
        }
        i += 1;
    }
    let mut dp = vec![vec![false; p.len() + 1]; t.len() + 1];
    dp[0][0] = true;
    for j in 1..=p.len() {
        if matches!(p[j - 1], LikeToken::Percent) {
            dp[0][j] = dp[0][j - 1];
        }
    }
    for i in 1..=t.len() {
        for j in 1..=p.len() {
            dp[i][j] = match p[j - 1] {
                LikeToken::Percent => dp[i][j - 1] || dp[i - 1][j],
                LikeToken::AnyChar => dp[i - 1][j - 1],
                LikeToken::Literal(c) => c == t[i - 1] && dp[i - 1][j - 1],
            };
        }
    }
    dp[t.len()][p.len()]
}

fn like_truth(value: &Value, pattern: &Value, escape: Option<&Value>) -> Truth {
    if is_null_value(value) || is_null_value(pattern) || escape.map(is_null_value).unwrap_or(false) {
        return Truth::Unknown;
    }
    if matches!(value, Value::Undefined) || matches!(pattern, Value::Undefined) {
        return Truth::False;
    }
    let escape_char = escape
        .map(|v| v.to_1c_string())
        .and_then(|s| s.chars().next());
    if like_match(&value.to_1c_string(), &pattern.to_1c_string(), escape_char) {
        Truth::True
    } else {
        Truth::False
    }
}

fn eval_binary(op: BinOp, l: Value, r: Value) -> Result<Value, QueryError> {
    match op {
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
            // NULL propagates through arithmetic (including `NULL / 0`).
            if is_null_value(&l) || is_null_value(&r) {
                return Ok(Value::Null);
            }
            let (Value::Number(a), Value::Number(b)) = (&l, &r) else {
                return Err(QueryError::Unsupported(format!(
                    "arithmetic on non-numbers: {} and {}",
                    l, r
                )));
            };
            let result = match op {
                BinOp::Add => a + b,
                BinOp::Sub => a - b,
                BinOp::Mul => a * b,
                BinOp::Div => {
                    if *b == 0.0 {
                        return Err(QueryError::Unsupported("division by zero".into()));
                    }
                    a / b
                }
                _ => unreachable!(),
            };
            Ok(Value::Number(result))
        }
        BinOp::Eq => Ok(truth_eq(&l, &r).to_value()),
        BinOp::Ne => Ok(truth_eq(&l, &r).not().to_value()),
        BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
            Ok(truth_compare(op, &l, &r).to_value())
        }
        BinOp::And | BinOp::Or | BinOp::Refs => unreachable!(),
    }
}

/// Evaluates `left ССЫЛКА <TypePath>`: whether `left` is a reference of the
/// named metadata type (e.g. `Документ.ДоговорРаботыУслуги`).
fn ref_matches_type(db: &Db, value: &Value, type_expr: &Expr) -> bool {
    let Value::Ref(r) = value else {
        return false;
    };
    let Expr::Field(path) = type_expr else {
        return false;
    };
    let (prefixed_kind, object_name) = ref_object_parts(&r.object);
    if object_name.is_empty() {
        return false;
    }
    let Some((first, rest)) = path.split_first() else {
        return false;
    };
    let Some(wanted_kind) = kind_prefix_kind(first) else {
        return rest.is_empty() && object_name.eq_ignore_ascii_case(first);
    };
    let actual_kind = prefixed_kind.or_else(|| {
        db.config
            .objects
            .iter()
            .find(|o| o.name.eq_ignore_ascii_case(object_name))
            .map(|o| o.kind.clone())
    });
    if actual_kind.as_ref() != Some(&wanted_kind) {
        return false;
    }
    match rest.first() {
        Some(expected) => object_name.eq_ignore_ascii_case(expected),
        None => true,
    }
}
/// SQL NULL is only `Value::Null`. 1C keeps `Неопределено` (Undefined) as a
/// distinct value: `Неопределено ЕСТЬ NULL` is false and `ЕСТЬNULL` does not
/// replace it.
fn is_null_value(v: &Value) -> bool {
    matches!(v, Value::Null)
}

fn is_nullish(v: &Value) -> bool {
    matches!(v, Value::Undefined | Value::Null)
}

/// Definite equality for non-NULL values. SQL NULL never compares equal here;
/// predicate evaluation wraps this through [`truth_eq`] so `NULL = NULL`
/// yields unknown (`Value::Null`). Plain `Value`/BSL equality is unaffected.
fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Undefined, Value::Undefined) => true,
        (Value::Null, Value::Null) => false,
        (Value::Undefined, _) | (_, Value::Undefined) => false,
        (Value::Null, _) | (_, Value::Null) => false,
        (Value::Number(x), Value::Number(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Ref(x), Value::Ref(y)) => x == y,
        (Value::Date(x), Value::Date(y)) => match (parse_date_key(x), parse_date_key(y)) {
            (Some(kx), Some(ky)) => kx == ky,
            _ => x == y,
        },
        (Value::Date(x), Value::String(y)) | (Value::String(y), Value::Date(x)) => {
            match (parse_date_key(x), parse_date_key(y)) {
                (Some(kx), Some(ky)) => kx == ky,
                _ => false,
            }
        }
        _ => false,
    }
}

fn compare_non_null(a: &Value, b: &Value) -> Option<Ordering> {
    if is_null_value(a) || is_null_value(b) {
        return None;
    }
    match (a, b) {
        // 1C orders `Неопределено` before every other value for `<`/`>`.
        (Value::Undefined, Value::Undefined) => Some(Ordering::Equal),
        (Value::Undefined, _) => Some(Ordering::Less),
        (_, Value::Undefined) => Some(Ordering::Greater),
        (Value::Number(x), Value::Number(y)) => x.partial_cmp(y),
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        (Value::Ref(x), Value::Ref(y)) => {
            Some((x.object.as_str(), x.key.as_str()).cmp(&(y.object.as_str(), y.key.as_str())))
        }
        (Value::Date(x), Value::Date(y)) => Some(match (parse_date_key(x), parse_date_key(y)) {
            (Some(kx), Some(ky)) => kx.cmp(&ky),
            _ => x.cmp(y),
        }),
        (Value::Date(x), Value::String(y)) => Some(
            match (parse_date_key(x), parse_date_key(y)) {
                (Some(kx), Some(ky)) => kx.cmp(&ky),
                _ => x.cmp(y),
            },
        ),
        (Value::String(x), Value::Date(y)) => Some(
            match (parse_date_key(x), parse_date_key(y)) {
                (Some(kx), Some(ky)) => kx.cmp(&ky),
                _ => x.cmp(y),
            },
        ),
        _ => None,
    }
}

fn compare_sort_values(a: &Value, b: &Value, desc: bool) -> Ordering {
    let an = is_nullish(a);
    let bn = is_nullish(b);
    if an || bn {
        // In 1C NULL sorts before every value ascending and after every
        // value descending.
        if an && bn {
            return Ordering::Equal;
        }
        if an {
            return if desc { Ordering::Greater } else { Ordering::Less };
        }
        return if desc { Ordering::Less } else { Ordering::Greater };
    }
    match compare_non_null(a, b) {
        Some(ord) => {
            if desc {
                ord.reverse()
            } else {
                ord
            }
        }
        None => {
            let (sa, sb) = (a.to_1c_string(), b.to_1c_string());
            if desc {
                sb.cmp(&sa)
            } else {
                sa.cmp(&sb)
            }
        }
    }
}

fn parse_date_key(s: &str) -> Option<i64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if (t.len() == 8 || t.len() == 14) && t.chars().all(|c| c.is_ascii_digit()) {
        let y: i64 = t[0..4].parse().ok()?;
        let mo: i64 = t[4..6].parse().ok()?;
        let d: i64 = t[6..8].parse().ok()?;
        let (h, mi, se) = if t.len() == 14 {
            (
                t[8..10].parse().ok()?,
                t[10..12].parse().ok()?,
                t[12..14].parse().ok()?,
            )
        } else {
            (0, 0, 0)
        };
        if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 59 {
            return None;
        }
        return Some(days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se);
    }
    let mut parts = t.split_whitespace();
    let date_part = parts.next()?;
    let time_part = parts.next().unwrap_or("");
    let dparts: Vec<&str> = date_part.split('.').collect();
    if dparts.len() != 3 {
        return None;
    }
    let d: i64 = dparts[0].parse().ok()?;
    let mo: i64 = dparts[1].parse().ok()?;
    let y: i64 = dparts[2].parse().ok()?;
    let (h, mi, se) = if time_part.is_empty() {
        (0, 0, 0)
    } else {
        let tparts: Vec<&str> = time_part.split(':').collect();
        if tparts.len() < 2 || tparts.len() > 3 {
            return None;
        }
        let h: i64 = tparts[0].parse().ok()?;
        let mi: i64 = tparts[1].parse().ok()?;
        let se: i64 = if tparts.len() == 3 {
            tparts[2].parse().ok()?
        } else {
            0
        };
        (h, mi, se)
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    Some(days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se)
}

/// Days since 1970-01-01 (Howard Hinnant's civil calendar algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Inverse of [`days_from_civil`]: (year, month, day) for days since 1970-01-01.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

/// Turnover periodicity (`Обороты(Начало, Конец, Периодичность)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Periodicity {
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Decade,
    Month,
    Quarter,
    HalfYear,
    Year,
    Registrar,
}

fn parse_periodicity(name: &str) -> Result<Periodicity, QueryError> {
    match name.trim().to_lowercase().as_str() {
        "секунда" | "second" => Ok(Periodicity::Second),
        "минута" | "minute" => Ok(Periodicity::Minute),
        "час" | "hour" => Ok(Periodicity::Hour),
        "день" | "day" => Ok(Periodicity::Day),
        "неделя" | "week" => Ok(Periodicity::Week),
        "декада" | "decade" => Ok(Periodicity::Decade),
        "месяц" | "month" => Ok(Periodicity::Month),
        "квартал" | "quarter" => Ok(Periodicity::Quarter),
        "полугодие" | "halfyear" | "half_year" | "half-year" => Ok(Periodicity::HalfYear),
        "год" | "year" => Ok(Periodicity::Year),
        "регистратор" | "recorder" => Ok(Periodicity::Registrar),
        // Modeled: the model has no register periodicity metadata, so `Авто`
        // groups by recorder (the finest standard periodicity).
        "авто" | "auto" => Ok(Periodicity::Registrar),
        other => Err(QueryError::Unsupported(format!(
            "unknown turnover periodicity: {}",
            other
        ))),
    }
}

fn periodicity_from_expr(expr: &Expr, env: &EvalEnv) -> Result<Periodicity, QueryError> {
    let name = match expr {
        Expr::Field(path) if path.len() == 1 => path[0].clone(),
        Expr::Str(s) => s.clone(),
        other => {
            let empty = RowData::default();
            match eval_expr(other, &empty, env)? {
                Value::String(s) => s,
                other => {
                    return Err(QueryError::Unsupported(format!(
                        "turnover periodicity must be a name or string, got {}",
                        other
                    )))
                }
            }
        }
    };
    parse_periodicity(&name)
}

/// Start (in date-key seconds) of the bucket following the one that starts at
/// `bucket_start`. Used to compute the inclusive end of a bucket.
fn next_period_bucket_start(bucket_start: i64, p: Periodicity) -> i64 {
    match p {
        Periodicity::Second | Periodicity::Registrar => bucket_start + 1,
        Periodicity::Minute => bucket_start + 60,
        Periodicity::Hour => bucket_start + 3600,
        Periodicity::Day => bucket_start + 86400,
        Periodicity::Week => bucket_start + 7 * 86400,
        Periodicity::Decade => period_bucket_start(bucket_start + 11 * 86400, p),
        Periodicity::Month => period_bucket_start(bucket_start + 32 * 86400, p),
        Periodicity::Quarter => period_bucket_start(bucket_start + 100 * 86400, p),
        Periodicity::HalfYear => period_bucket_start(bucket_start + 200 * 86400, p),
        Periodicity::Year => period_bucket_start(bucket_start + 400 * 86400, p),
    }
}

/// Start (in date-key seconds) of the calendar bucket containing `key`.
/// Weeks start on Monday; decades split a month into 1-10, 11-20, 21-end.
fn period_bucket_start(key: i64, p: Periodicity) -> i64 {
    match p {
        Periodicity::Minute => key - key.rem_euclid(60),
        Periodicity::Hour => key - key.rem_euclid(3600),
        Periodicity::Second | Periodicity::Registrar => key,
        _ => {
            let day = key.div_euclid(86400);
            let (y, m, d) = civil_from_days(day);
            let start_day = match p {
                Periodicity::Day => day,
                Periodicity::Week => day - (day + 3).rem_euclid(7),
                Periodicity::Decade => {
                    let sd = if d <= 10 {
                        1
                    } else if d <= 20 {
                        11
                    } else {
                        21
                    };
                    days_from_civil(y, m, sd)
                }
                Periodicity::Month => days_from_civil(y, m, 1),
                Periodicity::Quarter => {
                    let sm = ((m - 1) / 3) * 3 + 1;
                    days_from_civil(y, sm, 1)
                }
                Periodicity::HalfYear => {
                    let sm = if m <= 6 { 1 } else { 7 };
                    days_from_civil(y, sm, 1)
                }
                Periodicity::Year => days_from_civil(y, 1, 1),
                Periodicity::Minute
                | Periodicity::Hour
                | Periodicity::Second
                | Periodicity::Registrar => unreachable!(),
            };
            start_day * 86400
        }
    }
}

/// Format a date-key back into the 1C display form `DD.MM.YYYY H:MM:SS`.
fn format_date_key(key: i64) -> String {
    let day = key.div_euclid(86400);
    let secs = key.rem_euclid(86400);
    let (y, m, d) = civil_from_days(day);
    format!(
        "{:02}.{:02}.{:04} {:02}:{:02}:{:02}",
        d,
        m,
        y,
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

fn add_source_alias(src: &SourceRef, out: &mut HashSet<String>) {
    if let Some(alias) = &src.alias {
        out.insert(alias.to_lowercase());
    } else if let Some(last) = src.path.last() {
        out.insert(last.to_lowercase());
    }
}

fn query_source_aliases(q: &Query) -> HashSet<String> {
    let mut out = HashSet::new();
    add_source_alias(&q.source, &mut out);
    for join in &q.joins {
        add_source_alias(&join.source, &mut out);
    }
    for union in &q.unions {
        out.extend(query_source_aliases(&union.query));
    }
    out
}

/// Replaces references to the outer query row in a correlated subquery with
/// private parameters (`__corr_N`) bound to the current outer row values.
fn substitute_query_outer(
    q: &mut Query,
    row: &RowData,
    env: &EvalEnv,
    extra: &mut BTreeMap<String, Value>,
    counter: &mut usize,
) -> Result<(), QueryError> {
    let aliases = query_source_aliases(q);
    for item in &mut q.select {
        if let SelectItem::Expr { expr, .. } = item {
            substitute_expr_outer(expr, row, env, &aliases, extra, counter)?;
        }
    }
    substitute_source_outer(&mut q.source, row, env, &aliases, extra, counter)?;
    for join in &mut q.joins {
        substitute_source_outer(&mut join.source, row, env, &aliases, extra, counter)?;
        if let Some(on) = &mut join.on {
            substitute_expr_outer(on, row, env, &aliases, extra, counter)?;
        }
    }
    if let Some(where_expr) = &mut q.where_expr {
        substitute_expr_outer(where_expr, row, env, &aliases, extra, counter)?;
    }
    for expr in &mut q.group_by {
        substitute_expr_outer(expr, row, env, &aliases, extra, counter)?;
    }
    if let Some(having) = &mut q.having {
        substitute_expr_outer(having, row, env, &aliases, extra, counter)?;
    }
    for item in &mut q.order_by {
        substitute_expr_outer(&mut item.expr, row, env, &aliases, extra, counter)?;
    }
    for union in &mut q.unions {
        substitute_query_outer(&mut union.query, row, env, extra, counter)?;
    }
    if let Some(totals) = &mut q.totals {
        for expr in &mut totals.aggregates {
            substitute_expr_outer(expr, row, env, &aliases, extra, counter)?;
        }
    }
    Ok(())
}

fn substitute_source_outer(
    src: &mut SourceRef,
    row: &RowData,
    env: &EvalEnv,
    aliases: &HashSet<String>,
    extra: &mut BTreeMap<String, Value>,
    counter: &mut usize,
) -> Result<(), QueryError> {
    for arg in &mut src.args {
        if let Some(expr) = arg {
            substitute_expr_outer(expr, row, env, aliases, extra, counter)?;
        }
    }
    if let Some(sub) = &mut src.subquery {
        substitute_query_outer(sub, row, env, extra, counter)?;
    }
    Ok(())
}

fn substitute_expr_outer(
    expr: &mut Expr,
    row: &RowData,
    env: &EvalEnv,
    inner_aliases: &HashSet<String>,
    extra: &mut BTreeMap<String, Value>,
    counter: &mut usize,
) -> Result<(), QueryError> {
    match expr {
        Expr::Field(path) => {
            if path.len() >= 2 {
                let alias = path[0].to_lowercase();
                if !inner_aliases.contains(&alias) && row.namespaces.contains_key(&alias) {
                    if let Ok(value) = eval_expr(expr, row, env) {
                        let name = format!("__corr_{}", *counter);
                        *counter += 1;
                        extra.insert(name.clone(), value);
                        *expr = Expr::Param(name);
                    }
                }
            }
            Ok(())
        }
        Expr::Unary { expr, .. }
        | Expr::IsNull { expr, .. }
        | Expr::Cast { expr, .. }
        | Expr::Deref { expr, .. } => {
            substitute_expr_outer(expr, row, env, inner_aliases, extra, counter)
        }
        Expr::Aggregate { arg, .. } => {
            if let Some(arg) = arg {
                substitute_expr_outer(arg, row, env, inner_aliases, extra, counter)?;
            }
            Ok(())
        }
        Expr::Case {
            operand,
            whens,
            else_expr,
        } => {
            if let Some(op) = operand {
                substitute_expr_outer(op, row, env, inner_aliases, extra, counter)?;
            }
            for (cond, value) in whens {
                substitute_expr_outer(cond, row, env, inner_aliases, extra, counter)?;
                substitute_expr_outer(value, row, env, inner_aliases, extra, counter)?;
            }
            if let Some(e) = else_expr {
                substitute_expr_outer(e, row, env, inner_aliases, extra, counter)?;
            }
            Ok(())
        }
        Expr::Func { args, .. } => {
            for arg in args {
                substitute_expr_outer(arg, row, env, inner_aliases, extra, counter)?;
            }
            Ok(())
        }
        Expr::Tuple(items) => {
            for item in items {
                substitute_expr_outer(item, row, env, inner_aliases, extra, counter)?;
            }
            Ok(())
        }
        Expr::InList { expr, list } => {
            substitute_expr_outer(expr, row, env, inner_aliases, extra, counter)?;
            for item in list {
                substitute_expr_outer(item, row, env, inner_aliases, extra, counter)?;
            }
            Ok(())
        }
        Expr::InSubquery { expr, query } => {
            substitute_expr_outer(expr, row, env, inner_aliases, extra, counter)?;
            let mut nested = (**query).clone();
            substitute_query_outer(&mut nested, row, env, extra, counter)?;
            **query = nested;
            Ok(())
        }
        Expr::Between { expr, low, high } => {
            substitute_expr_outer(expr, row, env, inner_aliases, extra, counter)?;
            substitute_expr_outer(low, row, env, inner_aliases, extra, counter)?;
            substitute_expr_outer(high, row, env, inner_aliases, extra, counter)
        }
        Expr::Like { expr, pattern, escape } => {
            substitute_expr_outer(expr, row, env, inner_aliases, extra, counter)?;
            substitute_expr_outer(pattern, row, env, inner_aliases, extra, counter)?;
            if let Some(escape) = escape {
                substitute_expr_outer(escape, row, env, inner_aliases, extra, counter)?;
            }
            Ok(())
        }
        Expr::Binary { op, left, right } => {
            substitute_expr_outer(left, row, env, inner_aliases, extra, counter)?;
            if *op != BinOp::Refs {
                substitute_expr_outer(right, row, env, inner_aliases, extra, counter)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn collect_expr_subqueries(
    expr: &Expr,
    db: &Db,
    params: &BTreeMap<String, Value>,
    temps: &BTreeMap<String, QueryResult>,
    out: &mut HashMap<usize, Vec<Vec<Value>>>,
) -> Result<(), QueryError> {
    match expr {
        Expr::InSubquery { expr, query } => {
            collect_expr_subqueries(expr, db, params, temps, out)?;
            // Uncorrelated subqueries are evaluated once here. A correlated
            // subquery fails with an unknown outer alias and is evaluated per
            // outer row in `eval_expr` instead.
            if let Ok(result) = execute_query_ctx(db, query, params, temps) {
                if result.columns.is_empty() {
                    return Err(QueryError::Syntax(
                        "subquery in IN/В must return at least one column".into(),
                    ));
                }
                let expected_cols = match expr.as_ref() {
                    Expr::Tuple(items) => items.len(),
                    _ => 1,
                };
                if result.columns.len() != expected_cols {
                    return Err(QueryError::Syntax(format!(
                        "subquery in IN/В returns {} columns, expected {}",
                        result.columns.len(),
                        expected_cols
                    )));
                }
                out.insert(subquery_key(query), result.rows);
                collect_subqueries(query, db, params, temps, out)?;
            }
        }
        Expr::Unary { expr, .. }
        | Expr::IsNull { expr, .. }
        | Expr::Cast { expr, .. }
        | Expr::Deref { expr, .. } => {
            collect_expr_subqueries(expr, db, params, temps, out)?;
        }
        Expr::Aggregate { arg, .. } => {
            if let Some(a) = arg {
                collect_expr_subqueries(a, db, params, temps, out)?;
            }
        }
        Expr::Case {
            operand,
            whens,
            else_expr,
        } => {
            if let Some(op) = operand {
                collect_expr_subqueries(op, db, params, temps, out)?;
            }
            for (cond, value) in whens {
                collect_expr_subqueries(cond, db, params, temps, out)?;
                collect_expr_subqueries(value, db, params, temps, out)?;
            }
            if let Some(e) = else_expr {
                collect_expr_subqueries(e, db, params, temps, out)?;
            }
        }
        Expr::Func { args, .. } => {
            for arg in args {
                collect_expr_subqueries(arg, db, params, temps, out)?;
            }
        }
        Expr::Tuple(items) => {
            for item in items {
                collect_expr_subqueries(item, db, params, temps, out)?;
            }
        }
        Expr::Binary { op, left, right } => {
            collect_expr_subqueries(left, db, params, temps, out)?;
            if *op != BinOp::Refs {
                collect_expr_subqueries(right, db, params, temps, out)?;
            }
        }
        Expr::InList { expr, list } => {
            collect_expr_subqueries(expr, db, params, temps, out)?;
            for item in list {
                collect_expr_subqueries(item, db, params, temps, out)?;
            }
        }
        Expr::Between { expr, low, high } => {
            collect_expr_subqueries(expr, db, params, temps, out)?;
            collect_expr_subqueries(low, db, params, temps, out)?;
            collect_expr_subqueries(high, db, params, temps, out)?;
        }
        Expr::Like { expr, pattern, escape } => {
            collect_expr_subqueries(expr, db, params, temps, out)?;
            collect_expr_subqueries(pattern, db, params, temps, out)?;
            if let Some(escape) = escape {
                collect_expr_subqueries(escape, db, params, temps, out)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn collect_source_subqueries(
    src: &SourceRef,
    db: &Db,
    params: &BTreeMap<String, Value>,
    temps: &BTreeMap<String, QueryResult>,
    out: &mut HashMap<usize, Vec<Vec<Value>>>,
) -> Result<(), QueryError> {
    for arg in &src.args {
        if let Some(arg) = arg {
            collect_expr_subqueries(arg, db, params, temps, out)?;
        }
    }
    if let Some(sub) = &src.subquery {
        collect_subqueries(sub, db, params, temps, out)?;
    }
    Ok(())
}

fn collect_subqueries(
    query: &Query,
    db: &Db,
    params: &BTreeMap<String, Value>,
    temps: &BTreeMap<String, QueryResult>,
    out: &mut HashMap<usize, Vec<Vec<Value>>>,
) -> Result<(), QueryError> {
    collect_source_subqueries(&query.source, db, params, temps, out)?;
    for join in &query.joins {
        collect_source_subqueries(&join.source, db, params, temps, out)?;
        if let Some(on) = &join.on {
            collect_expr_subqueries(on, db, params, temps, out)?;
        }
    }
    for item in &query.select {
        if let SelectItem::Expr { expr, .. } = item {
            collect_expr_subqueries(expr, db, params, temps, out)?;
        }
    }
    if let Some(w) = &query.where_expr {
        collect_expr_subqueries(w, db, params, temps, out)?;
    }
    for g in &query.group_by {
        collect_expr_subqueries(g, db, params, temps, out)?;
    }
    if let Some(h) = &query.having {
        collect_expr_subqueries(h, db, params, temps, out)?;
    }
    for o in &query.order_by {
        collect_expr_subqueries(&o.expr, db, params, temps, out)?;
    }
    Ok(())
}

/// Executes a query or query package against `db`. Statements run in order
/// sharing a temporary-table map; the result of the last SELECT statement is
/// returned (`ПОМЕСТИТЬ` and `УНИЧТОЖИТЬ` statements yield an empty result).
pub fn execute_package(
    db: &Db,
    statements: &[Statement],
    params: &BTreeMap<String, Value>,
) -> Result<QueryResult, QueryError> {
    let results = execute_package_all(db, statements, params)?;
    Ok(results.into_iter().last().unwrap_or(QueryResult {
        columns: Vec::new(),
        rows: Vec::new(),
    }))
}

/// Executes a query package and returns one result per `ВЫБРАТЬ` statement,
/// mirroring 1C `Запрос.ВыполнитьПакет()`. `ПОМЕСТИТЬ` produces a single row
/// with column `Количество` (number of rows placed into the temporary table);
/// `УНИЧТОЖИТЬ` is a command and produces none.
pub fn execute_package_all(
    db: &Db,
    statements: &[Statement],
    params: &BTreeMap<String, Value>,
) -> Result<Vec<QueryResult>, QueryError> {
    Ok(execute_package_all_with_temps(db, statements, params)?.0)
}

/// Like [`execute_package_all`], additionally returning the schemas (column
/// names) of temporary tables left in the package at the end.
pub fn execute_package_all_with_temps(
    db: &Db,
    statements: &[Statement],
    params: &BTreeMap<String, Value>,
) -> Result<(Vec<QueryResult>, BTreeMap<String, Vec<String>>), QueryError> {
    let (results, temps) =
        execute_package_all_with_state(db, statements, params, &BTreeMap::new())?;
    let schemas = temps
        .into_iter()
        .map(|(name, result)| (name, result.columns))
        .collect();
    Ok((results, schemas))
}

/// Like [`execute_package_all_with_temps`], but starts from an existing map
/// of temporary tables and returns the full resulting temp-table contents.
/// This lets `МенеджерВременныхТаблиц` keep state instead of replaying all
/// previous statements on every query.
pub fn execute_package_all_with_state(
    db: &Db,
    statements: &[Statement],
    params: &BTreeMap<String, Value>,
    initial_temps: &BTreeMap<String, QueryResult>,
) -> Result<(Vec<QueryResult>, BTreeMap<String, QueryResult>), QueryError> {
    let mut temps = initial_temps.clone();
    let mut results = Vec::new();
    for statement in statements {
        match statement {
            Statement::Destroy(name) => {
                temps.remove(&name.to_lowercase());
            }
            Statement::Query(query) => {
                let result = execute_query_ctx(db, query, params, &temps)?;
                if let Some(name) = &query.into {
                    let count = result.rows.len() as f64;
                    temps.insert(name.to_lowercase(), result);
                    results.push(QueryResult {
                        columns: vec!["Количество".into()],
                        rows: vec![vec![Value::Number(count)]],
                    });
                } else {
                    results.push(result);
                }
            }
        }
    }
    Ok((results, temps))
}

#[allow(dead_code)]
pub fn execute_query(
    db: &Db,
    query: &Query,
    params: &BTreeMap<String, Value>,
) -> Result<QueryResult, QueryError> {
    let empty = BTreeMap::new();
    execute_query_ctx(db, query, params, &empty)
}

fn execute_query_ctx(
    db: &Db,
    query: &Query,
    params: &BTreeMap<String, Value>,
    temps: &BTreeMap<String, QueryResult>,
) -> Result<QueryResult, QueryError> {
    if query.unions.is_empty() {
        return execute_query_single(db, query, params, temps);
    }
    let mut base_query = query.clone();
    base_query.unions.clear();
    base_query.order_by.clear();
    base_query.auto_order = false;
    let mut result = execute_query_single(db, &base_query, params, temps)?;
    for branch in &query.unions {
        let branch_result = execute_query_ctx(db, &branch.query, params, temps)?;
        if branch_result.columns.len() != result.columns.len() {
            return Err(QueryError::Syntax(format!(
                "UNION queries return different column counts: {} and {}",
                result.columns.len(),
                branch_result.columns.len()
            )));
        }
        if branch.all {
            result.rows.extend(branch_result.rows);
        } else {
            let mut unique: Vec<Vec<Value>> = Vec::new();
            for row in result.rows.drain(..) {
                if !unique.contains(&row) {
                    unique.push(row);
                }
            }
            for row in branch_result.rows {
                if !unique.contains(&row) {
                    unique.push(row);
                }
            }
            result.rows = unique;
        }
    }
    if !query.order_by.is_empty() {
        apply_union_order(db, query, &mut result, params, temps)?;
    }
    Ok(result)
}

/// Sorts the combined rows of a UNION query by the trailing ORDER BY, using
/// the output columns of the first branch as a synthetic row schema.
fn apply_union_order(
    db: &Db,
    query: &Query,
    result: &mut QueryResult,
    params: &BTreeMap<String, Value>,
    temps: &BTreeMap<String, QueryResult>,
) -> Result<(), QueryError> {
    let mut schema = SourceSchema::default();
    for col in &result.columns {
        schema.add_bare_name(col);
    }
    let rows: Vec<RowData> = result
        .rows
        .iter()
        .map(|row| {
            let mut data = RowData::default();
            for (i, col) in result.columns.iter().enumerate() {
                data.bare.insert(
                    col.to_lowercase(),
                    row.get(i).cloned().unwrap_or(Value::Undefined),
                );
            }
            data
        })
        .collect();
    let source = SourceData {
        schema,
        columns: result.columns.clone(),
        rows,
    };
    let env = EvalEnv {
        db,
        params,
        subqueries: HashMap::new(),
        temps,
    };
    let mut orders: Vec<(OrderKey, bool)> = Vec::new();
    for item in &query.order_by {
        if let Expr::Number(n) = item.expr {
            if n.fract() == 0.0 && n >= 1.0 && (n as usize) <= result.columns.len() {
                orders.push((OrderKey::Output(n as usize - 1), item.desc));
                continue;
            }
        }
        if let Expr::Field(path) = &item.expr {
            if path.len() == 1 {
                let lower = path[0].to_lowercase();
                if let Some(idx) = result
                    .columns
                    .iter()
                    .position(|c| c.to_lowercase() == lower)
                {
                    orders.push((OrderKey::Output(idx), item.desc));
                    continue;
                }
            }
        }
        validate_expr(&item.expr, &source.schema)?;
        orders.push((OrderKey::Expr(item.expr.clone()), item.desc));
    }
    let mut keyed: Vec<(Vec<Value>, Vec<Value>)> = Vec::with_capacity(result.rows.len());
    for (idx, row) in result.rows.iter().enumerate() {
        let mut keys = Vec::with_capacity(orders.len());
        for (key, _) in &orders {
            let value = match key {
                OrderKey::Output(i) => row.get(*i).cloned().unwrap_or(Value::Undefined),
                OrderKey::Expr(expr) => eval_expr(expr, &source.rows[idx], &env)?,
            };
            keys.push(value);
        }
        keyed.push((keys, row.clone()));
    }
    keyed.sort_by(|a, b| {
        for (i, (_, desc)) in orders.iter().enumerate() {
            let cmp = compare_sort_values(&a.0[i], &b.0[i], *desc);
            if cmp != Ordering::Equal {
                return cmp;
            }
        }
        Ordering::Equal
    });
    result.rows = keyed.into_iter().map(|(_, row)| row).collect();
    Ok(())
}

fn is_rollup_accounting_virtual(db: &Db, src: &SourceRef) -> bool {
    if src.subquery.is_some() || src.param.is_some() || src.path.len() < 2 {
        return false;
    }
    let parsed_prefix = kind_prefix_kind(&src.path[0]);
    let (object_name, tail): (&str, &[String]) = match parsed_prefix {
        Some(ObjectKind::AccountingRegister) => (src.path[1].as_str(), &src.path[2..]),
        Some(_) => return false,
        None => {
            let Some(obj) = find_object(db, &src.path[0]) else {
                return false;
            };
            if obj.kind != ObjectKind::AccountingRegister {
                return false;
            }
            (src.path[0].as_str(), &src.path[1..])
        }
    };
    if tail.len() != 1 {
        return false;
    }
    matches!(
        accounting_virtual_kind(&tail[0]),
        Some(AccountingVirtualKind::Balances)
            | Some(AccountingVirtualKind::Turnovers)
            | Some(AccountingVirtualKind::BalancesAndTurnovers)
    )
}

fn collect_dimension_refs(expr: &Expr, dims: &[String], out: &mut Vec<String>) {
    match expr {
        Expr::Field(path) => {
            for part in path {
                for d in dims {
                    if part.eq_ignore_ascii_case(d) && !out.iter().any(|x| x == d) {
                        out.push(d.clone());
                    }
                }
            }
        }
        Expr::Unary { expr, .. }
        | Expr::IsNull { expr, .. }
        | Expr::Cast { expr, .. }
        | Expr::Deref { expr, .. }
        | Expr::Aggregate { arg: Some(expr), .. } => {
            collect_dimension_refs(expr, dims, out)
        }
        Expr::Case {
            operand,
            whens,
            else_expr,
        } => {
            if let Some(op) = operand {
                collect_dimension_refs(op, dims, out);
            }
            for (c, v) in whens {
                collect_dimension_refs(c, dims, out);
                collect_dimension_refs(v, dims, out);
            }
            if let Some(e) = else_expr {
                collect_dimension_refs(e, dims, out);
            }
        }
        Expr::Func { args, .. } => {
            for a in args {
                collect_dimension_refs(a, dims, out);
            }
        }
        Expr::Tuple(items) => {
            for item in items {
                collect_dimension_refs(item, dims, out);
            }
        }
        Expr::Binary { op, left, right } => {
            collect_dimension_refs(left, dims, out);
            if *op != BinOp::Refs {
                collect_dimension_refs(right, dims, out);
            }
        }
        Expr::InList { expr, list } => {
            collect_dimension_refs(expr, dims, out);
            for i in list {
                collect_dimension_refs(i, dims, out);
            }
        }
        Expr::InSubquery { expr, .. } => collect_dimension_refs(expr, dims, out),
        Expr::Between { expr, low, high } => {
            collect_dimension_refs(expr, dims, out);
            collect_dimension_refs(low, dims, out);
            collect_dimension_refs(high, dims, out);
        }
        Expr::Like { expr, pattern, escape } => {
            collect_dimension_refs(expr, dims, out);
            collect_dimension_refs(pattern, dims, out);
            if let Some(escape) = escape {
                collect_dimension_refs(escape, dims, out);
            }
        }
        _ => {}
    }
}

/// Accounting virtual tables (`Остатки`, `Обороты`, `ОстаткиИОбороты`)
/// in 1C are rolled up automatically over dimensions the query does not
/// reference: selecting only `Счет` totals the subconto detail away. This
/// mirrors that behavior when the query has no aggregates/joins.
fn rollup_accounting_source(
    query: &Query,
    source: &mut SourceData,
    env: &EvalEnv,
) -> Result<(), QueryError> {
    let dims: Vec<String> = source
        .columns
        .iter()
        .filter(|c| {
            let l = c.to_lowercase();
            l == "счет" || l.starts_with("субконто")
        })
        .cloned()
        .collect();
    if dims.is_empty() {
        return Ok(());
    }
    let mut keys: Vec<String> = Vec::new();
    for item in &query.select {
        match item {
            SelectItem::Star | SelectItem::QualifiedStar(_) => keys = dims.clone(),
            SelectItem::Expr { expr, .. } => collect_dimension_refs(expr, &dims, &mut keys),
        }
    }
    for ord in &query.order_by {
        collect_dimension_refs(&ord.expr, &dims, &mut keys);
    }
    let key_idx: Vec<usize> = keys
        .iter()
        .filter_map(|k| source.columns.iter().position(|c| c.eq_ignore_ascii_case(k)))
        .collect();
    let dim_lower: Vec<String> = dims.iter().map(|d| d.to_lowercase()).collect();
    struct Group {
        keys: Vec<Value>,
        rows: Vec<usize>,
    }
    let mut groups: Vec<Group> = Vec::new();
    for idx in 0..source.rows.len() {
        if let Some(w) = &query.where_expr {
            if !Truth::from_value(&eval_expr(w, &source.rows[idx], env)?).is_true() {
                continue;
            }
        }
        let key: Vec<Value> = key_idx
            .iter()
            .map(|&ci| {
                source.rows[idx]
                    .bare
                    .get(&source.columns[ci].to_lowercase())
                    .cloned()
                    .unwrap_or(Value::Null)
            })
            .collect();
        if let Some(g) = groups.iter_mut().find(|g| g.keys == key) {
            g.rows.push(idx);
        } else {
            groups.push(Group {
                keys: key,
                rows: vec![idx],
            });
        }
    }
    let mut new_rows = Vec::with_capacity(groups.len());
    for g in groups {
        let mut row = source.rows[g.rows[0]].clone();
        // Non-key dimensions are aggregated away.
        for (di, d) in dims.iter().enumerate() {
            if !key_idx.contains(&di) {
                let key = d.to_lowercase();
                row.bare.insert(key.clone(), Value::Null);
                for ns in row.namespaces.values_mut() {
                    ns.insert(key.clone(), Value::Null);
                }
            }
        }
        for (ci, col) in source.columns.iter().enumerate() {
            let lower = col.to_lowercase();
            if dim_lower.contains(&lower) {
                continue;
            }
            let mut sum = 0.0f64;
            for &ri in &g.rows {
                if let Some(Value::Number(n)) = source.rows[ri].bare.get(&lower) {
                    sum += *n;
                }
            }
            row.bare.insert(lower.clone(), Value::Number(sum));
            for ns in row.namespaces.values_mut() {
                ns.insert(lower.clone(), Value::Number(sum));
            }
        }
        new_rows.push(row);
    }
    source.rows = new_rows;
    Ok(())
}

fn execute_query_single(
    db: &Db,
    query: &Query,
    params: &BTreeMap<String, Value>,
    temps: &BTreeMap<String, QueryResult>,
) -> Result<QueryResult, QueryError> {
    // AUTOORDER is accepted for compatibility; applies no implicit ordering
    // beyond an explicit ORDER BY (modeled).
    let _ = query.auto_order;

    let mut subqueries = HashMap::new();
    collect_subqueries(query, db, params, temps, &mut subqueries)?;
    let mut env = EvalEnv {
        db,
        params,
        subqueries,
        temps,
    };

    let ref_filter = extract_ref_prefilter(query, &env);
    let info_filter = extract_info_prefilter(query, &env);
    let mut source = build_source_filtered(
        &env,
        &query.source,
        ref_filter.as_ref(),
        info_filter.as_ref(),
    )?;
    for join in &query.joins {
        source = apply_join(&env, source, join)?;
    }

    if let Some(w) = &query.where_expr {
        reject_aggregate(Some(w), "WHERE")?;
        validate_expr(w, &source.schema)?;
    }
    for g in &query.group_by {
        reject_aggregate(Some(g), "GROUP BY")?;
        validate_expr(g, &source.schema)?;
    }

    let projections = build_projections(query, &source)?;
    let columns: Vec<String> = projections.iter().map(|p| p.output.clone()).collect();
    if let Some(h) = &query.having {
        validate_expr_full(h, &source.schema, Some(&columns))?;
    }
    let orders = resolve_orders(query, &projections, &source)?;
    // Projections and resolved ORDER BY expressions are cloned from the AST,
    // so subqueries inside them need their own cache entries.
    for p in &projections {
        collect_expr_subqueries(&p.expr, db, params, temps, &mut env.subqueries)?;
    }
    for ord in &orders {
        if let OrderKey::Expr(e) = &ord.key {
            collect_expr_subqueries(e, db, params, temps, &mut env.subqueries)?;
        }
    }

    let select_has_agg = query.select.iter().any(|item| match item {
        SelectItem::Expr { expr, .. } => has_aggregate(expr),
        SelectItem::Star | SelectItem::QualifiedStar(_) => false,
    });
    let order_has_agg = query.order_by.iter().any(|item| has_aggregate(&item.expr));
    let aggregated = !query.group_by.is_empty()
        || query.having.is_some()
        || select_has_agg
        || order_has_agg;

    let mut where_preapplied = false;
    if !aggregated
        && query.joins.is_empty()
        && is_rollup_accounting_virtual(db, &query.source)
    {
        rollup_accounting_source(query, &mut source, &env)?;
        where_preapplied = true;
    }

    // WHERE row filter (before grouping).
    let mut filtered: Vec<usize> = Vec::new();
    for (idx, row) in source.rows.iter().enumerate() {
        if !where_preapplied {
            if let Some(w) = &query.where_expr {
                if !Truth::from_value(&eval_expr(w, row, &env)?).is_true() {
                    continue;
                }
            }
        }
        filtered.push(idx);
    }

    let mut projected: Vec<ProjectedRow> = Vec::new();
    if aggregated {
        let mut groups: Vec<(Vec<Value>, Vec<usize>)> = Vec::new();
        if query.group_by.is_empty() {
            // Aggregate without GROUP BY always yields one group (one output row,
            // even for empty input).
            groups.push((Vec::new(), filtered));
        } else {
            for &idx in &filtered {
                let row = &source.rows[idx];
                let mut key = Vec::with_capacity(query.group_by.len());
                for g in &query.group_by {
                    key.push(eval_expr(g, row, &env)?);
                }
                if let Some((_, rows)) = groups.iter_mut().find(|(k, _)| *k == key) {
                    rows.push(idx);
                } else {
                    groups.push((key, vec![idx]));
                }
            }
        }
        for (_, rows) in groups {
            let mut values = Vec::with_capacity(projections.len());
            for p in &projections {
                values.push(eval_group_expr(&p.expr, &source, &rows, &env, None)?);
            }
            if let Some(h) = &query.having {
                let mut aliases = BTreeMap::new();
                for (i, col) in columns.iter().enumerate() {
                    aliases.entry(col.to_lowercase()).or_insert_with(|| {
                        values.get(i).cloned().unwrap_or(Value::Undefined)
                    });
                }
                let cond = eval_group_expr(h, &source, &rows, &env, Some(&aliases))?;
                if !Truth::from_value(&cond).is_true() {
                    continue;
                }
            }
            projected.push(ProjectedRow {
                context: RowContext::Group(rows),
                values,
            });
        }
    } else {
        for idx in filtered {
            let row = &source.rows[idx];
            let mut values = Vec::with_capacity(projections.len());
            for p in &projections {
                values.push(eval_expr(&p.expr, row, &env)?);
            }
            projected.push(ProjectedRow {
                context: RowContext::Row(idx),
                values,
            });
        }
    }

    // Order of operations: FROM/JOIN -> WHERE -> GROUP BY -> aggregates/HAVING
    // -> projection -> DISTINCT -> ORDER BY -> TOP.
    if query.distinct {
        let mut unique: Vec<ProjectedRow> = Vec::new();
        for p in projected {
            if !unique.iter().any(|u| u.values == p.values) {
                unique.push(p);
            }
        }
        projected = unique;
    }

    if !orders.is_empty() {
        let mut keyed: Vec<(ProjectedRow, Vec<Value>)> = Vec::with_capacity(projected.len());
        for p in projected {
            let mut keys = Vec::with_capacity(orders.len());
            // Output column aliases are visible inside ORDER BY expressions.
            let mut aliases: BTreeMap<String, Value> = BTreeMap::new();
            for (i, col) in columns.iter().enumerate() {
                aliases
                    .entry(col.to_lowercase())
                    .or_insert_with(|| p.values.get(i).cloned().unwrap_or(Value::Undefined));
            }
            for ord in &orders {
                let value = match &ord.key {
                    OrderKey::Output(i) => p.values[*i].clone(),
                    OrderKey::Expr(e) => match &p.context {
                        RowContext::Row(idx) => {
                            eval_group_expr(e, &source, &[*idx], &env, Some(&aliases))?
                        }
                        RowContext::Group(rows) => {
                            eval_group_expr(e, &source, rows, &env, Some(&aliases))?
                        }
                    },
                };
                keys.push(value);
            }
            keyed.push((p, keys));
        }
        keyed.sort_by(|a, b| {
            for (i, ord) in orders.iter().enumerate() {
                let cmp = compare_sort_values(&a.1[i], &b.1[i], ord.desc);
                if cmp != Ordering::Equal {
                    return cmp;
                }
            }
            Ordering::Equal
        });
        projected = keyed.into_iter().map(|(p, _)| p).collect();
    }

    if let Some(top) = query.top {
        if projected.len() > top {
            projected.truncate(top);
        }
    }

    let rows = if let Some(totals) = &query.totals {
        build_rows_with_totals(
            &columns,
            &projections,
            &projected,
            &source,
            &env,
            totals,
        )?
    } else {
        projected.into_iter().map(|p| p.values).collect()
    };

    Ok(QueryResult { columns, rows })
}

fn totals_column_index(columns: &[String], name: &str) -> Option<usize> {
    // Unicode-aware lowercase: Cyrillic identifiers are case-insensitive too.
    let lower = name.to_lowercase();
    let last = lower.rsplit('.').next().unwrap_or(&lower);
    columns.iter().position(|c| {
        let col = c.to_lowercase();
        col == lower || col == last
    })
}

fn totals_aggregate_target(
    expr: &Expr,
    columns: &[String],
    projections: &[Projection],
) -> Option<usize> {
    let arg = match expr {
        Expr::Aggregate { arg: Some(a), .. } => a.as_ref(),
        _ => return None,
    };
    let Expr::Field(path) = arg else {
        return None;
    };
    let last = path.last()?.to_lowercase();
    if let Some(i) = columns.iter().position(|c| c.to_lowercase() == last) {
        return Some(i);
    }
    projections.iter().position(|p| match &p.expr {
        Expr::Field(fp) => fp
            .last()
            .map(|n| n.to_lowercase() == last)
            .unwrap_or(false),
        _ => false,
    })
}

fn totals_row_values(
    columns: &[String],
    projections: &[Projection],
    totals: &super::parser::TotalsClause,
    group_values: &[(usize, Value)],
    detail_indices: &[usize],
    contexts: &[Vec<usize>],
    detail_rows: &[Vec<Value>],
    source: &SourceData,
    env: &EvalEnv,
) -> Result<Vec<Value>, QueryError> {
    let mut row = vec![Value::Null; columns.len()];
    for (col, value) in group_values {
        if *col < row.len() {
            row[*col] = value.clone();
        }
    }
    let mut source_rows: Vec<usize> = Vec::new();
    for &di in detail_indices {
        if let Some(ctx) = contexts.get(di) {
            for &ri in ctx {
                if !source_rows.contains(&ri) {
                    source_rows.push(ri);
                }
            }
        }
    }
    // Output column aliases of the first detail row, for aggregate arguments
    // that refer to an alias.
    let mut aliases: BTreeMap<String, Value> = BTreeMap::new();
    if let Some(&first) = detail_indices.first() {
        if let Some(vals) = detail_rows.get(first) {
            for (i, col) in columns.iter().enumerate() {
                aliases
                    .entry(col.to_lowercase())
                    .or_insert_with(|| vals.get(i).cloned().unwrap_or(Value::Null));
            }
        }
    }
    for agg in &totals.aggregates {
        let value = eval_group_expr(agg, source, &source_rows, env, Some(&aliases))?;
        if let Some(col) = totals_aggregate_target(agg, columns, projections) {
            if col < row.len() {
                row[col] = value;
            }
        } else if let Expr::Aggregate {
            func: AggFunc::Count,
            arg: None,
            ..
        } = agg
        {
            // COUNT(*) totals have no selected argument column: keep the
            // value in the last column so it is not silently lost.
            if let Some(last) = row.last_mut() {
                *last = value;
            }
        }
    }
    Ok(row)
}

fn build_rows_with_totals(
    columns: &[String],
    projections: &[Projection],
    projected: &[ProjectedRow],
    source: &SourceData,
    env: &EvalEnv,
    totals: &super::parser::TotalsClause,
) -> Result<Vec<Vec<Value>>, QueryError> {
    let detail_rows: Vec<Vec<Value>> = projected.iter().map(|p| p.values.clone()).collect();
    let contexts: Vec<Vec<usize>> = projected
        .iter()
        .map(|p| match &p.context {
            RowContext::Row(i) => vec![*i],
            RowContext::Group(v) => v.clone(),
        })
        .collect();
    let group_cols: Vec<Option<usize>> = totals
        .groups
        .iter()
        .map(|g| totals_column_index(columns, g))
        .collect();
    let all_indices: Vec<usize> = (0..detail_rows.len()).collect();
    let mut out: Vec<Vec<Value>> = Vec::new();
    if totals.overall {
        out.push(totals_row_values(
            columns,
            projections,
            totals,
            &[],
            &all_indices,
            &contexts,
            &detail_rows,
            source,
            env,
        )?);
    }
    fn emit_level(
        level: usize,
        prefix: &[(usize, Value)],
        indices: &[usize],
        group_cols: &[Option<usize>],
        detail_rows: &[Vec<Value>],
        contexts: &[Vec<usize>],
        columns: &[String],
        projections: &[Projection],
        totals: &super::parser::TotalsClause,
        source: &SourceData,
        env: &EvalEnv,
        out: &mut Vec<Vec<Value>>,
    ) -> Result<(), QueryError> {
        if level >= group_cols.len() {
            for &di in indices {
                if let Some(row) = detail_rows.get(di) {
                    out.push(row.clone());
                }
            }
            return Ok(());
        }
        let Some(gcol) = group_cols[level] else {
            // Unresolved grouping field: fall back to flat details.
            for &di in indices {
                if let Some(row) = detail_rows.get(di) {
                    out.push(row.clone());
                }
            }
            return Ok(());
        };
        let mut groups: Vec<(Value, Vec<usize>)> = Vec::new();
        for &di in indices {
            let key = detail_rows
                .get(di)
                .and_then(|r| r.get(gcol))
                .cloned()
                .unwrap_or(Value::Null);
            if let Some((_, list)) = groups.iter_mut().find(|(k, _)| *k == key) {
                list.push(di);
            } else {
                groups.push((key, vec![di]));
            }
        }
        for (key, list) in groups {
            let mut next_prefix = prefix.to_vec();
            next_prefix.push((gcol, key));
            let subtotal = totals_row_values(
                columns,
                projections,
                totals,
                &next_prefix,
                &list,
                contexts,
                detail_rows,
                source,
                env,
            )?;
            out.push(subtotal);
            emit_level(
                level + 1,
                &next_prefix,
                &list,
                group_cols,
                detail_rows,
                contexts,
                columns,
                projections,
                totals,
                source,
                env,
                out,
            )?;
        }
        Ok(())
    }
    if totals.groups.is_empty() || group_cols.iter().all(|c| c.is_none()) {
        out.extend(detail_rows);
    } else {
        emit_level(
            0,
            &[],
            &all_indices,
            &group_cols,
            &detail_rows,
            &contexts,
            columns,
            projections,
            totals,
            source,
            env,
            &mut out,
        )?;
    }
    Ok(out)
}

#[cfg(test)]
mod rls_tests {
    use super::*;
    use crate::core::raw_store::{RawRef, RawTableStore, RawValue};
    use crate::meta::demo::demo_configuration;
    use crate::meta::rights::{Right, RightsManager, Role, User};

    fn params() -> BTreeMap<String, Value> {
        BTreeMap::new()
    }

    fn column_strings(result: &QueryResult, column: &str) -> Vec<String> {
        let idx = result
            .column_index(column)
            .unwrap_or_else(|| panic!("no column {} in {:?}", column, result.columns));
        result
            .rows
            .iter()
            .map(|row| match row.get(idx) {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Date(s)) => s.clone(),
                Some(Value::Number(n)) => crate::core::value::format_number(*n),
                Some(other) => other.to_1c_string(),
                None => String::new(),
            })
            .collect()
    }

    fn raw_table(name: &str, fields: &[&str], rows: Vec<Vec<RawValue>>) -> RawTable {
        RawTable {
            name: name.into(),
            schema_name: name.into(),
            kind: "N".into(),
            owner: String::new(),
            fields: fields.iter().map(|f| (*f).to_string()).collect(),
            field_types: vec![vec!["S".into()]; fields.len()],
            rows,
            prefixes: Vec::new(),
        }
    }

    fn raw_row(code: &str, description: &str, amount: f64) -> Vec<RawValue> {
        vec![
            RawValue::Ref(Box::new(RawRef {
                table: "Reference53".into(),
                id: vec![code.as_bytes()[0]; 16],
            })),
            RawValue::String(code.into()),
            RawValue::String(description.into()),
            RawValue::Number(amount),
        ]
    }

    fn rls_db() -> Db {
        let mut db = Db::new(demo_configuration());
        // Seed data before registering users (demo mode allows writes).
        db.create_catalog_item("Номенклатура", "", "Товар1").unwrap();
        db.create_catalog_item("Номенклатура", "", "Товар2").unwrap();
        db.create_catalog_item("Номенклатура", "", "Товар3").unwrap();
        let mut store = RawTableStore::new();
        store.insert(raw_table(
            "Reference53",
            &["ID", "Code", "Description", "Amount"],
            vec![
                raw_row("001", "A", 10.0),
                raw_row("002", "B", 20.0),
                raw_row("003", "C", 30.0),
            ],
        ));
        store.insert(raw_table(
            "Reference99",
            &["ID", "Code", "Description", "Amount"],
            vec![raw_row("001", "X", 10.0), raw_row("002", "Y", 20.0)],
        ));
        db.set_raw_tables(store);

        let mut rights = RightsManager::new();
        let mut manager = Role::new("Менеджер");
        manager.grant_object("Номенклатура", Right::Read);
        manager.grant_object("Reference53", Right::Read);
        let mut second = Role::new("ВторойОтдел");
        second.grant_object("Reference53", Right::Read);
        let mut observer = Role::new("Наблюдатель");
        observer.grant_object("Номенклатура", Right::Read);
        let mut bad = Role::new("ПлохаяРоль");
        bad.grant_object("Номенклатура", Right::Read);
        let mut admin = Role::new("Администратор");
        admin.grant(Right::Administration);
        for role in [manager, second, observer, bad, admin] {
            rights.add_role(role).unwrap();
        }
        // Union inside one role is OR; different roles are OR'ed too.
        rights
            .set_row_restrictions(
                "Менеджер",
                "Номенклатура",
                ["Наименование = 'Товар1'", "Наименование = 'Товар3'"],
            )
            .unwrap();
        rights
            .set_row_restriction("Менеджер", "Reference53", "Code = '001' И Amount >= 10")
            .unwrap();
        rights
            .set_row_restrictions(
                "ВторойОтдел",
                "Reference53",
                ["Code В ('003')", "Description = 'B'"],
            )
            .unwrap();
        rights
            .set_row_restriction("ПлохаяРоль", "Номенклатура", "НеизвестноеПоле = 'x'")
            .unwrap();
        rights
            .add_user(
                User::new("Иванов")
                    .with_role("Менеджер")
                    .with_role("ВторойОтдел"),
            )
            .unwrap();
        rights
            .add_user(User::new("Петров").with_role("Наблюдатель"))
            .unwrap();
        rights
            .add_user(User::new("Плохой").with_role("ПлохаяРоль"))
            .unwrap();
        rights
            .add_user(User::new("Админ").with_role("Администратор"))
            .unwrap();
        db.rights = rights;
        db
    }

    #[test]
    fn rls_filters_typed_catalog_queries_per_user() {
        let mut db = rls_db();
        let sql = "ВЫБРАТЬ Код, Наименование ИЗ Справочник.Номенклатура УПОРЯДОЧИТЬ ПО Код";

        // Users configured, nobody logged in: fail-closed.
        let empty = crate::query::execute(&db, sql, &params()).unwrap();
        assert!(empty.rows.is_empty());

        // Manager role: restriction allows Товар1 and Товар3 (OR of expressions).
        db.authenticate("Иванов").unwrap();
        let result = crate::query::execute(&db, sql, &params()).unwrap();
        assert_eq!(column_strings(&result, "Наименование"), vec!["Товар1", "Товар3"]);

        // The user's own WHERE cannot bypass RLS (filter is applied at source).
        let narrowed = crate::query::execute(
            &db,
            "ВЫБРАТЬ Наименование ИЗ Справочник.Номенклатура ГДЕ Наименование = \"Товар2\"",
            &params(),
        )
        .unwrap();
        assert!(narrowed.rows.is_empty());

        // Aliased source and prefixed name get the same restriction.
        let aliased = crate::query::execute(
            &db,
            "ВЫБРАТЬ Т.Наименование ИЗ Справочник.Номенклатура КАК Т",
            &params(),
        )
        .unwrap();
        assert_eq!(column_strings(&aliased, "Наименование").len(), 2);

        // Subquery in FROM is filtered as well.
        let sub = crate::query::execute(
            &db,
            "ВЫБРАТЬ П.Наименование ИЗ (ВЫБРАТЬ Наименование ИЗ Справочник.Номенклатура) КАК П",
            &params(),
        )
        .unwrap();
        assert_eq!(column_strings(&sub, "Наименование").len(), 2);

        // Another role without restrictions sees all rows.
        db.logout();
        db.authenticate("Петров").unwrap();
        let all = crate::query::execute(&db, sql, &params()).unwrap();
        assert_eq!(all.rows.len(), 3);

        // Unknown fields fail closed: no rows for this user.
        db.logout();
        db.authenticate("Плохой").unwrap();
        let denied = crate::query::execute(&db, sql, &params()).unwrap();
        assert!(denied.rows.is_empty());

        // Administrator is never restricted.
        db.logout();
        db.authenticate("Админ").unwrap();
        let admin = crate::query::execute(&db, sql, &params()).unwrap();
        assert_eq!(admin.rows.len(), 3);

        // Switching back to the manager changes the result again.
        db.logout();
        db.authenticate("иванов").unwrap();
        let again = crate::query::execute(&db, sql, &params()).unwrap();
        assert_eq!(again.rows.len(), 2);
    }

    #[test]
    fn rls_filters_raw_tables_union_fail_closed_and_params() {
        let mut db = rls_db();
        db.authenticate("Иванов").unwrap();
        let sql = "ВЫБРАТЬ Code, Description, Amount ИЗ Reference53 УПОРЯДОЧИТЬ ПО Code";

        // Role "Менеджер" allows Code='001'; role "ВторойОтдел" allows
        // Code='003' OR Description='B'; roles are combined with OR.
        let result = crate::query::execute(&db, sql, &params()).unwrap();
        // Description = 'B' matches Code 002, so all three rows pass for Иванов.
        assert_eq!(column_strings(&result, "Code"), vec!["001", "002", "003"]);

        // Restrict to only the manager role: numeric comparison and AND apply.
        db.rights_mut().remove_user("Иванов").unwrap();
        db.rights_mut()
            .add_user(User::new("Иванов").with_role("Менеджер"))
            .unwrap();
        db.logout();
        db.authenticate("Иванов").unwrap();
        let result = crate::query::execute(&db, sql, &params()).unwrap();
        assert_eq!(column_strings(&result, "Code"), vec!["001"]);
        assert_eq!(column_strings(&result, "Amount"), vec!["10"]);

        // Explicit raw prefix and table parameter are filtered too.
        let prefixed = crate::query::execute(
            &db,
            "ВЫБРАТЬ Code ИЗ raw.Reference53",
            &params(),
        )
        .unwrap();
        assert_eq!(column_strings(&prefixed, "Code"), vec!["001"]);
        let mut p = params();
        p.insert("Таблица".into(), Value::String("Reference53".into()));
        let via_param = crate::query::execute(&db, "ВЫБРАТЬ Code ИЗ &Таблица", &p).unwrap();
        assert_eq!(column_strings(&via_param, "Code"), vec!["001"]);

        // A table with no restriction for this user is unrestricted.
        let other = crate::query::execute(&db, "ВЫБРАТЬ Code ИЗ Reference99", &params()).unwrap();
        assert_eq!(column_strings(&other, "Code"), vec!["001", "002"]);

        // Fail-closed for an object restricted by an unknown field: use the
        // catalog error case via a raw table restriction referencing a missing
        // column on a new role.
        let mut bad = Role::new("СыраяПлохая");
        bad.grant_object("Reference53", Right::Read);
        db.rights_mut().add_role(bad).unwrap();
        db.rights_mut()
            .set_row_restriction("СыраяПлохая", "Reference53", "НетТакогоПоля = 'x'")
            .unwrap();
        db.rights_mut()
            .set_row_restriction("Менеджер", "Reference53", "")
            .unwrap();
        db.logout();
        db.rights_mut()
            .add_user(User::new("Сырой").with_role("СыраяПлохая"))
            .unwrap();
        db.authenticate("Сырой").unwrap();
        let denied = crate::query::execute(&db, sql, &params()).unwrap();
        assert!(denied.rows.is_empty());

        // Administrator sees every raw row.
        db.logout();
        db.authenticate("Админ").unwrap();
        let all = crate::query::execute(&db, sql, &params()).unwrap();
        assert_eq!(column_strings(&all, "Code"), vec!["001", "002", "003"]);
    }

    #[test]
    fn rls_query_uses_session_parameters_and_template_scripts() {
        let mut db = rls_db();
        db.authenticate("Иванов").unwrap();
        let sql = "ВЫБРАТЬ Code, Description, Amount ИЗ Reference53 УПОРЯДОЧИТЬ ПО Code";

        // Leading ГДЕ + session parameter; missing parameter fails closed.
        db.rights_mut()
            .set_row_restriction("Менеджер", "Reference53", "ГДЕ Code = &Код")
            .unwrap();
        db.rights_mut()
            .set_row_restriction("ВторойОтдел", "Reference53", "ГДЕ ЛОЖЬ")
            .unwrap();
        let none = crate::query::execute(&db, sql, &params()).unwrap();
        assert!(none.rows.is_empty());
        db.set_session_parameter("&Код", Value::String("002".into()));
        let one = crate::query::execute(&db, sql, &params()).unwrap();
        assert_eq!(column_strings(&one, "Code"), vec!["002"]);
        db.remove_session_parameter("Код");

        // Template scripts need raw attachment (model API validates via parse).
        let script = "#Если &Флаг #Тогда ГДЕ Code = \"001\" #Иначе ГДЕ ЛОЖЬ #КонецЕсли";
        assert!(db
            .rights_mut()
            .set_row_restriction("Менеджер", "Reference53", script)
            .is_err());
        db.rights_mut()
            .role_mut("Менеджер")
            .unwrap()
            .restrictions
            .insert("Reference53".into(), vec![script.to_string()]);
        // Missing condition parameter -> expansion fails closed (no rows).
        let missing = crate::query::execute(&db, sql, &params()).unwrap();
        assert!(missing.rows.is_empty());
        db.set_session_parameter("Флаг", Value::Bool(true));
        let flag_on = crate::query::execute(&db, sql, &params()).unwrap();
        assert_eq!(column_strings(&flag_on, "Code"), vec!["001"]);
        db.set_session_parameter("Флаг", Value::Bool(false));
        let flag_off = crate::query::execute(&db, sql, &params()).unwrap();
        assert!(flag_off.rows.is_empty());

        // Unknown template remains fail-closed.
        db.rights_mut()
            .role_mut("Менеджер")
            .unwrap()
            .restrictions
            .insert(
                "Reference53".into(),
                vec!["#Неизвестный(\"x\")".into()],
            );
        db.set_session_parameter("Флаг", Value::Bool(true));
        let unknown = crate::query::execute(&db, sql, &params()).unwrap();
        assert!(unknown.rows.is_empty());
    }

    #[test]
    fn rls_auto_wired_configuration_templates_and_session_user_apply_in_queries() {
        use crate::meta::rights::{RlsTemplate, RIGHT_GUID_READ};
        use crate::meta::{MetadataRef, ObjectExtras, RoleRights};
        use std::collections::HashMap;

        let mut config = demo_configuration();
        config.metadata_refs.push(MetadataRef {
            guid: "role-manager".into(),
            kind_code: 6,
            name: "Менеджер".into(),
            synonym: "Менеджер".into(),
        });
        config.metadata_refs.push(MetadataRef {
            guid: "role-store".into(),
            kind_code: 6,
            name: "Склад".into(),
            synonym: "Склад".into(),
        });
        let mut extras = HashMap::new();
        let mut manager_restrictions = BTreeMap::new();
        manager_restrictions.insert(
            "Менеджер".to_string(),
            vec!["#ДляОбъекта(\"Наименование\")".to_string()],
        );
        extras.insert(
            "Номенклатура".to_string(),
            ObjectExtras {
                rights: vec![RoleRights {
                    role_guid: "role-manager".into(),
                    role_name: "Менеджер".into(),
                    granted_rights: vec![RIGHT_GUID_READ.into()],
                }],
                row_restrictions: manager_restrictions,
                ..Default::default()
            },
        );
        let mut store_restrictions = BTreeMap::new();
        store_restrictions.insert(
            "Склад".to_string(),
            vec!["#ДляРегистра(\"Регистр\", \"Code\", \"\", \"\", \"\", \"\")".to_string()],
        );
        extras.insert(
            "Reference53".to_string(),
            ObjectExtras {
                rights: vec![RoleRights {
                    role_guid: "role-store".into(),
                    role_name: "Склад".into(),
                    granted_rights: vec![RIGHT_GUID_READ.into()],
                }],
                row_restrictions: store_restrictions,
                ..Default::default()
            },
        );
        config.object_extras = extras;

        let templates = [
            RlsTemplate::from_signature(
                "ДляОбъекта(ПолеОбъекта)",
                "#Если &Флаг #Тогда ГДЕ #ПолеОбъекта = &ТекущийПользователь #Иначе ГДЕ ЛОЖЬ #КонецЕсли",
            ),
            RlsTemplate::from_signature(
                "ДляРегистра(Регистр,Поле1,Поле2,Поле3,Поле4,Поле5)",
                "#Если #ИмяТекущейТаблицы = \"Reference53\" #Тогда ГДЕ #Поле1 = &Код #Иначе ГДЕ ЛОЖЬ #КонецЕсли",
            ),
        ];
        let mut db = Db::from_configuration_with_templates(config, templates);
        db.create_catalog_item("Номенклатура", "", "Иванов").unwrap();
        db.create_catalog_item("Номенклатура", "", "Петров").unwrap();
        let mut store = RawTableStore::new();
        store.insert(raw_table(
            "Reference53",
            &["ID", "Code", "Description", "Amount"],
            vec![
                raw_row("001", "A", 10.0),
                raw_row("002", "B", 20.0),
            ],
        ));
        db.set_raw_tables(store);
        db.rights_mut()
            .add_user_with_roles("Иванов", ["Менеджер"])
            .unwrap();
        db.rights_mut()
            .add_user_with_roles("Петров", ["Склад"])
            .unwrap();

        // Typed catalog query: restriction and template came from the
        // configuration; &ТекущийПользователь comes from login.
        db.authenticate("Иванов").unwrap();
        let catalog_sql = "ВЫБРАТЬ Наименование ИЗ Справочник.Номенклатура";
        let no_flag = crate::query::execute(&db, catalog_sql, &params()).unwrap();
        assert!(no_flag.rows.is_empty());
        db.set_session_parameter("Флаг", Value::Bool(true));
        let visible = crate::query::execute(&db, catalog_sql, &params()).unwrap();
        assert_eq!(column_strings(&visible, "Наименование"), vec!["Иванов"]);

        // Raw table query: table-name context placeholder and session param.
        db.logout();
        db.authenticate("Петров").unwrap();
        let raw_sql = "ВЫБРАТЬ Code ИЗ Reference53 УПОРЯДОЧИТЬ ПО Code";
        let missing = crate::query::execute(&db, raw_sql, &params()).unwrap();
        assert!(missing.rows.is_empty());
        db.set_session_parameter("Код", Value::String("002".into()));
        let one = crate::query::execute(&db, raw_sql, &params()).unwrap();
        assert_eq!(column_strings(&one, "Code"), vec!["002"]);
    }
}
