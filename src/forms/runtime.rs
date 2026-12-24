//! Logical form runtime bound to `core::Db` (no pixels, no egui).
//!
//! `ItemForm` edits a single catalog item or document (with tabular sections)
//! and `ListForm` displays/filters a catalog or document list. Dirty-close
//! behaviour models the measured 1C prompt: Да (save), Нет (discard), Отмена.
//!
//! `ItemForm` also runs server form module events (`ПриСозданииНаСервере`,
//! `ПриЧтенииНаСервере`, `ПередЗаписьюНаСервере`, `ПриЗаписиНаСервере`,
//! `ПослеЗаписиНаСервере`, `ПриОткрытии`) and user command procedures
//! (`Команда<Имя>`) through [`crate::lang::Interp`]. Initialization/read
//! events run read-only; write events run inside a `core::Db` transaction so
//! `Отказ` or a module error rolls back both the database and the form.

use super::{default_forms, FormModel};
use crate::core::{CatalogItem, Db, DbError, DocumentObject, Ref, RowMap, TabularRow, Value};
use crate::lang::{FormEvent, FormEventInput, FormEventOutcome, Interp};
use crate::meta::rights::Right;
use crate::meta::ObjectKind;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, MutexGuard};

static NEXT_LIST_INSTANCE: AtomicU64 = AtomicU64::new(1);

fn next_list_instance() -> u64 {
    NEXT_LIST_INSTANCE.fetch_add(1, AtomicOrdering::Relaxed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormError {
    Db(DbError),
    BadField(String),
    BadTable(String),
    BadRow(String),
    NoRecord,
    /// Form module handler failed (parse/runtime error).
    Module(String),
    /// Form module handler set `Отказ = Истина`.
    Cancelled(String),
}

impl fmt::Display for FormError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FormError::Db(e) => write!(f, "{}", e),
            FormError::BadField(s) => write!(f, "bad field: {}", s),
            FormError::BadTable(s) => write!(f, "bad table section: {}", s),
            FormError::BadRow(s) => write!(f, "bad table row: {}", s),
            FormError::NoRecord => write!(f, "no current record"),
            FormError::Module(s) => write!(f, "form module error: {}", s),
            FormError::Cancelled(s) => write!(f, "form operation cancelled by {}", s),
        }
    }
}

impl std::error::Error for FormError {}

impl From<DbError> for FormError {
    fn from(e: DbError) -> Self {
        FormError::Db(e)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDecision {
    Save,
    Discard,
    Cancel,
}

#[derive(Debug, Clone, PartialEq)]
struct FormSnapshot {
    number: String,
    date: String,
    posted: bool,
    marked: bool,
    fields: RowMap<Value>,
    tables: RowMap<Vec<TabularRow>>,
}

impl FormSnapshot {
    fn capture(form: &ItemForm) -> Self {
        FormSnapshot {
            number: form.number.clone(),
            date: form.date.clone(),
            posted: form.posted,
            marked: form.marked,
            fields: form.fields.clone(),
            tables: form.tables.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ItemForm {
    pub model: FormModel,
    pub is_new: bool,
    pub object: String,
    /// Document number or catalog code (assigned by `Db` on first write).
    pub number: String,
    pub date: String,
    pub posted: bool,
    pub fields: RowMap<Value>,
    pub tables: RowMap<Vec<TabularRow>>,
    pub dirty: bool,
    pub closed: bool,
    pub close_prompt: bool,
    original_key: Option<String>,
    marked: bool,
    /// Metadata columns/defaults per tabular section (for `add_table_row`/`set_cell`).
    table_columns: BTreeMap<String, Vec<String>>,
    column_defaults: BTreeMap<String, BTreeMap<String, Value>>,
    snapshot: FormSnapshot,
}

fn names_eq_ci(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
}

fn column_matches_name(column: &super::ListColumn, name: &str) -> bool {
    names_eq_ci(&column.key, name)
        || names_eq_ci(&column.name, name)
        || names_eq_ci(&column.title, name)
        || names_eq_ci(&column.data_path, name)
}

fn require_kind(db: &Db, name: &str, kind: ObjectKind) -> Result<(), FormError> {
    let obj = db
        .config
        .object(name)
        .ok_or_else(|| FormError::Db(DbError::ObjectNotFound(name.to_string())))?;
    if obj.kind != kind {
        return Err(FormError::Db(match kind {
            ObjectKind::Catalog => DbError::NotACatalog(name.to_string()),
            ObjectKind::Document => DbError::NotADocument(name.to_string()),
            _ => DbError::ObjectNotFound(name.to_string()),
        }));
    }
    Ok(())
}

/// Item form model for an object.
///
/// A form configured on the metadata object is preferred; when the object has
/// no item form at all, the auto-generated default form from
/// [`default_forms`] is used, so an object without forms can still be opened
/// and edited.
fn build_model(db: &Db, name: &str) -> Result<FormModel, FormError> {
    let obj = db
        .config
        .object(name)
        .ok_or_else(|| FormError::Db(DbError::ObjectNotFound(name.to_string())))?;
    if !matches!(obj.kind, ObjectKind::Catalog | ObjectKind::Document) {
        return Err(FormError::BadField(name.to_string()));
    }
    let mut model = default_forms::item_form_with_resolver(obj, |guid| {
        db.config.resolve_form_type_guid(guid).map(str::to_string)
    });
    let _ = db.apply_form_extensions(&mut model);
    Ok(model)
}

/// Default values for the object's own metadata attributes (excluding special
/// form attributes like Номер/Дата/Код).
fn default_fields(db: &Db, object: &str) -> RowMap<Value> {
    let mut fields = RowMap::new();
    if let Some(obj) = db.config.object(object) {
        for a in &obj.attributes {
            fields.insert(a.name.clone(), a.ty.default_value());
        }
    }
    fields
}

type TableSchema = (
    RowMap<Vec<TabularRow>>,
    BTreeMap<String, Vec<String>>,
    BTreeMap<String, BTreeMap<String, Value>>,
);

fn build_table_schema(db: &Db, object: &str) -> TableSchema {
    let mut tables = RowMap::new();
    let mut columns = BTreeMap::new();
    let mut defaults = BTreeMap::new();
    if let Some(obj) = db.config.object(object) {
        for ts in &obj.tabular_sections {
            tables.insert(ts.name.clone(), Vec::new());
            let mut cols = Vec::new();
            let mut defs = BTreeMap::new();
            for a in &ts.attributes {
                cols.push(a.name.clone());
                defs.insert(a.name.clone(), a.ty.default_value());
            }
            columns.insert(ts.name.clone(), cols);
            defaults.insert(ts.name.clone(), defs);
        }
    }
    (tables, columns, defaults)
}

impl ItemForm {
    /// Create a new document item form (date defaults to now, number assigned
    /// on first `write`).
    pub fn new_document(db: &Db, doc_type: &str) -> Result<ItemForm, FormError> {
        require_kind(db, doc_type, ObjectKind::Document)?;
        db.check_right(doc_type, Right::Insert)?;
        let doc = db.new_document(doc_type)?;
        let model = build_model(db, doc_type)?;
        let object = model.object.clone();
        let (tables, table_columns, column_defaults) = build_table_schema(db, &object);
        let mut form = ItemForm {
            model,
            is_new: true,
            object,
            number: doc.number,
            date: doc.date,
            posted: doc.posted,
            fields: default_fields(db, doc_type),
            tables,
            dirty: false,
            closed: false,
            close_prompt: false,
            original_key: None,
            marked: false,
            table_columns,
            column_defaults,
            snapshot: FormSnapshot {
                number: String::new(),
                date: String::new(),
                posted: false,
                marked: false,
                fields: RowMap::new(),
                tables: RowMap::new(),
            },
        };
        form.snapshot = FormSnapshot::capture(&form);
        form.run_initial_events(db)?;
        Ok(form)
    }

    /// Open an existing document item form.
    pub fn open_document(db: &Db, doc_type: &str, number: &str) -> Result<ItemForm, FormError> {
        require_kind(db, doc_type, ObjectKind::Document)?;
        db.check_right(doc_type, Right::Read)?;
        let doc = db
            .document(doc_type, number)
            .cloned()
            .ok_or(FormError::NoRecord)?;
        let model = build_model(db, doc_type)?;
        let object = model.object.clone();
        let (mut tables, table_columns, column_defaults) = build_table_schema(db, &object);
        for (section, rows) in doc.tabular {
            tables.insert(section.to_string(), rows);
        }
        let mut fields = default_fields(db, doc_type);
        for (k, v) in doc.attrs {
            fields.insert(k.to_string(), v);
        }
        let mut form = ItemForm {
            model,
            is_new: false,
            object,
            number: doc.number.clone(),
            date: doc.date,
            posted: doc.posted,
            fields,
            tables,
            dirty: false,
            closed: false,
            close_prompt: false,
            original_key: Some(doc.number),
            marked: doc.marked,
            table_columns,
            column_defaults,
            snapshot: FormSnapshot {
                number: String::new(),
                date: String::new(),
                posted: false,
                marked: false,
                fields: RowMap::new(),
                tables: RowMap::new(),
            },
        };
        form.snapshot = FormSnapshot::capture(&form);
        form.run_initial_events(db)?;
        Ok(form)
    }

    /// Create a new catalog item form (code assigned on first `write`).
    pub fn new_catalog(db: &Db, catalog: &str) -> Result<ItemForm, FormError> {
        require_kind(db, catalog, ObjectKind::Catalog)?;
        db.check_right(catalog, Right::Insert)?;
        let model = build_model(db, catalog)?;
        let object = model.object.clone();
        let (tables, table_columns, column_defaults) = build_table_schema(db, &object);
        let fields = default_fields(db, catalog);
        let mut form = ItemForm {
            model,
            is_new: true,
            object,
            number: String::new(),
            date: String::new(),
            posted: false,
            fields,
            tables,
            dirty: false,
            closed: false,
            close_prompt: false,
            original_key: None,
            marked: false,
            table_columns,
            column_defaults,
            snapshot: FormSnapshot {
                number: String::new(),
                date: String::new(),
                posted: false,
                marked: false,
                fields: RowMap::new(),
                tables: RowMap::new(),
            },
        };
        form.snapshot = FormSnapshot::capture(&form);
        form.run_initial_events(db)?;
        Ok(form)
    }

    /// Open an existing catalog item form.
    pub fn open_catalog(
        db: &Db,
        catalog: &str,
        code: &str,
    ) -> Result<ItemForm, FormError> {
        require_kind(db, catalog, ObjectKind::Catalog)?;
        db.check_right(catalog, Right::Read)?;
        let item = db
            .catalog_item(catalog, code)
            .cloned()
            .ok_or(FormError::NoRecord)?;
        let model = build_model(db, catalog)?;
        let object = model.object.clone();
        let (tables, table_columns, column_defaults) = build_table_schema(db, &object);
        let mut fields = default_fields(db, catalog);
        for (k, v) in item.attrs {
            fields.insert(k.to_string(), v);
        }
        fields.insert(
            "Наименование".to_string(),
            Value::String(item.description.clone()),
        );
        let mut form = ItemForm {
            model,
            is_new: false,
            object,
            number: item.code.clone(),
            date: String::new(),
            posted: false,
            fields,
            tables,
            dirty: false,
            closed: false,
            close_prompt: false,
            original_key: Some(item.code),
            marked: item.marked,
            table_columns,
            column_defaults,
            snapshot: FormSnapshot {
                number: String::new(),
                date: String::new(),
                posted: false,
                marked: false,
                fields: RowMap::new(),
                tables: RowMap::new(),
            },
        };
        form.snapshot = FormSnapshot::capture(&form);
        form.run_initial_events(db)?;
        Ok(form)
    }

    /// Update a field. Documents handle "Номер"/"Дата" specially; other fields
    /// go into `fields`. Dirty is set only when the value actually changes.
    pub fn set_field(&mut self, name: &str, value: Value) -> Result<(), FormError> {
        let is_doc = self.model.object_kind == ObjectKind::Document;
        if is_doc && name == "Номер" {
            let s = match value {
                Value::String(s) => s,
                _ => return Err(FormError::BadField(name.to_string())),
            };
            if self.number != s {
                self.number = s;
                self.dirty = true;
            }
            return Ok(());
        }
        if is_doc && name == "Дата" {
            let s = match value {
                Value::String(s) | Value::Date(s) => s,
                _ => return Err(FormError::BadField(name.to_string())),
            };
            if self.date != s {
                self.date = s;
                self.dirty = true;
            }
            return Ok(());
        }
        if name == "Наименование" || self.model.attribute(name).is_some() {
            let old = self
                .fields
                .get(name)
                .cloned()
                .unwrap_or(Value::Undefined);
            if old != value {
                self.fields.insert(name.to_string(), value);
                self.dirty = true;
            }
            return Ok(());
        }
        Err(FormError::BadField(name.to_string()))
    }

    /// Append a row to a tabular section with metadata default values (the
    /// synthetic "N" column is not stored).
    pub fn add_table_row(&mut self, section: &str) -> Result<usize, FormError> {
        let cols = self
            .table_columns
            .get(section)
            .cloned()
            .ok_or_else(|| FormError::BadTable(section.to_string()))?;
        let defaults = self.column_defaults.get(section);
        let mut row = TabularRow::new();
        for col in cols {
            let value = defaults
                .and_then(|m| m.get(&col))
                .cloned()
                .unwrap_or(Value::Undefined);
            row.insert(col, value);
        }
        let rows = self.tables.entry(section.to_string()).or_default();
        rows.push(row);
        self.dirty = true;
        Ok(rows.len() - 1)
    }

    pub fn remove_table_row(&mut self, section: &str, row: usize) -> Result<(), FormError> {
        let rows = self
            .tables
            .get_mut(section)
            .ok_or_else(|| FormError::BadTable(section.to_string()))?;
        if row >= rows.len() {
            return Err(FormError::BadRow(format!("{}[{}]", section, row)));
        }
        rows.remove(row);
        self.dirty = true;
        Ok(())
    }

    pub fn set_cell(
        &mut self,
        section: &str,
        row: usize,
        col: &str,
        value: Value,
    ) -> Result<(), FormError> {
        let cols = self
            .table_columns
            .get(section)
            .ok_or_else(|| FormError::BadTable(section.to_string()))?;
        if !cols.iter().any(|c| c == col) {
            return Err(FormError::BadField(col.to_string()));
        }
        let changed = {
            let rows = self
                .tables
                .get_mut(section)
                .ok_or_else(|| FormError::BadTable(section.to_string()))?;
            let row_data = rows
                .get_mut(row)
                .ok_or_else(|| FormError::BadRow(format!("{}[{}]", section, row)))?;
            let old = row_data.get(col).cloned().unwrap_or(Value::Undefined);
            if old != value {
                row_data.insert(col.to_string(), value);
                true
            } else {
                false
            }
        };
        if changed {
            self.dirty = true;
        }
        Ok(())
    }

    pub fn table_rows(&self, section: &str) -> &[TabularRow] {
        self.tables
            .get(section)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    pub fn title(&self) -> String {
        let mut t = match self.model.object_kind {
            ObjectKind::Catalog => {
                if self.is_new {
                    format!("{} (создание)", self.object)
                } else {
                    format!("{} {}", self.object, self.number)
                }
            }
            _ => {
                if self.is_new {
                    format!("{} (создание)", self.object)
                } else {
                    format!("{} {} от {}", self.object, self.number, self.date)
                }
            }
        };
        if self.dirty {
            t.push_str(" *");
        }
        t
    }

    /// Attach a 1C form module and run its server initialization events
    /// (`ПриСозданииНаСервере`, `ПриЧтенииНаСервере` for an existing item,
    /// `ПриОткрытии`) in read-only mode.
    pub fn attach_module(&mut self, db: &Db, source: &str) -> Result<(), FormError> {
        self.model.attach_module(source).map_err(FormError::Module)?;
        self.run_initial_events(db)
    }

    fn run_initial_events(&mut self, db: &Db) -> Result<(), FormError> {
        if self.model.module.trim().is_empty() && self.model.events.is_empty() {
            return Ok(());
        }
        let mut events = vec![FormEvent::CreateAtServer];
        if !self.is_new {
            events.push(FormEvent::ReadAtServer);
        }
        events.push(FormEvent::OnOpen);
        let mut ran_any = false;
        for event in events {
            if self.model.event_handler(event).is_none() {
                continue;
            }
            ran_any = true;
            let input = self.event_input();
            let outcome = Interp::run_form_event(db, input.clone(), &self.model.module, event)
                .map_err(|e| FormError::Module(e.to_string()))?;
            if outcome.cancel {
                return Err(FormError::Cancelled(event.handler_name().to_string()));
            }
            self.apply_event_outcome(&input, outcome);
        }
        if ran_any {
            self.snapshot = FormSnapshot::capture(self);
            self.dirty = false;
        }
        Ok(())
    }

    /// Cheap content fingerprint of everything the generic item screen
    /// displays from the form: field values, tabular section shape and the
    /// form model (elements, groups/pages, commands, conditional appearance).
    /// The GUI caches its prepared display data (converted field strings,
    /// appearance colours, button metadata, group panel layouts) behind this
    /// fingerprint and only rebuilds it when the item changes.
    pub fn view_fingerprint(&self) -> u64 {
        let mut hash = HASH_SEED;
        hash_bytes(&mut hash, self.object.as_bytes());
        hash_u64(&mut hash, self.is_new as u64);
        hash_bytes(&mut hash, self.number.as_bytes());
        hash_bytes(&mut hash, self.date.as_bytes());
        hash_u64(&mut hash, self.posted as u64);

        hash_u64(&mut hash, self.fields.len() as u64);
        for (name, value) in &self.fields {
            hash_bytes(&mut hash, name.as_bytes());
            hash_value(&mut hash, value);
        }
        hash_u64(&mut hash, self.tables.len() as u64);
        for (section, rows) in &self.tables {
            hash_bytes(&mut hash, section.as_bytes());
            hash_u64(&mut hash, rows.len() as u64);
            if let Some(first) = rows.first() {
                hash_u64(&mut hash, first.len() as u64);
                for name in first.keys() {
                    hash_bytes(&mut hash, name.as_bytes());
                }
            }
        }

        let model = &self.model;
        hash_bytes(&mut hash, model.title.as_bytes());
        hash_bytes(&mut hash, model.object.as_bytes());
        hash_component_list(&mut hash, &model.elements);
        hash_u64(&mut hash, model.groups.len() as u64);
        for group in &model.groups {
            hash_bytes(&mut hash, group.name.as_bytes());
            hash_bytes(&mut hash, group.title.as_bytes());
            hash_u64(&mut hash, group.visible as u64);
            hash_u64(&mut hash, group.current_page as u64);
            hash_u64(&mut hash, group.children.len() as u64);
            hash_component_list(&mut hash, &group.children);
            hash_u64(&mut hash, group.pages.len() as u64);
            for page in &group.pages {
                hash_bytes(&mut hash, page.name.as_bytes());
                hash_bytes(&mut hash, page.title.as_bytes());
                hash_u64(&mut hash, page.children.len() as u64);
                hash_component_list(&mut hash, &page.children);
            }
        }
        hash_u64(&mut hash, model.commands.len() as u64);
        for command in &model.commands {
            hash_bytes(&mut hash, command.name.as_bytes());
            hash_bytes(&mut hash, command.title.as_bytes());
            hash_bytes(&mut hash, command.action.as_bytes());
        }
        for item in model.appearance.items() {
            hash_bytes(&mut hash, item.name.as_bytes());
            hash_bytes(&mut hash, item.presentation.as_bytes());
            hash_u64(&mut hash, item.enabled as u64);
            hash_u64(&mut hash, item.targets.len() as u64);
            for target in &item.targets {
                hash_bytes(&mut hash, target.as_bytes());
            }
            hash_u64(&mut hash, item.conditions.len() as u64);
            for condition in &item.conditions {
                hash_condition(&mut hash, condition);
            }
            if let Some(filter) = &item.filter {
                hash_filter(&mut hash, filter);
            }
            hash_format(&mut hash, &item.format);
        }
        hash
    }

    /// Build the module input from the current form state: owner object
    /// (document/catalog) plus form attributes and special variables.
    fn event_input(&self) -> FormEventInput {
        let mut variables = BTreeMap::new();
        for (k, v) in &self.fields {
            variables.insert(k.to_lowercase(), v.clone());
        }
        let (document, catalog) = match self.model.object_kind {
            ObjectKind::Document => {
                variables.insert("номер".into(), Value::String(self.number.clone()));
                variables.insert("дата".into(), Value::Date(self.date.clone()));
                variables.insert("проведен".into(), Value::Bool(self.posted));
                variables.insert("пометкаудаления".into(), Value::Bool(self.marked));
                (
                    Some(DocumentObject {
                        number: self.number.clone(),
                        date: self.date.clone(),
                        posted: self.posted,
                        written: !self.is_new,
                        marked: self.marked,
                        attrs: self.fields.clone(),
                        tabular: self.tables.clone(),
                    }),
                    None,
                )
            }
            ObjectKind::Catalog => {
                let description = self
                    .fields
                    .get("Наименование")
                    .map(|v| v.to_1c_string())
                    .unwrap_or_default();
                let mut attrs = self.fields.clone();
                attrs.remove("Наименование");
                attrs.remove("Код");
                variables.insert("код".into(), Value::String(self.number.clone()));
                variables.insert(
                    "наименование".into(),
                    Value::String(description.clone()),
                );
                variables.insert("пометкаудаления".into(), Value::Bool(self.marked));
                (
                    None,
                    Some(CatalogItem {
                        code: self.number.clone(),
                        description,
                        attrs,
                        marked: self.marked,
                        tabular: Default::default(),
                    }),
                )
            }
            _ => (None, None),
        };
        FormEventInput {
            object_kind: self.model.object_kind.clone(),
            object_name: self.object.clone(),
            document,
            catalog,
            variables,
        }
    }

    /// Merge a module handler result back into the form: owner object
    /// changes first, then changed direct variables (`Комментарий = ...`,
    /// `Наименование = ...`, ...).
    fn apply_event_outcome(&mut self, input: &FormEventInput, outcome: FormEventOutcome) {
        match self.model.object_kind {
            ObjectKind::Document => {
                if let Some(doc) = outcome.document {
                    self.number = doc.number;
                    self.date = doc.date;
                    self.posted = doc.posted;
                    self.marked = doc.marked;
                    self.fields = doc.attrs;
                    self.tables = doc.tabular;
                }
            }
            ObjectKind::Catalog => {
                if let Some(item) = outcome.catalog {
                    self.number = item.code;
                    self.marked = item.marked;
                    self.fields = item.attrs;
                    self.fields
                        .insert("Наименование".into(), Value::String(item.description));
                }
            }
            _ => {}
        }
        for (key, value) in outcome.variables {
            if input.variables.get(&key) == Some(&value) {
                continue;
            }
            if matches!(
                key.as_str(),
                "объект" | "этотобъект" | "thisobject" | "object"
            ) {
                continue;
            }
            match self.model.object_kind {
                ObjectKind::Document => match key.as_str() {
                    "номер" => self.number = value.to_1c_string(),
                    "дата" => {
                        self.date = match value {
                            Value::Date(s) | Value::String(s) => s,
                            other => other.to_1c_string(),
                        }
                    }
                    "проведен" => self.posted = value.truthy(),
                    "пометкаудаления" => self.marked = value.truthy(),
                    _ => self.set_field_by_lower_key(&key, value),
                },
                ObjectKind::Catalog => match key.as_str() {
                    "код" => self.number = value.to_1c_string(),
                    "наименование" => {
                        self.fields
                            .insert("Наименование".into(), Value::String(value.to_1c_string()));
                    }
                    "пометкаудаления" => self.marked = value.truthy(),
                    _ => self.set_field_by_lower_key(&key, value),
                },
                _ => {}
            }
        }
    }

    fn set_field_by_lower_key(&mut self, key: &str, value: Value) {
        let lower = key.to_lowercase();
        let canonical = self
            .fields
            .keys()
            .find(|k| k.to_lowercase() == lower)
            .map(|k| k.to_string())
            .or_else(|| {
                self.model
                    .attributes
                    .iter()
                    .find(|a| a.name.to_lowercase() == lower)
                    .map(|a| a.name.clone())
            })
            .or_else(|| {
                if lower == "наименование" {
                    Some("Наименование".to_string())
                } else {
                    None
                }
            });
        if let Some(name) = canonical {
            self.fields.insert(name, value);
        }
    }

    fn recompute_dirty(&mut self) {
        let snap = &self.snapshot;
        self.dirty = self.number != snap.number
            || self.date != snap.date
            || self.posted != snap.posted
            || self.marked != snap.marked
            || self.fields != snap.fields
            || self.tables != snap.tables;
    }

    fn run_write_event(&mut self, db: &mut Db, event: FormEvent) -> Result<(), FormError> {
        if self.model.event_handler(event).is_none() {
            return Ok(());
        }
        let input = self.event_input();
        let outcome = Interp::run_form_event_mut(db, input.clone(), &self.model.module, event)
            .map_err(|e| FormError::Module(e.to_string()))?;
        if outcome.cancel {
            return Err(FormError::Cancelled(event.handler_name().to_string()));
        }
        self.apply_event_outcome(&input, outcome);
        Ok(())
    }

    /// Save (insert or update) the record in `Db`.
    ///
    /// Server events run in 1C order: `ПередЗаписьюНаСервере`, record write,
    /// `ПриЗаписиНаСервере` (all inside one transactional working copy of
    /// `db`), then after commit `ПослеЗаписиНаСервере`. A module error or
    /// `Отказ` rolls the database transaction back and restores the form.
    pub fn write(&mut self, db: &mut Db) -> Result<(), FormError> {
        let before = self.clone();
        let result = db.transaction(|tx| -> Result<(), FormError> {
            self.run_write_event(tx, FormEvent::BeforeWriteAtServer)?;
            self.write_record(tx)?;
            self.run_write_event(tx, FormEvent::OnWriteAtServer)?;
            Ok(())
        });
        if let Err(e) = result {
            *self = before;
            return Err(e);
        }
        if self.model.event_handler(FormEvent::AfterWriteAtServer).is_some() {
            let input = self.event_input();
            let outcome = Interp::run_form_event_mut(
                db,
                input.clone(),
                &self.model.module,
                FormEvent::AfterWriteAtServer,
            )
            .map_err(|e| FormError::Module(e.to_string()))?;
            if outcome.cancel {
                return Err(FormError::Cancelled(
                    FormEvent::AfterWriteAtServer.handler_name().to_string(),
                ));
            }
            self.apply_event_outcome(&input, outcome);
        }
        self.is_new = false;
        self.dirty = false;
        self.original_key = Some(self.number.clone());
        self.snapshot = FormSnapshot::capture(self);
        Ok(())
    }

    /// Persist the record itself (without form server events).
    fn write_record(&mut self, db: &mut Db) -> Result<(), FormError> {
        if self.model.object_kind == ObjectKind::Catalog {
            let description = self
                .fields
                .get("Наименование")
                .map(|v| v.to_1c_string())
                .unwrap_or_default();
            let mut attrs = self.fields.clone();
            attrs.remove("Наименование");
            attrs.remove("Код");
            let key = self
                .original_key
                .clone()
                .unwrap_or_else(|| self.number.clone());
            let code = if !key.is_empty() && db.catalog_item(&self.object, &key).is_some() {
                db.check_right(&self.object, Right::Update)?;
                if let Some(item) = db.catalog_item_mut(&self.object, &key) {
                    item.description = description;
                    item.attrs = attrs;
                }
                key
            } else {
                let r = db.create_catalog_item(&self.object, "", &description)?;
                if let Some(item) = db.catalog_item_mut(&self.object, &r.key) {
                    item.attrs = attrs;
                }
                r.key
            };
            self.number = code;
        } else {
            let doc = DocumentObject {
                number: self.number.clone(),
                date: self.date.clone(),
                posted: self.posted,
                written: true,
                marked: self.marked,
                attrs: self.fields.clone(),
                tabular: self.tables.clone(),
            };
            let number = db.save_document(&self.object, doc)?;
            self.number = number;
        }
        self.is_new = false;
        Ok(())
    }

    /// Write and post a document (re-posting is allowed).
    pub fn post(&mut self, db: &mut Db) -> Result<(), FormError> {
        if self.model.object_kind != ObjectKind::Document {
            return Err(FormError::BadField("Провести".to_string()));
        }
        self.write(db)?;
        db.post_document(&self.object, &self.number)?;
        self.posted = true;
        self.dirty = false;
        self.snapshot = FormSnapshot::capture(self);
        Ok(())
    }

    pub fn post_and_close(&mut self, db: &mut Db) -> Result<(), FormError> {
        self.post(db)?;
        self.closed = true;
        self.close_prompt = false;
        Ok(())
    }

    pub fn close(&mut self) {
        self.closed = true;
        self.close_prompt = false;
    }

    /// Returns true if a dirty-close prompt is needed. If clean, closes
    /// immediately and returns false.
    pub fn request_close(&mut self) -> bool {
        if self.dirty {
            self.close_prompt = true;
            true
        } else {
            self.closed = true;
            self.close_prompt = false;
            false
        }
    }

    pub fn resolve_close(
        &mut self,
        decision: CloseDecision,
        db: &mut Db,
    ) -> Result<(), FormError> {
        match decision {
            CloseDecision::Save => {
                self.write(db)?;
                self.closed = true;
                self.close_prompt = false;
            }
            CloseDecision::Discard => {
                let snap = self.snapshot.clone();
                self.number = snap.number;
                self.date = snap.date;
                self.posted = snap.posted;
                self.marked = snap.marked;
                self.fields = snap.fields;
                self.tables = snap.tables;
                self.dirty = false;
                self.closed = true;
                self.close_prompt = false;
            }
            CloseDecision::Cancel => {
                self.close_prompt = false;
            }
        }
        Ok(())
    }

    /// Run a user form command handler procedure attached by the module.
    fn run_command_procedure(
        &mut self,
        procedure: &str,
        db: &mut Db,
    ) -> Result<(), FormError> {
        let input = self.event_input();
        let outcome = Interp::run_form_procedure(
            db,
            input.clone(),
            &self.model.module,
            procedure,
        )
        .map_err(|e| FormError::Module(e.to_string()))?;
        if outcome.cancel {
            return Err(FormError::Cancelled(procedure.to_string()));
        }
        self.apply_event_outcome(&input, outcome);
        self.recompute_dirty();
        Ok(())
    }

    pub fn apply_command(&mut self, action: &str, db: &mut Db) -> Result<(), FormError> {
        // A user command handler from the form module overrides built-ins.
        if let Some(procedure) = self.model.command_handler(action).map(str::to_string) {
            return self.run_command_procedure(&procedure, db);
        }
        let key = action.trim().to_lowercase();
        match key.as_str() {
            "post_close" | "postandclose" => self.post_and_close(db),
            "write" | "save" => self.write(db),
            "post" => self.post(db),
            "write_close" | "writeandclose" => {
                self.write(db)?;
                self.close();
                Ok(())
            }
            "close" => {
                self.close();
                Ok(())
            }
            "unpost" => {
                if self.model.object_kind != ObjectKind::Document {
                    return Err(FormError::BadField("Провести".to_string()));
                }
                if self.number.is_empty() {
                    return Ok(());
                }
                db.unpost_document(&self.object, &self.number)?;
                self.posted = false;
                self.dirty = false;
                self.snapshot = FormSnapshot::capture(self);
                Ok(())
            }
            "refresh" => {
                self.dirty = false;
                Ok(())
            }
            "edit" | "открыть" => Ok(()),
            _ => {
                // A button name/title passed instead of the declared action.
                if let Some(cmd) = self.model.command(action) {
                    let cmd_action = cmd.action.clone();
                    if !names_eq_ci(&cmd_action, action) {
                        if let Some(procedure) = self
                            .model
                            .command_handler(&cmd_action)
                            .map(str::to_string)
                        {
                            return self.run_command_procedure(&procedure, db);
                        }
                        return self.apply_command(&cmd_action, db);
                    }
                }
                Err(FormError::BadField(action.to_string()))
            }
        }
    }

    /// Runs form-module change handlers after an interactive edit.
    ///
    /// `candidates` are handler/event names without the event suffix, e.g.
    /// `["НоменклатураПриИзменении", "ТоварыПриИзмененииСтроки"]`. Handlers
    /// are looked up both in the layout event map (`model.events`, matching
    /// the event key or handler name, including `НаСервере`/`НаКлиенте`
    /// variants) and among the module procedures with the same name. Every
    /// matched handler runs once in metadata order. A module error is returned
    /// as [`FormError::Module`] and the already-applied data edit is kept.
    pub fn run_change_handlers(
        &mut self,
        db: &mut Db,
        candidates: &[String],
    ) -> Result<usize, FormError> {
        if self.model.module.trim().is_empty() || candidates.is_empty() {
            return Ok(0);
        }
        let want: Vec<String> = candidates
            .iter()
            .map(|c| c.trim().to_lowercase())
            .filter(|c| !c.is_empty())
            .collect();
        if want.is_empty() {
            return Ok(0);
        }
        let matches = |name: &str| -> bool {
            let lower = name.trim().to_lowercase();
            want.iter().any(|w| {
                lower == *w
                    || lower == format!("{}насервере", w)
                    || lower == format!("{}наклиенте", w)
            })
        };
        let mut handlers: Vec<String> = Vec::new();
        for (event, handler) in &self.model.events {
            if matches(event) || matches(handler) {
                if !handlers.iter().any(|h| names_eq_ci(h, handler)) {
                    handlers.push(handler.clone());
                }
            }
        }
        if let Ok(module) = crate::lang::parse_module(&self.model.module) {
            for f in &module.functions {
                if matches(&f.name) && !handlers.iter().any(|h| names_eq_ci(h, &f.name)) {
                    handlers.push(f.name.clone());
                }
            }
        }
        let mut ran = 0usize;
        for handler in handlers {
            self.run_command_procedure(&handler, db)?;
            ran += 1;
        }
        Ok(ran)
    }
}

#[derive(Debug, Clone)]
pub struct ListRow {
    pub key: String,
    pub date: String,
    pub posted: bool,
    pub description: String,
    pub marked: bool,
    /// Displayed column values by metadata name (used by filters/search/sort).
    pub values: BTreeMap<String, Value>,
}

/// Comparison used by [`ListForm::add_filter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareOp {
    Eq,
    NotEq,
    Contains,
    StartsWith,
    More,
    MoreEq,
    Less,
    LessEq,
}

impl CompareOp {
    /// All comparison operators in the order offered by the GUI selector.
    pub const ALL: [CompareOp; 8] = [
        CompareOp::Eq,
        CompareOp::NotEq,
        CompareOp::Contains,
        CompareOp::StartsWith,
        CompareOp::More,
        CompareOp::MoreEq,
        CompareOp::Less,
        CompareOp::LessEq,
    ];

    /// Stable short identifier (used for serialization / GUI state).
    pub fn key(self) -> &'static str {
        match self {
            CompareOp::Eq => "eq",
            CompareOp::NotEq => "ne",
            CompareOp::Contains => "contains",
            CompareOp::StartsWith => "starts_with",
            CompareOp::More => "gt",
            CompareOp::MoreEq => "gte",
            CompareOp::Less => "lt",
            CompareOp::LessEq => "lte",
        }
    }

    /// Human-readable Russian label shown in the filter panel.
    pub fn label_ru(self) -> &'static str {
        match self {
            CompareOp::Eq => "=",
            CompareOp::NotEq => "<>",
            CompareOp::Contains => "содержит",
            CompareOp::StartsWith => "начинается с",
            CompareOp::More => ">",
            CompareOp::MoreEq => ">=",
            CompareOp::Less => "<",
            CompareOp::LessEq => "<=",
        }
    }

    /// Parse an operator from its [`CompareOp::key`] or common aliases.
    pub fn from_key(text: &str) -> Option<CompareOp> {
        match text.trim().to_lowercase().as_str() {
            "eq" | "=" | "==" | "равно" => Some(CompareOp::Eq),
            "ne" | "!=" | "<>" | "не равно" => Some(CompareOp::NotEq),
            "contains" | "like" | "содержит" => Some(CompareOp::Contains),
            "starts_with" | "startswith" | "starts" | "начинается с" | "начинается" => {
                Some(CompareOp::StartsWith)
            }
            "gt" | "more" | ">" | "больше" => Some(CompareOp::More),
            "gte" | "moreeq" | "more_eq" | ">=" | "больше или равно" => Some(CompareOp::MoreEq),
            "lt" | "less" | "<" | "меньше" => Some(CompareOp::Less),
            "lte" | "lesseq" | "less_eq" | "<=" | "меньше или равно" => Some(CompareOp::LessEq),
            _ => None,
        }
    }
}

/// One list filter: `field <cmp> value`. Filters are combined with AND.
#[derive(Debug, Clone, PartialEq)]
pub struct ListFilter {
    pub field: String,
    pub value: Value,
    pub cmp: CompareOp,
}

/// List sort order: a column and a direction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListSort {
    pub field: String,
    pub ascending: bool,
}

/// Saved/persisted view settings of a list form: structured filters,
/// multi-column sort, hidden/reordered columns, global search and the legacy
/// quick filter text.
///
/// The struct is independent of the database and can be stored per user and
/// per metadata object (the GUI keeps an in-memory map keyed by
/// `(user, object)`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ListSettings {
    pub filters: Vec<ListFilter>,
    pub sorts: Vec<ListSort>,
    /// Column keys/names hidden by the user.
    pub hidden_columns: Vec<String>,
    /// Explicit column order (column keys/names). Empty = layout order.
    pub column_order: Vec<String>,
    /// Global search text.
    pub search: String,
    /// Legacy quick filter (`ListForm::filter`).
    pub quick_filter: String,
}

impl ListSettings {
    /// True when the settings do not change the default list view.
    pub fn is_empty(&self) -> bool {
        self.filters.is_empty()
            && self.sorts.is_empty()
            && self.hidden_columns.is_empty()
            && self.column_order.is_empty()
            && self.search.trim().is_empty()
            && self.quick_filter.trim().is_empty()
    }
}

/// Name of the list-settings file under `%APPDATA%\remove-1c` (or the
/// platform config directory).
pub const LIST_SETTINGS_FILE_NAME: &str = "list-settings.txt";
/// Environment variable overriding the list-settings file location (useful
/// for portable runs and tests).
pub const LIST_SETTINGS_ENV: &str = "REMOVE1C_LIST_SETTINGS_PATH";
/// First line of a persisted list-settings file.
pub const LIST_SETTINGS_HEADER: &str = "remove1c-list-settings 1";

/// Default location of the persisted list-settings file:
/// `%APPDATA%\remove-1c\list-settings.txt` on Windows (falls back to
/// `$XDG_CONFIG_HOME` / `$HOME` elsewhere). `None` only when no base directory
/// is known.
pub fn default_list_settings_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))?;
    Some(base.join("remove-1c").join(LIST_SETTINGS_FILE_NAME))
}

/// Persisted map of list view settings keyed by `(user, metadata object)`.
///
/// The on-disk format is a small line-oriented UTF-8 text (no external
/// dependencies): a header line plus one `entry` block per key with `filter`,
/// `sort`, `hidden`, `order`, `search`, `quick` and `end` lines. Fields are
/// backslash-escaped so tabs/newlines in user data are safe. Parsing is
/// fail-safe: a missing, unreadable, truncated or corrupt file yields an empty
/// (or partially recovered) store and never panics.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ListSettingsStore {
    entries: BTreeMap<(String, String), ListSettings>,
}

fn escape_list_field(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

fn unescape_list_field(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn encode_list_value(value: &Value) -> (&'static str, String) {
    match value {
        Value::Bool(b) => ("bool", if *b { "true" } else { "false" }.to_string()),
        Value::Number(n) => ("number", n.to_string()),
        Value::String(s) => ("string", s.clone()),
        Value::Date(s) => ("date", s.clone()),
        Value::Ref(r) => ("ref", format!("{}\u{1f}{}", r.object, r.key)),
        Value::Null => ("null", String::new()),
        _ => ("undef", String::new()),
    }
}

fn decode_list_value(kind: &str, text: &str) -> Option<Value> {
    match kind {
        "bool" => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "да" => Some(Value::Bool(true)),
            "false" | "0" | "нет" => Some(Value::Bool(false)),
            _ => None,
        },
        "number" => {
            let n = text.trim().parse::<f64>().ok()?;
            if n.is_finite() {
                Some(Value::Number(n))
            } else {
                None
            }
        }
        "string" => Some(Value::String(text.to_string())),
        "date" => Some(Value::Date(text.to_string())),
        "ref" => {
            let (object, key) = text.split_once('\u{1f}')?;
            if object.trim().is_empty() {
                return None;
            }
            Some(Value::Ref(Ref::new(object, key)))
        }
        "null" => Some(Value::Null),
        "undef" => Some(Value::Undefined),
        _ => None,
    }
}

impl ListSettingsStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, user: &str, object: &str) -> Option<&ListSettings> {
        self.entries
            .get(&(user.to_string(), object.to_string()))
    }

    pub fn insert(
        &mut self,
        user: impl Into<String>,
        object: impl Into<String>,
        settings: ListSettings,
    ) -> Option<ListSettings> {
        self.entries.insert((user.into(), object.into()), settings)
    }

    pub fn remove(&mut self, user: &str, object: &str) -> Option<ListSettings> {
        self.entries.remove(&(user.to_string(), object.to_string()))
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&(String, String), &ListSettings)> {
        self.entries.iter()
    }

    /// Serialize the whole store to the line-oriented text format.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(LIST_SETTINGS_HEADER);
        out.push('\n');
        for ((user, object), settings) in &self.entries {
            out.push_str("entry\t");
            out.push_str(&escape_list_field(user));
            out.push('\t');
            out.push_str(&escape_list_field(object));
            out.push('\n');
            for filter in &settings.filters {
                let (kind, value) = encode_list_value(&filter.value);
                out.push_str("filter\t");
                out.push_str(&escape_list_field(&filter.field));
                out.push('\t');
                out.push_str(filter.cmp.key());
                out.push('\t');
                out.push_str(kind);
                out.push('\t');
                out.push_str(&escape_list_field(&value));
                out.push('\n');
            }
            for sort in &settings.sorts {
                out.push_str("sort\t");
                out.push_str(&escape_list_field(&sort.field));
                out.push('\t');
                out.push_str(if sort.ascending { "asc" } else { "desc" });
                out.push('\n');
            }
            for column in &settings.hidden_columns {
                out.push_str("hidden\t");
                out.push_str(&escape_list_field(column));
                out.push('\n');
            }
            for column in &settings.column_order {
                out.push_str("order\t");
                out.push_str(&escape_list_field(column));
                out.push('\n');
            }
            out.push_str("search\t");
            out.push_str(&escape_list_field(&settings.search));
            out.push('\n');
            out.push_str("quick\t");
            out.push_str(&escape_list_field(&settings.quick_filter));
            out.push('\n');
            out.push_str("end\n");
        }
        out
    }

    /// Parse the text format. A file without the expected header (or with
    /// unreadable structure) yields an empty store; malformed individual lines
    /// inside a valid file are skipped without aborting valid entries.
    pub fn from_text(text: &str) -> Self {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut lines = text.lines();
        let mut header_ok = false;
        for line in lines.by_ref() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            header_ok = trimmed == LIST_SETTINGS_HEADER;
            break;
        }
        let mut store = ListSettingsStore::default();
        if !header_ok {
            return store;
        }
        let mut current: Option<(String, String, ListSettings)> = None;
        fn flush(
            store: &mut ListSettingsStore,
            current: &mut Option<(String, String, ListSettings)>,
        ) {
            if let Some((user, object, settings)) = current.take() {
                store.entries.insert((user, object), settings);
            }
        }
        for raw in lines {
            let line = raw.trim_end_matches('\r');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = line.split('\t').collect();
            let tag = parts[0];
            match tag {
                "entry" => {
                    flush(&mut store, &mut current);
                    if parts.len() >= 3 {
                        let user = unescape_list_field(parts[1]);
                        let object = unescape_list_field(parts[2]);
                        if !user.is_empty() && !object.is_empty() {
                            current = Some((user, object, ListSettings::default()));
                        }
                    }
                }
                "end" => flush(&mut store, &mut current),
                _ => {
                    let Some((_, _, settings)) = current.as_mut() else {
                        continue;
                    };
                    match tag {
                        "filter" if parts.len() >= 5 => {
                            let Some(op) = CompareOp::from_key(parts[2]) else {
                                continue;
                            };
                            let value_text = unescape_list_field(parts[4]);
                            let Some(value) = decode_list_value(parts[3], &value_text) else {
                                continue;
                            };
                            let field = unescape_list_field(parts[1]);
                            if !field.is_empty() {
                                settings.filters.push(ListFilter {
                                    field,
                                    value,
                                    cmp: op,
                                });
                            }
                        }
                        "sort" if parts.len() >= 3 => {
                            let ascending = match parts[2].trim().to_ascii_lowercase().as_str() {
                                "asc" | "true" | "1" | "да" => true,
                                "desc" | "false" | "0" | "нет" => false,
                                _ => continue,
                            };
                            let field = unescape_list_field(parts[1]);
                            if !field.is_empty() {
                                settings.sorts.push(ListSort { field, ascending });
                            }
                        }
                        "hidden" if parts.len() >= 2 => {
                            let column = unescape_list_field(parts[1]);
                            if !column.is_empty() {
                                settings.hidden_columns.push(column);
                            }
                        }
                        "order" if parts.len() >= 2 => {
                            let column = unescape_list_field(parts[1]);
                            if !column.is_empty() {
                                settings.column_order.push(column);
                            }
                        }
                        "search" if parts.len() >= 2 => {
                            settings.search = unescape_list_field(parts[1]);
                        }
                        "quick" if parts.len() >= 2 => {
                            settings.quick_filter = unescape_list_field(parts[1]);
                        }
                        _ => {}
                    }
                }
            }
        }
        flush(&mut store, &mut current);
        store
    }

    /// Load settings from `path`. A missing, unreadable or corrupt file yields
    /// an empty store (never an error or panic).
    pub fn load(path: impl AsRef<Path>) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => Self::from_text(&text),
            Err(_) => Self::default(),
        }
    }

    /// Atomically persist the store: write a temporary sibling file and rename
    /// it over `path` (creating the parent directory when needed). On failure
    /// the previous file is left intact and the temporary file is removed.
    pub fn save(&self, path: impl AsRef<Path>) -> io::Result<()> {
        static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| LIST_SETTINGS_FILE_NAME.to_string());
        let tmp = path.with_file_name(format!(
            ".{}.{}.{}.tmp",
            file_name,
            std::process::id(),
            NEXT_TMP.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        let text = self.to_text();
        if let Err(err) = fs::write(&tmp, text) {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        match fs::rename(&tmp, path) {
            Ok(()) => Ok(()),
            Err(first) => {
                // Windows may refuse to replace an existing file; retry once
                // after removing it. If that fails, keep the original error.
                if path.exists() {
                    let _ = fs::remove_file(path);
                    if fs::rename(&tmp, path).is_ok() {
                        return Ok(());
                    }
                }
                let _ = fs::remove_file(&tmp);
                Err(first)
            }
        }
    }
}

/// Memoized result of [`ListForm::filtered_rows`] / [`ListForm::filtered_indices`].
///
/// `ListForm` keeps its inputs in public fields (`search`, `filter`, `filters`,
/// `sort`, `rows`) that callers may mutate directly, so the cache stores the
/// exact input values plus a content fingerprint of `rows` (and of the display
/// columns when search is active) and recomputes whenever any of them changes.
#[derive(Debug, Default)]
struct FilterCache {
    key: Option<FilterKey>,
    indices: Arc<Vec<usize>>,
}

#[derive(Debug, Clone, PartialEq)]
struct FilterKey {
    search: String,
    filter: String,
    filters: Vec<ListFilter>,
    sort: Option<ListSort>,
    sorts: Vec<ListSort>,
    rows_len: usize,
    rows_rev: u64,
    columns_rev: u64,
    /// Content fingerprint of all relevant row fields (only used when a
    /// filter/search/sort is active; the unfiltered, unsorted view depends
    /// only on `rows_len`).
    rows_hash: u64,
    /// Fingerprint of the displayed columns (only used when search is active).
    columns_hash: u64,
}

impl Clone for ListForm {
    fn clone(&self) -> Self {
        ListForm {
            model: self.model.clone(),
            object: self.object.clone(),
            object_kind: self.object_kind.clone(),
            rows: self.rows.clone(),
            selected: self.selected,
            filter: self.filter.clone(),
            filters: self.filters.clone(),
            search: self.search.clone(),
            sort: self.sort.clone(),
            sorts: self.sorts.clone(),
            cache: Mutex::new(FilterCache::default()),
            instance_id: self.instance_id,
            base_columns: self.base_columns.clone(),
            layout_rev: self.layout_rev,
            row_rev: self.row_rev,
        }
    }
}

impl fmt::Debug for ListForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ListForm")
            .field("model", &self.model)
            .field("object", &self.object)
            .field("object_kind", &self.object_kind)
            .field("rows", &self.rows)
            .field("selected", &self.selected)
            .field("filter", &self.filter)
            .field("filters", &self.filters)
            .field("search", &self.search)
            .field("sort", &self.sort)
            .field("sorts", &self.sorts)
            .finish()
    }
}

pub struct ListForm {
    pub model: FormModel,
    pub object: String,
    pub object_kind: ObjectKind,
    pub rows: Vec<ListRow>,
    /// Index into `rows` (original, unsorted order), so selection stays stable
    /// across filtering and sorting.
    pub selected: Option<usize>,
    /// Legacy quick filter text (kept for the enterprise shell).
    pub filter: String,
    /// Structured filters, applied before search and sort.
    pub filters: Vec<ListFilter>,
    /// Global search text, matched against all displayed columns.
    pub search: String,
    /// Primary sort order (legacy single-sort API).
    pub sort: Option<ListSort>,
    /// Additional sort keys applied after [`Self::sort`] (multi-column sort).
    pub sorts: Vec<ListSort>,
    cache: Mutex<FilterCache>,
    /// Unique id of this opened list instance (used by the GUI to apply saved
    /// settings once per open without overwriting live edits).
    instance_id: u64,
    /// Original list columns captured before the first [`Self::apply_settings`],
    /// so hidden/reordered columns can always be restored.
    base_columns: Option<Vec<super::ListColumn>>,
    /// Revision of the display geometry (visible columns/order). Incremented
    /// whenever the column layout changes so the GUI can cache column widths.
    layout_rev: u64,
    /// Revision of the row data rebuilt by `refresh`/mutating operations. The
    /// GUI rendering path trusts this revision instead of re-hashing every
    /// row on each frame; `filtered_indices()` keeps the full content check.
    row_rev: u64,
}

impl ListForm {
    pub fn open(db: &Db, object_name: &str) -> Result<ListForm, FormError> {
        let obj = db
            .config
            .object(object_name)
            .ok_or_else(|| FormError::Db(DbError::ObjectNotFound(object_name.to_string())))?;
        if !matches!(obj.kind, ObjectKind::Catalog | ObjectKind::Document) {
            return Err(FormError::BadField(object_name.to_string()));
        }
        db.check_right(object_name, Right::Read)?;
        // Configured list form first; a generated default form otherwise.
        let mut model = default_forms::list_form_with_resolver(obj, |guid| {
            db.config.resolve_form_type_guid(guid).map(str::to_string)
        });
        let _ = db.apply_form_extensions(&mut model);
        let mut form = ListForm {
            object: model.object.clone(),
            object_kind: model.object_kind.clone(),
            model,
            rows: Vec::new(),
            selected: None,
            filter: String::new(),
            filters: Vec::new(),
            search: String::new(),
            sort: None,
            sorts: Vec::new(),
            cache: Mutex::new(FilterCache::default()),
            instance_id: next_list_instance(),
            base_columns: None,
            layout_rev: 0,
            row_rev: 0,
        };
        form.run_initial_events(db)?;
        form.refresh(db);
        Ok(form)
    }

    /// Revision of the list's column layout (bumped by settings changes).
    pub fn layout_revision(&self) -> u64 {
        self.layout_rev
    }

    /// Revision of the list's row data (bumped by `refresh`).
    pub fn data_revision(&self) -> u64 {
        self.row_rev
    }

    /// Marks the cached column layout as stale (e.g. after the model was
    /// replaced).
    pub fn invalidate_layout(&mut self) {
        self.layout_rev = self.layout_rev.wrapping_add(1);
    }

    /// Unique identifier of this opened list instance.
    pub fn instance_id(&self) -> u64 {
        self.instance_id
    }

    /// Current view settings of the list (filters, sorts, hidden/reordered
    /// columns, search).
    pub fn settings(&self) -> ListSettings {
        let base = self
            .base_columns
            .clone()
            .unwrap_or_else(|| self.model.list_columns());
        let current: Vec<super::ListColumn> = if self.model.list_columns.is_empty() {
            base.clone()
        } else {
            self.model.list_columns.clone()
        };
        let base_order: Vec<String> = base.iter().map(|c| c.key.to_lowercase()).collect();
        let current_order: Vec<String> = current.iter().map(|c| c.key.to_lowercase()).collect();
        let column_order = if base.is_empty() || base_order == current_order {
            Vec::new()
        } else {
            current.iter().map(|c| c.key.clone()).collect()
        };
        let mut hidden_columns = Vec::new();
        for col in &base {
            if !col.visible {
                continue;
            }
            if let Some(cur) = current
                .iter()
                .find(|c| names_eq_ci(&c.key, &col.key))
            {
                if !cur.visible {
                    hidden_columns.push(col.key.clone());
                }
            }
        }
        ListSettings {
            filters: self.filters.clone(),
            sorts: self.sort_keys(),
            hidden_columns,
            column_order,
            search: self.search.clone(),
            quick_filter: self.filter.clone(),
        }
    }

    /// Replace the current view settings with `settings` (live: filters,
    /// sorts, search, column visibility and column order are updated and the
    /// filter cache is invalidated on the next access because its key includes
    /// filters/sorts/search/display columns).
    pub fn apply_settings(&mut self, settings: &ListSettings) {
        self.filters = settings.filters.clone();
        self.set_sorts(settings.sorts.clone());
        self.search = settings.search.clone();
        self.filter = settings.quick_filter.clone();
        self.layout_rev = self.layout_rev.wrapping_add(1);

        let base = self
            .base_columns
            .clone()
            .unwrap_or_else(|| self.model.list_columns());
        if base.is_empty() {
            self.base_columns = Some(Vec::new());
            return;
        }
        let mut ordered: Vec<super::ListColumn> = Vec::with_capacity(base.len());
        let mut used = vec![false; base.len()];
        for name in &settings.column_order {
            for (idx, col) in base.iter().enumerate() {
                if !used[idx] && column_matches_name(col, name) {
                    used[idx] = true;
                    ordered.push(col.clone());
                    break;
                }
            }
        }
        for (idx, col) in base.iter().enumerate() {
            if !used[idx] {
                ordered.push(col.clone());
            }
        }
        for col in &mut ordered {
            let hidden = settings
                .hidden_columns
                .iter()
                .any(|name| column_matches_name(col, name));
            col.visible = col.visible && !hidden;
        }
        self.base_columns = Some(base);
        self.model.list_columns = ordered;
    }

    /// Restore the default view (no filters, no sorts, all columns visible in
    /// layout order, empty search).
    pub fn reset_settings(&mut self) {
        self.apply_settings(&ListSettings::default());
    }

    pub fn remove_filter(&mut self, index: usize) -> Option<ListFilter> {
        if index < self.filters.len() {
            Some(self.filters.remove(index))
        } else {
            None
        }
    }

    /// All list columns including hidden ones, in current display order.
    pub fn all_columns(&self) -> Vec<super::ListColumn> {
        if !self.model.list_columns.is_empty() {
            return self.model.list_columns.clone();
        }
        self.model.list_columns()
    }

    /// Value of `field` in row `row_index` (same lookup as filters/search).
    pub fn field_value(&self, row_index: usize, field: &str) -> Option<Value> {
        let row = self.rows.get(row_index)?;
        column_value_lower(row, &field.to_lowercase())
    }

    /// Conditional appearance of a whole row: matches rules selecting the
    /// list/table element (`Список`, dynamic-list attribute, form-wide rules).
    pub fn row_appearance(&self, row_index: usize) -> super::managed::AppearanceFormat {
        let Some(row) = self.rows.get(row_index) else {
            return super::managed::AppearanceFormat::default();
        };
        let names = list_row_names(&self.model);
        self.model.appearance_format_for_names(&names, &row.values)
    }

    /// Conditional appearance of one cell: matches rules selecting the column
    /// (key/name/title/data path), its table/list element or form-wide rules.
    pub fn cell_appearance(
        &self,
        row_index: usize,
        column: &super::ListColumn,
    ) -> super::managed::AppearanceFormat {
        let Some(row) = self.rows.get(row_index) else {
            return super::managed::AppearanceFormat::default();
        };
        let names = list_cell_names(&self.model, column);
        self.model.appearance_format_for_names(&names, &row.values)
    }

    /// Whether a row is hidden by conditional appearance (`Видимость` /
    /// `Отображать = Ложь`).
    pub fn row_visible(&self, row_index: usize) -> bool {
        let Some(row) = self.rows.get(row_index) else {
            return false;
        };
        let names = list_row_names(&self.model);
        let format = self.model.appearance_format_for_names(&names, &row.values);
        !appearance_format_hidden(&format)
    }

    /// Whether a cell is visible under conditional appearance.
    pub fn cell_visible(&self, row_index: usize, column: &super::ListColumn) -> bool {
        !appearance_format_hidden(&self.cell_appearance(row_index, column))
    }

    /// Cell text after `Текст` conditional appearance (literal or bound field).
    pub fn cell_display_text(&self, row_index: usize, column: &super::ListColumn) -> String {
        let Some(row) = self.rows.get(row_index) else {
            return String::new();
        };
        let original = list_row_cell_text(row, column);
        let format = self.cell_appearance(row_index, column);
        appearance_format_display_text(&format, &row.values, &original)
    }

    /// Visibility of a named form element for the values of row `row_index`
    /// (element visibility + conditional appearance).
    pub fn element_visible(&self, element: &str, row_index: usize) -> bool {
        let Some(row) = self.rows.get(row_index) else {
            return false;
        };
        self.model.element_visible(element, &row.values)
    }

    fn module_input(&self) -> FormEventInput {
        let (document, catalog) = match self.object_kind {
            ObjectKind::Document => (
                Some(DocumentObject {
                    number: String::new(),
                    date: String::new(),
                    posted: false,
                    written: false,
                    marked: false,
                    attrs: RowMap::new(),
                    tabular: RowMap::new(),
                }),
                None,
            ),
            ObjectKind::Catalog => (
                None,
                Some(CatalogItem {
                    code: String::new(),
                    description: String::new(),
                    attrs: RowMap::new(),
                    marked: false,
                    tabular: RowMap::new(),
                }),
            ),
            _ => (None, None),
        };
        FormEventInput {
            object_kind: self.object_kind.clone(),
            object_name: self.object.clone(),
            document,
            catalog,
            variables: BTreeMap::new(),
        }
    }

    fn run_initial_events(&mut self, db: &Db) -> Result<(), FormError> {
        if self.model.module.trim().is_empty() || self.model.events.is_empty() {
            return Ok(());
        }
        for event in [FormEvent::CreateAtServer, FormEvent::OnOpen] {
            if self.model.event_handler(event).is_none() {
                continue;
            }
            let input = self.module_input();
            let outcome = Interp::run_form_event(db, input, &self.model.module, event)
                .map_err(|e| FormError::Module(e.to_string()))?;
            if outcome.cancel {
                return Err(FormError::Cancelled(event.handler_name().to_string()));
            }
        }
        Ok(())
    }

    /// Run a list form command: a module command handler first, then the
    /// built-in list actions (`refresh`, `post`, `delete`, `close`).
    pub fn apply_command(&mut self, action: &str, db: &mut Db) -> Result<(), FormError> {
        if let Some(procedure) = self.model.command_handler(action).map(str::to_string) {
            let input = self.module_input();
            let outcome = Interp::run_form_procedure(db, input, &self.model.module, &procedure)
                .map_err(|e| FormError::Module(e.to_string()))?;
            if outcome.cancel {
                return Err(FormError::Cancelled(procedure));
            }
            self.refresh(db);
            return Ok(());
        }
        match action.trim().to_lowercase().as_str() {
            "refresh" | "обновить" => {
                self.refresh(db);
                Ok(())
            }
            "post" | "провести" => self.post_selected(db),
            "delete" | "удалить" => self.delete_selected(db),
            "close" | "закрыть" => Ok(()),
            _ => {
                if let Some(cmd) = self.model.command(action) {
                    let cmd_action = cmd.action.clone();
                    if !names_eq_ci(&cmd_action, action) {
                        return self.apply_command(&cmd_action, db);
                    }
                }
                Err(FormError::BadField(action.to_string()))
            }
        }
    }

    pub fn refresh(&mut self, db: &Db) {
        self.rows.clear();
        self.row_rev = self.row_rev.wrapping_add(1);
        match self.object_kind {
            ObjectKind::Catalog => {
                let items = db.catalog_items(&self.object);
                self.rows.reserve(items.len());
                for item in items {
                    let mut values: BTreeMap<String, Value> = item.attrs.to_btree_map();
                    values.insert("Код".into(), Value::String(item.code.clone()));
                    values.insert(
                        "Наименование".into(),
                        Value::String(item.description.clone()),
                    );
                    values.insert("ПометкаУдаления".into(), Value::Bool(item.marked));
                    self.rows.push(ListRow {
                        key: item.code.clone(),
                        date: String::new(),
                        posted: false,
                        description: item.description.clone(),
                        marked: item.marked,
                        values,
                    });
                }
            }
            ObjectKind::Document => {
                let docs = db.documents(&self.object);
                self.rows.reserve(docs.len());
                for doc in docs {
                    let description = doc
                        .attrs
                        .get("Комментарий")
                        .map(|v| v.to_1c_string())
                        .unwrap_or_default();
                    let mut values: BTreeMap<String, Value> = doc.attrs.to_btree_map();
                    values.insert("Номер".into(), Value::String(doc.number.clone()));
                    values.insert("Дата".into(), Value::Date(doc.date.clone()));
                    values.insert("Проведен".into(), Value::Bool(doc.posted));
                    values.insert("ПометкаУдаления".into(), Value::Bool(doc.marked));
                    values.insert("Комментарий".into(), Value::String(description.clone()));
                    self.rows.push(ListRow {
                        key: doc.number.clone(),
                        date: doc.date.clone(),
                        posted: doc.posted,
                        description,
                        marked: doc.marked,
                        values,
                    });
                }
            }
            _ => {}
        }
        if let Some(idx) = self.selected {
            if idx >= self.rows.len() {
                self.selected = None;
            }
        }
    }

    /// Add a structured filter (Eq / NotEq / Contains). Filters are ANDed.
    pub fn add_filter(&mut self, field: &str, value: Value, cmp: CompareOp) {
        self.filters.push(ListFilter {
            field: field.to_string(),
            value,
            cmp,
        });
    }

    pub fn clear_filters(&mut self) {
        self.filters.clear();
    }

    pub fn filters(&self) -> &[ListFilter] {
        &self.filters
    }

    /// Sort by a column; `ascending = false` for descending order. Replaces
    /// any previous (including multi-column) sort.
    pub fn set_sort(&mut self, field: &str, ascending: bool) {
        self.sort = Some(ListSort {
            field: field.to_string(),
            ascending,
        });
        self.sorts.clear();
    }

    pub fn clear_sort(&mut self) {
        self.sort = None;
        self.sorts.clear();
    }

    /// Effective sort keys: primary `sort` first, then additional `sorts`
    /// (duplicate fields are ignored).
    pub fn sort_keys(&self) -> Vec<ListSort> {
        let mut keys: Vec<ListSort> = Vec::new();
        if let Some(primary) = &self.sort {
            keys.push(primary.clone());
        }
        for extra in &self.sorts {
            if !keys
                .iter()
                .any(|k| k.field.eq_ignore_ascii_case(&extra.field))
            {
                keys.push(extra.clone());
            }
        }
        keys
    }

    /// Replace the whole sort key list (first becomes primary `sort`, the
    /// rest are additional keys). Empty clears sorting.
    pub fn set_sorts(&mut self, keys: Vec<ListSort>) {
        let mut iter = keys.into_iter();
        self.sort = iter.next();
        self.sorts = iter.collect();
    }

    /// Add a sort key: without a primary sort it becomes the primary one,
    /// otherwise it is added as an additional key (or replaces the existing
    /// key for the same field).
    pub fn add_sort(&mut self, field: &str, ascending: bool) {
        let key = ListSort {
            field: field.to_string(),
            ascending,
        };
        if let Some(primary) = self.sort.as_mut() {
            if primary.field.eq_ignore_ascii_case(field) {
                primary.ascending = ascending;
                return;
            }
            if let Some(existing) = self
                .sorts
                .iter_mut()
                .find(|k| k.field.eq_ignore_ascii_case(field))
            {
                *existing = key;
            } else {
                self.sorts.push(key);
            }
        } else {
            self.sort = Some(key);
            self.sorts.clear();
        }
    }

    /// Remove one sort key by field name.
    pub fn remove_sort(&mut self, field: &str) {
        if self
            .sort
            .as_ref()
            .map(|s| s.field.eq_ignore_ascii_case(field))
            .unwrap_or(false)
        {
            if self.sorts.is_empty() {
                self.sort = None;
            } else {
                let next = self.sorts.remove(0);
                self.sort = Some(next);
            }
        }
        self.sorts
            .retain(|s| !s.field.eq_ignore_ascii_case(field));
    }

    /// GUI header click: cycle a column through ascending -> descending ->
    /// none. Clicking another column starts ascending on it (as primary).
    /// Returns the new sort state for that column: `Some(true)` ascending,
    /// `Some(false)` descending, `None` unsorted.
    pub fn toggle_sort(&mut self, field: &str) -> Option<bool> {
        let current = self
            .sort
            .as_ref()
            .filter(|s| s.field.eq_ignore_ascii_case(field));
        match current {
            Some(s) if s.ascending => {
                self.set_sort(field, false);
                Some(false)
            }
            Some(_) => {
                self.clear_sort();
                None
            }
            None => {
                self.set_sort(field, true);
                Some(true)
            }
        }
    }

    /// Multi-column sort click (Ctrl/Shift+click on a header): cycle `field`
    /// through ascending -> descending -> unsorted without dropping the other
    /// sort keys. Returns the new direction for `field` (`None` = removed).
    pub fn toggle_sort_multi(&mut self, field: &str) -> Option<bool> {
        let mut keys = self.sort_keys();
        match keys
            .iter()
            .position(|s| s.field.eq_ignore_ascii_case(field))
        {
            None => {
                keys.push(ListSort {
                    field: field.to_string(),
                    ascending: true,
                });
                self.set_sorts(keys);
                Some(true)
            }
            Some(idx) if keys[idx].ascending => {
                keys[idx].ascending = false;
                self.set_sorts(keys);
                Some(false)
            }
            Some(idx) => {
                keys.remove(idx);
                self.set_sorts(keys);
                None
            }
        }
    }

    /// Sort direction of a column in the current sort list (`None` when not
    /// sorted by it).
    pub fn sort_direction(&self, field: &str) -> Option<bool> {
        if let Some(primary) = &self.sort {
            if primary.field.eq_ignore_ascii_case(field) {
                return Some(primary.ascending);
            }
        }
        self.sorts
            .iter()
            .find(|s| s.field.eq_ignore_ascii_case(field))
            .map(|s| s.ascending)
    }

    /// Display columns of the list table (visible columns from the form
    /// model, falling back to the standard identity columns).
    pub fn columns(&self) -> Vec<super::ListColumn> {
        self.model.visible_list_columns()
    }

    /// Global search text; matched case-insensitively against every displayed
    /// column of the list form.
    pub fn set_search(&mut self, text: &str) {
        self.search = text.to_string();
    }

    fn lock_cache(&self) -> MutexGuard<'_, FilterCache> {
        self.cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether the view is the identity view: every row in original order.
    fn is_identity_view(&self) -> bool {
        self.filter.trim().is_empty()
            && self.filters.is_empty()
            && self.search.trim().is_empty()
            && self.sort.is_none()
            && self.sorts.is_empty()
    }

    fn columns_fingerprint(&self) -> u64 {
        let mut hash = HASH_SEED;
        for column in self.display_columns() {
            hash_bytes(&mut hash, column.as_bytes());
        }
        hash
    }

    fn rows_fingerprint(&self, fields: &[String]) -> u64 {
        let mut hash = HASH_SEED;
        hash_u64(&mut hash, self.rows.len() as u64);
        for row in &self.rows {
            hash_bytes(&mut hash, row.key.as_bytes());
            hash_bytes(&mut hash, row.date.as_bytes());
            hash_bytes(&mut hash, row.description.as_bytes());
            hash_u64(&mut hash, row.posted as u64);
            hash_u64(&mut hash, row.marked as u64);
            // Hash only the attribute values the current view depends on
            // (filters, sort keys, searched display columns). The previous
            // full-map hash scanned every attribute of every row on each
            // call, which is expensive for 30k-100k row lists with an active
            // search/filter even when the cached result is reused.
            for field in fields {
                if let Some(value) = row.values.get(field) {
                    hash_bytes(&mut hash, field.as_bytes());
                    hash_value(&mut hash, value);
                } else if let Some((name, value)) = row
                    .values
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(field))
                {
                    hash_bytes(&mut hash, name.as_bytes());
                    hash_value(&mut hash, value);
                } else {
                    hash_u64(&mut hash, 0x9E37_79B9_7F4A_7C15);
                }
            }
        }
        hash
    }

    /// Attribute names that influence the filtered/sorted view: every filter
    /// field, every sort key and (for a non-empty search) the displayed
    /// columns. Kept in original spelling with case-insensitive de-duplication
    /// so `BTreeMap::get` hits the common exact-name case.
    fn relevant_value_fields(&self) -> Vec<String> {
        let mut fields: Vec<String> = Vec::new();
        let mut push = |name: &str| {
            let name = name.trim();
            if name.is_empty() {
                return;
            }
            if !fields.iter().any(|f| f.eq_ignore_ascii_case(name)) {
                fields.push(name.to_string());
            }
        };
        for filter in &self.filters {
            push(&filter.field);
        }
        for sort in self.sort_keys() {
            push(&sort.field);
        }
        if !self.search.trim().is_empty() {
            for column in self.display_columns() {
                push(&column);
            }
        }
        fields
    }

    /// Row indices in display order: filters first, then search, then sort.
    /// Indices point into [`ListForm::rows`], so selection by index/key is
    /// stable regardless of the current view.
    ///
    /// The result is cached: repeated calls with unchanged inputs (including
    /// direct mutations of `search`, `filter`, `filters`, `sort`, `rows` or
    /// `model.elements`) reuse the cached index vector.
    pub fn filtered_rows(&self) -> Vec<usize> {
        (*self.filtered_indices()).clone()
    }

    /// Shared row indices in display order (same result as [`Self::filtered_rows`])
    /// without cloning the index vector on every call; intended for per-frame
    /// UI rendering.
    pub fn filtered_indices(&self) -> Arc<Vec<usize>> {
        let identity = self.is_identity_view();
        let rows_len = self.rows.len();
        // Non-identity views cache their result behind input + relevant row
        // content fingerprints; compute those once per call (not once in the
        // fast path and again for the key).
        let (rows_hash, columns_hash) = if identity {
            (0u64, 0u64)
        } else {
            let fields = self.relevant_value_fields();
            let rows_hash = self.rows_fingerprint(&fields);
            let columns_hash = if self.search.trim().is_empty() {
                0
            } else {
                self.columns_fingerprint()
            };
            (rows_hash, columns_hash)
        };

        // Fast path: parameters match the cached entry and row content is
        // unchanged (or irrelevant for the identity view).
        {
            let cache = self.lock_cache();
            if let Some(key) = &cache.key {
                if key.rows_len == rows_len
                    && key.search == self.search
                    && key.filter == self.filter
                    && key.filters == self.filters
                    && key.sort == self.sort
                    && key.sorts == self.sorts
                {
                    if identity {
                        return Arc::clone(&cache.indices);
                    }
                    if key.rows_hash == rows_hash && key.columns_hash == columns_hash {
                        return Arc::clone(&cache.indices);
                    }
                }
            }
        }

        let key = FilterKey {
            search: self.search.clone(),
            filter: self.filter.clone(),
            filters: self.filters.clone(),
            sort: self.sort.clone(),
            sorts: self.sorts.clone(),
            rows_len,
            rows_rev: self.row_rev,
            columns_rev: self.layout_rev,
            rows_hash,
            columns_hash,
        };
        let indices = Arc::new(if identity {
            (0..rows_len).collect::<Vec<usize>>()
        } else {
            self.compute_filtered_indices()
        });
        let mut cache = self.lock_cache();
        cache.key = Some(key);
        cache.indices = Arc::clone(&indices);
        indices
    }

    /// Fast rendering path used by the GUI each frame: like
    /// [`Self::filtered_indices`] but reuses the cached result whenever the
    /// visible inputs (search/filters/sort, row count, data revision, column
    /// layout revision) are unchanged, without re-hashing every row's content.
    /// Any data change goes through `refresh` which bumps `row_rev`; direct
    /// external mutations in tests keep using `filtered_indices()` with its
    /// full content fingerprint.
    pub fn filtered_indices_view(&self) -> Arc<Vec<usize>> {
        let identity = self.is_identity_view();
        let rows_len = self.rows.len();
        {
            let cache = self.lock_cache();
            if let Some(key) = &cache.key {
                if key.rows_len == rows_len
                    && key.rows_rev == self.row_rev
                    && key.columns_rev == self.layout_rev
                    && key.search == self.search
                    && key.filter == self.filter
                    && key.filters == self.filters
                    && key.sort == self.sort
                    && key.sorts == self.sorts
                {
                    return Arc::clone(&cache.indices);
                }
            }
        }
        let rows_hash = if identity {
            0
        } else {
            let fields = self.relevant_value_fields();
            self.rows_fingerprint(&fields)
        };
        let columns_hash = if identity || self.search.trim().is_empty() {
            0
        } else {
            self.columns_fingerprint()
        };
        let key = FilterKey {
            search: self.search.clone(),
            filter: self.filter.clone(),
            filters: self.filters.clone(),
            sort: self.sort.clone(),
            sorts: self.sorts.clone(),
            rows_len,
            rows_rev: self.row_rev,
            columns_rev: self.layout_rev,
            rows_hash,
            columns_hash,
        };
        let indices = Arc::new(if identity {
            (0..rows_len).collect::<Vec<usize>>()
        } else {
            self.compute_filtered_indices()
        });
        let mut cache = self.lock_cache();
        cache.key = Some(key);
        cache.indices = Arc::clone(&indices);
        indices
    }

    fn compute_filtered_indices(&self) -> Vec<usize> {
        let quick = self.filter.trim().to_lowercase();
        let needle = self.search.trim().to_lowercase();
        let columns: Vec<String> = if needle.is_empty() {
            Vec::new()
        } else {
            self.display_columns()
                .iter()
                .map(|column| column.to_lowercase())
                .collect()
        };
        let filters: Vec<PreparedFilter<'_>> = self
            .filters
            .iter()
            .map(|filter| PreparedFilter {
                field_lower: filter.field.to_lowercase(),
                value: &filter.value,
                value_lower: filter.value.to_1c_string().to_lowercase(),
                cmp: filter.cmp,
            })
            .collect();
        let mut indices: Vec<usize> = Vec::with_capacity(self.rows.len());
        for (i, row) in self.rows.iter().enumerate() {
            if row_matches_prepared(row, &quick, &filters, &needle, &columns) {
                indices.push(i);
            }
        }
        let sort_keys = self.sort_keys();
        if !sort_keys.is_empty() {
            // Resolve each sort column once per row instead of recomputing it
            // inside every comparison. `sort_by` is stable: equal keys keep
            // their original order. Multiple keys are compared in order until
            // a difference is found.
            let fields: Vec<String> = sort_keys
                .iter()
                .map(|s| s.field.to_lowercase())
                .collect();
            let keys: Vec<Vec<Option<Value>>> = self
                .rows
                .iter()
                .map(|row| {
                    fields
                        .iter()
                        .map(|field| column_value_lower(row, field))
                        .collect()
                })
                .collect();
            indices.sort_by(|&a, &b| {
                for (i, sort) in sort_keys.iter().enumerate() {
                    let ord = compare_options(
                        keys[a][i].as_ref(),
                        keys[b][i].as_ref(),
                    );
                    if ord != Ordering::Equal {
                        return if sort.ascending { ord } else { ord.reverse() };
                    }
                }
                Ordering::Equal
            });
        }
        indices
    }

    /// Rows in display order (after filters, search and sort).
    pub fn visible_rows(&self) -> Vec<&ListRow> {
        self.filtered_indices()
            .iter()
            .map(|&i| &self.rows[i])
            .collect()
    }

    /// Column data keys of the list table (from the form model's visible
    /// layout columns), or the standard identity columns when the model has
    /// no table.
    fn display_columns(&self) -> Vec<String> {
        let mut columns: Vec<String> = Vec::new();
        for column in self.model.visible_list_columns() {
            let key = column.key;
            if !key.is_empty()
                && !columns.iter().any(|c| c.eq_ignore_ascii_case(&key))
            {
                columns.push(key);
            }
        }
        if columns.is_empty() {
            columns = ["Код", "Наименование", "Дата", "Номер", "Проведен", "Комментарий"]
                .iter()
                .map(|s| s.to_string())
                .collect();
        }
        columns
    }

    pub fn select(&mut self, idx: usize) {
        self.selected = if idx < self.rows.len() {
            Some(idx)
        } else {
            None
        };
    }

    /// Select a row by its original key (code/number), independent of the
    /// current filter/search/sort view.
    pub fn select_by_key(&mut self, key: &str) -> bool {
        match self.rows.iter().position(|r| r.key == key) {
            Some(idx) => {
                self.selected = Some(idx);
                true
            }
            None => {
                self.selected = None;
                false
            }
        }
    }

    pub fn selected_row(&self) -> Option<&ListRow> {
        self.selected.and_then(|idx| self.rows.get(idx))
    }

    pub fn selected_key(&self) -> Option<&str> {
        self.selected_row().map(|r| r.key.as_str())
    }

    pub fn create(&mut self, db: &Db) -> Result<ItemForm, FormError> {
        match self.object_kind {
            ObjectKind::Catalog => ItemForm::new_catalog(db, &self.object),
            ObjectKind::Document => ItemForm::new_document(db, &self.object),
            _ => Err(FormError::BadField(self.object.clone())),
        }
    }

    pub fn open_selected(&mut self, db: &Db) -> Result<ItemForm, FormError> {
        let idx = self.selected.ok_or(FormError::NoRecord)?;
        let key = self
            .rows
            .get(idx)
            .ok_or(FormError::NoRecord)?
            .key
            .clone();
        match self.object_kind {
            ObjectKind::Catalog => ItemForm::open_catalog(db, &self.object, &key),
            ObjectKind::Document => ItemForm::open_document(db, &self.object, &key),
            _ => Err(FormError::BadField(self.object.clone())),
        }
    }

    pub fn post_selected(&mut self, db: &mut Db) -> Result<(), FormError> {
        let idx = self.selected.ok_or(FormError::NoRecord)?;
        if self.object_kind != ObjectKind::Document {
            return Err(FormError::BadField(self.object.clone()));
        }
        let key = self
            .rows
            .get(idx)
            .ok_or(FormError::NoRecord)?
            .key
            .clone();
        db.post_document(&self.object, &key)?;
        self.refresh(db);
        Ok(())
    }

    /// Catalogs: physically delete the item. Documents: modeled as marking the
    /// document deleted (`marked = true`), as 1C normally marks rather than
    /// physically removes documents.
    pub fn delete_selected(&mut self, db: &mut Db) -> Result<(), FormError> {
        let idx = self.selected.ok_or(FormError::NoRecord)?;
        let key = self
            .rows
            .get(idx)
            .ok_or(FormError::NoRecord)?
            .key
            .clone();
        match self.object_kind {
            ObjectKind::Catalog => {
                db.delete_catalog_item(&self.object, &key)?;
            }
            ObjectKind::Document => {
                db.check_right(&self.object, Right::Delete)?;
                let doc = db
                    .document_mut(&self.object, &key)
                    .ok_or(FormError::NoRecord)?;
                doc.marked = true;
            }
            _ => return Err(FormError::BadField(self.object.clone())),
        }
        self.selected = None;
        self.refresh(db);
        Ok(())
    }
}

/// Read-only list form of an accumulation or information register, bound to
/// [`Db`].
///
/// Rows are the register movements (accumulation register) or records
/// (information register) stored in the database. The form reuses the
/// [`ListForm`] filter/search/sort/selection machinery; it exposes no write,
/// post or delete actions.
#[derive(Debug, Clone)]
pub struct RegisterListForm {
    pub list: ListForm,
}

impl RegisterListForm {
    /// Open the register list form. Returns
    /// [`DbError::ObjectNotFound`](crate::core::DbError::ObjectNotFound) for an
    /// unknown object and [`DbError::NotARegister`](crate::core::DbError::NotARegister)
    /// when the object is not an accumulation or information register.
    pub fn open(db: &Db, register_name: &str) -> Result<RegisterListForm, FormError> {
        let obj = db
            .config
            .object(register_name)
            .ok_or_else(|| FormError::Db(DbError::ObjectNotFound(register_name.to_string())))?;
        if !matches!(
            obj.kind,
            ObjectKind::AccumulationRegister | ObjectKind::InformationRegister
        ) {
            return Err(FormError::Db(DbError::NotARegister(
                register_name.to_string(),
            )));
        }
        db.check_right(register_name, Right::Read)?;
        let mut model = default_forms::register_list_form_with_resolver(obj, |guid| {
            db.config.resolve_form_type_guid(guid).map(str::to_string)
        });
        let _ = db.apply_form_extensions(&mut model);
        let mut form = RegisterListForm {
            list: ListForm {
                object: model.object.clone(),
                object_kind: model.object_kind.clone(),
                model,
                rows: Vec::new(),
                selected: None,
                filter: String::new(),
                filters: Vec::new(),
                search: String::new(),
                sort: None,
                sorts: Vec::new(),
                cache: Mutex::new(FilterCache::default()),
                instance_id: next_list_instance(),
                base_columns: None,
                layout_rev: 0,
                row_rev: 0,
            },
        };
        form.refresh(db);
        Ok(form)
    }

    pub fn instance_id(&self) -> u64 {
        self.list.instance_id()
    }

    pub fn settings(&self) -> ListSettings {
        self.list.settings()
    }

    pub fn apply_settings(&mut self, settings: &ListSettings) {
        self.list.apply_settings(settings);
    }

    pub fn reset_settings(&mut self) {
        self.list.reset_settings();
    }

    pub fn all_columns(&self) -> Vec<super::ListColumn> {
        self.list.all_columns()
    }

    pub fn remove_filter(&mut self, index: usize) -> Option<ListFilter> {
        self.list.remove_filter(index)
    }

    pub fn field_value(&self, row_index: usize, field: &str) -> Option<Value> {
        self.list.field_value(row_index, field)
    }

    /// Conditional appearance of a register row (table/list targets).
    pub fn row_appearance(
        &self,
        row_index: usize,
    ) -> super::managed::AppearanceFormat {
        self.list.row_appearance(row_index)
    }

    /// Conditional appearance of a register cell (column/table targets).
    pub fn cell_appearance(
        &self,
        row_index: usize,
        column: &super::ListColumn,
    ) -> super::managed::AppearanceFormat {
        self.list.cell_appearance(row_index, column)
    }

    pub fn row_visible(&self, row_index: usize) -> bool {
        self.list.row_visible(row_index)
    }

    pub fn cell_visible(&self, row_index: usize, column: &super::ListColumn) -> bool {
        self.list.cell_visible(row_index, column)
    }

    pub fn cell_display_text(&self, row_index: usize, column: &super::ListColumn) -> String {
        self.list.cell_display_text(row_index, column)
    }

    pub fn element_visible(&self, element: &str, row_index: usize) -> bool {
        self.list.element_visible(element, row_index)
    }

    pub fn title(&self) -> &str {
        &self.list.model.title
    }

    /// Rebuild rows from the current database contents.
    ///
    /// Accumulation register rows carry `Период` (the registrar document
    /// date), `Регистратор`, dimensions and resources. Information register
    /// rows carry `Период` only when the register is periodic, then dimensions
    /// and resources.
    pub fn refresh(&mut self, db: &Db) {
        self.list.rows.clear();
        self.list.row_rev = self.list.row_rev.wrapping_add(1);
        match self.list.object_kind {
            ObjectKind::AccumulationRegister => {
                let movements = db.register_movements(&self.list.object);
                self.list.rows.reserve(movements.len());
                for (idx, movement) in movements.iter().enumerate() {
                    let period = db
                        .document(&movement.registrar.object, &movement.registrar.key)
                        .map(|doc| doc.date.clone())
                        .unwrap_or_default();
                    let mut values = BTreeMap::new();
                    values.insert("Период".into(), Value::Date(period.clone()));
                    values.insert(
                        "Регистратор".into(),
                        Value::Ref(movement.registrar.clone()),
                    );
                    for (name, value) in &movement.dims {
                        values.insert(name.to_string(), value.clone());
                    }
                    for (name, value) in &movement.resources {
                        values.insert(name.to_string(), Value::Number(*value));
                    }
                    self.list.rows.push(ListRow {
                        key: format!("{}#{}", movement.registrar, idx),
                        date: period,
                        posted: true,
                        description: movement.registrar.to_string(),
                        marked: false,
                        values,
                    });
                }
            }
            ObjectKind::InformationRegister => {
                let periodic = db
                    .config
                    .object(&self.list.object)
                    .map(|obj| obj.periodic)
                    .unwrap_or(false);
                let records = db.information_records(&self.list.object);
                self.list.rows.reserve(records.len());
                for (idx, record) in records.iter().enumerate() {
                    let period = record.period.clone().unwrap_or_default();
                    let mut values = BTreeMap::new();
                    if periodic {
                        values.insert("Период".into(), Value::Date(period.clone()));
                    }
                    for (name, value) in &record.dims {
                        values.insert(name.to_string(), value.clone());
                    }
                    for (name, value) in &record.resources {
                        values.insert(name.to_string(), value.clone());
                    }
                    self.list.rows.push(ListRow {
                        key: format!("{}#{}", self.list.object, idx),
                        date: period,
                        posted: false,
                        description: String::new(),
                        marked: false,
                        values,
                    });
                }
            }
            _ => {}
        }
        if let Some(idx) = self.list.selected {
            if idx >= self.list.rows.len() {
                self.list.selected = None;
            }
        }
    }

    pub fn add_filter(&mut self, field: &str, value: Value, cmp: CompareOp) {
        self.list.add_filter(field, value, cmp);
    }

    pub fn clear_filters(&mut self) {
        self.list.clear_filters();
    }

    pub fn filters(&self) -> &[ListFilter] {
        self.list.filters()
    }

    pub fn set_sort(&mut self, field: &str, ascending: bool) {
        self.list.set_sort(field, ascending);
    }

    pub fn toggle_sort(&mut self, field: &str) -> Option<bool> {
        self.list.toggle_sort(field)
    }

    pub fn toggle_sort_multi(&mut self, field: &str) -> Option<bool> {
        self.list.toggle_sort_multi(field)
    }

    pub fn sort_direction(&self, field: &str) -> Option<bool> {
        self.list.sort_direction(field)
    }

    pub fn clear_sort(&mut self) {
        self.list.clear_sort();
    }

    pub fn set_sorts(&mut self, keys: Vec<ListSort>) {
        self.list.set_sorts(keys);
    }

    pub fn sort_keys(&self) -> Vec<ListSort> {
        self.list.sort_keys()
    }

    pub fn set_search(&mut self, text: &str) {
        self.list.set_search(text);
    }

    pub fn filtered_rows(&self) -> Vec<usize> {
        self.list.filtered_rows()
    }

    /// Shared cached row indices (see [`ListForm::filtered_indices`]).
    pub fn filtered_indices(&self) -> Arc<Vec<usize>> {
        self.list.filtered_indices()
    }

    /// Shared cached row indices for per-frame GUI rendering (see
    /// [`ListForm::filtered_indices_view`]).
    pub fn filtered_indices_view(&self) -> Arc<Vec<usize>> {
        self.list.filtered_indices_view()
    }

    pub fn visible_rows(&self) -> Vec<&ListRow> {
        self.list.visible_rows()
    }

    pub fn select(&mut self, idx: usize) {
        self.list.select(idx);
    }

    pub fn select_by_key(&mut self, key: &str) -> bool {
        self.list.select_by_key(key)
    }

    pub fn selected_row(&self) -> Option<&ListRow> {
        self.list.selected_row()
    }

    pub fn selected_key(&self) -> Option<&str> {
        self.list.selected_key()
    }
}

/// Row-level conditional-appearance candidate names: the list table element
/// and its data path, falling back to the conventional `Список`.
fn list_row_names(model: &FormModel) -> Vec<String> {
    let mut names = model.list_table_names();
    if names.is_empty() {
        names.push("Список".to_string());
    }
    names
}

/// Cell-level conditional-appearance candidate names: column key/name/title/
/// data path (with path tails) plus the list/table element names.
fn list_cell_names(model: &FormModel, column: &super::ListColumn) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut push = |name: &str| {
        let name = name.trim();
        if !name.is_empty() && !names.iter().any(|n| names_eq_ci(n, name)) {
            names.push(name.to_string());
        }
    };
    for name in [
        column.key.as_str(),
        column.name.as_str(),
        column.title.as_str(),
        column.data_path.as_str(),
    ] {
        push(name);
        if let Some((_, tail)) = name.split_once('.') {
            push(tail);
        }
    }
    for table in list_row_names(model) {
        push(&table);
    }
    names
}

fn appearance_format_hidden(format: &super::managed::AppearanceFormat) -> bool {
    format.visible == Some(false) || format.show == Some(false)
}

fn appearance_format_display_text(
    format: &super::managed::AppearanceFormat,
    values: &BTreeMap<String, Value>,
    original: &str,
) -> String {
    let mut out = if let Some(field) = format.text_field.as_deref() {
        if let Some(value) = super::managed::resolve_condition_value(values, field) {
            value.to_1c_string()
        } else if let Some(text) = format.text.as_deref() {
            text.to_string()
        } else {
            original.to_string()
        }
    } else if let Some(text) = format.text.as_deref() {
        text.to_string()
    } else {
        original.to_string()
    };
    if let Some(pattern) = format.format.as_deref() {
        if let Some(formatted) = apply_number_format_pattern(pattern, &out) {
            out = formatted;
        }
    }
    out
}

/// Applies a conditional-appearance `Формат` pattern to numeric text.
///
/// Supports 1C format strings (`ЧДЦ=2`, `ЧРГ=1`, ...) and the MXL pattern
/// descriptors/masks accepted by [`crate::meta::mxl::MxlNumberFormat`].
/// Returns `None` for non-numeric text or an unrecognised pattern so callers
/// keep the original text.
pub fn apply_number_format_pattern(pattern: &str, text: &str) -> Option<String> {
    let cleaned: String = text
        .trim()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '\u{a0}')
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    let value = cleaned.replace(',', ".").parse::<f64>().ok()?;
    if !value.is_finite() {
        return None;
    }
    let upper = pattern.to_uppercase();
    if upper.contains("ЧДЦ")
        || upper.contains("ЧРГ")
        || upper.contains("ЧЦ=")
        || upper.contains("ЧН=")
        || upper.contains("ЧО=")
        || upper.contains("ЧДН")
    {
        return apply_1c_format_string(pattern, &cleaned, value);
    }
    let parsed = crate::meta::mxl::MxlNumberFormat::parse(pattern);
    parsed.format_number(value)
}

fn apply_1c_format_string(pattern: &str, original: &str, value: f64) -> Option<String> {
    let mut fractional: Option<usize> = None;
    let mut grouping = false;
    let mut grouping_set = false;
    for part in pattern.split(';') {
        let Some((key, val)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim().to_uppercase();
        let val = val.trim();
        match key.as_str() {
            "ЧДЦ" => {
                let n = val.parse::<usize>().ok()?;
                fractional = Some(n.min(18));
            }
            "ЧРГ" => {
                grouping = matches!(
                    val.to_uppercase().as_str(),
                    "1" | "ДА" | "ИСТИНА" | "TRUE" | "YES"
                );
                grouping_set = true;
            }
            _ => {}
        }
    }
    if fractional.is_none() && !grouping_set {
        return None;
    }
    let digits = fractional.unwrap_or_else(|| {
        let normalized = original.replace(',', ".");
        normalized
            .split_once('.')
            .map(|(_, frac)| frac.trim_end_matches('0').len())
            .unwrap_or(0)
    });
    let abs = value.abs();
    let negative = value.is_sign_negative() && abs != 0.0;
    let raw = format!("{:.*}", digits, abs);
    let (int_part, frac_part) = match raw.split_once('.') {
        Some((i, f)) => (i.to_string(), Some(f.to_string())),
        None => (raw, None),
    };
    let int_text = if grouping {
        group_digits(&int_part)
    } else {
        int_part
    };
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    out.push_str(&int_text);
    if let (Some(frac), true) = (frac_part, digits > 0) {
        out.push(',');
        out.push_str(&frac);
    }
    Some(out)
}

fn group_digits(digits: &str) -> String {
    let mut out = String::new();
    let len = digits.len();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}

/// Cell text of a list row by column key, data path and layout name.
fn list_row_cell_text(row: &ListRow, column: &super::ListColumn) -> String {
    let text_of = |name: &str| {
        column_value_lower(row, &name.to_lowercase())
            .map(|v| v.to_1c_string())
            .unwrap_or_default()
    };
    let mut text = text_of(&column.key);
    if text.is_empty() && !column.data_path.eq_ignore_ascii_case(&column.key) {
        text = text_of(&column.data_path);
    }
    if text.is_empty() && !column.name.eq_ignore_ascii_case(&column.key) {
        text = text_of(&column.name);
    }
    text
}

/// Value of a list column by metadata name (case-insensitive), with the field
/// name already lowercased. Standard identity columns are always available;
/// other names come from the row's attribute map.
fn column_value_lower(row: &ListRow, lower: &str) -> Option<Value> {
    let standard = match lower {
        "код" | "code" | "key" | "номер" | "number" => Some(Value::String(row.key.clone())),
        "наименование" | "description" | "комментарий" | "comment" => {
            Some(Value::String(row.description.clone()))
        }
        "дата" | "date" => Some(Value::Date(row.date.clone())),
        "проведен" | "posted" => Some(Value::Bool(row.posted)),
        "пометкаудаления" | "deletionmark" | "marked" => Some(Value::Bool(row.marked)),
        _ => None,
    };
    standard.or_else(|| {
        row.values
            .iter()
            .find(|(name, _)| name.to_lowercase() == lower)
            .map(|(_, value)| value.clone())
    })
    .or_else(|| {
        // Layout paths can be nested (`Список.Контрагент.ИНН`): try the last
        // segment, then strip one leading segment at a time.
        lower
            .rsplit_once('.')
            .and_then(|(_, suffix)| column_value_lower(row, suffix))
    })
}

fn values_equal(a: &Value, b: &Value) -> bool {
    if is_empty_value(a) && is_empty_value(b) {
        return true;
    }
    if let Some((x, y)) = numeric_pair(a, b) {
        return (x - y).abs() < f64::EPSILON.max(1e-9 * x.abs().max(y.abs()));
    }
    if let Some((x, y)) = bool_pair(a, b) {
        return x == y;
    }
    if let Some((x, y)) = date_pair(a, b) {
        return x == y;
    }
    match (a, b) {
        (Value::Ref(x), Value::Ref(y)) => {
            names_eq_ci(&x.object, &y.object) && names_eq_ci(&x.key, &y.key)
        }
        (Value::Ref(x), Value::String(s)) | (Value::String(s), Value::Ref(x)) => {
            names_eq_ci(&x.key, s.trim())
        }
        _ => a.to_1c_string().to_lowercase() == b.to_1c_string().to_lowercase(),
    }
}

fn is_empty_value(v: &Value) -> bool {
    match v {
        Value::Undefined | Value::Null => true,
        Value::String(s) | Value::Date(s) => s.trim().is_empty(),
        Value::Ref(r) => r.key.trim().is_empty(),
        _ => false,
    }
}

fn parse_bool_text(s: &str) -> Option<bool> {
    match s.trim().to_lowercase().as_str() {
        "да" | "истина" | "true" | "1" | "yes" | "+" => Some(true),
        "нет" | "ложь" | "false" | "0" | "no" | "-" => Some(false),
        _ => None,
    }
}

fn numeric_pair(a: &Value, b: &Value) -> Option<(f64, f64)> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => Some((*x, *y)),
        (Value::Number(x), Value::String(s)) => parse_number(s).map(|y| (*x, y)),
        (Value::String(s), Value::Number(y)) => parse_number(s).map(|x| (x, *y)),
        _ => None,
    }
}

fn bool_pair(a: &Value, b: &Value) -> Option<(bool, bool)> {
    match (a, b) {
        (Value::Bool(x), Value::Bool(y)) => Some((*x, *y)),
        (Value::Bool(x), Value::String(s)) => parse_bool_text(s).map(|y| (*x, y)),
        (Value::String(s), Value::Bool(y)) => parse_bool_text(s).map(|x| (x, *y)),
        _ => None,
    }
}

/// Parsed date/time tuple `(year, month, day, hour, minute, second)`.
/// Accepts `DD.MM.YYYY [H:MM:SS]` and ISO `YYYY-MM-DD[ T]HH:MM[:SS]`.
fn parse_date_tuple(text: &str) -> Option<(u32, u32, u32, u32, u32, u32)> {
    let s = text.trim();
    if s.is_empty() {
        return None;
    }
    let (date_part, time_part) = if let Some((d, t)) = s.split_once(' ') {
        (d, t)
    } else if let Some((d, t)) = s.split_once('T') {
        (d, t)
    } else {
        (s, "")
    };
    let (day, month, year) = if date_part.contains('.') {
        let mut parts = date_part.split('.');
        let day = parts.next()?.parse::<u32>().ok()?;
        let month = parts.next()?.parse::<u32>().ok()?;
        let year = parts.next()?.parse::<u32>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        (day, month, year)
    } else if date_part.contains('-') {
        let mut parts = date_part.split('-');
        let year = parts.next()?.parse::<u32>().ok()?;
        let month = parts.next()?.parse::<u32>().ok()?;
        let day = parts.next()?.parse::<u32>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        (day, month, year)
    } else {
        return None;
    };
    if !(1..=31).contains(&day) || !(1..=12).contains(&month) || year == 0 {
        return None;
    }
    let (mut hour, mut minute, mut second) = (0u32, 0u32, 0u32);
    if !time_part.trim().is_empty() {
        let mut parts = time_part.trim().split(':');
        hour = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        minute = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        second = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        if hour > 23 || minute > 59 || second > 59 {
            return None;
        }
    }
    Some((year, month, day, hour, minute, second))
}

fn date_pair(
    a: &Value,
    b: &Value,
) -> Option<((u32, u32, u32, u32, u32, u32), (u32, u32, u32, u32, u32, u32))> {
    match (a, b) {
        (Value::Date(x), Value::Date(y)) => {
            let x = parse_date_tuple(x)?;
            let y = parse_date_tuple(y)?;
            Some((x, y))
        }
        (Value::Date(x), Value::String(y)) => {
            let x = parse_date_tuple(x)?;
            let y = parse_date_tuple(y)?;
            Some((x, y))
        }
        (Value::String(x), Value::Date(y)) => {
            let x = parse_date_tuple(x)?;
            let y = parse_date_tuple(y)?;
            Some((x, y))
        }
        _ => None,
    }
}

/// Ordering comparison of two non-empty values. Numbers and dates compare
/// numerically/chronologically, booleans false < true, strings and references
/// case-insensitively. Returns `None` when either side is empty or the values
/// are not comparable.
fn compare_filter_values(a: &Value, b: &Value) -> Option<Ordering> {
    if is_empty_value(a) || is_empty_value(b) {
        return None;
    }
    if let Some((x, y)) = numeric_pair(a, b) {
        return x.partial_cmp(&y);
    }
    if let Some((x, y)) = bool_pair(a, b) {
        return Some(x.cmp(&y));
    }
    if let Some((x, y)) = date_pair(a, b) {
        return Some(x.cmp(&y));
    }
    match (a, b) {
        (Value::Ref(x), Value::Ref(y)) => {
            let xo = x.object.to_lowercase();
            let yo = y.object.to_lowercase();
            Some(
                xo.cmp(&yo)
                    .then_with(|| x.key.to_lowercase().cmp(&y.key.to_lowercase())),
            )
        }
        (Value::Ref(x), Value::String(s)) => Some(x.key.to_lowercase().cmp(&s.to_lowercase())),
        (Value::String(s), Value::Ref(x)) => Some(s.to_lowercase().cmp(&x.key.to_lowercase())),
        _ => Some(
            a.to_1c_string()
                .to_lowercase()
                .cmp(&b.to_1c_string().to_lowercase()),
        ),
    }
}

/// A structured filter with its case-folded field/value prepared once per
/// filtering pass instead of once per row.
struct PreparedFilter<'a> {
    field_lower: String,
    value: &'a Value,
    value_lower: String,
    cmp: CompareOp,
}

fn filter_matches_prepared(row: &ListRow, filter: &PreparedFilter<'_>) -> bool {
    let Some(actual) = column_value_lower(row, &filter.field_lower) else {
        return false;
    };
    match filter.cmp {
        CompareOp::Eq => values_equal(&actual, filter.value),
        CompareOp::NotEq => !values_equal(&actual, filter.value),
        CompareOp::Contains => actual
            .to_1c_string()
            .to_lowercase()
            .contains(&filter.value_lower),
        CompareOp::StartsWith => actual
            .to_1c_string()
            .to_lowercase()
            .starts_with(&filter.value_lower),
        CompareOp::More => {
            compare_filter_values(&actual, filter.value) == Some(Ordering::Greater)
        }
        CompareOp::MoreEq => matches!(
            compare_filter_values(&actual, filter.value),
            Some(Ordering::Greater) | Some(Ordering::Equal)
        ),
        CompareOp::Less => compare_filter_values(&actual, filter.value) == Some(Ordering::Less),
        CompareOp::LessEq => matches!(
            compare_filter_values(&actual, filter.value),
            Some(Ordering::Less) | Some(Ordering::Equal)
        ),
    }
}

fn row_matches_prepared(
    row: &ListRow,
    quick: &str,
    filters: &[PreparedFilter<'_>],
    needle: &str,
    columns_lower: &[String],
) -> bool {
    // Legacy quick filter: substring across key/date/description.
    if !quick.is_empty()
        && !(row.key.to_lowercase().contains(quick)
            || row.date.to_lowercase().contains(quick)
            || row.description.to_lowercase().contains(quick))
    {
        return false;
    }
    if !filters.is_empty() && !filters.iter().all(|f| filter_matches_prepared(row, f)) {
        return false;
    }
    if needle.is_empty() {
        return true;
    }
    columns_lower.iter().any(|column| {
        column_value_lower(row, column)
            .map(|v| v.to_1c_string().to_lowercase().contains(needle))
            .unwrap_or(false)
    })
}

fn compare_options(a: Option<&Value>, b: Option<&Value>) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => compare_values(x, y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn hash_component_list(hash: &mut u64, elements: &[super::FormElement]) {
    for element in elements {
        hash_bytes(hash, element.name.as_bytes());
        hash_bytes(hash, element.title.as_bytes());
        hash_bytes(hash, element.data_path.as_bytes());
        hash_u64(hash, element.visible as u64);
        hash_u64(hash, element.children.len() as u64);
        hash_component_list(hash, &element.children);
    }
}

fn hash_comparison(hash: &mut u64, comparison: super::managed::Comparison) {
    use super::managed::Comparison::*;
    let code = match comparison {
        Eq => 1u64,
        Ne => 2,
        Lt => 3,
        Le => 4,
        Gt => 5,
        Ge => 6,
        Contains => 7,
        IsNull => 8,
        IsFilled => 9,
        IsNotFilled => 10,
        InList => 11,
        NotInList => 12,
    };
    hash_u64(hash, code);
}

fn hash_condition(hash: &mut u64, condition: &super::managed::AppearanceCondition) {
    hash_bytes(hash, condition.field.as_bytes());
    hash_comparison(hash, condition.comparison);
    hash_value(hash, &condition.value);
    match &condition.right_field {
        Some(field) => {
            hash_u64(hash, 1);
            hash_bytes(hash, field.as_bytes());
        }
        None => hash_u64(hash, 0),
    }
}

fn hash_filter(hash: &mut u64, filter: &super::managed::FilterExpr) {
    use super::managed::FilterExpr;
    match filter {
        FilterExpr::Condition(condition) => {
            hash_u64(hash, 1);
            hash_condition(hash, condition);
        }
        FilterExpr::And(items) => {
            hash_u64(hash, 2);
            hash_u64(hash, items.len() as u64);
            for item in items {
                hash_filter(hash, item);
            }
        }
        FilterExpr::Or(items) => {
            hash_u64(hash, 3);
            hash_u64(hash, items.len() as u64);
            for item in items {
                hash_filter(hash, item);
            }
        }
        FilterExpr::Not(item) => {
            hash_u64(hash, 4);
            hash_filter(hash, item);
        }
    }
}

fn hash_opt_str(hash: &mut u64, value: &Option<String>) {
    match value {
        Some(value) => {
            hash_u64(hash, 1);
            hash_bytes(hash, value.as_bytes());
        }
        None => hash_u64(hash, 0),
    }
}

fn hash_opt_bool(hash: &mut u64, value: Option<bool>) {
    hash_u64(hash, 2 + value.map(|v| v as u64 + 1).unwrap_or(0));
}

fn hash_format(hash: &mut u64, format: &super::managed::AppearanceFormat) {
    hash_opt_str(hash, &format.text_color);
    hash_opt_str(hash, &format.back_color);
    hash_opt_bool(hash, format.bold);
    hash_opt_bool(hash, format.italic);
    hash_opt_bool(hash, format.underline);
    hash_opt_bool(hash, format.strikeout);
    hash_opt_str(hash, &format.font_ref);
    hash_opt_bool(hash, format.visible);
    hash_opt_bool(hash, format.available);
    hash_opt_str(hash, &format.title);
    hash_opt_str(hash, &format.text);
    hash_opt_str(hash, &format.text_field);
    hash_opt_str(hash, &format.format);
    hash_opt_bool(hash, format.read_only);
    hash_opt_bool(hash, format.show);
    hash_opt_bool(hash, format.mark_unfilled);
    hash_opt_str(hash, &format.horizontal_align);
}

const HASH_SEED: u64 = 0xcbf2_9ce4_8422_2325;

#[inline]
fn hash_u64(hash: &mut u64, value: u64) {
    *hash ^= value;
    *hash = hash.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    *hash ^= *hash >> 32;
}

#[inline]
fn hash_bytes(hash: &mut u64, bytes: &[u8]) {
    hash_u64(hash, bytes.len() as u64);
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let mut word = [0u8; 8];
        word.copy_from_slice(chunk);
        hash_u64(hash, u64::from_le_bytes(word));
    }
    let remainder = chunks.remainder();
    if !remainder.is_empty() {
        let mut word = [0u8; 8];
        word[..remainder.len()].copy_from_slice(remainder);
        hash_u64(hash, u64::from_le_bytes(word));
    }
}

fn hash_value(hash: &mut u64, value: &Value) {
    match value {
        Value::Undefined => hash_u64(hash, 0),
        Value::Null => hash_u64(hash, 1),
        Value::Bool(b) => hash_u64(hash, 2 + *b as u64),
        Value::Number(n) => {
            hash_u64(hash, 4);
            hash_u64(hash, n.to_bits());
        }
        Value::String(s) => {
            hash_u64(hash, 5);
            hash_bytes(hash, s.as_bytes());
        }
        Value::Date(s) => {
            hash_u64(hash, 6);
            hash_bytes(hash, s.as_bytes());
        }
        Value::Ref(r) => {
            hash_u64(hash, 7);
            hash_bytes(hash, r.object.as_bytes());
            hash_bytes(hash, r.key.as_bytes());
        }
        Value::Array(items) => {
            hash_u64(hash, 8);
            hash_u64(hash, items.len() as u64);
            for item in items {
                hash_value(hash, item);
            }
        }
        Value::Structure(map) => {
            hash_u64(hash, 9);
            hash_u64(hash, map.len() as u64);
            for (key, item) in map {
                hash_bytes(hash, key.as_bytes());
                hash_value(hash, item);
            }
        }
        Value::Map(pairs) => {
            hash_u64(hash, 10);
            hash_u64(hash, pairs.len() as u64);
            for (key, item) in pairs {
                hash_value(hash, key);
                hash_value(hash, item);
            }
        }
        Value::Query(id) => hash_u64(hash, 11 + *id as u64 * 32),
        Value::QueryResult(id) => hash_u64(hash, 12 + *id as u64 * 32),
        Value::QuerySelection(id) => hash_u64(hash, 13 + *id as u64 * 32),
        Value::CatalogsRoot => hash_u64(hash, 14),
        Value::DocumentsRoot => hash_u64(hash, 15),
        Value::CatalogManager(name) => {
            hash_u64(hash, 16);
            hash_bytes(hash, name.as_bytes());
        }
        Value::DocumentManager(name) => {
            hash_u64(hash, 17);
            hash_bytes(hash, name.as_bytes());
        }
        Value::CatalogObject(id) => hash_u64(hash, 18 + *id as u64 * 32),
        Value::DocumentObject(id) => hash_u64(hash, 19 + *id as u64 * 32),
        Value::TabularSection(id) => hash_u64(hash, 20 + *id as u64 * 32),
        Value::TabularRow(id) => hash_u64(hash, 21 + *id as u64 * 32),
        Value::ValueTable(id) => hash_u64(hash, 22 + *id as u64 * 32),
        Value::ValueTableColumns(id) => hash_u64(hash, 23 + *id as u64 * 32),
        Value::ValueTableRow(id) => hash_u64(hash, 24 + *id as u64 * 32),
    }
}

fn compare_values(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::Date(x), Value::Date(y)) => date_sort_key(x).cmp(&date_sort_key(y)),
        _ => {
            let xs = a.to_1c_string();
            let ys = b.to_1c_string();
            match (parse_number(&xs), parse_number(&ys)) {
                (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
                _ => xs.to_lowercase().cmp(&ys.to_lowercase()),
            }
        }
    }
}

fn parse_number(s: &str) -> Option<f64> {
    s.trim().replace(',', ".").parse::<f64>().ok()
}

/// `DD.MM.YYYY H:MM:SS` -> sortable `YYYYMMDDHHMMSS` (other text unchanged).
fn date_sort_key(s: &str) -> String {
    let s = s.trim();
    let (date, time) = s.split_once(' ').unwrap_or((s, ""));
    let mut parts = date.split('.');
    let (Some(day), Some(month), Some(year)) = (parts.next(), parts.next(), parts.next()) else {
        return s.to_string();
    };
    let (Ok(day), Ok(month), Ok(year)) = (
        day.parse::<u32>(),
        month.parse::<u32>(),
        year.parse::<u32>(),
    ) else {
        return s.to_string();
    };
    let mut time_parts = time.split(':');
    let hour = time_parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let minute = time_parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let second = time_parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    format!(
        "{:04}{:02}{:02}{:02}{:02}{:02}",
        year, month, day, hour, minute, second
    )
}

/// Форма выбора: a list form used as a picker. The caller filters/searches the
/// list and confirms the selected row, receiving its reference.
#[derive(Debug, Clone)]
pub struct ChoiceForm {
    pub list: ListForm,
}

impl ChoiceForm {
    /// Open the choice form of a catalog/document. Rows and columns come from
    /// the object's list form; the form model is the (configured or default)
    /// choice form.
    pub fn open(db: &Db, object_name: &str) -> Result<ChoiceForm, FormError> {
        let obj = db
            .config
            .object(object_name)
            .ok_or_else(|| FormError::Db(DbError::ObjectNotFound(object_name.to_string())))?;
        db.check_right(object_name, Right::Read)?;
        let mut list = ListForm::open(db, object_name)?;
        let mut model = default_forms::choice_form_with_resolver(obj, |guid| {
            db.config.resolve_form_type_guid(guid).map(str::to_string)
        });
        let _ = db.apply_form_extensions(&mut model);
        list.model = model;
        list.invalidate_layout();
        Ok(ChoiceForm { list })
    }

    pub fn refresh(&mut self, db: &Db) {
        self.list.refresh(db);
    }

    pub fn settings(&self) -> ListSettings {
        self.list.settings()
    }

    pub fn apply_settings(&mut self, settings: &ListSettings) {
        self.list.apply_settings(settings);
    }

    pub fn reset_settings(&mut self) {
        self.list.reset_settings();
    }

    pub fn all_columns(&self) -> Vec<super::ListColumn> {
        self.list.all_columns()
    }

    pub fn add_filter(&mut self, field: &str, value: Value, cmp: CompareOp) {
        self.list.add_filter(field, value, cmp);
    }

    pub fn remove_filter(&mut self, index: usize) -> Option<ListFilter> {
        self.list.remove_filter(index)
    }

    pub fn clear_filters(&mut self) {
        self.list.clear_filters();
    }

    pub fn filters(&self) -> &[ListFilter] {
        self.list.filters()
    }

    pub fn filtered_rows(&self) -> Vec<usize> {
        self.list.filtered_rows()
    }

    pub fn filtered_indices(&self) -> Arc<Vec<usize>> {
        self.list.filtered_indices()
    }

    /// Shared cached row indices for per-frame GUI rendering (see
    /// [`ListForm::filtered_indices_view`]).
    pub fn filtered_indices_view(&self) -> Arc<Vec<usize>> {
        self.list.filtered_indices_view()
    }

    pub fn field_value(&self, row_index: usize, field: &str) -> Option<Value> {
        self.list.field_value(row_index, field)
    }

    /// Conditional appearance of a choice-form row (table/list targets).
    pub fn row_appearance(
        &self,
        row_index: usize,
    ) -> super::managed::AppearanceFormat {
        self.list.row_appearance(row_index)
    }

    /// Conditional appearance of a choice-form cell (column/table targets).
    pub fn cell_appearance(
        &self,
        row_index: usize,
        column: &super::ListColumn,
    ) -> super::managed::AppearanceFormat {
        self.list.cell_appearance(row_index, column)
    }

    pub fn row_visible(&self, row_index: usize) -> bool {
        self.list.row_visible(row_index)
    }

    pub fn cell_visible(&self, row_index: usize, column: &super::ListColumn) -> bool {
        self.list.cell_visible(row_index, column)
    }

    pub fn cell_display_text(&self, row_index: usize, column: &super::ListColumn) -> String {
        self.list.cell_display_text(row_index, column)
    }

    pub fn element_visible(&self, element: &str, row_index: usize) -> bool {
        self.list.element_visible(element, row_index)
    }

    pub fn set_sort(&mut self, field: &str, ascending: bool) {
        self.list.set_sort(field, ascending);
    }

    pub fn toggle_sort(&mut self, field: &str) -> Option<bool> {
        self.list.toggle_sort(field)
    }

    pub fn toggle_sort_multi(&mut self, field: &str) -> Option<bool> {
        self.list.toggle_sort_multi(field)
    }

    pub fn sort_direction(&self, field: &str) -> Option<bool> {
        self.list.sort_direction(field)
    }

    pub fn clear_sort(&mut self) {
        self.list.clear_sort();
    }

    pub fn set_sorts(&mut self, keys: Vec<ListSort>) {
        self.list.set_sorts(keys);
    }

    pub fn sort_keys(&self) -> Vec<ListSort> {
        self.list.sort_keys()
    }

    pub fn set_search(&mut self, text: &str) {
        self.list.set_search(text);
    }

    pub fn title(&self) -> &str {
        &self.list.model.title
    }

    /// Visible display columns of the choice list.
    pub fn columns(&self) -> Vec<super::ListColumn> {
        self.list.columns()
    }

    pub fn visible_rows(&self) -> Vec<&ListRow> {
        self.list.visible_rows()
    }

    pub fn select(&mut self, idx: usize) {
        self.list.select(idx);
    }

    pub fn select_by_key(&mut self, key: &str) -> bool {
        self.list.select_by_key(key)
    }

    pub fn selected_row(&self) -> Option<&ListRow> {
        self.list.selected_row()
    }

    /// Selected row as a `СправочникСсылка` / `ДокументСсылка`.
    pub fn selected_ref(&self) -> Option<Ref> {
        self.selected_row()
            .map(|row| Ref::new(&self.list.object, &row.key))
    }

    pub fn selected_value(&self) -> Option<Value> {
        self.selected_ref().map(Value::Ref)
    }

    /// Confirm the choice. `NoRecord` when nothing is selected.
    pub fn choose(&self) -> Result<Ref, FormError> {
        self.selected_ref().ok_or(FormError::NoRecord)
    }

    /// Quick selection: filter the choice list by the global `query` and
    /// return the reference of the first matching row (`NoRecord` when nothing
    /// matches). The matching row becomes the current selection.
    pub fn quick_choose(&mut self, query: &str) -> Result<Ref, FormError> {
        self.list.search = query.trim().to_string();
        let first = self.list.filtered_indices().first().copied();
        match first {
            Some(idx) => {
                self.list.select(idx);
                self.choose()
            }
            None => {
                self.list.selected = None;
                Err(FormError::NoRecord)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::PostingRule;
    use crate::forms::FormCommand;
    use crate::meta::demo::demo_configuration;

    fn demo_db() -> Db {
        let mut db = Db::new(demo_configuration());
        db.add_posting_rule(PostingRule {
            document: "Заказы".into(),
            tabular_section: "Товары".into(),
            register: "ОстаткиТоваров".into(),
            dim_map: vec![("Номенклатура".into(), "Номенклатура".into())],
            resource_map: vec![("Количество".into(), "Количество".into())],
        });
        db
    }

    #[test]
    fn form_extensions_loaded_from_file_apply_to_built_item_form() {
        use crate::forms::managed::FormExtension;
        let dir =
            std::env::temp_dir().join(format!("remove1c_fext_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let extension = FormExtension::new("Расш", "Номенклатура")
            .with_title("Номенклатура (расширено)");
        extension.save_to_file(dir.join("01_extension.fext")).unwrap();
        std::fs::write(dir.join("readme.txt"), "ignored").unwrap();

        let mut db = demo_db();
        assert_eq!(db.load_form_extensions(&dir).unwrap(), 1);
        assert_eq!(db.form_extensions.len(), 1);
        assert_eq!(db.load_form_extensions(&dir).unwrap(), 0);
        assert_eq!(db.form_extensions.len(), 1);
        let form = ItemForm::new_catalog(&db, "Номенклатура").expect("new catalog form");
        assert_eq!(form.model.title, "Номенклатура (расширено)");
        let _ = std::fs::remove_dir_all(&dir);

        let bad =
            std::env::temp_dir().join(format!("remove1c_bad_fext_{}.fext", std::process::id()));
        std::fs::write(&bad, "{2}").unwrap();
        assert!(Db::new(demo_configuration())
            .load_form_extensions(&bad)
            .is_err());
        let _ = std::fs::remove_file(&bad);
    }

    fn fill_document(form: &mut ItemForm, nom: &crate::core::Ref) {
        form.set_field("Комментарий", Value::String("Первый".into()))
            .unwrap();
        let row = form.add_table_row("Товары").unwrap();
        form.set_cell("Товары", row, "Номенклатура", Value::Ref(nom.clone()))
            .unwrap();
        form.set_cell("Товары", row, "Цена", Value::Number(100.0))
            .unwrap();
        form.set_cell("Товары", row, "Количество", Value::Number(2.0))
            .unwrap();
        form.set_cell("Товары", row, "Скидка", Value::Number(10.0))
            .unwrap();
        form.set_cell("Товары", row, "Сумма", Value::Number(180.0))
            .unwrap();
    }

    #[test]
    fn new_document_initializes_model_and_title() {
        let db = demo_db();
        let form = ItemForm::new_document(&db, "Заказы").unwrap();
        assert!(form.is_new);
        assert!(!form.dirty);
        assert!(!form.posted);
        assert!(!form.closed);
        assert!(form.number.is_empty());
        assert!(!form.date.is_empty());
        assert_eq!(form.model.object, "Заказы");
        assert_eq!(form.title(), "Заказы (создание)");
        assert!(form.tables.contains_key("Товары"));
        assert!(form.table_rows("Товары").is_empty());
    }

    #[test]
    fn set_field_marks_dirty_only_on_change() {
        let mut form = ItemForm::new_document(&demo_db(), "Заказы").unwrap();
        // Default attribute value is an empty string: setting it changes nothing.
        form.set_field("Комментарий", Value::String(String::new()))
            .unwrap();
        assert!(!form.dirty);

        form.set_field("Комментарий", Value::String("Привет".into()))
            .unwrap();
        assert!(form.dirty);
        assert_eq!(
            form.fields.get("Комментарий"),
            Some(&Value::String("Привет".into()))
        );

        form.dirty = false;
        form.set_field("Комментарий", Value::String("Привет".into()))
            .unwrap();
        assert!(!form.dirty);

        form.set_field("Комментарий", Value::String("Другой".into()))
            .unwrap();
        assert!(form.dirty);

        form.dirty = false;
        form.set_field("Номер", Value::String("77".into())).unwrap();
        assert_eq!(form.number, "77");
        assert!(form.dirty);

        form.dirty = false;
        form.set_field("Дата", Value::Date("16.12.2026 10:00:00".into()))
            .unwrap();
        assert_eq!(form.date, "16.12.2026 10:00:00");
        assert!(form.dirty);

        assert!(matches!(
            form.set_field("НетТакого", Value::Number(1.0)),
            Err(FormError::BadField(_))
        ));
    }

    #[test]
    fn table_rows_cells_and_removal() {
        let mut form = ItemForm::new_document(&demo_db(), "Заказы").unwrap();
        let r0 = form.add_table_row("Товары").unwrap();
        assert_eq!(r0, 0);
        assert!(form.dirty);
        let rows = form.table_rows("Товары");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("Номенклатура"), Some(&Value::Undefined));
        assert_eq!(rows[0].get("Цена"), Some(&Value::Number(0.0)));
        assert!(!rows[0].contains_key("N"));

        form.set_cell("Товары", 0, "Цена", Value::Number(100.0))
            .unwrap();
        form.set_cell("Товары", 0, "Количество", Value::Number(2.0))
            .unwrap();
        assert_eq!(
            form.table_rows("Товары")[0].get("Количество"),
            Some(&Value::Number(2.0))
        );
        assert!(matches!(
            form.set_cell("Товары", 0, "НетКолонки", Value::Number(1.0)),
            Err(FormError::BadField(_))
        ));
        assert!(matches!(
            form.set_cell("НетТаблицы", 0, "Цена", Value::Number(1.0)),
            Err(FormError::BadTable(_))
        ));
        assert!(matches!(
            form.set_cell("Товары", 5, "Цена", Value::Number(1.0)),
            Err(FormError::BadRow(_))
        ));

        let r1 = form.add_table_row("Товары").unwrap();
        assert_eq!(r1, 1);
        form.remove_table_row("Товары", 0).unwrap();
        assert_eq!(form.table_rows("Товары").len(), 1);
        assert!(matches!(
            form.remove_table_row("Товары", 9),
            Err(FormError::BadRow(_))
        ));
    }

    #[test]
    fn write_reopen_and_posting() {
        let mut db = demo_db();
        let nom = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        let mut form = ItemForm::new_document(&db, "Заказы").unwrap();
        form.set_field("Дата", Value::String("15.12.2026 13:19:13".into()))
            .unwrap();
        fill_document(&mut form, &nom);
        assert_eq!(form.title(), "Заказы (создание) *");

        form.write(&mut db).unwrap();
        assert_eq!(form.number, "00000001");
        assert!(!form.dirty);
        assert!(!form.is_new);
        assert_eq!(form.title(), "Заказы 00000001 от 15.12.2026 13:19:13");
        assert_eq!(db.documents("Заказы").len(), 1);

        let mut reopened = ItemForm::open_document(&db, "Заказы", "00000001").unwrap();
        assert!(!reopened.is_new);
        assert!(!reopened.dirty);
        assert_eq!(
            reopened.fields.get("Комментарий"),
            Some(&Value::String("Первый".into()))
        );
        assert_eq!(reopened.table_rows("Товары").len(), 1);
        let row = &reopened.table_rows("Товары")[0];
        assert_eq!(row.get("Номенклатура"), Some(&Value::Ref(nom.clone())));
        assert_eq!(row.get("Цена"), Some(&Value::Number(100.0)));
        assert_eq!(row.get("Скидка"), Some(&Value::Number(10.0)));

        reopened.post(&mut db).unwrap();
        assert!(reopened.posted);
        assert!(!reopened.dirty);
        assert_eq!(db.register_movements("ОстаткиТоваров").len(), 1);
        let bal = db.register_balance("ОстаткиТоваров").unwrap();
        assert_eq!(bal.len(), 1);
        assert_eq!(bal[0].1, 2.0);
        assert_eq!(bal[0].0[0].to_string(), "Номенклатура.000000001");
        assert!(db.document("Заказы", "00000001").unwrap().posted);
    }

    #[test]
    fn close_prompt_cancel_discard_save() {
        let mut db = demo_db();
        let mut form = ItemForm::new_document(&db, "Заказы").unwrap();
        form.set_field("Дата", Value::String("15.12.2026 13:19:13".into()))
            .unwrap();
        form.set_field("Комментарий", Value::String("Исходный".into()))
            .unwrap();
        form.write(&mut db).unwrap();

        let mut existing = ItemForm::open_document(&db, "Заказы", "00000001").unwrap();
        assert!(!existing.request_close());
        assert!(existing.closed);

        let mut existing = ItemForm::open_document(&db, "Заказы", "00000001").unwrap();
        existing
            .set_field("Комментарий", Value::String("Изменённый".into()))
            .unwrap();
        assert!(existing.request_close());
        assert!(existing.close_prompt);
        assert!(!existing.closed);

        existing.resolve_close(CloseDecision::Cancel, &mut db).unwrap();
        assert!(!existing.close_prompt);
        assert!(!existing.closed);
        assert!(existing.dirty);
        assert_eq!(
            existing.fields.get("Комментарий"),
            Some(&Value::String("Изменённый".into()))
        );

        assert!(existing.request_close());
        existing
            .resolve_close(CloseDecision::Discard, &mut db)
            .unwrap();
        assert!(existing.closed);
        assert!(!existing.close_prompt);
        assert!(!existing.dirty);
        assert_eq!(
            existing.fields.get("Комментарий"),
            Some(&Value::String("Исходный".into()))
        );

        let mut existing = ItemForm::open_document(&db, "Заказы", "00000001").unwrap();
        existing
            .set_field("Комментарий", Value::String("Сохранённый".into()))
            .unwrap();
        assert!(existing.request_close());
        existing.resolve_close(CloseDecision::Save, &mut db).unwrap();
        assert!(existing.closed);
        assert!(!existing.dirty);
        assert_eq!(
            db.document("Заказы", "00000001")
                .unwrap()
                .attrs
                .get("Комментарий"),
            Some(&Value::String("Сохранённый".into()))
        );

        // New form discard resets to the initial new state.
        let mut fresh = ItemForm::new_document(&db, "Заказы").unwrap();
        fresh.add_table_row("Товары").unwrap();
        fresh.set_field("Комментарий", Value::String("X".into())).unwrap();
        assert!(fresh.request_close());
        fresh.resolve_close(CloseDecision::Discard, &mut db).unwrap();
        assert!(fresh.closed);
        assert!(!fresh.dirty);
        assert_eq!(fresh.number, "");
        assert!(fresh.table_rows("Товары").is_empty());
    }

    #[test]
    fn catalog_new_open_write_auto_code() {
        let mut db = demo_db();
        let mut form = ItemForm::new_catalog(&db, "Номенклатура").unwrap();
        assert_eq!(form.title(), "Номенклатура (создание)");
        form.set_field("Наименование", Value::String("Товар А".into()))
            .unwrap();
        form.set_field("Цена", Value::Number(50.0)).unwrap();
        assert_eq!(form.title(), "Номенклатура (создание) *");
        form.write(&mut db).unwrap();
        assert_eq!(form.number, "000000001");
        assert!(!form.is_new);
        assert!(!form.dirty);
        assert_eq!(form.title(), "Номенклатура 000000001");
        let item = db.catalog_item("Номенклатура", "000000001").unwrap();
        assert_eq!(item.description, "Товар А");
        assert_eq!(item.attrs.get("Цена"), Some(&Value::Number(50.0)));

        let mut opened = ItemForm::open_catalog(&db, "Номенклатура", "000000001").unwrap();
        assert_eq!(opened.title(), "Номенклатура 000000001");
        assert_eq!(
            opened.fields.get("Наименование"),
            Some(&Value::String("Товар А".into()))
        );
        assert_eq!(opened.fields.get("Цена"), Some(&Value::Number(50.0)));
        opened
            .set_field("Наименование", Value::String("Товар Б".into()))
            .unwrap();
        opened.write(&mut db).unwrap();
        assert_eq!(
            db.catalog_item("Номенклатура", "000000001")
                .unwrap()
                .description,
            "Товар Б"
        );

        let mut second = ItemForm::new_catalog(&db, "Номенклатура").unwrap();
        second
            .set_field("Наименование", Value::String("Товар В".into()))
            .unwrap();
        second.write(&mut db).unwrap();
        assert_eq!(second.number, "000000002");
    }

    #[test]
    fn list_form_rows_filter_select_and_actions() {
        let mut db = demo_db();
        let mut c1 = ItemForm::new_catalog(&db, "Номенклатура").unwrap();
        c1.set_field("Наименование", Value::String("Демо-товар".into()))
            .unwrap();
        c1.write(&mut db).unwrap();
        let nom = crate::core::Ref::new("Номенклатура", &c1.number);

        let mut c2 = ItemForm::new_catalog(&db, "Номенклатура").unwrap();
        c2.set_field("Наименование", Value::String("Другой товар".into()))
            .unwrap();
        c2.write(&mut db).unwrap();

        let mut doc = ItemForm::new_document(&db, "Заказы").unwrap();
        doc.set_field("Дата", Value::String("15.12.2026 13:19:13".into()))
            .unwrap();
        fill_document(&mut doc, &nom);
        doc.write(&mut db).unwrap();

        // Catalog list.
        let mut cats = ListForm::open(&db, "Номенклатура").unwrap();
        assert_eq!(cats.rows.len(), 2);
        assert_eq!(cats.rows[0].key, "000000001");
        assert_eq!(cats.rows[0].description, "Демо-товар");
        assert_eq!(cats.rows[0].date, "");
        cats.filter = "демо".into();
        assert_eq!(cats.filtered_rows(), vec![0]);
        cats.filter = "ТОВАР".into();
        assert_eq!(cats.filtered_rows(), vec![0, 1]);
        cats.filter = String::new();
        assert_eq!(cats.filtered_rows(), vec![0, 1]);
        cats.select(1);
        let opened_cat = cats.open_selected(&db).unwrap();
        assert_eq!(opened_cat.number, "000000002");
        let created_cat = cats.create(&db).unwrap();
        assert!(created_cat.is_new);
        cats.select(0);
        cats.delete_selected(&mut db).unwrap();
        assert_eq!(db.catalog_items("Номенклатура").len(), 1);
        assert_eq!(cats.rows.len(), 1);
        assert_eq!(cats.rows[0].key, "000000002");

        // Document list.
        let mut docs = ListForm::open(&db, "Заказы").unwrap();
        assert_eq!(docs.rows.len(), 1);
        assert_eq!(docs.rows[0].key, "00000001");
        assert_eq!(docs.rows[0].date, "15.12.2026 13:19:13");
        assert!(!docs.rows[0].posted);
        assert_eq!(docs.rows[0].description, "Первый");
        docs.filter = "первый".into();
        assert_eq!(docs.filtered_rows(), vec![0]);
        docs.filter = "нет-совпадений".into();
        assert!(docs.filtered_rows().is_empty());
        docs.filter = String::new();

        let created_doc = docs.create(&db).unwrap();
        assert!(created_doc.is_new);
        docs.select(0);
        let opened_doc = docs.open_selected(&db).unwrap();
        assert_eq!(opened_doc.number, "00000001");
        assert_eq!(opened_doc.table_rows("Товары").len(), 1);

        docs.post_selected(&mut db).unwrap();
        assert!(docs.rows[0].posted);
        assert!(db.document("Заказы", "00000001").unwrap().posted);
        assert_eq!(db.register_movements("ОстаткиТоваров").len(), 1);

        docs.select(0);
        docs.delete_selected(&mut db).unwrap();
        assert!(docs.rows[0].marked);
        assert!(db.document("Заказы", "00000001").unwrap().marked);

        let mut empty = ListForm::open(&db, "Номенклатура").unwrap();
        assert!(matches!(empty.open_selected(&db), Err(FormError::NoRecord)));
    }

    #[test]
    fn apply_command_dispatch_and_post_close() {
        let mut db = demo_db();
        let nom = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        let mut form = ItemForm::new_document(&db, "Заказы").unwrap();
        fill_document(&mut form, &nom);
        form.apply_command("post_close", &mut db).unwrap();
        assert!(form.closed);
        assert!(form.posted);
        assert!(!form.close_prompt);
        assert_eq!(form.number, "00000001");
        assert!(db.document("Заказы", "00000001").unwrap().posted);

        let mut form2 = ItemForm::new_document(&db, "Заказы").unwrap();
        form2.set_field("Комментарий", Value::String("X".into())).unwrap();
        form2.apply_command("write", &mut db).unwrap();
        assert_eq!(form2.number, "00000002");
        assert!(!form2.dirty);
        assert!(matches!(
            form2.apply_command("unknown", &mut db),
            Err(FormError::BadField(_))
        ));
    }

    #[test]
    fn form_events_initialize_and_read_existing() {
        let mut db = demo_db();
        let mut form = ItemForm::new_document(&db, "Заказы").unwrap();
        let src = r#"
            &НаСервере
            Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
                Если СтандартнаяОбработка Тогда
                    Комментарий = "Создан на сервере";
                КонецЕсли;
            КонецПроцедуры
        "#;
        form.attach_module(&db, src).unwrap();
        assert_eq!(
            form.fields.get("Комментарий"),
            Some(&Value::String("Создан на сервере".into()))
        );
        assert!(!form.dirty);
        form.write(&mut db).unwrap();
        assert_eq!(
            db.document("Заказы", "00000001")
                .unwrap()
                .attrs
                .get("Комментарий"),
            Some(&Value::String("Создан на сервере".into()))
        );

        // Existing document: ПриСозданииНаСервере -> ПриЧтенииНаСервере -> ПриОткрытии.
        let mut opened = ItemForm::open_document(&db, "Заказы", "00000001").unwrap();
        let src2 = r#"
            Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
                Комментарий = Комментарий + "C";
            КонецПроцедуры
            Процедура ПриЧтенииНаСервере(ТекущийОбъект)
                Комментарий = ТекущийОбъект.Комментарий + "R";
                ТекущийОбъект.ПометкаУдаления = Ложь;
            КонецПроцедуры
            Процедура ПриОткрытии(Отказ)
                Комментарий = Комментарий + "O";
            КонецПроцедуры
        "#;
        opened.attach_module(&db, src2).unwrap();
        assert_eq!(
            opened.fields.get("Комментарий"),
            Some(&Value::String("Создан на сервереCRO".into()))
        );
        assert!(!opened.dirty);

        // OnOpen can cancel opening.
        let mut cancelled = ItemForm::new_document(&db, "Заказы").unwrap();
        let cancel_open = r#"
            Процедура ПриОткрытии(Отказ)
                Отказ = Истина;
            КонецПроцедуры
        "#;
        assert!(matches!(
            cancelled.attach_module(&db, cancel_open),
            Err(FormError::Cancelled(_))
        ));
    }

    #[test]
    fn form_constructor_events_cannot_write_db() {
        let db = demo_db();
        let mut form = ItemForm::new_document(&db, "Заказы").unwrap();
        let src = r#"
            Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
                ЭтотОбъект.Записать();
            КонецПроцедуры
        "#;
        let err = form.attach_module(&db, src).unwrap_err();
        assert!(matches!(err, FormError::Module(_)), "{:?}", err);
        assert!(db.documents("Заказы").is_empty());
    }

    #[test]
    fn form_write_events_order_and_after_write() {
        let mut db = demo_db();
        let mut form = ItemForm::new_document(&db, "Заказы").unwrap();
        let src = r#"
            Процедура ПередЗаписьюНаСервере(Отказ, ТекущийОбъект)
                ТекущийОбъект.Комментарий = "Изменено перед записью";
            КонецПроцедуры
            Процедура ПриЗаписиНаСервере(Отказ, ТекущийОбъект)
                Если ТекущийОбъект.Номер = "" Тогда
                    ВызватьИсключение "номер не присвоен";
                КонецЕсли;
            КонецПроцедуры
            Процедура ПослеЗаписиНаСервере(ТекущийОбъект, ПараметрыЗаписи)
                Комментарий = ТекущийОбъект.Комментарий + " (после)";
            КонецПроцедуры
        "#;
        form.attach_module(&db, src).unwrap();
        form.set_field("Комментарий", Value::String("Исходный".into()))
            .unwrap();
        form.write(&mut db).unwrap();
        assert_eq!(form.number, "00000001");
        assert_eq!(
            form.fields.get("Комментарий"),
            Some(&Value::String("Изменено перед записью (после)".into()))
        );
        assert!(!form.dirty);
        assert!(!form.is_new);
        assert_eq!(
            db.document("Заказы", "00000001")
                .unwrap()
                .attrs
                .get("Комментарий"),
            Some(&Value::String("Изменено перед записью".into()))
        );
    }

    #[test]
    fn form_write_cancel_and_errors_roll_back() {
        // Отказ in ПередЗаписьюНаСервере restores form and leaves Db intact.
        let mut db = demo_db();
        let mut form = ItemForm::new_document(&db, "Заказы").unwrap();
        let cancel_src = r#"
            Процедура ПередЗаписьюНаСервере(Отказ, ТекущийОбъект)
                ТекущийОбъект.Комментарий = "Не сохранять";
                Отказ = Истина;
            КонецПроцедуры
        "#;
        form.attach_module(&db, cancel_src).unwrap();
        form.set_field("Комментарий", Value::String("Исходный".into()))
            .unwrap();
        let err = form.write(&mut db).unwrap_err();
        assert!(matches!(err, FormError::Cancelled(_)), "{:?}", err);
        assert!(db.documents("Заказы").is_empty());
        assert_eq!(
            form.fields.get("Комментарий"),
            Some(&Value::String("Исходный".into()))
        );
        assert!(form.is_new);
        assert!(form.number.is_empty());
        assert!(form.dirty);

        // Exception in ПриЗаписиНаСервере rolls back the record and form.
        let mut db2 = demo_db();
        let mut form2 = ItemForm::new_document(&db2, "Заказы").unwrap();
        let err_src = r#"
            Процедура ПередЗаписьюНаСервере(Отказ, ТекущийОбъект)
                ТекущийОбъект.Комментарий = "Будет откат";
            КонецПроцедуры
            Процедура ПриЗаписиНаСервере(Отказ, ТекущийОбъект)
                ВызватьИсключение "сбой";
            КонецПроцедуры
        "#;
        form2.attach_module(&db2, err_src).unwrap();
        let err = form2.write(&mut db2).unwrap_err();
        assert!(matches!(err, FormError::Module(_)), "{:?}", err);
        assert!(db2.documents("Заказы").is_empty());
        assert_eq!(
            form2.fields.get("Комментарий"),
            Some(&Value::String(String::new()))
        );
        assert!(form2.is_new);
        assert!(form2.number.is_empty());

        // Отказ in ПриЗаписиНаСервере also rolls the write back.
        let mut db3 = demo_db();
        let mut form3 = ItemForm::new_document(&db3, "Заказы").unwrap();
        let onwrite_cancel = r#"
            Процедура ПриЗаписиНаСервере(Отказ, ТекущийОбъект)
                Отказ = Истина;
            КонецПроцедуры
        "#;
        form3.attach_module(&db3, onwrite_cancel).unwrap();
        assert!(matches!(
            form3.write(&mut db3),
            Err(FormError::Cancelled(_))
        ));
        assert!(db3.documents("Заказы").is_empty());
        assert!(form3.is_new);
    }

    #[test]
    fn form_command_procedures_dispatch() {
        let mut db = demo_db();
        let mut form = ItemForm::new_document(&db, "Заказы").unwrap();
        form.model.commands.push(FormCommand {
            name: "Очистить".into(),
            title: "Очистить".into(),
            action: "clear".into(),
            enabled_when: None,
        });
        form.model.commands.push(FormCommand {
            name: "МояПроцедура".into(),
            title: "Моя процедура".into(),
            action: "my_proc".into(),
            enabled_when: None,
        });
        let src = r#"
            Процедура КомандаЗаполнитьДанные(Команда)
                Комментарий = "Заполнено командой";
            КонецПроцедуры
            Процедура КомандаОчистить(Команда)
                Комментарий = "";
            КонецПроцедуры
            Процедура МояПроцедура(Команда)
                Комментарий = "Прямая процедура";
            КонецПроцедуры
            Процедура КомандаСохранить(Команда)
                Объект.Комментарий = "Сохранено";
                Объект.Записать();
            КонецПроцедуры
        "#;
        form.model.attach_module(src).unwrap();

        form.apply_command("ЗаполнитьДанные", &mut db).unwrap();
        assert_eq!(
            form.fields.get("Комментарий"),
            Some(&Value::String("Заполнено командой".into()))
        );
        assert!(form.dirty);

        // Command found by metadata action id (case-insensitive).
        form.apply_command("CLEAR", &mut db).unwrap();
        assert_eq!(
            form.fields.get("Комментарий"),
            Some(&Value::String(String::new()))
        );

        // Plain procedure matching a declared command name.
        form.apply_command("my_proc", &mut db).unwrap();
        assert_eq!(
            form.fields.get("Комментарий"),
            Some(&Value::String("Прямая процедура".into()))
        );

        // Command procedure can write the object through the writable Db.
        form.apply_command("сохранить", &mut db).unwrap();
        assert_eq!(form.number, "00000001");
        assert_eq!(
            form.fields.get("Комментарий"),
            Some(&Value::String("Сохранено".into()))
        );
        assert_eq!(
            db.document("Заказы", "00000001")
                .unwrap()
                .attrs
                .get("Комментарий"),
            Some(&Value::String("Сохранено".into()))
        );

        // Built-in commands still work and unknown commands fail.
        assert!(matches!(
            form.apply_command("unknown", &mut db),
            Err(FormError::BadField(_))
        ));
        form.apply_command("write", &mut db).unwrap();
    }

    #[test]
    fn layout_commands_from_form_meta_dispatch_and_report_errors() {
        use crate::meta::form_layout::FormLayoutElement;
        use crate::meta::{FormKind, FormMeta};
        use crate::meta::form_layout::FormLayout;

        let mut db = demo_db();
        let module = r#"
            Процедура КомандаЗаполнитьИзМакета(Команда)
                Комментарий = "Из макета формы";
            КонецПроцедуры
            Процедура КомандаОшибка(Команда)
                ВызватьИсключение "сбой модуля формы";
            КонецПроцедуры
        "#;
        let layout = FormLayout {
            elements: vec![
                FormLayoutElement {
                    tag: 29,
                    name: "КомандаЗаполнитьИзМакета".into(),
                    ..Default::default()
                },
                FormLayoutElement {
                    tag: 29,
                    name: "Записать".into(),
                    ..Default::default()
                },
                FormLayoutElement {
                    tag: 29,
                    name: "КомандаОшибка".into(),
                    ..Default::default()
                },
            ],
            module: module.to_string(),
            ..Default::default()
        };
        let meta = FormMeta {
            name: "ФормаДокумента".into(),
            kind: FormKind::Item,
            module: module.to_string(),
            layout: Some(layout),
        };
        let mut form = ItemForm::new_document(&db, "Заказы").unwrap();
        form.model.apply_layout(&meta);
        assert_eq!(form.model.commands.len(), 3);
        assert_eq!(
            form.model.command("Записать").map(|c| c.action.as_str()),
            Some("write")
        );
        assert!(form.model.module_error.is_none());
        form.model.attach_module(module).unwrap();
        assert_eq!(
            form.model.command_handler("КомандаЗаполнитьИзМакета"),
            Some("КомандаЗаполнитьИзМакета")
        );

        form.apply_command("заполнитьизмакета", &mut db).unwrap();
        assert_eq!(
            form.fields.get("Комментарий"),
            Some(&Value::String("Из макета формы".into()))
        );
        assert!(form.dirty);

        let err = form.apply_command("ошибка", &mut db).unwrap_err();
        assert!(matches!(err, FormError::Module(_)), "{:?}", err);
        assert!(err.to_string().contains("сбой модуля формы"), "{}", err);

        // Standard layout button «Записать» maps to the built-in write.
        form.apply_command("write", &mut db).unwrap();
        assert_eq!(
            db.document("Заказы", "00000001")
                .unwrap()
                .attrs
                .get("Комментарий"),
            Some(&Value::String("Из макета формы".into()))
        );

        // write_close writes and closes the form.
        let mut form2 = ItemForm::new_document(&db, "Заказы").unwrap();
        form2.set_field("Комментарий", Value::String("Закрыть".into())).unwrap();
        form2.apply_command("write_close", &mut db).unwrap();
        assert!(form2.closed);
        assert!(!form2.is_new);
        assert_eq!(form2.number, "00000002");

        // unpost clears posting on an existing document.
        let mut posted = ItemForm::open_document(&db, "Заказы", "00000002").unwrap();
        posted.apply_command("post", &mut db).unwrap();
        assert!(db.document("Заказы", "00000002").unwrap().posted);
        posted.apply_command("unpost", &mut db).unwrap();
        assert!(!posted.posted);
        assert!(!db.document("Заказы", "00000002").unwrap().posted);
    }

    #[test]
    fn list_form_runs_module_events_and_commands() {
        use crate::meta::{FormKind, FormMeta};
        let mut db = demo_db();
        let module = r#"
            Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
                Если Отказ Тогда
                    ВызватьИсключение "не должно";
                КонецЕсли;
            КонецПроцедуры
            Процедура КомандаОбновить(Команда)
                ВызватьИсключение "сбой команды списка";
            КонецПроцедуры
        "#;
        let meta = FormMeta {
            name: "ФормаСписка".into(),
            kind: FormKind::List,
            module: module.to_string(),
            layout: None,
        };
        if let Some(obj) = db.config.objects.iter_mut().find(|o| o.name == "Номенклатура") {
            obj.forms.retain(|f| f.kind != FormKind::List);
            obj.forms.push(meta);
        }
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();
        assert_eq!(list.model.title, "ФормаСписка");
        assert!(list.model.module_error.is_none(), "{:?}", list.model.module_error);
        assert!(
            list.model.module.contains("КомандаОбновить"),
            "module={:?} cmds={:?} handlers={:?}",
            list.model.module,
            list.model.commands,
            list.model.command_handlers
        );
        assert_eq!(
            list.model.command_handler("обновить"),
            Some("КомандаОбновить")
        );
        let err = list.apply_command("обновить", &mut db).unwrap_err();
        assert!(matches!(err, FormError::Module(_)), "{:?}", err);
        assert!(err.to_string().contains("сбой команды списка"), "{}", err);

        // An open-time module error surfaces from ListForm::open.
        if let Some(obj) = db.config.objects.iter_mut().find(|o| o.name == "Заказы") {
            obj.forms.retain(|f| f.kind != FormKind::List);
            obj.forms.push(FormMeta {
                name: "ПлохаяФормаСписка".into(),
                kind: FormKind::List,
                module: "Процедура ПриСозданииНаСервере(Отказ)\n    ВызватьИсключение \"сбой открытия\";\nКонецПроцедуры".into(),
                layout: None,
            });
        }
        let err = ListForm::open(&db, "Заказы").unwrap_err();
        assert!(matches!(err, FormError::Module(_)), "{:?}", err);
        assert!(err.to_string().contains("сбой открытия"), "{}", err);
    }

    #[test]
    fn catalog_form_events_and_attributes() {
        let mut db = demo_db();
        let mut form = ItemForm::new_catalog(&db, "Номенклатура").unwrap();
        let src = r#"
            Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
                Наименование = "Товар из модуля";
                Цена = 55;
            КонецПроцедуры
        "#;
        form.attach_module(&db, src).unwrap();
        assert_eq!(
            form.fields.get("Наименование"),
            Some(&Value::String("Товар из модуля".into()))
        );
        assert_eq!(form.fields.get("Цена"), Some(&Value::Number(55.0)));
        assert!(!form.dirty);
        form.write(&mut db).unwrap();
        let item = db.catalog_item("Номенклатура", &form.number).unwrap();
        assert_eq!(item.description, "Товар из модуля");
        assert_eq!(item.attrs.get("Цена"), Some(&Value::Number(55.0)));

        // Existing catalog: ПриЧтенииНаСервере sees the current object.
        let mut opened = ItemForm::open_catalog(&db, "Номенклатура", &form.number).unwrap();
        let read_src = r#"
            Процедура ПриЧтенииНаСервере(ТекущийОбъект)
                Наименование = ТекущийОбъект.Наименование + "!";
                Цена = ТекущийОбъект.Цена + 5;
            КонецПроцедуры
        "#;
        opened.attach_module(&db, read_src).unwrap();
        assert_eq!(
            opened.fields.get("Наименование"),
            Some(&Value::String("Товар из модуля!".into()))
        );
        assert_eq!(opened.fields.get("Цена"), Some(&Value::Number(60.0)));
        assert_eq!(opened.number, form.number);
        assert!(!opened.dirty);
    }

    fn plain_attr(name: &str, ty: crate::meta::TypeDef) -> crate::meta::Attribute {
        crate::meta::Attribute {
            name: name.into(),
            synonym: name.into(),
            ty,
            required: false,
            role: crate::meta::AttributeRole::Attribute,
        }
    }

    /// Configuration with a catalog and a document that define no forms.
    fn plain_config() -> crate::meta::Configuration {
        use crate::meta::{Configuration, MetadataObject, ObjectKind, TabularSection, TypeDef};
        Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            object_tables: Vec::new(),
            objects: vec![
                MetadataObject {
                    name: "Товары".into(),
                    synonym: "Товары".into(),
                    kind: ObjectKind::Catalog,
                    attributes: vec![
                        plain_attr("Артикул", TypeDef::String { length: 20 }),
                        plain_attr(
                            "Цена",
                            TypeDef::Number {
                                length: 10,
                                precision: 2,
                            },
                        ),
                    ],
                    tabular_sections: vec![],
                    forms: vec![],
                    module: String::new(),
                    posting: false,
                    number_length: 9,
                    number_auto: true,
                    periodic: false,
                },
                MetadataObject {
                    name: "Счета".into(),
                    synonym: "Счета".into(),
                    kind: ObjectKind::Document,
                    attributes: vec![plain_attr(
                        "Комментарий",
                        TypeDef::String { length: 200 },
                    )],
                    tabular_sections: vec![TabularSection {
                        name: "Строки".into(),
                        synonym: "Строки".into(),
                        attributes: vec![
                            plain_attr(
                                "Товар",
                                TypeDef::Ref {
                                    object: "Товары".into(),
                                },
                            ),
                            plain_attr(
                                "Сумма",
                                TypeDef::Number {
                                    length: 10,
                                    precision: 2,
                                },
                            ),
                        ],
                    }],
                    forms: vec![],
                    module: String::new(),
                    posting: true,
                    number_length: 8,
                    number_auto: true,
                    periodic: false,
                },
            ],
            subsystems: vec![],
        subsystem_defs: vec![],
        metadata_refs: Vec::new(),
        object_extras: Default::default(),
        common_modules: Vec::new(),
        templates: Vec::new(),
        }
    }

    #[test]
    fn default_item_form_used_when_object_has_no_forms() {
        let db = Db::new(plain_config());
        let form = ItemForm::new_catalog(&db, "Товары").unwrap();
        assert_eq!(form.model.title, "Товары");
        assert!(form.model.attribute("Код").is_some());
        assert!(form.model.attribute("Артикул").is_some());
        assert!(crate::forms::default_forms::uses_default_item_form(
            db.config.object("Товары").unwrap()
        ));
    }

    #[test]
    fn default_list_form_and_selection_open_item_form() {
        let mut db = Db::new(plain_config());
        let mut created = ItemForm::new_catalog(&db, "Товары").unwrap();
        created
            .set_field("Наименование", Value::String("Товар 1".into()))
            .unwrap();
        created.write(&mut db).unwrap();
        let code = created.number.clone();

        let mut list = ListForm::open(&db, "Товары").unwrap();
        assert_eq!(list.model.title, "Товары");
        assert_eq!(list.rows.len(), 1);
        list.select(0);
        let opened = list.open_selected(&db).unwrap();
        assert_eq!(opened.number, code);
        assert_eq!(opened.model.title, "Товары");
        assert_eq!(
            opened.fields.get("Наименование"),
            Some(&Value::String("Товар 1".into()))
        );
    }

    #[test]
    fn editing_through_default_form_writes_values() {
        let mut db = Db::new(plain_config());
        let mut form = ItemForm::new_catalog(&db, "Товары").unwrap();
        form.set_field("Наименование", Value::String("Товар А".into()))
            .unwrap();
        form.set_field("Артикул", Value::String("A-1".into()))
            .unwrap();
        form.set_field("Цена", Value::Number(10.0)).unwrap();
        form.write(&mut db).unwrap();

        let item = db.catalog_item("Товары", &form.number).unwrap();
        assert_eq!(item.description, "Товар А");
        assert_eq!(item.attrs.get("Артикул"), Some(&Value::String("A-1".into())));
        assert_eq!(item.attrs.get("Цена"), Some(&Value::Number(10.0)));
    }

    #[test]
    fn default_document_form_supports_tabular_sections() {
        let mut db = Db::new(plain_config());
        let mut form = ItemForm::new_document(&db, "Счета").unwrap();
        assert!(form.model.attribute("Номер").is_some());
        assert!(form.model.attribute("Дата").is_some());
        assert!(form.model.attribute("Проведен").is_some());
        assert_eq!(form.model.element("Строки").unwrap().children.len(), 3);

        form.set_field("Дата", Value::String("17.12.2026 12:00:00".into()))
            .unwrap();
        let row = form.add_table_row("Строки").unwrap();
        form.set_cell("Строки", row, "Сумма", Value::Number(42.0))
            .unwrap();
        form.write(&mut db).unwrap();

        let reopened = ItemForm::open_document(&db, "Счета", &form.number).unwrap();
        assert_eq!(reopened.table_rows("Строки").len(), 1);
        assert_eq!(
            reopened.table_rows("Строки")[0].get("Сумма"),
            Some(&Value::Number(42.0))
        );
    }

    #[test]
    fn configured_form_preferred_in_runtime() {
        let db = demo_db();
        let item = ItemForm::new_catalog(&db, "Номенклатура").unwrap();
        assert_eq!(item.model.title, "ФормаЭлемента");
        let list = ListForm::open(&db, "Номенклатура").unwrap();
        assert_eq!(list.model.title, "ФормаСписка");
        assert!(!crate::forms::default_forms::uses_default_list_form(
            db.config.object("Номенклатура").unwrap()
        ));
    }

    fn add_catalog_items(db: &mut Db, names: &[&str]) -> Vec<String> {
        let mut codes = Vec::new();
        for name in names {
            let mut form = ItemForm::new_catalog(db, "Номенклатура").unwrap();
            form.set_field("Наименование", Value::String((*name).into()))
                .unwrap();
            form.write(db).unwrap();
            codes.push(form.number);
        }
        codes
    }

    #[test]
    fn list_filter_eq_and_not_eq() {
        let mut db = demo_db();
        add_catalog_items(&mut db, &["Яблоко", "Банан", "Яблочный сок"]);
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();

        list.add_filter("Наименование", Value::String("яблоко".into()), CompareOp::Eq);
        assert_eq!(list.filters().len(), 1);
        assert_eq!(list.filtered_rows(), vec![0]);

        list.clear_filters();
        list.add_filter(
            "Наименование",
            Value::String("Яблоко".into()),
            CompareOp::NotEq,
        );
        assert_eq!(list.filtered_rows(), vec![1, 2]);

        list.clear_filters();
        assert!(list.filters().is_empty());
        assert_eq!(list.filtered_rows(), vec![0, 1, 2]);
    }

    #[test]
    fn list_filter_contains_and_multiple_filters() {
        let mut db = demo_db();
        add_catalog_items(&mut db, &["Яблоко", "Банан", "Яблочный сок"]);
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();

        list.add_filter("Наименование", Value::String("ябло".into()), CompareOp::Contains);
        assert_eq!(list.filtered_rows(), vec![0, 2]);

        // Filters are ANDed.
        list.add_filter("Наименование", Value::String("сок".into()), CompareOp::Contains);
        assert_eq!(list.filtered_rows(), vec![2]);

        list.clear_filters();
        list.add_filter("Код", Value::String("000000002".into()), CompareOp::Eq);
        assert_eq!(list.filtered_rows(), vec![1]);
    }

    #[test]
    fn list_sort_ascending_and_descending() {
        let mut db = demo_db();
        add_catalog_items(&mut db, &["Яблоко", "Банан", "Яблочный сок"]);
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();

        list.set_sort("Наименование", true);
        assert_eq!(list.filtered_rows(), vec![1, 0, 2]);
        list.set_sort("Наименование", false);
        assert_eq!(list.filtered_rows(), vec![2, 0, 1]);
        list.clear_sort();
        assert_eq!(list.filtered_rows(), vec![0, 1, 2]);
    }

    #[test]
    fn list_sort_by_number_attribute_is_numeric() {
        let mut db = demo_db();
        for (name, price) in [("Дешёвый", 2.0), ("Дорогой", 10.0), ("Средний", 5.0)] {
            let mut form = ItemForm::new_catalog(&db, "Номенклатура").unwrap();
            form.set_field("Наименование", Value::String(name.into()))
                .unwrap();
            form.set_field("Цена", Value::Number(price)).unwrap();
            form.write(&mut db).unwrap();
        }
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();
        list.set_sort("Цена", true);
        assert_eq!(list.filtered_rows(), vec![0, 2, 1]); // 2 < 5 < 10
    }

    #[test]
    fn list_search_across_displayed_columns() {
        let mut db = demo_db();
        add_catalog_items(&mut db, &["Яблоко", "Банан", "Яблочный сок"]);
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();

        list.set_search("банан");
        assert_eq!(list.filtered_rows(), vec![1]);
        list.set_search("000000003");
        assert_eq!(list.filtered_rows(), vec![2]);
        list.set_search("ЯБЛОЧНЫЙ");
        assert_eq!(list.filtered_rows(), vec![2]);
        list.set_search("");
        assert_eq!(list.filtered_rows(), vec![0, 1, 2]);
    }

    #[test]
    fn list_filter_search_and_sort_combined() {
        let mut db = demo_db();
        add_catalog_items(
            &mut db,
            &["Яблоко", "Яблочный сок", "Яблочный пирог", "Банан"],
        );
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();

        list.add_filter("Наименование", Value::String("яблоч".into()), CompareOp::Contains);
        list.set_search("ый");
        list.set_sort("Наименование", false);
        assert_eq!(list.filtered_rows(), vec![1, 2]);
        let descriptions: Vec<&str> = list
            .visible_rows()
            .iter()
            .map(|r| r.description.as_str())
            .collect();
        assert_eq!(descriptions, vec!["Яблочный сок", "Яблочный пирог"]);
    }

    #[test]
    fn list_empty_result() {
        let mut db = demo_db();
        add_catalog_items(&mut db, &["Яблоко", "Банан"]);
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();
        list.add_filter(
            "Наименование",
            Value::String("нет такого".into()),
            CompareOp::Contains,
        );
        assert!(list.filtered_rows().is_empty());
        assert!(list.visible_rows().is_empty());
        list.clear_filters();
        assert_eq!(list.filtered_rows().len(), 2);
    }

    #[test]
    fn list_selection_stable_by_key_after_filtering() {
        let mut db = demo_db();
        let codes = add_catalog_items(&mut db, &["Яблоко", "Банан", "Яблочный сок"]);
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();

        list.add_filter("Наименование", Value::String("яблоч".into()), CompareOp::Contains);
        list.set_sort("Наименование", false);
        assert!(list.select_by_key(&codes[0]));
        assert_eq!(list.selected_key(), Some(codes[0].as_str()));

        // Re-sorting does not move the selection: it is an index into `rows`.
        list.set_sort("Наименование", true);
        assert_eq!(list.selected_key(), Some(codes[0].as_str()));
        let opened = list.open_selected(&db).unwrap();
        assert_eq!(opened.number, codes[0]);

        assert!(!list.select_by_key("нет такого"));
        assert!(list.selected_row().is_none());
    }

    #[test]
    fn list_document_filter_search_and_date_sort() {
        let mut db = demo_db();
        let nom = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        let mut first = ItemForm::new_document(&db, "Заказы").unwrap();
        first
            .set_field("Дата", Value::String("10.01.2026 10:00:00".into()))
            .unwrap();
        fill_document(&mut first, &nom);
        first.write(&mut db).unwrap();
        first.post(&mut db).unwrap();

        let mut second = ItemForm::new_document(&db, "Заказы").unwrap();
        second
            .set_field("Дата", Value::String("05.02.2026 12:00:00".into()))
            .unwrap();
        fill_document(&mut second, &nom);
        second.write(&mut db).unwrap();

        let mut list = ListForm::open(&db, "Заказы").unwrap();
        list.add_filter("Проведен", Value::Bool(true), CompareOp::Eq);
        assert_eq!(list.filtered_rows(), vec![0]);

        list.clear_filters();
        list.set_search("05.02.2026");
        assert_eq!(list.filtered_rows(), vec![1]);

        list.set_search("");
        list.set_sort("Дата", true);
        assert_eq!(list.filtered_rows(), vec![0, 1]);
    }

    #[test]
    fn choice_form_selects_and_returns_ref() {
        let mut db = demo_db();
        let codes = add_catalog_items(&mut db, &["Товар А", "Товар Б", "Товар В"]);
        let mut choice = ChoiceForm::open(&db, "Номенклатура").unwrap();
        assert_eq!(choice.list.model.kind, crate::meta::FormKind::Choice);
        assert!(matches!(choice.choose(), Err(FormError::NoRecord)));

        choice.set_search("Б");
        assert_eq!(choice.list.filtered_rows(), vec![1]);
        assert!(choice.select_by_key(&codes[1]));
        assert_eq!(choice.choose().unwrap(), Ref::new("Номенклатура", &codes[1]));
        assert_eq!(
            choice.selected_value(),
            Some(Value::Ref(Ref::new("Номенклатура", &codes[1])))
        );

        choice.set_search("");
        choice.add_filter(
            "Наименование",
            Value::String("Товар В".into()),
            CompareOp::Eq,
        );
        assert_eq!(choice.filters().len(), 1);
        assert!(choice.select_by_key(&codes[2]));
        assert_eq!(choice.selected_row().unwrap().description, "Товар В");

        choice.clear_filters();
        choice.set_sort("Наименование", false);
        assert_eq!(choice.visible_rows()[0].description, "Товар В");
        choice.clear_sort();
        choice.refresh(&db);
        assert_eq!(choice.list.rows.len(), 3);
    }

    // ---- Register list form -------------------------------------------------

    /// Demo configuration plus a periodic and a non-periodic information
    /// register, and the order -> ОстаткиТоваров posting rule.
    fn register_db() -> Db {
        let mut config = demo_configuration();
        config
            .objects
            .push(crate::meta::demo::demo_information_register());
        let mut non_periodic = crate::meta::demo::demo_information_register();
        non_periodic.name = "Склады".into();
        non_periodic.synonym = "Склады".into();
        non_periodic.periodic = false;
        config.objects.push(non_periodic);
        let mut db = Db::new(config);
        db.add_posting_rule(PostingRule {
            document: "Заказы".into(),
            tabular_section: "Товары".into(),
            register: "ОстаткиТоваров".into(),
            dim_map: vec![("Номенклатура".into(), "Номенклатура".into())],
            resource_map: vec![("Количество".into(), "Количество".into())],
        });
        db
    }

    fn post_order(db: &mut Db, date: &str, nom: &Ref, qty: f64) -> String {
        let mut form = ItemForm::new_document(db, "Заказы").unwrap();
        form.set_field("Дата", Value::String(date.into()))
            .unwrap();
        let row = form.add_table_row("Товары").unwrap();
        form.set_cell("Товары", row, "Номенклатура", Value::Ref(nom.clone()))
            .unwrap();
        form.set_cell("Товары", row, "Количество", Value::Number(qty))
            .unwrap();
        form.write(db).unwrap();
        form.post(db).unwrap();
        form.number
    }

    fn information_record(
        period: Option<&str>,
        currency: &str,
        rate: f64,
    ) -> crate::core::InformationRecord {
        crate::core::InformationRecord {
            period: period.map(str::to_string),
            recorder: None,
            dims: RowMap::from([("Валюта".into(), Value::String(currency.into()))]),
            resources: RowMap::from([("Курс".into(), Value::Number(rate))]),
        }
    }

    #[test]
    fn register_list_accumulation_row_from_posted_document() {
        let mut db = register_db();
        let nom = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        let number = post_order(&mut db, "15.12.2026 13:19:13", &nom, 3.0);

        let form = RegisterListForm::open(&db, "ОстаткиТоваров").unwrap();
        assert_eq!(form.title(), "Остатки товаров");
        assert!(form.list.model.commands.is_empty());
        assert_eq!(form.list.rows.len(), 1);
        let row = &form.list.rows[0];
        assert_eq!(row.date, "15.12.2026 13:19:13");
        assert_eq!(
            row.values.get("Период"),
            Some(&Value::Date("15.12.2026 13:19:13".into()))
        );
        assert_eq!(
            row.values.get("Регистратор"),
            Some(&Value::Ref(Ref::new("Заказы", &number)))
        );
        assert_eq!(row.values.get("Номенклатура"), Some(&Value::Ref(nom)));
        assert_eq!(row.values.get("Количество"), Some(&Value::Number(3.0)));
        assert_eq!(form.filtered_rows(), vec![0]);
    }

    #[test]
    fn register_list_filter_by_dimension() {
        let mut db = register_db();
        let a = db
            .create_catalog_item("Номенклатура", "", "Товар А")
            .unwrap();
        let b = db
            .create_catalog_item("Номенклатура", "", "Товар Б")
            .unwrap();
        post_order(&mut db, "10.01.2026 10:00:00", &a, 1.0);
        post_order(&mut db, "11.01.2026 10:00:00", &b, 2.0);

        let mut form = RegisterListForm::open(&db, "ОстаткиТоваров").unwrap();
        assert_eq!(form.list.rows.len(), 2);
        form.add_filter("Номенклатура", Value::Ref(b), CompareOp::Eq);
        assert_eq!(form.filters().len(), 1);
        assert_eq!(form.filtered_rows(), vec![1]);
        assert_eq!(
            form.visible_rows()[0].values.get("Количество"),
            Some(&Value::Number(2.0))
        );
    }

    #[test]
    fn register_list_search_by_registrar() {
        let mut db = register_db();
        let nom = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        post_order(&mut db, "10.01.2026 10:00:00", &nom, 1.0);
        let second = post_order(&mut db, "11.01.2026 10:00:00", &nom, 2.0);

        let mut form = RegisterListForm::open(&db, "ОстаткиТоваров").unwrap();
        // `Регистратор` text is the document number; the second number is not
        // a substring of the dimension code, so only its row matches.
        form.set_search(&second);
        assert_eq!(form.filtered_rows(), vec![1]);
        form.set_search("");
        form.add_filter(
            "Регистратор",
            Value::Ref(Ref::new("Заказы", &second)),
            CompareOp::Eq,
        );
        assert_eq!(form.filtered_rows(), vec![1]);
        form.clear_filters();
        assert_eq!(form.filtered_rows(), vec![0, 1]);
    }

    #[test]
    fn register_list_sort_by_resource() {
        let mut db = register_db();
        let nom = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        for (date, qty) in [
            ("10.01.2026 10:00:00", 5.0),
            ("11.01.2026 10:00:00", 2.0),
            ("12.01.2026 10:00:00", 10.0),
        ] {
            post_order(&mut db, date, &nom, qty);
        }

        let mut form = RegisterListForm::open(&db, "ОстаткиТоваров").unwrap();
        form.set_sort("Количество", true);
        assert_eq!(form.filtered_rows(), vec![1, 0, 2]); // 2 < 5 < 10
        form.set_sort("Количество", false);
        assert_eq!(form.filtered_rows(), vec![2, 0, 1]);
        form.clear_sort();
        assert_eq!(form.filtered_rows(), vec![0, 1, 2]);
    }

    #[test]
    fn register_list_information_periodic_rows() {
        let mut db = register_db();
        db.write_information_record(
            "КурсыВалют",
            information_record(Some("01.01.2026 00:00:00"), "USD", 90.5),
        )
        .unwrap();
        db.write_information_record(
            "КурсыВалют",
            information_record(Some("02.01.2026 00:00:00"), "USD", 91.0),
        )
        .unwrap();

        let form = RegisterListForm::open(&db, "КурсыВалют").unwrap();
        assert_eq!(form.list.rows.len(), 2);
        let row = &form.list.rows[0];
        assert_eq!(row.date, "01.01.2026 00:00:00");
        assert_eq!(
            row.values.get("Период"),
            Some(&Value::Date("01.01.2026 00:00:00".into()))
        );
        assert_eq!(
            row.values.get("Валюта"),
            Some(&Value::String("USD".into()))
        );
        assert_eq!(row.values.get("Курс"), Some(&Value::Number(90.5)));
    }

    #[test]
    fn register_list_information_non_periodic_rows() {
        let mut db = register_db();
        db.write_information_record(
            "Склады",
            information_record(Some("01.01.2026 00:00:00"), "EUR", 100.0),
        )
        .unwrap();

        let form = RegisterListForm::open(&db, "Склады").unwrap();
        assert_eq!(form.list.rows.len(), 1);
        let row = &form.list.rows[0];
        // Non-periodic registers ignore the period and have no Период column.
        assert!(row.date.is_empty());
        assert!(!row.values.contains_key("Период"));
        assert_eq!(
            row.values.get("Валюта"),
            Some(&Value::String("EUR".into()))
        );
        assert_eq!(row.values.get("Курс"), Some(&Value::Number(100.0)));
    }

    #[test]
    fn register_list_empty_register() {
        let db = register_db();
        let form = RegisterListForm::open(&db, "ОстаткиТоваров").unwrap();
        assert!(form.list.rows.is_empty());
        assert!(form.filtered_rows().is_empty());
        assert!(form.visible_rows().is_empty());
        assert!(form.selected_row().is_none());
    }

    #[test]
    fn register_list_unknown_register_errors() {
        let db = register_db();
        assert!(matches!(
            RegisterListForm::open(&db, "НетТакого"),
            Err(FormError::Db(DbError::ObjectNotFound(_)))
        ));
        // A catalog is not a register.
        assert!(matches!(
            RegisterListForm::open(&db, "Номенклатура"),
            Err(FormError::Db(DbError::NotARegister(_)))
        ));
    }

    #[test]
    fn register_list_selection_stable_after_filtering() {
        let mut db = register_db();
        let a = db
            .create_catalog_item("Номенклатура", "", "Товар А")
            .unwrap();
        let b = db
            .create_catalog_item("Номенклатура", "", "Товар Б")
            .unwrap();
        post_order(&mut db, "10.01.2026 10:00:00", &a, 1.0);
        post_order(&mut db, "11.01.2026 10:00:00", &b, 2.0);

        let mut form = RegisterListForm::open(&db, "ОстаткиТоваров").unwrap();
        let key = form.list.rows[1].key.clone();
        assert!(form.select_by_key(&key));
        form.add_filter("Номенклатура", Value::Ref(a), CompareOp::Eq);
        assert_eq!(form.filtered_rows(), vec![0]);
        // Selection is an index into `rows`, unaffected by the filter.
        assert_eq!(form.selected_key(), Some(key.as_str()));
        form.clear_filters();
        form.set_sort("Количество", false);
        assert_eq!(form.selected_key(), Some(key.as_str()));
    }

    #[test]
    fn list_filtered_cache_reuses_result_until_inputs_change() {
        let mut db = demo_db();
        add_catalog_items(&mut db, &["Яблоко", "Банан", "Яблочный сок"]);
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();

        // Identity view: one allocation, then the same shared vector.
        let first = list.filtered_indices();
        assert_eq!(*first, vec![0, 1, 2]);
        let second = list.filtered_indices();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(list.filtered_rows(), vec![0, 1, 2]);

        // Direct mutation of `search` (as the GUI does) invalidates.
        list.search = "банан".into();
        let searched = list.filtered_indices();
        assert!(!Arc::ptr_eq(&second, &searched));
        assert_eq!(*searched, vec![1]);
        let repeated = list.filtered_indices();
        assert!(Arc::ptr_eq(&searched, &repeated));

        // Direct mutation of the legacy quick filter.
        list.search.clear();
        list.filter = "000000002".into();
        let quick = list.filtered_indices();
        assert_eq!(*quick, vec![1]);
        assert!(Arc::ptr_eq(&quick, &list.filtered_indices()));
        list.filter.clear();
        assert_eq!(list.filtered_rows(), vec![0, 1, 2]);

        // Direct mutation of `sort`.
        list.sort = Some(ListSort {
            field: "Наименование".into(),
            ascending: false,
        });
        let sorted = list.filtered_indices();
        assert_eq!(*sorted, vec![2, 0, 1]);
        assert!(Arc::ptr_eq(&sorted, &list.filtered_indices()));
        list.sort.as_mut().unwrap().ascending = true;
        assert_eq!(list.filtered_rows(), vec![1, 0, 2]);

        // Structured filters (via API and direct vec mutation).
        list.clear_sort();
        list.add_filter(
            "Наименование",
            Value::String("ябло".into()),
            CompareOp::Contains,
        );
        assert_eq!(list.filtered_rows(), vec![0, 2]);
        assert_eq!(list.filtered_rows(), vec![0, 2]);
        list.filters.clear();
        assert_eq!(list.filtered_rows(), vec![0, 1, 2]);
    }

    #[test]
    fn list_filtered_cache_tracks_direct_row_mutations() {
        let mut db = demo_db();
        add_catalog_items(&mut db, &["Яблоко", "Банан"]);
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();

        list.add_filter("ПометкаУдаления", Value::Bool(true), CompareOp::Eq);
        assert!(list.filtered_rows().is_empty());
        assert!(list.filtered_indices().is_empty());

        // Direct mutation of `rows[i].marked` invalidates the cache.
        list.rows[0].marked = true;
        assert_eq!(list.filtered_rows(), vec![0]);
        let marked_cache = list.filtered_indices();
        assert!(Arc::ptr_eq(&marked_cache, &list.filtered_indices()));
        list.rows[0].marked = false;
        assert!(list.filtered_rows().is_empty());

        // Direct mutation of description / key is visible to search.
        list.clear_filters();
        list.search = "банан".into();
        assert_eq!(list.filtered_rows(), vec![1]);
        list.rows[0].description = "Банан".into();
        assert_eq!(list.filtered_rows(), vec![0, 1]);
        list.rows[0].description = "Яблоко".into();
        list.search = "000000099".into();
        list.rows[1].key = "000000099".into();
        assert_eq!(list.filtered_rows(), vec![1]);
        list.rows[0].key = "000000099".into();
        assert_eq!(list.filtered_rows(), vec![0, 1]);

        // Direct mutation of the row's attribute map is visible to filters.
        list.search.clear();
        list.add_filter("Цена", Value::Number(5.0), CompareOp::Eq);
        assert!(list.filtered_rows().is_empty());
        list.rows[1]
            .values
            .insert("Цена".into(), Value::Number(5.0));
        assert_eq!(list.filtered_rows(), vec![1]);
    }

    #[test]
    fn list_filtered_cache_tracks_rows_added_removed_cleared_and_refreshed() {
        let mut db = demo_db();
        add_catalog_items(&mut db, &["Яблоко", "Банан"]);
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();

        let base = list.filtered_indices();
        assert_eq!(*base, vec![0, 1]);

        let mut extra = list.rows[0].clone();
        extra.key = "000000003".into();
        extra.description = "Вишня".into();
        list.rows.push(extra);
        list.search = "вишня".into();
        assert_eq!(list.filtered_rows(), vec![2]);
        list.search.clear();
        assert_eq!(list.filtered_rows(), vec![0, 1, 2]);

        list.rows.pop();
        assert_eq!(list.filtered_rows(), vec![0, 1]);
        list.rows.clear();
        assert!(list.filtered_rows().is_empty());
        assert!(!Arc::ptr_eq(&base, &list.filtered_indices()));

        // Refresh from the database rebuilds the cache for the new rows.
        add_catalog_items(&mut db, &["Яблоко", "Банан", "Вишня"]);
        list.refresh(&db);
        assert_eq!(list.filtered_rows(), vec![0, 1, 2, 3, 4]);
        list.set_search("000000004");
        assert_eq!(list.filtered_rows(), vec![3]);
    }

    #[test]
    fn register_list_filtered_indices_cache_tracks_changes() {
        let mut db = register_db();
        let nom = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        post_order(&mut db, "10.01.2026 10:00:00", &nom, 1.0);
        post_order(&mut db, "11.01.2026 10:00:00", &nom, 2.0);
        let mut form = RegisterListForm::open(&db, "ОстаткиТоваров").unwrap();

        let first = form.filtered_indices();
        assert_eq!(*first, vec![0, 1]);
        assert!(Arc::ptr_eq(&first, &form.filtered_indices()));

        form.set_search("11.01.2026");
        assert_eq!(form.filtered_rows(), vec![1]);
        assert_eq!(form.filtered_rows(), vec![1]);

        form.set_search("");
        form.set_sort("Количество", false);
        assert_eq!(form.filtered_rows(), vec![1, 0]);

        // A refreshed register list reflects newly posted movements.
        post_order(&mut db, "12.01.2026 10:00:00", &nom, 3.0);
        form.refresh(&db);
        form.clear_sort();
        assert_eq!(form.filtered_rows(), vec![0, 1, 2]);
    }

    #[test]
    fn list_forms_are_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<ListForm>();
        assert_send_sync::<RegisterListForm>();
        assert_send_sync::<ChoiceForm>();
    }

    fn db_with_form_users() -> Db {
        use crate::meta::rights::{Right, RightsManager, Role, User};
        let mut db = demo_db();
        if db.config.object("КурсыВалют").is_none() {
            db.config
                .objects
                .push(crate::meta::demo::demo_information_register());
            db.information_registers
                .insert("КурсыВалют".into(), Vec::new());
        }
        let mut manager = RightsManager::new();

        let mut reader = Role::new("Чтение");
        reader.grant_object("Номенклатура", Right::Read);
        reader.grant_object("Заказы", Right::Read);
        reader.grant_object("ОстаткиТоваров", Right::Read);
        manager.add_role(reader).unwrap();

        let mut catalog = Role::new("Каталог");
        catalog.grant_object("Номенклатура", Right::Read);
        catalog.grant_object("Номенклатура", Right::Insert);
        catalog.grant_object("Заказы", Right::Read);
        manager.add_role(catalog).unwrap();

        let mut deleter = Role::new("Удаляющий");
        deleter.grant_object("Заказы", Right::Read);
        deleter.grant_object("Заказы", Right::Delete);
        deleter.grant_object("Номенклатура", Right::Read);
        deleter.grant_object("Номенклатура", Right::Delete);
        manager.add_role(deleter).unwrap();

        manager.add_role(Role::new("БезПрав")).unwrap();

        let mut admin = Role::new("Администратор");
        admin.grant(Right::Administration);
        manager.add_role(admin).unwrap();

        manager
            .add_user(User::new("Читатель").with_role("Чтение"))
            .unwrap();
        manager
            .add_user(User::new("БезПрав").with_role("БезПрав"))
            .unwrap();
        manager
            .add_user(User::new("Каталог").with_role("Каталог"))
            .unwrap();
        manager
            .add_user(User::new("Удаляющий").with_role("Удаляющий"))
            .unwrap();
        manager
            .add_user(User::new("Админ").with_role("Администратор"))
            .unwrap();
        db.rights = manager;
        db
    }

    fn is_denied(result: Result<impl std::fmt::Debug, FormError>, right: &str) -> bool {
        match result {
            Err(FormError::Db(DbError::PermissionDenied { right: got, .. })) => got == right,
            _ => false,
        }
    }

    #[test]
    fn forms_enforce_read_and_insert_rights() {
        let mut db = db_with_form_users();
        db.authenticate("Админ").unwrap();
        let nom = db
            .create_catalog_item("Номенклатура", "", "Товар")
            .unwrap();
        let mut doc = db.new_document("Заказы").unwrap();
        let mut row = TabularRow::new();
        row.insert("Номенклатура".into(), Value::Ref(nom.clone()));
        doc.tabular_rows_mut("Товары").push(row);
        db.save_document("Заказы", doc).unwrap();

        // Anonymous session: every form open/create is denied.
        db.logout();
        assert!(is_denied(
            ItemForm::new_document(&db, "Заказы").map(|_| ()),
            "Insert"
        ));
        assert!(is_denied(
            ItemForm::new_catalog(&db, "Номенклатура").map(|_| ()),
            "Insert"
        ));
        assert!(is_denied(
            ItemForm::open_document(&db, "Заказы", "00000001").map(|_| ()),
            "Read"
        ));
        assert!(is_denied(
            ItemForm::open_catalog(&db, "Номенклатура", "000000001").map(|_| ()),
            "Read"
        ));
        assert!(is_denied(
            ListForm::open(&db, "Номенклатура").map(|_| ()),
            "Read"
        ));
        assert!(is_denied(
            RegisterListForm::open(&db, "ОстаткиТоваров").map(|_| ()),
            "Read"
        ));
        assert!(is_denied(
            ChoiceForm::open(&db, "Номенклатура").map(|_| ()),
            "Read"
        ));

        // Read-only user can open lists/items, but cannot create.
        db.authenticate("Читатель").unwrap();
        assert!(ListForm::open(&db, "Номенклатура").is_ok());
        assert!(ListForm::open(&db, "Заказы").is_ok());
        assert!(ItemForm::open_catalog(&db, "Номенклатура", "000000001").is_ok());
        assert!(ItemForm::open_document(&db, "Заказы", "00000001").is_ok());
        assert!(ChoiceForm::open(&db, "Номенклатура").is_ok());
        assert!(RegisterListForm::open(&db, "ОстаткиТоваров").is_ok());
        assert!(is_denied(
            RegisterListForm::open(&db, "КурсыВалют").map(|_| ()),
            "Read"
        ));
        assert!(is_denied(
            ItemForm::new_catalog(&db, "Номенклатура").map(|_| ()),
            "Insert"
        ));
        assert!(is_denied(
            ItemForm::new_document(&db, "Заказы").map(|_| ()),
            "Insert"
        ));
        db.logout();
        db.authenticate("БезПрав").unwrap();
        assert!(is_denied(
            ListForm::open(&db, "Номенклатура").map(|_| ()),
            "Read"
        ));
        assert!(is_denied(
            ChoiceForm::open(&db, "Номенклатура").map(|_| ()),
            "Read"
        ));
        assert!(is_denied(
            RegisterListForm::open(&db, "ОстаткиТоваров").map(|_| ()),
            "Read"
        ));
    }

    #[test]
    fn forms_enforce_update_and_delete_rights() {
        let mut db = db_with_form_users();
        db.authenticate("Админ").unwrap();
        db.create_catalog_item("Номенклатура", "", "Товар").unwrap();
        db.create_catalog_item("Номенклатура", "", "Второй").unwrap();
        db.save_document("Заказы", db.new_document("Заказы").unwrap()).unwrap();

        // Catalog writer may insert, but updating an existing item needs Update.
        db.logout();
        db.authenticate("Каталог").unwrap();
        let mut existing = ItemForm::open_catalog(&db, "Номенклатура", "000000001").unwrap();
        existing
            .set_field("Наименование", Value::String("Изменено".into()))
            .unwrap();
        let err = existing.write(&mut db).unwrap_err();
        assert!(
            matches!(&err, FormError::Db(DbError::PermissionDenied { right, .. }) if right == "Update"),
            "{:?}",
            err
        );
        assert_eq!(
            db.catalog_item("Номенклатура", "000000001")
                .unwrap()
                .description,
            "Товар"
        );

        let mut fresh = ItemForm::new_catalog(&db, "Номенклатура").unwrap();
        fresh
            .set_field("Наименование", Value::String("Новый".into()))
            .unwrap();
        fresh.write(&mut db).unwrap();
        assert_eq!(db.catalog_items("Номенклатура").len(), 3);

        // Deleting a catalog item without Delete is refused.
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();
        list.select_by_key("000000001");
        let err = list.delete_selected(&mut db).unwrap_err();
        assert!(
            matches!(&err, FormError::Db(DbError::PermissionDenied { right, .. }) if right == "Delete"),
            "{:?}",
            err
        );
        assert!(db.catalog_item("Номенклатура", "000000001").is_some());

        // Deleting (marking) a document without Delete is refused.
        let mut docs = ListForm::open(&db, "Заказы").unwrap();
        docs.select_by_key("00000001");
        let err = docs.delete_selected(&mut db).unwrap_err();
        assert!(
            matches!(&err, FormError::Db(DbError::PermissionDenied { right, .. }) if right == "Delete"),
            "{:?}",
            err
        );
        assert!(!db.document("Заказы", "00000001").unwrap().marked);

        // A role with Delete may mark the document and delete a catalog item.
        db.logout();
        db.authenticate("Удаляющий").unwrap();
        let mut docs = ListForm::open(&db, "Заказы").unwrap();
        docs.select_by_key("00000001");
        docs.delete_selected(&mut db).unwrap();
        assert!(db.document("Заказы", "00000001").unwrap().marked);
        let mut items = ListForm::open(&db, "Номенклатура").unwrap();
        items.select_by_key("000000002");
        items.delete_selected(&mut db).unwrap();
        assert!(db.catalog_item("Номенклатура", "000000002").is_none());
    }

    #[test]
    fn list_form_uses_layout_columns_titles_sorting_and_commands() {
        use crate::meta::form_layout::{
            FormLayout, FormLayoutAttribute, FormLayoutCommand, FormLayoutElement,
            FormLayoutElementKind as K,
        };
        use crate::meta::{FormKind, FormMeta};
        let mut db = demo_db();
        add_catalog_items(&mut db, &["Яблоко", "Банан", "Яблоко", "Вишня"]);

        let el = |tag: i64,
                  name: &str,
                  parent: Option<usize>,
                  kind: K,
                  title: Option<&str>,
                  path: Option<&str>| FormLayoutElement {
            tag,
            name: name.into(),
            parent,
            kind,
            title: title.map(str::to_string),
            data_path: path.map(str::to_string),
            ..Default::default()
        };
        let mut button = el(29, "КомандаПроверка", None, K::Button, None, None);
        button.command = Some("Проверка".into());
        let layout = FormLayout {
            title: Some("Список товаров".into()),
            attributes: vec![FormLayoutAttribute {
                id: 1,
                name: "Список".into(),
                title: None,
                ty_hint: Some("DynamicList".into()),
                main: true,
                columns: Vec::new(),
            }],
            commands: vec![FormLayoutCommand {
                id: 6,
                name: "Проверка".into(),
                title: "Проверить".into(),
                tooltip: None,
                action: Some("Проверка".into()),
                visible: None,
                enabled: None,
            }],
            elements: vec![
                el(55, "Список", None, K::Table, None, Some("Список")),
                el(
                    37,
                    "Наименование",
                    Some(0),
                    K::Field,
                    Some("Товар"),
                    Some("Список.Наименование"),
                ),
                el(
                    37,
                    "Код",
                    Some(0),
                    K::Field,
                    Some("Артикул"),
                    Some("Список.Код"),
                ),
                button,
            ],
            module: "Процедура КомандаПроверка(Команда)\n    Сообщить(\"проверено\");\nКонецПроцедуры".into(),
            ..Default::default()
        };
        let meta = FormMeta {
            name: "ФормаСписка".into(),
            kind: FormKind::List,
            module: String::new(),
            layout: Some(layout),
        };
        if let Some(obj) = db
            .config
            .objects
            .iter_mut()
            .find(|o| o.name == "Номенклатура")
        {
            obj.forms.retain(|f| f.kind != FormKind::List);
            obj.forms.push(meta);
        }

        let mut list = ListForm::open(&db, "Номенклатура").unwrap();
        assert_eq!(list.model.title, "Список товаров");
        assert!(list.model.dynamic_list);
        let columns = list.columns();
        assert_eq!(
            columns
                .iter()
                .map(|c| (c.key.as_str(), c.title.as_str()))
                .collect::<Vec<_>>(),
            vec![("Наименование", "Товар"), ("Код", "Артикул")]
        );
        // Layout commands are preserved together with their module handlers.
        let command = list
            .model
            .commands
            .iter()
            .find(|c| c.name == "КомандаПроверка")
            .expect("layout command preserved");
        assert_eq!(command.title, "Проверить");
        assert_eq!(command.action, "проверка");
        assert!(list.model.command_handler("проверка").is_some());
        list.apply_command("проверка", &mut db).unwrap();

        // Sort by the layout column key (ascending -> descending -> reset).
        assert_eq!(list.toggle_sort("Наименование"), Some(true));
        assert_eq!(list.filtered_rows(), vec![1, 3, 0, 2]);
        assert_eq!(list.toggle_sort("Наименование"), Some(false));
        assert_eq!(list.filtered_rows(), vec![0, 2, 3, 1]);
        assert_eq!(list.toggle_sort("Наименование"), None);
        assert_eq!(list.filtered_rows(), vec![0, 1, 2, 3]);
        assert_eq!(list.sort_direction("Наименование"), None);

        // Multiple sort keys: description ascending, code descending.
        list.set_sorts(vec![
            ListSort {
                field: "Наименование".into(),
                ascending: true,
            },
            ListSort {
                field: "Код".into(),
                ascending: false,
            },
        ]);
        assert_eq!(list.filtered_rows(), vec![1, 3, 2, 0]);
        assert_eq!(list.sort_keys().len(), 2);
        list.clear_sort();
        assert!(list.sort_keys().is_empty());

        // Structured filters + global search over the layout columns.
        list.add_filter("Наименование", Value::String("ябло".into()), CompareOp::Contains);
        assert_eq!(list.filtered_rows(), vec![0, 2]);
        list.set_search("000000003");
        assert_eq!(list.filtered_rows(), vec![2]);
        list.clear_filters();
        list.set_search("");
        assert_eq!(list.filtered_rows(), vec![0, 1, 2, 3]);
    }

    // ---- W20-B: extended comparisons, list settings, filter panel ---------

    #[test]
    fn compare_op_keys_and_labels_cover_extended_operators() {
        assert_eq!(CompareOp::ALL.len(), 8);
        for op in CompareOp::ALL {
            assert_eq!(CompareOp::from_key(op.key()), Some(op));
            assert!(!op.label_ru().is_empty());
        }
        assert_eq!(CompareOp::from_key(">"), Some(CompareOp::More));
        assert_eq!(CompareOp::from_key("starts_with"), Some(CompareOp::StartsWith));
        assert_eq!(CompareOp::from_key("неизвестно"), None);
    }

    #[test]
    fn list_extended_filters_compare_numbers_strings_booleans_and_dates() {
        let mut db = demo_db();
        for (name, price) in [("Яблоко", 10.0), ("Банан", 5.0), ("Яблочный сок", 20.0), ("Апельсин", 5.5)] {
            let mut form = ItemForm::new_catalog(&db, "Номенклатура").unwrap();
            form.set_field("Наименование", Value::String(name.into()))
                .unwrap();
            form.set_field("Цена", Value::Number(price)).unwrap();
            form.write(&mut db).unwrap();
        }
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();

        // Strings: case-insensitive starts-with / contains.
        list.add_filter("Наименование", Value::String("ябло".into()), CompareOp::StartsWith);
        assert_eq!(list.filtered_rows(), vec![0, 2]);
        list.clear_filters();
        list.add_filter("Наименование", Value::String("СОК".into()), CompareOp::Contains);
        assert_eq!(list.filtered_rows(), vec![2]);

        // Numbers: greater / greater-or-equal / less / less-or-equal.
        list.clear_filters();
        list.add_filter("Цена", Value::Number(10.0), CompareOp::More);
        assert_eq!(list.filtered_rows(), vec![2]);
        list.clear_filters();
        list.add_filter("Цена", Value::Number(10.0), CompareOp::MoreEq);
        assert_eq!(list.filtered_rows(), vec![0, 2]);
        list.clear_filters();
        list.add_filter("Цена", Value::Number(10.0), CompareOp::Less);
        assert_eq!(list.filtered_rows(), vec![1, 3]);
        list.clear_filters();
        list.add_filter("Цена", Value::Number(5.5), CompareOp::LessEq);
        assert_eq!(list.filtered_rows(), vec![1, 3]);

        // Mixed types: numeric string with comma compares numerically.
        list.clear_filters();
        list.add_filter("Цена", Value::String("10,0".into()), CompareOp::Eq);
        assert_eq!(list.filtered_rows(), vec![0]);
        list.clear_filters();
        list.add_filter("Цена", Value::String("5,5".into()), CompareOp::MoreEq);
        assert_eq!(list.filtered_rows(), vec![0, 2, 3]);

        // Empty actual values never pass ordering comparisons.
        list.rows[0].values.insert("Цена".into(), Value::Undefined);
        list.rows[1].values.insert("Цена".into(), Value::String(String::new()));
        list.clear_filters();
        list.add_filter("Цена", Value::Number(0.0), CompareOp::MoreEq);
        assert_eq!(list.filtered_rows(), vec![2, 3]);
        list.clear_filters();
        list.add_filter("Цена", Value::Number(100.0), CompareOp::Less);
        assert_eq!(list.filtered_rows(), vec![2, 3]);

        // Booleans and dates on a document list.
        let nom = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        for (date, posted) in [
            ("10.01.2026 10:00:00", true),
            ("05.02.2026 12:00:00", false),
            ("20.01.2026 08:30:00", true),
        ] {
            let mut doc = ItemForm::new_document(&db, "Заказы").unwrap();
            doc.set_field("Дата", Value::String(date.into())).unwrap();
            fill_document(&mut doc, &nom);
            doc.write(&mut db).unwrap();
            if posted {
                doc.post(&mut db).unwrap();
            }
        }
        let mut docs = ListForm::open(&db, "Заказы").unwrap();
        docs.add_filter("Проведен", Value::Bool(true), CompareOp::Eq);
        assert_eq!(docs.filtered_rows(), vec![0, 2]);
        docs.clear_filters();
        docs.add_filter("Проведен", Value::Bool(true), CompareOp::Less);
        assert_eq!(docs.filtered_rows(), vec![1]); // false < true
        docs.clear_filters();
        docs.add_filter(
            "Дата",
            Value::Date("15.01.2026".into()),
            CompareOp::More,
        );
        assert_eq!(docs.filtered_rows(), vec![1, 2]);
        docs.clear_filters();
        // Date column compared with a string filter value (mixed types).
        docs.add_filter(
            "Дата",
            Value::String("15.01.2026 00:00:00".into()),
            CompareOp::LessEq,
        );
        assert_eq!(docs.filtered_rows(), vec![0]);
        docs.clear_filters();
        docs.add_filter(
            "Дата",
            Value::String("20.01.2026 08:30:00".into()),
            CompareOp::Eq,
        );
        assert_eq!(docs.filtered_rows(), vec![2]);

        // NotEq / Contains / StartsWith still work on booleans via text.
        docs.clear_filters();
        docs.add_filter("Проведен", Value::Bool(true), CompareOp::NotEq);
        assert_eq!(docs.filtered_rows(), vec![1]);
        docs.clear_filters();
        docs.add_filter("Проведен", Value::Bool(true), CompareOp::Eq);
        docs.add_filter("Номер", Value::String("0000000".into()), CompareOp::StartsWith);
        assert!(docs.filtered_rows().iter().all(|&i| docs.rows[i].posted));
    }

    #[test]
    fn register_and_choice_forms_support_extended_filters_and_settings() {
        let mut db = register_db();
        let nom = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        post_order(&mut db, "10.01.2026 10:00:00", &nom, 1.0);
        post_order(&mut db, "11.01.2026 10:00:00", &nom, 2.0);
        post_order(&mut db, "12.01.2026 10:00:00", &nom, 5.0);

        let mut reg = RegisterListForm::open(&db, "ОстаткиТоваров").unwrap();
        reg.add_filter("Количество", Value::Number(2.0), CompareOp::MoreEq);
        assert_eq!(reg.filtered_rows(), vec![1, 2]);
        reg.clear_filters();
        reg.add_filter("Количество", Value::Number(2.0), CompareOp::Less);
        assert_eq!(reg.filtered_rows(), vec![0]);
        let mut settings = reg.settings();
        assert_eq!(settings.filters.len(), 1);
        settings.filters.clear();
        settings.sorts = vec![ListSort {
            field: "Количество".into(),
            ascending: false,
        }];
        settings.hidden_columns = vec!["Период".into()];
        reg.apply_settings(&settings);
        assert_eq!(reg.filtered_rows(), vec![2, 1, 0]); // 5, 2, 1 descending
        assert!(Arc::ptr_eq(&reg.filtered_indices(), &reg.filtered_indices()));
        assert_eq!(reg.sort_keys().len(), 1);
        assert!(reg.list.columns().iter().all(|c| c.key != "Период"));
        let roundtrip = reg.settings();
        assert_eq!(roundtrip.hidden_columns, vec!["Период".to_string()]);
        assert_eq!(roundtrip.sorts, settings.sorts);
        reg.reset_settings();
        assert!(reg.filters().is_empty());
        assert!(reg.sort_keys().is_empty());
        assert!(reg.list.columns().iter().any(|c| c.key == "Период"));

        let mut choice = ChoiceForm::open(&db, "Номенклатура").unwrap();
        for (name, price) in [("Дешёвый", 3.0), ("Дорогой", 30.0), ("Средний", 12.0)] {
            let mut form = ItemForm::new_catalog(&db, "Номенклатура").unwrap();
            form.set_field("Наименование", Value::String(name.into()))
                .unwrap();
            form.set_field("Цена", Value::Number(price)).unwrap();
            form.write(&mut db).unwrap();
        }
        choice.refresh(&db);
        choice.add_filter("Цена", Value::Number(10.0), CompareOp::More);
        assert_eq!(choice.filters().len(), 1);
        let rows: Vec<&str> = choice
            .visible_rows()
            .iter()
            .map(|r| r.description.as_str())
            .collect();
        assert_eq!(rows.len(), 2);
        assert!(rows.contains(&"Дорогой") && rows.contains(&"Средний"));
        choice.clear_filters();
        let mut cs = choice.settings();
        cs.search = "Дорог".into();
        cs.sorts = vec![ListSort {
            field: "Цена".into(),
            ascending: true,
        }];
        choice.apply_settings(&cs);
        assert_eq!(choice.visible_rows().len(), 1);
        assert_eq!(choice.visible_rows()[0].description, "Дорогой");
        assert_eq!(choice.settings().search, "Дорог");
    }

    #[test]
    fn list_settings_roundtrip_columns_search_and_cache_invalidation() {
        let mut db = demo_db();
        add_catalog_items(&mut db, &["Яблоко", "Банан", "Яблочный сок"]);
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();
        let default_settings = list.settings();
        assert!(default_settings.is_empty());
        let base_columns: Vec<String> = list.columns().iter().map(|c| c.key.clone()).collect();
        assert!(base_columns.len() >= 2);

        // Add filters, multi-sort, hide + reorder columns, search.
        list.add_filter("Наименование", Value::String("ябло".into()), CompareOp::StartsWith);
        list.add_filter("Наименование", Value::String("сок".into()), CompareOp::Contains);
        list.set_sorts(vec![
            ListSort {
                field: "Наименование".into(),
                ascending: false,
            },
            ListSort {
                field: "Код".into(),
                ascending: true,
            },
        ]);
        let hidden_key = base_columns
            .iter()
            .find(|k| k.eq_ignore_ascii_case("Наименование"))
            .cloned()
            .expect("catalog has Наименование column");
        let last_key = base_columns
            .iter()
            .rev()
            .find(|k| !k.eq_ignore_ascii_case(&hidden_key))
            .cloned()
            .expect("catalog has another column");
        list.apply_settings(&ListSettings {
            filters: list.filters().to_vec(),
            sorts: list.sort_keys(),
            hidden_columns: vec![hidden_key.clone()],
            column_order: vec![last_key.clone(), hidden_key.clone()],
            search: "000000003".into(),
            quick_filter: String::new(),
        });
        let saved = list.settings();
        assert_eq!(saved.filters.len(), 2);
        assert_eq!(saved.sorts.len(), 2);
        assert_eq!(saved.hidden_columns, vec![hidden_key.clone()]);
        assert_eq!(saved.column_order.first(), Some(&last_key));
        assert_eq!(saved.search, "000000003");
        assert_eq!(list.filtered_rows(), vec![2]);
        let cols = list.columns();
        assert!(cols.iter().all(|c| c.key != hidden_key));
        assert_eq!(cols[0].key, last_key);

        // Cache invalidation after apply_settings on a fresh list instance.
        let mut restored = ListForm::open(&db, "Номенклатура").unwrap();
        let identity = restored.filtered_indices();
        assert_eq!(*identity, vec![0, 1, 2]);
        restored.apply_settings(&saved);
        let after = restored.filtered_indices();
        assert!(!Arc::ptr_eq(&identity, &after));
        assert_eq!(*after, vec![2]);
        assert_eq!(restored.settings(), saved);
        let cols2 = restored.columns();
        assert!(cols2.iter().all(|c| c.key != hidden_key));
        assert_eq!(cols2[0].key, last_key);

        // Search only looks at visible columns (hidden Наименование excluded).
        restored.reset_settings();
        let all_visible = restored.columns();
        assert_eq!(
            all_visible.iter().map(|c| c.key.clone()).collect::<Vec<_>>(),
            base_columns
        );
        restored.apply_settings(&ListSettings {
            hidden_columns: vec!["Наименование".into()],
            ..Default::default()
        });
        restored.set_search("ябло");
        assert!(restored.filtered_rows().is_empty());
        assert!(restored.select_by_key("000000001"));
        restored.set_search("000000001");
        assert_eq!(restored.filtered_rows(), vec![0]);
        restored.apply_settings(&ListSettings::default());
        assert!(restored.settings().is_empty());
        assert_eq!(
            restored.columns().iter().map(|c| c.key.clone()).collect::<Vec<_>>(),
            base_columns
        );
        restored.set_search("ябло");
        assert_eq!(restored.filtered_rows(), vec![0, 2]);

        // Paths/names matching works for hidden columns and order entries.
        restored.apply_settings(&ListSettings {
            hidden_columns: vec!["наименование".into()],
            ..Default::default()
        });
        assert!(restored.columns().iter().all(|c| c.key != "Наименование"));
    }

    struct SettingsTempDir(PathBuf);

    impl SettingsTempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "remove1c-list-settings-{}-{}-{}",
                tag,
                std::process::id(),
                nanos
            ));
            fs::create_dir_all(&dir).unwrap();
            SettingsTempDir(dir)
        }

        fn dir(&self) -> &Path {
            &self.0
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for SettingsTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn list_settings_store_text_roundtrip_escapes_and_users() {
        let anna = ListSettings {
            filters: vec![
                ListFilter {
                    field: "Проведен".into(),
                    value: Value::Bool(true),
                    cmp: CompareOp::Eq,
                },
                ListFilter {
                    field: "Количество".into(),
                    value: Value::Number(2.5),
                    cmp: CompareOp::MoreEq,
                },
                ListFilter {
                    field: "Дата".into(),
                    value: Value::Date("15.12.2026 13:20:00".into()),
                    cmp: CompareOp::LessEq,
                },
                ListFilter {
                    field: "Комментарий\tс\nпереносом\\и".into(),
                    value: Value::String("строка\tс\nпереносом\\и =".into()),
                    cmp: CompareOp::Contains,
                },
            ],
            sorts: vec![
                ListSort {
                    field: "Дата".into(),
                    ascending: false,
                },
                ListSort {
                    field: "Номер".into(),
                    ascending: true,
                },
            ],
            hidden_columns: vec!["Комментарий".into(), "Поле\tСтолбец".into()],
            column_order: vec!["Номер".into(), "Дата".into()],
            search: "поиск\nв две строки".into(),
            quick_filter: "быстрый\tфильтр".into(),
        };
        let boris = ListSettings {
            filters: vec![ListFilter {
                field: "Цена".into(),
                value: Value::Number(-10.0),
                cmp: CompareOp::Less,
            }],
            ..Default::default()
        };
        let mut store = ListSettingsStore::new();
        store.insert("w22_anna", "Заказы", anna.clone());
        store.insert("w22_boris", "Заказы", boris.clone());
        assert_eq!(store.len(), 2);

        let text = store.to_text();
        assert!(text.starts_with(LIST_SETTINGS_HEADER));
        assert!(
            !text.contains("поиск\nв две строки"),
            "newlines inside fields must be escaped"
        );
        let parsed = ListSettingsStore::from_text(&text);
        assert_eq!(parsed, store);
        assert_eq!(parsed.get("w22_anna", "Заказы"), Some(&anna));
        assert_eq!(parsed.get("w22_boris", "Заказы"), Some(&boris));
        assert!(parsed.get("w22_anna", "Номенклатура").is_none());

        // Empty store and BOM-prefixed files round-trip too.
        let empty_text = ListSettingsStore::new().to_text();
        assert!(ListSettingsStore::from_text(&empty_text).is_empty());
        let bom = format!("\u{feff}{}", text);
        assert_eq!(ListSettingsStore::from_text(&bom), store);
    }

    #[test]
    fn list_settings_store_persists_atomically_isolates_users_and_tolerates_corruption() {
        let dir = SettingsTempDir::new("persist");
        let path = dir.path("list-settings.txt");
        // Missing file yields an empty store.
        assert!(ListSettingsStore::load(&path).is_empty());

        let anna = ListSettings {
            search: "Анна".into(),
            sorts: vec![ListSort {
                field: "Дата".into(),
                ascending: true,
            }],
            ..Default::default()
        };
        let boris = ListSettings {
            search: "Борис".into(),
            ..Default::default()
        };
        let mut store = ListSettingsStore::new();
        store.insert("anna", "Заказы", anna.clone());
        store.insert("boris", "Заказы", boris.clone());
        store.save(&path).unwrap();
        assert!(path.exists());
        let leftovers: Vec<String> = fs::read_dir(dir.dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temporary files left: {:?}", leftovers);

        let loaded = ListSettingsStore::load(&path);
        assert_eq!(loaded, store);
        assert_eq!(loaded.get("anna", "Заказы"), Some(&anna));
        assert_eq!(loaded.get("boris", "Заказы"), Some(&boris));
        assert!(loaded.get("anna", "Номенклатура").is_none());
        assert!(loaded.get("carol", "Заказы").is_none());

        // Overwrite an existing file atomically (rename replaces on Windows).
        let mut updated = loaded.clone();
        updated.remove("anna", "Заказы");
        updated.insert(
            "anna",
            "Номенклатура",
            ListSettings {
                search: "Товар".into(),
                ..Default::default()
            },
        );
        updated.save(&path).unwrap();
        let reloaded = ListSettingsStore::load(&path);
        assert!(reloaded.get("anna", "Заказы").is_none());
        assert_eq!(
            reloaded.get("anna", "Номенклатура").unwrap().search,
            "Товар"
        );
        assert_eq!(reloaded.get("boris", "Заказы"), Some(&boris));
        assert_eq!(reloaded.len(), 2);

        // Corrupt / invalid UTF-8 files fail safe to an empty store.
        fs::write(&path, "not a settings file\nentry\tbroken").unwrap();
        assert!(ListSettingsStore::load(&path).is_empty());
        fs::write(&path, [0xff, 0xfe, 0x00, 0x01]).unwrap();
        assert!(ListSettingsStore::load(&path).is_empty());

        // A valid header with malformed lines keeps the recoverable records.
        let partial = format!(
            "{}\nentry\tanna\tЗаказы\nfilter\tПроведен\t???\tbool\ttrue\nfilter\tНомер\teq\tstring\t0001\nsort\tДата\tsideways\nsearch\tignored\nend\nentry\tbroken\n",
            LIST_SETTINGS_HEADER
        );
        fs::write(&path, partial).unwrap();
        let recovered = ListSettingsStore::load(&path);
        let got = recovered
            .get("anna", "Заказы")
            .expect("valid entry survives malformed lines");
        assert_eq!(got.filters.len(), 1);
        assert_eq!(got.filters[0].field, "Номер");
        assert_eq!(got.filters[0].value, Value::String("0001".into()));
        assert_eq!(got.sorts.len(), 0);
        assert_eq!(got.search, "ignored");
        assert!(recovered.get("broken", "").is_none());

        // An impossible target path returns an error instead of panicking.
        fs::write(dir.path("blocker"), b"x").unwrap();
        assert!(store
            .save(dir.path("blocker").join("nested.txt"))
            .is_err());
    }

    #[test]
    fn register_and_choice_forms_expose_conditional_appearance() {
        use crate::forms::managed::{
            AppearanceCondition, AppearanceFormat, AppearanceItem, Comparison,
        };
        let mut db = register_db();
        let nom = db
            .create_catalog_item("Номенклатура", "", "Товар")
            .unwrap();
        post_order(&mut db, "10.01.2026 10:00:00", &nom, 1.0);
        post_order(&mut db, "11.01.2026 10:00:00", &nom, 3.0);

        let mut reg = RegisterListForm::open(&db, "ОстаткиТоваров").unwrap();
        let big = reg
            .list
            .rows
            .iter()
            .position(|r| {
                matches!(r.values.get("Количество"), Some(Value::Number(n)) if (*n - 3.0).abs() < 1e-9)
            })
            .expect("row with quantity 3");
        let small = reg
            .list
            .rows
            .iter()
            .position(|r| {
                matches!(r.values.get("Количество"), Some(Value::Number(n)) if (*n - 1.0).abs() < 1e-9)
            })
            .expect("row with quantity 1");
        reg.list.model.add_appearance(
            AppearanceItem::new("Строка", "Большое количество")
                .with_target("Список")
                .with_condition(AppearanceCondition::new(
                    "Количество",
                    Comparison::Ge,
                    Value::Number(2.0),
                ))
                .with_format(AppearanceFormat {
                    back_color: Some("#FFF8CB".into()),
                    visible: Some(false),
                    ..Default::default()
                }),
        );
        reg.list.model.add_appearance(
            AppearanceItem::new("Количество", "Подмена количества")
                .with_target("Количество")
                .with_condition(AppearanceCondition::new(
                    "Количество",
                    Comparison::Ge,
                    Value::Number(2.0),
                ))
                .with_format(AppearanceFormat {
                    text_color: Some("web:Red".into()),
                    text: Some("Много".into()),
                    ..Default::default()
                }),
        );
        reg.list.model.add_appearance(
            AppearanceItem::new("Скрыть регистратор", "Скрыть регистратор")
                .with_target("Регистратор")
                .with_condition(AppearanceCondition::new(
                    "Количество",
                    Comparison::Ge,
                    Value::Number(2.0),
                ))
                .with_format(AppearanceFormat {
                    visible: Some(false),
                    ..Default::default()
                }),
        );
        let columns = reg.all_columns();
        let qty_col = columns
            .iter()
            .find(|c| c.key.eq_ignore_ascii_case("Количество"))
            .expect("register has Количество column");
        let reg_col = columns
            .iter()
            .find(|c| c.key.eq_ignore_ascii_case("Регистратор"))
            .expect("register has Регистратор column");
        assert_eq!(
            reg.row_appearance(big).back_color.as_deref(),
            Some("#FFF8CB")
        );
        assert_eq!(
            reg.cell_appearance(big, qty_col).text_color.as_deref(),
            Some("web:Red")
        );
        assert_eq!(reg.cell_display_text(big, qty_col), "Много");
        assert!(!reg.row_visible(big));
        assert!(!reg.cell_visible(big, reg_col));
        assert_eq!(reg.cell_display_text(small, qty_col), "1");
        assert!(reg.row_visible(small));
        assert!(reg.cell_visible(small, reg_col));

        // Choice form: same appearance helpers over its configured model.
        for (name, price) in [("Дешёвый", 3.0), ("Дорогой", 30.0)] {
            let mut form = ItemForm::new_catalog(&db, "Номенклатура").unwrap();
            form.set_field("Наименование", Value::String(name.into()))
                .unwrap();
            form.set_field("Цена", Value::Number(price)).unwrap();
            form.write(&mut db).unwrap();
        }
        let mut choice = ChoiceForm::open(&db, "Номенклатура").unwrap();
        choice.refresh(&db);
        choice.list.model.add_appearance(
            AppearanceItem::new("Строка", "Дорогие товары")
                .with_target("Список")
                .with_condition(AppearanceCondition::new(
                    "Цена",
                    Comparison::Gt,
                    Value::Number(10.0),
                ))
                .with_format(AppearanceFormat {
                    back_color: Some("#E0FFE0".into()),
                    ..Default::default()
                }),
        );
        choice.list.model.add_appearance(
            AppearanceItem::new("Наименование", "Пометка наименования")
                .with_target("Наименование")
                .with_condition(AppearanceCondition::new(
                    "Цена",
                    Comparison::Gt,
                    Value::Number(10.0),
                ))
                .with_format(AppearanceFormat {
                    text_color: Some("web:DarkGreen".into()),
                    text_field: Some("Наименование".into()),
                    ..Default::default()
                }),
        );
        choice.list.model.add_appearance(
            AppearanceItem::new("Скрыть код", "Скрыть код")
                .with_target("Код")
                .with_condition(AppearanceCondition::new(
                    "Цена",
                    Comparison::Gt,
                    Value::Number(10.0),
                ))
                .with_format(AppearanceFormat {
                    visible: Some(false),
                    ..Default::default()
                }),
        );
        let expensive = choice
            .list
            .rows
            .iter()
            .position(|r| r.description == "Дорогой")
            .expect("Дорогой row");
        let cheap = choice
            .list
            .rows
            .iter()
            .position(|r| r.description == "Дешёвый")
            .expect("Дешёвый row");
        let name_col = choice
            .all_columns()
            .into_iter()
            .find(|c| c.key.eq_ignore_ascii_case("Наименование"))
            .expect("choice has Наименование column");
        assert_eq!(
            choice.row_appearance(expensive).back_color.as_deref(),
            Some("#E0FFE0")
        );
        assert_eq!(
            choice
                .cell_appearance(expensive, &name_col)
                .text_color
                .as_deref(),
            Some("web:DarkGreen")
        );
        assert_eq!(
            choice.cell_display_text(expensive, &name_col),
            "Дорогой"
        );
        assert!(!choice.element_visible("Код", expensive));
        assert!(choice.element_visible("Код", cheap));
        assert!(choice.row_appearance(cheap).back_color.is_none());
        assert!(choice.cell_appearance(cheap, &name_col).text_color.is_none());
        assert!(choice.row_visible(expensive));
        assert!(choice.cell_visible(cheap, &name_col));
    }

    #[test]
    fn list_and_choice_multi_sort_cycles_keys_without_losing_others() {
        let mut db = demo_db();
        let codes = add_catalog_items(&mut db, &["Яблоко", "Банан", "Яблочный сок"]);
        let mut list = ListForm::open(&db, "Номенклатура").unwrap();
        assert_eq!(list.toggle_sort_multi("Наименование"), Some(true));
        assert_eq!(list.sort_keys().len(), 1);
        assert_eq!(list.toggle_sort_multi("Код"), Some(true));
        assert_eq!(list.sort_keys().len(), 2);
        assert_eq!(list.sort_keys()[0].field, "Наименование");
        assert_eq!(list.sort_keys()[1].field, "Код");
        // Cycling the primary key keeps the secondary key.
        assert_eq!(list.toggle_sort_multi("Наименование"), Some(false));
        assert_eq!(list.sort_keys().len(), 2);
        assert!(!list.sort_keys()[0].ascending);
        assert_eq!(list.toggle_sort_multi("Код"), Some(false));
        assert_eq!(list.sort_keys().len(), 2);
        assert_eq!(list.sort_keys()[1].field, "Код");
        assert!(!list.sort_keys()[1].ascending);
        assert_eq!(list.toggle_sort_multi("Код"), None);
        assert_eq!(list.sort_keys().len(), 1);
        assert_eq!(list.toggle_sort_multi("Наименование"), None);
        assert!(list.sort_keys().is_empty());
        // Plain toggle_sort still replaces the whole sort list.
        list.set_sorts(vec![
            ListSort {
                field: "Наименование".into(),
                ascending: true,
            },
            ListSort {
                field: "Код".into(),
                ascending: false,
            },
        ]);
        assert_eq!(list.toggle_sort("Код"), Some(true));
        assert_eq!(list.sort_keys().len(), 1);
        assert_eq!(list.sort_keys()[0].field, "Код");

        // Choice form exposes the same multi-sort API plus quick selection.
        let mut choice = ChoiceForm::open(&db, "Номенклатура").unwrap();
        assert_eq!(choice.title(), "Номенклатура");
        assert!(!choice.columns().is_empty());
        assert_eq!(choice.toggle_sort_multi("Наименование"), Some(true));
        assert_eq!(choice.sort_direction("Наименование"), Some(true));
        assert_eq!(choice.toggle_sort_multi("Наименование"), Some(false));
        assert_eq!(choice.sort_direction("Наименование"), Some(false));
        assert_eq!(choice.toggle_sort_multi("Наименование"), None);
        assert!(matches!(
            choice.quick_choose("нет такого"),
            Err(FormError::NoRecord)
        ));
        let picked = choice.quick_choose("Банан").expect("quick choose");
        assert_eq!(picked, Ref::new("Номенклатура", &codes[1]));
        assert_eq!(choice.selected_row().unwrap().description, "Банан");
        let picked2 = choice.quick_choose("Яблочный").expect("quick choose 2");
        assert_eq!(picked2, Ref::new("Номенклатура", &codes[2]));
    }

    #[test]
    fn conditional_appearance_applies_number_format_patterns() {
        use crate::forms::managed::{AppearanceCondition, AppearanceFormat, AppearanceItem, Comparison};
        assert_eq!(
            apply_number_format_pattern("ЧДЦ=2; ЧРГ=1", "1234.5").as_deref(),
            Some("1 234,50")
        );
        assert_eq!(
            apply_number_format_pattern("ЧДЦ=0", "-12.6").as_deref(),
            Some("-13")
        );
        assert_eq!(apply_number_format_pattern("ЧДЦ=2", "text"), None);
        assert_eq!(apply_number_format_pattern("ЧДЦ=2", ""), None);

        let mut db = register_db();
        let nom = db
            .create_catalog_item("Номенклатура", "", "Товар")
            .unwrap();
        post_order(&mut db, "10.01.2026 10:00:00", &nom, 1234.5);
        let mut reg = RegisterListForm::open(&db, "ОстаткиТоваров").unwrap();
        let qty = reg
            .list
            .rows
            .iter()
            .position(|r| {
                matches!(r.values.get("Количество"), Some(Value::Number(n)) if (*n - 1234.5).abs() < 1e-9)
            })
            .expect("row with quantity 1234.5");
        let qty_col = reg
            .all_columns()
            .into_iter()
            .find(|c| c.key.eq_ignore_ascii_case("Количество"))
            .expect("Количество column");
        reg.list.model.add_appearance(
            AppearanceItem::new("Формат количества", "Числовой формат")
                .with_target("Количество")
                .with_condition(AppearanceCondition::new(
                    "Количество",
                    Comparison::Ge,
                    Value::Number(0.0),
                ))
                .with_format(AppearanceFormat {
                    format: Some("ЧДЦ=2; ЧРГ=1".into()),
                    ..Default::default()
                }),
        );
        assert_eq!(reg.cell_display_text(qty, &qty_col), "1 234,50");
    }

    #[test]
    fn list_choice_and_register_forms_resolve_metadata_type_guids() {
        use crate::meta::form_layout::{FormLayout, FormLayoutAttribute};
        use crate::meta::{FormKind, FormMeta, TypeDef};
        let guid = "aabbcccc-1111-1111-1111-111111111111";
        let layout = || FormLayout {
            attributes: vec![FormLayoutAttribute {
                id: 1,
                name: "Ссылка".into(),
                title: Some("Ссылка".into()),
                ty_hint: Some(format!("#{}", guid)),
                main: false,
                columns: Vec::new(),
            }],
            ..Default::default()
        };
        let mut db = demo_db();
        let mut guids = std::collections::HashMap::new();
        guids.insert(guid.to_string(), "Номенклатура".to_string());
        db.config.set_form_type_guids(guids);
        let attr_ty = |model: &FormModel| {
            model
                .attributes
                .iter()
                .find(|a| a.name == "Ссылка")
                .and_then(|a| a.ty.clone())
        };
        let expected = Some(TypeDef::Ref {
            object: "Номенклатура".into(),
        });
        // Catalog list form.
        if let Some(obj) = db.config.objects.iter_mut().find(|o| o.name == "Номенклатура") {
            obj.forms.retain(|f| !matches!(f.kind, FormKind::List | FormKind::Choice));
            obj.forms.push(FormMeta {
                name: "ФормаСписка".into(),
                kind: FormKind::List,
                module: String::new(),
                layout: Some(layout()),
            });
            obj.forms.push(FormMeta {
                name: "ФормаВыбора".into(),
                kind: FormKind::Choice,
                module: String::new(),
                layout: Some(layout()),
            });
        }
        let list = ListForm::open(&db, "Номенклатура").unwrap();
        assert_eq!(attr_ty(&list.model), expected);
        let choice = ChoiceForm::open(&db, "Номенклатура").unwrap();
        assert_eq!(attr_ty(&choice.list.model), expected);
        // Register list form.
        let register = db
            .config
            .objects
            .iter()
            .find(|o| {
                matches!(
                    o.kind,
                    ObjectKind::InformationRegister | ObjectKind::AccumulationRegister
                )
            })
            .map(|o| o.name.clone())
            .expect("demo register");
        if let Some(obj) = db.config.objects.iter_mut().find(|o| o.name == register) {
            obj.forms.retain(|f| f.kind != FormKind::List);
            obj.forms.push(FormMeta {
                name: "ФормаСписка".into(),
                kind: FormKind::List,
                module: String::new(),
                layout: Some(layout()),
            });
        }
        let reg = RegisterListForm::open(&db, &register).unwrap();
        assert_eq!(attr_ty(&reg.list.model), expected);
    }
}
