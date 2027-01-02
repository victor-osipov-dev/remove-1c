//! Edits of the CONFIG metadata text from an editable [`ConfigModel`].
//!
//! # What is edited
//!
//! The `#CONFIG-BUNDLE 1` text (see [`crate::core::persist`]) wraps every
//! `CONFIG` metadata file as one `#FILE`/`#DATA` pair. Each file is parsed with
//! [`crate::meta::v8text`], fields are changed in place and the file is written
//! back in canonical V8 form. The editor supports:
//!
//! * configuration synonym;
//! * all typed model objects — catalogs, documents, accumulation registers and
//!   information registers: name/synonym of matched objects, attributes (added,
//!   removed, renamed, retyped, required, synonym) and tabular sections of
//!   catalogs/documents (added, removed, renamed, synonym) and their attributes;
//! * adding model objects missing from the bundle as new CONFIG metadata files
//!   (with their new attributes, tabular sections, form references and module
//!   resources) and removing bundle objects the model no longer describes;
//! * object modules (`<object guid>.0` plain BSL text) and forms: form metadata
//!   files (`<form guid>`, name/synonym), form resources
//!   (`<form guid>.0` module text or V8 layout JSON), added/removed/renamed
//!   forms and form references in the object file;
//! * form layout write-back in the `<form guid>.0` resource (real CONFIG form
//!   descriptors carry only name/synonym): form attributes (name, title,
//!   synonym, type hint, main flag), form commands (name, title, action) and
//!   basic UI elements (field, group/pages/command bar, button, table, label,
//!   decoration: name, kind, title, data path). Existing layout ASTs are
//!   edited in place so columns, events, geometry, helper elements and
//!   conditional-appearance settings survive; unsupported element kinds and
//!   data paths that a kind cannot store are listed in
//!   [`EditReport::skipped`]. When a form with a layout is edited its module
//!   string is updated inside the layout; a form whose `.0` resource was a
//!   plain BSL module is upgraded to a layout resource when layout data is
//!   added;
//! * preserved (other-kind) objects matched by name/kind: descriptor
//!   name/synonym, attributes/tabular sections when they use the ordinary
//!   attribute collection, module resources; removing an unmatched preserved
//!   object file in full mode works too.
//!
//! Two modes select the removal policy:
//!
//! * [`edit_configuration_text`] is [`ConfigEditMode::Full`]: the model is the
//!   whole configuration; objects, forms and modules absent from the model are
//!   removed (an unmatched bundle object whose synonym is ambiguous in the
//!   model is kept and reported instead of guessed/removed);
//! * [`edit_configuration_text_merged`] is [`ConfigEditMode::Merged`]: the model
//!   is a project on top of the base; matched objects still take the model's
//!   attribute/type/section edits, but base-only objects, forms, modules,
//!   attributes and sections are kept unchanged.
//!
//! # Matching (mirrors [`crate::meta::loader`])
//!
//! * The configuration descriptor is the first named descriptor whose name is
//!   `Конфигурация` (the loader scans every file for exactly that name).
//! * An object descriptor is `{0,{3,{1,0,<guid>},"Name",{...}}}` in the
//!   object file header; the class code in `top[1][0]` classifies its kind.
//!   Objects match by exact name + kind first, then by a unique synonym
//!   (rename), for every typed kind and preserved kind.
//! * Attribute and tabular-section matching works like object matching: exact
//!   names first, then an unambiguous synonym match (keeping descriptor GUIDs
//!   across renames).
//!
//! # Write-back and schema metadata
//!
//! [`write_configuration_bundle`], [`save_model_to_copy`] and
//! [`rewrite_configuration_in_file`] also write the edited files back into the
//! infobase's `CONFIG` table (adding rows for new files, clearing rows for
//! removed files). When new objects, attributes or tabular sections are added,
//! the same pass updates `PARAMS/DBNames`, a `PARAMS/*.si` name-mapping list and
//! `DBSCHEMA` with matching deterministic ids (`Reference<n>`, `Document<n>`,
//! `VT<n>`, `Fld<n>`, `AccumRg<n>`/`InfoRg<n>` by register order, matching the
//! schema planner in `core::persist`), and creates missing physical tables or
//! columns through `Cd1Writer::create_table_with_schema`/`add_field`.
//!
//! # Modeled decisions and limitations
//!
//! * The configuration *name* is not written: `meta::loader` identifies the
//!   configuration by the fixed descriptor name `Конфигурация`; the requested
//!   name is reported in `skipped` while the synonym is applied.
//! * Object renames are applied only when no model attribute has a `Ref` type
//!   pointing at the old name; otherwise reported. Renamed objects keep their
//!   descriptor/type GUIDs; `.si`/`DBNames` still use the old name (loader
//!   matches by GUID for types).
//! * New objects get deterministic GUIDs derived from kind/name; the parser
//!   loader classifies generated object files by real class codes (57 catalog,
//!   40 document, 28 accumulation register, 29 information register).
//! * Register attributes are written as the shared attribute collection;
//!   explicit Dimension/Resource roles and the accumulation kind are not
//!   encoded in CONFIG (the loader derives roles by the numeric/ref type
//!   heuristic). A periodic information register is recognized from the
//!   `Period` field added to its `DBSCHEMA` table; changing `periodic` on an
//!   already existing information register is not written to `DBSCHEMA` by
//!   this editor.
//! * Forms: new forms get a metadata file with the model name/synonym and a
//!   `.0` resource: a layout V8 tree when form attributes/commands/elements
//!   are set (with the form module embedded in the layout), otherwise a plain
//!   module resource when a module is set. Existing layout resources are
//!   edited in place for attributes/commands/elements and module changes;
//!   layouts that are not V8 text (or plain module resources with no layout
//!   data) keep the previous module-only handling and report unsupported
//!   edits in `skipped`. Form kind is inferred from the form name by the
//!   loader (a modeled kind that differs from that inference is reported).
//!   `meta::FormMeta` itself carries no form synonym; form layout data is
//!   carried in `FormMeta::layout` and imported/exported by the designer model.
//! * Layout elements: supported kinds are field/input, checkbox, group,
//!   button_group, pages, page, command_bar, button, table, label, decoration.
//!   Changing an element's kind when it contains nested controls is reported
//!   in `skipped` instead of dropping them; unsupported kinds and data paths
//!   on kinds without a data-path slot are reported too. Tabular attribute
//!   columns are not modeled by `FormAttrDef`: they are preserved in existing
//!   layout records but not created for new tabular attributes.
//! * Generated layouts use the observed V8 layout record shapes. Arbitrary
//!   edited data paths that cannot be expressed by attribute/column ids are
//!   stored as modeled `{"Path","..."}` (empty: `{"NoPath"}`) path records that
//!   [`crate::meta::form_layout`] decodes back losslessly; real 1C records are
//!   left untouched. Existing form layout metadata is only rewritten when the
//!   model differs from the decoded layout, so an unchanged model keeps the
//!   bundle byte-identical.
//! * Preserved objects: editing enumeration values is not implemented
//!   (reported); adding a new preserved object has no CONFIG template and is
//!   reported (`adding preserved objects is not supported`). Preserved objects
//!   present in the model and matching a bundle file can still have their
//!   descriptor/attributes/module/forms edited or be removed in full mode.
//! * Removal does not rewrite CONFIG `versions`, subsystem/root reference lists
//!   or stale `PARAMS`/`DBSCHEMA` entries of removed objects; the loader ignores
//!   stale mappings and the data migration handles physical rows.
//! * Document posting/auto-numbering flags, configuration version/subsystems,
//!   roles/users/templates/appearance are not written by CONFIG editing; new
//!   document `Number` length is mirrored in DBSCHEMA, existing document
//!   number-length changes are not. New catalog tabular sections are written in
//!   CONFIG but have no physical table planned by the shared schema writer.
//! * `Any`-typed attributes (or `Ref` targets not present in the bundle/model)
//!   cannot be written and are reported in `skipped`.
//! * Edited files are rewritten canonically (no whitespace between tokens).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;

use crate::core::DbError;
use crate::designer::model::{
    AttrDef, ConfigModel, FormAttrDef, FormCommandDef, FormElementDef, FormKind as ModelFormKind,
    TabularDef, TypeDef as ModelTypeDef,
};
use crate::meta::form_layout;
use crate::meta::v8text::{self, V8TextError, V8Value};
use crate::storage::Cd1File;

/// Banner of the editable CONFIG text bundle.
pub const CONFIG_BUNDLE_BANNER: &str = "#CONFIG-BUNDLE 1";
/// Prefix of a file name line.
pub const CONFIG_FILE_PREFIX: &str = "#FILE ";
/// Prefix of a file content line.
pub const CONFIG_DATA_PREFIX: &str = "#DATA ";

/// Ordered `file name -> file text` map of a CONFIG bundle.
///
/// File names are unique and keep the order of the bundle, so serializing a
/// parsed bundle reproduces it exactly (line endings are normalized to `\n`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigBundle {
    files: Vec<(String, String)>,
}

impl ConfigBundle {
    /// Build a bundle from ordered pairs (duplicates are kept as given).
    pub fn from_files(files: Vec<(String, String)>) -> Self {
        ConfigBundle { files }
    }

    /// Parse the `#CONFIG-BUNDLE 1` text.
    ///
    /// `#DATA` escapes `\\`, `\n` and `\r`; blank lines are ignored. A
    /// duplicate file name is rejected because the bundle is a map.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text.lines();
        match lines.next() {
            Some(line) if line.trim_end_matches('\r') == CONFIG_BUNDLE_BANNER => {}
            _ => {
                return Err(format!(
                    "CONFIG bundle: expected first line {:?}",
                    CONFIG_BUNDLE_BANNER
                ))
            }
        }
        let mut files: Vec<(String, String)> = Vec::new();
        let mut pending: Option<String> = None;
        for line in lines {
            let line = line.trim_end_matches('\r');
            if let Some(name) = line.strip_prefix(CONFIG_FILE_PREFIX) {
                if pending.is_some() {
                    return Err(
                        "CONFIG bundle: #FILE without a following #DATA".to_string()
                    );
                }
                if files.iter().any(|(n, _)| n == name) {
                    return Err(format!("CONFIG bundle: duplicate #FILE {:?}", name));
                }
                pending = Some(name.to_string());
            } else if let Some(data) = line.strip_prefix(CONFIG_DATA_PREFIX) {
                let name = pending.take().ok_or_else(|| {
                    "CONFIG bundle: #DATA without #FILE".to_string()
                })?;
                files.push((name, unescape_config_text(data)?));
            } else if line.is_empty() {
                continue;
            } else {
                return Err(format!("CONFIG bundle: unexpected line {:?}", line));
            }
        }
        if pending.is_some() {
            return Err("CONFIG bundle: #FILE without a following #DATA".to_string());
        }
        Ok(ConfigBundle { files })
    }

    /// Serialize back to the bundle text (a trailing newline after each file).
    pub fn serialize(&self) -> String {
        let mut out = String::new();
        out.push_str(CONFIG_BUNDLE_BANNER);
        out.push('\n');
        for (name, text) in &self.files {
            out.push_str(CONFIG_FILE_PREFIX);
            out.push_str(name);
            out.push('\n');
            out.push_str(CONFIG_DATA_PREFIX);
            out.push_str(&escape_config_text(text));
            out.push('\n');
        }
        out
    }

    /// Files in bundle order.
    pub fn files(&self) -> &[(String, String)] {
        &self.files
    }

    /// Consume the bundle into its ordered pairs.
    pub fn into_files(self) -> Vec<(String, String)> {
        self.files
    }

    /// Text of one file, `None` when the name is not in the bundle.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.files
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, text)| text.as_str())
    }

    /// Replace the text of an existing file. Returns `false` (and does nothing)
    /// when the bundle has no such file.
    pub fn set(&mut self, name: &str, text: String) -> bool {
        match self.files.iter_mut().find(|(n, _)| n == name) {
            Some((_, slot)) => {
                *slot = text;
                true
            }
            None => false,
        }
    }

    /// Append a new file to the bundle (returns `false` when the name is
    /// already present).
    pub fn insert(&mut self, name: impl Into<String>, text: impl Into<String>) -> bool {
        let name = name.into();
        if self.files.iter().any(|(n, _)| n == &name) {
            return false;
        }
        self.files.push((name, text.into()));
        true
    }

    /// Remove a file from the bundle; `true` when it existed.
    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.files.len();
        self.files.retain(|(n, _)| n != name);
        self.files.len() != before
    }

    /// `true` when the bundle has a file with this name.
    pub fn contains(&self, name: &str) -> bool {
        self.files.iter().any(|(n, _)| n == name)
    }
}

fn escape_config_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

fn unescape_config_text(text: &str) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(other) => {
                return Err(format!("CONFIG bundle: unknown escape \\{}", other))
            }
            None => return Err("CONFIG bundle: trailing backslash".to_string()),
        }
    }
    Ok(out)
}

/// One object generated into a CONFIG file by [`edit_configuration_text`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedObjectInfo {
    /// `Catalog`, `Document`, `AccumulationRegister` or `InformationRegister`.
    pub kind: String,
    pub name: String,
    /// Descriptor GUID (also the CONFIG file name).
    pub descriptor_guid: String,
    /// Type GUID referenced by attribute `Ref` types.
    pub type_guid: String,
}

/// One attribute generated into a CONFIG file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedAttributeInfo {
    /// Owning object name (name in the model/bundle).
    pub owner: String,
    /// `Some(section)` for an attribute of a tabular section.
    pub section: Option<String>,
    pub name: String,
    pub guid: String,
}

/// One tabular section generated into a CONFIG file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedTabularSectionInfo {
    pub owner: String,
    pub name: String,
    pub guid: String,
}

/// Outcome of [`edit_configuration_text`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditReport {
    /// Bundle file names whose text changed, in bundle order.
    pub changed_files: Vec<String>,
    /// Bundle file names added by this edit, in insertion order.
    pub added_files: Vec<String>,
    /// Bundle file names removed by this edit, in source bundle order.
    pub removed_files: Vec<String>,
    /// Number of descriptor fields that changed (object name/synonym and
    /// matched attribute name/synonym/type/required).
    pub changed_fields: usize,
    /// Attributes added to a matched object.
    pub added_attributes: usize,
    /// Attributes removed from a matched object.
    pub removed_attributes: usize,
    /// Matched attributes with at least one edited field.
    pub changed_attributes: usize,
    /// Tabular sections added to a matched object.
    pub added_tabular_sections: usize,
    /// Tabular sections removed from a matched object.
    pub removed_tabular_sections: usize,
    /// Tabular sections with at least one edited descriptor field or attribute
    /// change.
    pub changed_tabular_sections: usize,
    /// Attributes added to a matched tabular section.
    pub added_tabular_attributes: usize,
    /// Attributes removed from a matched tabular section.
    pub removed_tabular_attributes: usize,
    /// Matched tabular attributes with at least one edited field.
    pub changed_tabular_attributes: usize,
    /// Objects added to the CONFIG (new metadata files).
    pub added_objects: usize,
    /// Objects removed from the CONFIG.
    pub removed_objects: usize,
    /// Forms added to objects.
    pub added_forms: usize,
    /// Forms removed from objects.
    pub removed_forms: usize,
    /// Object/form descriptors whose module source changed.
    pub changed_modules: usize,
    /// Form layout resources (`<form guid>.0`) whose attributes, commands or
    /// elements were written or removed.
    pub changed_form_layouts: usize,
    /// Details of objects generated by this edit (for PARAMS/DBSCHEMA updates).
    pub added_object_info: Vec<AddedObjectInfo>,
    /// Details of attributes generated by this edit.
    pub added_attributes_info: Vec<AddedAttributeInfo>,
    /// Details of tabular sections generated by this edit.
    pub added_tabular_sections_info: Vec<AddedTabularSectionInfo>,
    /// Model or bundle entries that were not edited, with the reason.
    pub skipped: Vec<String>,
}

/// Errors of the CONFIG text editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigEditError {
    /// The bundle text itself is malformed.
    Bundle(String),
    /// One CONFIG file is not valid V8 text.
    V8 { file: String, error: V8TextError },
    /// Reading or writing the infobase failed.
    Persist(DbError),
}

impl fmt::Display for ConfigEditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigEditError::Bundle(message) => write!(f, "{}", message),
            ConfigEditError::V8 { file, error } => {
                write!(f, "CONFIG file {:?}: {}", file, error)
            }
            ConfigEditError::Persist(error) => write!(f, "{}", error),
        }
    }
}

impl std::error::Error for ConfigEditError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ConfigEditError::V8 { error, .. } => Some(error),
            ConfigEditError::Persist(error) => Some(error),
            ConfigEditError::Bundle(_) => None,
        }
    }
}

// ---------------------------------------------------------------------------
// V8 AST helpers (same shape as the loader's private helpers)
// ---------------------------------------------------------------------------

fn is_named_desc(value: &V8Value) -> bool {
    let Some(list) = value.as_list() else {
        return false;
    };
    if list.len() < 4 || list[0].as_atom() != Some("3") {
        return false;
    }
    let Some(ids) = list[1].as_list() else {
        return false;
    };
    ids.len() >= 3
        && ids[0].as_atom() == Some("1")
        && ids[1].as_atom() == Some("0")
        && matches!(ids[2], V8Value::Atom(_) | V8Value::String(_))
        && list[2].as_quoted_str().is_some()
}

fn named_desc_name(value: &V8Value) -> Option<&str> {
    if !is_named_desc(value) {
        return None;
    }
    value.get(2).and_then(|v| v.as_quoted_str())
}

/// Find the first named descriptor matching `pred`, without descending into a
/// descriptor that did not match (the loader's `collect_named_descs` shape).
fn find_named_desc_mut<'a, F>(value: &'a mut V8Value, pred: &mut F) -> Option<&'a mut V8Value>
where
    F: FnMut(&V8Value) -> bool,
{
    if is_named_desc(value) {
        return if pred(value) { Some(value) } else { None };
    }
    if let V8Value::List(items) = value {
        for item in items {
            if let Some(found) = find_named_desc_mut(item, pred) {
                return Some(found);
            }
        }
    }
    None
}

/// Object descriptor in the header: `{1,<header>,...}` where the header holds
/// `{0,<named desc>}` (mirrors `object_metadata_info`).
fn object_desc(file: &V8Value) -> Option<&V8Value> {
    let V8Value::List(top) = file else {
        return None;
    };
    if top.first().and_then(V8Value::as_atom) != Some("1") {
        return None;
    }
    let header = top.get(1)?;
    let V8Value::List(items) = header else {
        return None;
    };
    if items.len() < 10 {
        return None;
    }
    for item in items {
        let V8Value::List(container) = item else {
            continue;
        };
        if container.len() >= 2
            && container[0].as_atom() == Some("0")
            && is_named_desc(&container[1])
        {
            return Some(&container[1]);
        }
    }
    None
}

fn object_desc_mut(file: &mut V8Value) -> Option<&mut V8Value> {
    let V8Value::List(top) = file else {
        return None;
    };
    if top.first().and_then(V8Value::as_atom) != Some("1") {
        return None;
    }
    let header = top.get_mut(1)?;
    let V8Value::List(items) = header else {
        return None;
    };
    if items.len() < 10 {
        return None;
    }
    for item in items.iter_mut() {
        let V8Value::List(container) = item else {
            continue;
        };
        if container.len() >= 2
            && container[0].as_atom() == Some("0")
            && is_named_desc(&container[1])
        {
            return Some(&mut container[1]);
        }
    }
    None
}

fn named_desc_guid(desc: &V8Value) -> Option<String> {
    desc.get(1)
        .and_then(|ids| ids.get(2))
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// Form metadata descriptor in a CONFIG file (mirrors `loader::form_metadata_desc`):
/// returns `(guid, name, synonym)`.
fn form_metadata_desc(value: &V8Value) -> Option<(String, String, String)> {
    let top = value.as_list()?;
    if top.len() < 2 || top.first().and_then(V8Value::as_atom) != Some("1") {
        return None;
    }
    let mut header = top.get(1)?.as_list()?;
    let mut unwrapped = 0;
    while header.first().and_then(V8Value::as_atom) == Some("1") && unwrapped < 4 {
        header = header.get(1)?.as_list()?;
        unwrapped += 1;
    }
    let named = if header.len() >= 2 && header.first().and_then(V8Value::as_atom) == Some("0") {
        let inner = header.get(1)?.as_list()?;
        if inner.is_empty()
            || !matches!(inner.first().and_then(V8Value::as_str), Some("12" | "13" | "14"))
        {
            return None;
        }
        inner.get(1)?
    } else if header.len() >= 2 && header.first().and_then(V8Value::as_atom) == Some("13") {
        header.get(1)?
    } else {
        return None;
    };
    if !is_named_desc(named) {
        return None;
    }
    Some((
        named_desc_guid(named)?,
        named_desc_name(named)?.to_string(),
        effective_synonym(named),
    ))
}

/// Best-effort object kind of a CONFIG object metadata file (same class codes
/// as `meta::loader`). Returns `None` for non-object files (configuration
/// root, forms, roles, subsystems, ...).
fn bundle_object_kind(ast: &V8Value) -> Option<crate::meta::ObjectKind> {
    let top = ast.as_list()?;
    let header = top.get(1)?.as_list()?;
    let code = header.first()?.as_str()?.parse::<i64>().ok()?;
    let top_len = top.len();
    let hlen = header.len();
    use crate::meta::ObjectKind;
    match code {
        45 | 46 | 47 | 51 | 52 | 53 | 54 | 55 | 56 | 57 => Some(ObjectKind::Catalog),
        38 | 39 | 40 => Some(ObjectKind::Document),
        28 => {
            if top_len == 8 {
                Some(ObjectKind::ExchangePlan)
            } else if top_len == 9 && hlen >= 45 {
                Some(ObjectKind::Task)
            } else {
                Some(ObjectKind::AccumulationRegister)
            }
        }
        26 => Some(ObjectKind::AccumulationRegister),
        27 => {
            if top_len == 9 {
                Some(ObjectKind::InformationRegister)
            } else {
                Some(ObjectKind::ChartOfCharacteristicTypes)
            }
        }
        29 | 33 | 30 => Some(ObjectKind::InformationRegister),
        20 | 18 => Some(ObjectKind::Enumeration),
        19 => Some(ObjectKind::Report),
        17 => Some(ObjectKind::DataProcessor),
        16 | 15 | 14 => Some(ObjectKind::Constant),
        11 => Some(ObjectKind::ExternalDataSource),
        25 => Some(ObjectKind::DocumentJournal),
        32 => Some(ObjectKind::ChartOfAccounts),
        34 => Some(ObjectKind::ChartOfCharacteristicTypes),
        36 => Some(ObjectKind::ExchangePlan),
        35 => Some(ObjectKind::ChartOfCalculationTypes),
        _ => None,
    }
}

fn kind_label(kind: &crate::meta::ObjectKind) -> &'static str {
    use crate::meta::ObjectKind;
    match kind {
        ObjectKind::Catalog => "catalog",
        ObjectKind::Document => "document",
        ObjectKind::AccumulationRegister => "accumulation register",
        ObjectKind::InformationRegister => "information register",
        ObjectKind::Enumeration => "enumeration",
        ObjectKind::Constant => "constant",
        ObjectKind::Report => "report",
        ObjectKind::DataProcessor => "data processor",
        ObjectKind::DocumentJournal => "document journal",
        ObjectKind::BusinessProcess => "business process",
        ObjectKind::Task => "task",
        ObjectKind::ChartOfAccounts => "chart of accounts",
        ObjectKind::ChartOfCharacteristicTypes => "chart of characteristic types",
        ObjectKind::ChartOfCalculationTypes => "chart of calculation types",
        ObjectKind::AccountingRegister => "accounting register",
        ObjectKind::CalculationRegister => "calculation register",
        ObjectKind::ExchangePlan => "exchange plan",
        ObjectKind::FilterCriterion => "filter criterion",
        ObjectKind::Sequence => "sequence",
        ObjectKind::ExternalDataSource => "external data source",
    }
}

fn effective_synonym(desc: &V8Value) -> String {
    let name = desc.get(2).and_then(|v| v.as_str()).unwrap_or("");
    if let Some(list) = desc.get(3).and_then(|v| v.as_list()) {
        if list.len() >= 3 {
            let count = list[0]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0);
            if count > 0.0 {
                if let Some(text) = list[2].as_str() {
                    return text.to_string();
                }
            }
        }
    }
    name.to_string()
}

fn set_synonym(desc: &mut V8Value, text: &str) {
    match desc.get(3).cloned() {
        Some(V8Value::List(mut items)) if items.len() >= 3 && items[2].as_str().is_some() => {
            items[0] = V8Value::Atom("1".to_string());
            if items[1].as_str().map(str::is_empty).unwrap_or(true) {
                items[1] = V8Value::String("ru".to_string());
            }
            items[2] = V8Value::String(text.to_string());
            desc.set(3, V8Value::List(items));
        }
        _ => {
            desc.set(
                3,
                V8Value::List(vec![
                    V8Value::Atom("1".to_string()),
                    V8Value::String("ru".to_string()),
                    V8Value::String(text.to_string()),
                ]),
            );
        }
    }
}

/// Update name (when `rename` is set) and synonym of one descriptor.
fn edit_desc_fields(desc: &mut V8Value, rename: Option<&str>, synonym: &str) -> usize {
    let mut changed = 0;
    if let Some(new_name) = rename {
        if desc.get(2).and_then(|v| v.as_str()) != Some(new_name) {
            desc.set(2, V8Value::String(new_name.to_string()));
            changed += 1;
        }
    }
    if effective_synonym(desc) != synonym {
        set_synonym(desc, synonym);
        changed += 1;
    }
    changed
}

fn attrs_reference(attrs: &[AttrDef], name: &str) -> bool {
    attrs
        .iter()
        .any(|a| matches!(&a.ty, ModelTypeDef::Ref { to } if to == name))
}

/// `true` when any modeled attribute refers to `name`.
fn model_references(model: &ConfigModel, name: &str) -> bool {
    for catalog in &model.catalogs {
        if attrs_reference(&catalog.attributes, name)
            || catalog
                .tabular_sections
                .iter()
                .any(|t| attrs_reference(&t.attributes, name))
        {
            return true;
        }
    }
    for document in &model.documents {
        if attrs_reference(&document.attributes, name)
            || document
                .tabular_sections
                .iter()
                .any(|t| attrs_reference(&t.attributes, name))
        {
            return true;
        }
    }
    for register in &model.accumulation_registers {
        if attrs_reference(&register.dimensions, name)
            || attrs_reference(&register.resources, name)
        {
            return true;
        }
    }
    for register in &model.information_registers {
        if attrs_reference(&register.dimensions, name)
            || attrs_reference(&register.resources, name)
        {
            return true;
        }
    }
    false
}

fn edit_config_desc(desc: &mut V8Value, model: &ConfigModel, report: &mut EditReport) -> usize {
    let current_name = desc.get(2).and_then(|v| v.as_str()).unwrap_or("");
    if current_name != model.name {
        report.skipped.push(format!(
            "configuration name: meta::loader identifies the configuration by the descriptor name \
             \"Конфигурация\"; wanted {:?}",
            model.name
        ));
    }
    if effective_synonym(desc) == model.synonym {
        return 0;
    }
    set_synonym(desc, &model.synonym);
    1
}

/// Form definition carried by an object edit.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FormEdit {
    name: String,
    synonym: String,
    module: String,
    kind: ModelFormKind,
    attributes: Vec<FormAttrDef>,
    commands: Vec<FormCommandDef>,
    elements: Vec<FormElementDef>,
    /// Whether the model owns this form's layout data. Forms of preserved
    /// (opaque) objects keep their CONFIG layout untouched.
    layout_editable: bool,
}

/// Snapshots a model form for CONFIG editing.
fn form_edit_from_model(form: &crate::designer::model::FormDef) -> FormEdit {
    FormEdit {
        name: form.name.clone(),
        synonym: form.synonym.clone(),
        module: form.module.clone(),
        kind: form.kind.clone(),
        attributes: form.attributes.clone(),
        commands: form.commands.clone(),
        elements: form.elements.clone(),
        layout_editable: true,
    }
}

/// Form kind the loader infers from a form name (CONFIG form metadata carries
/// no explicit kind).
fn inferred_form_kind(name: &str) -> ModelFormKind {
    let lower = name.to_lowercase();
    if lower.contains("списк") || lower.contains("list") {
        ModelFormKind::List
    } else if lower.contains("выбор") || lower.contains("choice") {
        ModelFormKind::Choice
    } else {
        ModelFormKind::Item
    }
}

/// A bundle object descriptor resolved to a model object.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ObjectEdit {
    kind: &'static str,
    /// Concrete metadata kind (for classification/generation).
    object_kind: crate::meta::ObjectKind,
    model_name: String,
    synonym: String,
    attributes: Vec<AttrDef>,
    tabular_sections: Vec<TabularDef>,
    module: String,
    forms: Vec<FormEdit>,
    /// Preserved/opaque objects never get invented attribute collections.
    preserved: bool,
    /// Attributes of a preserved enumeration are enum values, not a plain
    /// attribute collection.
    enum_values: bool,
}

/// A model object viewed uniformly for matching against CONFIG files.
enum ModelObject<'a> {
    Catalog(&'a crate::designer::model::CatalogDef),
    Document(&'a crate::designer::model::DocumentDef),
    Accumulation(&'a crate::designer::model::AccumulationRegisterDef),
    Information(&'a crate::designer::model::InformationRegisterDef),
    Preserved(&'a crate::designer::model::PreservedObject),
}

fn meta_attr_to_model(attr: &crate::meta::Attribute) -> AttrDef {
    let ty = match &attr.ty {
        crate::meta::TypeDef::String { .. } => ModelTypeDef::String,
        crate::meta::TypeDef::Number { length, precision } => ModelTypeDef::Number {
            precision: *length,
            scale: *precision,
        },
        crate::meta::TypeDef::Date | crate::meta::TypeDef::DateOnly => ModelTypeDef::Date,
        crate::meta::TypeDef::Boolean => ModelTypeDef::Bool,
        crate::meta::TypeDef::Ref { object } => ModelTypeDef::Ref { to: object.clone() },
        crate::meta::TypeDef::Uuid | crate::meta::TypeDef::Any => ModelTypeDef::Any,
    };
    AttrDef {
        name: attr.name.clone(),
        synonym: attr.synonym.clone(),
        ty,
        required: attr.required,
    }
}

fn meta_section_to_model(section: &crate::meta::TabularSection) -> TabularDef {
    TabularDef {
        name: section.name.clone(),
        synonym: section.synonym.clone(),
        attributes: section
            .attributes
            .iter()
            .map(meta_attr_to_model)
            .collect(),
    }
}

impl<'a> ModelObject<'a> {
    fn kind(&self) -> &crate::meta::ObjectKind {
        use crate::meta::ObjectKind;
        static CATALOG: ObjectKind = ObjectKind::Catalog;
        static DOCUMENT: ObjectKind = ObjectKind::Document;
        static ACC: ObjectKind = ObjectKind::AccumulationRegister;
        static INFO: ObjectKind = ObjectKind::InformationRegister;
        match self {
            ModelObject::Catalog(_) => &CATALOG,
            ModelObject::Document(_) => &DOCUMENT,
            ModelObject::Accumulation(_) => &ACC,
            ModelObject::Information(_) => &INFO,
            ModelObject::Preserved(p) => &p.kind,
        }
    }

    fn name(&self) -> &str {
        match self {
            ModelObject::Catalog(c) => &c.name,
            ModelObject::Document(d) => &d.name,
            ModelObject::Accumulation(r) => &r.name,
            ModelObject::Information(r) => &r.name,
            ModelObject::Preserved(p) => &p.name,
        }
    }

    fn synonym(&self) -> &str {
        match self {
            ModelObject::Catalog(c) => &c.synonym,
            ModelObject::Document(d) => &d.synonym,
            ModelObject::Accumulation(r) => &r.synonym,
            ModelObject::Information(r) => &r.synonym,
            ModelObject::Preserved(p) => &p.synonym,
        }
    }

    fn to_edit(&self) -> ObjectEdit {
        match self {
            ModelObject::Catalog(c) => ObjectEdit {
                kind: "catalog",
                object_kind: crate::meta::ObjectKind::Catalog,
                model_name: c.name.clone(),
                synonym: c.synonym.clone(),
                attributes: c.attributes.clone(),
                tabular_sections: c.tabular_sections.clone(),
                module: c.module.clone(),
                forms: c.forms.iter().map(form_edit_from_model).collect(),
                preserved: false,
                enum_values: false,
            },
            ModelObject::Document(d) => ObjectEdit {
                kind: "document",
                object_kind: crate::meta::ObjectKind::Document,
                model_name: d.name.clone(),
                synonym: d.synonym.clone(),
                attributes: d.attributes.clone(),
                tabular_sections: d.tabular_sections.clone(),
                module: d.module.clone(),
                forms: d.forms.iter().map(form_edit_from_model).collect(),
                preserved: false,
                enum_values: false,
            },
            ModelObject::Accumulation(r) => ObjectEdit {
                kind: "accumulation register",
                object_kind: crate::meta::ObjectKind::AccumulationRegister,
                model_name: r.name.clone(),
                synonym: r.synonym.clone(),
                attributes: r
                    .dimensions
                    .iter()
                    .chain(r.resources.iter())
                    .cloned()
                    .collect(),
                tabular_sections: Vec::new(),
                module: String::new(),
                forms: Vec::new(),
                preserved: false,
                enum_values: false,
            },
            ModelObject::Information(r) => ObjectEdit {
                kind: "information register",
                object_kind: crate::meta::ObjectKind::InformationRegister,
                model_name: r.name.clone(),
                synonym: r.synonym.clone(),
                attributes: r
                    .dimensions
                    .iter()
                    .chain(r.resources.iter())
                    .cloned()
                    .collect(),
                tabular_sections: Vec::new(),
                module: String::new(),
                forms: Vec::new(),
                preserved: false,
                enum_values: false,
            },
            ModelObject::Preserved(p) => {
                let mut edit = ObjectEdit {
                    kind: kind_label(&p.kind),
                    object_kind: p.kind.clone(),
                    model_name: p.name.clone(),
                    synonym: p.synonym.clone(),
                    attributes: Vec::new(),
                    tabular_sections: Vec::new(),
                    module: String::new(),
                    forms: Vec::new(),
                    preserved: true,
                    enum_values: p.kind == crate::meta::ObjectKind::Enumeration,
                };
                if let Some(meta) = p.to_metadata() {
                    edit.attributes = meta.attributes.iter().map(meta_attr_to_model).collect();
                    edit.tabular_sections =
                        meta.tabular_sections.iter().map(meta_section_to_model).collect();
                    edit.module = meta.module.clone();
                    edit.forms = meta
                        .forms
                        .iter()
                        .map(|f| FormEdit {
                            name: f.name.clone(),
                            synonym: String::new(),
                            module: f.module.clone(),
                            kind: match f.kind {
                                crate::meta::FormKind::Item => ModelFormKind::Item,
                                crate::meta::FormKind::List => ModelFormKind::List,
                                crate::meta::FormKind::Choice => ModelFormKind::Choice,
                            },
                            attributes: Vec::new(),
                            commands: Vec::new(),
                            elements: Vec::new(),
                            layout_editable: false,
                        })
                        .collect();
                }
                edit
            }
        }
    }
}

fn model_objects(model: &ConfigModel) -> Vec<ModelObject<'_>> {
    let mut out = Vec::new();
    for c in &model.catalogs {
        out.push(ModelObject::Catalog(c));
    }
    for d in &model.documents {
        out.push(ModelObject::Document(d));
    }
    for r in &model.accumulation_registers {
        out.push(ModelObject::Accumulation(r));
    }
    for r in &model.information_registers {
        out.push(ModelObject::Information(r));
    }
    for p in &model.preserved_objects {
        out.push(ModelObject::Preserved(p));
    }
    out
}

/// Resolve bundle object descriptors to model objects.
///
/// Exact names of the same kind are matched first. A renamed model object (its
/// old name is no longer in the model) is then matched by synonym when exactly
/// one unclaimed model object of that kind has the synonym.
fn plan_object_edits(
    model: &ConfigModel,
    objects: &[(usize, String, Option<crate::meta::ObjectKind>)],
    parsed: &[(String, V8Value)],
) -> Vec<Option<ObjectEdit>> {
    let candidates = model_objects(model);
    let mut edits: Vec<Option<ObjectEdit>> = vec![None; objects.len()];
    let mut claimed: Vec<bool> = vec![false; candidates.len()];

    for (i, (_, name, file_kind)) in objects.iter().enumerate() {
        // Exact name + matching kind (a preserved object matches by name even
        // when the header classification is ambiguous).
        let mut found = None;
        for (ci, candidate) in candidates.iter().enumerate() {
            if claimed[ci] || candidate.name() != name {
                continue;
            }
            let same_kind = match file_kind {
                Some(k) => candidate.kind() == k
                    || (matches!(candidate, ModelObject::Preserved(_))
                        && k != &crate::meta::ObjectKind::Catalog
                        && k != &crate::meta::ObjectKind::Document
                        && k != &crate::meta::ObjectKind::AccumulationRegister
                        && k != &crate::meta::ObjectKind::InformationRegister),
                None => true,
            };
            if same_kind {
                found = Some(ci);
                break;
            }
        }
        if let Some(ci) = found {
            claimed[ci] = true;
            edits[i] = Some(candidates[ci].to_edit());
        }
    }

    // Unique synonym match for renamed objects.
    for (i, (file_index, _, file_kind)) in objects.iter().enumerate() {
        if edits[i].is_some() {
            continue;
        }
        let Some(desc) = object_desc(&parsed[*file_index].1) else {
            continue;
        };
        let synonym = effective_synonym(desc);
        let wanted_kind = file_kind.as_ref();
        let matching: Vec<usize> = candidates
            .iter()
            .enumerate()
            .filter(|(ci, candidate)| {
                !claimed[*ci]
                    && candidate.synonym() == synonym
                    && match wanted_kind {
                        Some(k) => candidate.kind() == k,
                        None => true,
                    }
            })
            .map(|(ci, _)| ci)
            .collect();
        if matching.len() == 1 {
            claimed[matching[0]] = true;
            edits[i] = Some(candidates[matching[0]].to_edit());
        }
    }
    edits
}

// ---------------------------------------------------------------------------
// Attributes of matched objects
// ---------------------------------------------------------------------------

/// Collection GUID of the plain attributes of a catalog/document CONFIG file
/// (same GUID for both kinds, observed on the real infobase).
const ATTR_COLLECTION_GUID: &str = "3daea016-69b7-4ed4-9453-127911372fe6";

fn named_desc_field(desc: &V8Value, index: usize) -> Option<&str> {
    desc.get(index).and_then(|v| v.as_str())
}

fn named_desc_field_mut(desc: &mut V8Value, index: usize, value: &str) -> bool {
    if named_desc_field(desc, index) == Some(value) {
        return false;
    }
    desc.set(index, V8Value::String(value.to_string()));
    true
}

/// `true` when `value` is `{2,<named desc>,{"Pattern",<type>}}`.
fn is_attr_desc(value: &V8Value) -> bool {
    let Some(list) = value.as_list() else {
        return false;
    };
    if list.len() < 3 || list[0].as_atom() != Some("2") || !is_named_desc(&list[1]) {
        return false;
    }
    matches!(
        list[2].as_list(),
        Some(pattern) if pattern.first().and_then(|v| v.as_str()) == Some("Pattern")
    )
}

fn find_attr_desc(value: &V8Value) -> Option<&V8Value> {
    if is_attr_desc(value) {
        return Some(value);
    }
    if let V8Value::List(items) = value {
        for item in items {
            if let Some(found) = find_attr_desc(item) {
                return Some(found);
            }
        }
    }
    None
}

fn find_attr_desc_mut(value: &mut V8Value) -> Option<&mut V8Value> {
    if is_attr_desc(value) {
        return Some(value);
    }
    if let V8Value::List(items) = value {
        for item in items {
            if let Some(found) = find_attr_desc_mut(item) {
                return Some(found);
            }
        }
    }
    None
}

fn attr_desc_name(desc: &V8Value) -> Option<&str> {
    desc.get(1).and_then(|named| named.get(2)).and_then(|v| v.as_str())
}

/// The plain attributes collection of an object file.
///
/// The known collection GUID (observed on catalogs/documents) is preferred;
/// register files may use another top-level collection holding attribute
/// descriptors, so any non-tabular collection with an attribute descriptor is
/// accepted. With `create`, a missing collection is appended with the known
/// GUID and the top-level collection count is bumped.
fn attr_collection_mut(file: &mut V8Value, create: bool) -> Option<&mut V8Value> {
    let V8Value::List(top) = file else {
        return None;
    };
    let fixed = top.iter().position(|collection| {
        collection
            .as_list()
            .and_then(|list| list.first())
            .and_then(V8Value::as_atom)
            == Some(ATTR_COLLECTION_GUID)
    });
    if let Some(index) = fixed {
        return top.get_mut(index);
    }
    let dynamic = top.iter().skip(3).position(|collection| {
        let Some(list) = collection.as_list() else {
            return false;
        };
        if list.len() < 2 || list.iter().skip(2).any(|item| find_ts(item).is_some()) {
            return false;
        }
        list.iter().skip(2).any(|item| find_attr_desc(item).is_some())
    });
    if let Some(relative) = dynamic {
        return top.get_mut(relative + 3);
    }
    if !create {
        return None;
    }
    let index = top.len();
    top.push(V8Value::List(vec![
        V8Value::Atom(ATTR_COLLECTION_GUID.to_string()),
        V8Value::Atom("0".to_string()),
    ]));
    if let Some(count) = top
        .get(2)
        .and_then(V8Value::as_atom)
        .and_then(|s| s.parse::<i64>().ok())
    {
        top[2] = V8Value::Atom((count + 1).to_string());
    }
    top.get_mut(index)
}

/// Type GUID of an object file: `top[1][3]` of the header, the GUID the loader
/// resolves `{"#",<guid>}` attribute types with.
fn object_type_guid(file: &V8Value) -> Option<&str> {
    let top = file.as_list()?;
    if top.first().and_then(V8Value::as_atom) != Some("1") {
        return None;
    }
    top.get(1)?
        .as_list()?
        .get(3)
        .and_then(V8Value::as_str)
}

/// Attribute type GUID -> object name and object name -> type GUID maps from
/// the parsed CONFIG files.
fn object_guid_maps(
    parsed: &[(String, V8Value)],
) -> (HashMap<String, String>, HashMap<String, String>) {
    let mut guid_to_name = HashMap::new();
    let mut name_to_guid = HashMap::new();
    for (_, ast) in parsed {
        let Some(desc) = object_desc(ast) else {
            continue;
        };
        let Some(name) = named_desc_field(desc, 2) else {
            continue;
        };
        if let Some(guid) = object_type_guid(ast) {
            guid_to_name.insert(guid.to_ascii_lowercase(), name.to_string());
            name_to_guid.insert(name.to_string(), guid.to_string());
        }
        // The descriptor GUID is not a type GUID, but mapping it as an alias
        // helps older text that used it.
        if let Some(guid) = desc.get(1).and_then(|ids| ids.get(2)).and_then(|v| v.as_str()) {
            guid_to_name
                .entry(guid.to_ascii_lowercase())
                .or_insert_with(|| name.to_string());
        }
    }
    (guid_to_name, name_to_guid)
}

/// Every atom of the bundle, lowercased, to avoid handing out a used GUID.
fn collect_used_guids(parsed: &[(String, V8Value)]) -> HashSet<String> {
    fn walk(value: &V8Value, out: &mut HashSet<String>) {
        match value {
            V8Value::Atom(text) | V8Value::String(text) => {
                out.insert(text.to_ascii_lowercase());
            }
            V8Value::List(items) => {
                for item in items {
                    walk(item, out);
                }
            }
        }
    }
    let mut out = HashSet::new();
    for (_, ast) in parsed {
        walk(ast, &mut out);
    }
    out
}

fn fnv1a64(bytes: &[u8], seed: u64) -> u64 {
    let mut hash = seed;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Deterministic fresh GUID for a newly added descriptor (a UUID-shaped atom,
/// derived from `seed` and retried until it is not in `used`).
fn fresh_guid(seed: &str, used: &mut HashSet<String>) -> String {
    let mut counter = 0u32;
    loop {
        let key = format!("{}:{}", seed, counter);
        let a = fnv1a64(key.as_bytes(), 0xcbf29ce484222325);
        let b = fnv1a64(key.as_bytes(), 0x84222325cbf29ce4);
        let hex = format!("{:016x}{:016x}", a, b);
        let guid = format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        );
        if !used.contains(&guid) {
            used.insert(guid.clone());
            return guid;
        }
        counter += 1;
    }
}

/// Attribute type normalized for comparison: the model has no string length
/// and no `Any` target, so those differences must not cause a rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NormType {
    String,
    Number(u32, u32),
    Date,
    Bool,
    Ref(Option<String>),
    Other,
}

fn config_norm_type(spec: &V8Value, guid_to_name: &HashMap<String, String>) -> NormType {
    let Some(list) = spec.as_list() else {
        return NormType::Other;
    };
    let Some(code) = list.first().and_then(|v| v.as_str()) else {
        return NormType::Other;
    };
    let num = |index: usize| {
        list.get(index)
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0)
    };
    match code {
        "S" => NormType::String,
        "N" => NormType::Number(num(1), num(2)),
        "D" | "T" => NormType::Date,
        "B" | "L" => NormType::Bool,
        "#" => NormType::Ref(
            list.get(1)
                .and_then(|v| v.as_str())
                .map(|guid| guid.to_ascii_lowercase())
                .and_then(|guid| guid_to_name.get(&guid).cloned()),
        ),
        _ => NormType::Other,
    }
}

fn model_norm_type(ty: &ModelTypeDef) -> NormType {
    match ty {
        ModelTypeDef::String => NormType::String,
        ModelTypeDef::Number { precision, scale } => NormType::Number(*precision, *scale),
        ModelTypeDef::Date => NormType::Date,
        ModelTypeDef::Bool => NormType::Bool,
        ModelTypeDef::Ref { to } => NormType::Ref(Some(to.clone())),
        ModelTypeDef::Any => NormType::Other,
    }
}

fn attr_type_matches(
    model: &ModelTypeDef,
    desc: &V8Value,
    guid_to_name: &HashMap<String, String>,
) -> bool {
    if matches!(model, ModelTypeDef::Any) {
        return true;
    }
    let Some(spec) = desc.get(2).and_then(|pattern| pattern.get(1)) else {
        return false;
    };
    let wanted = model_norm_type(model);
    let current = config_norm_type(spec, guid_to_name);
    // An unresolved reference target is not evidence of a different type.
    if matches!(wanted, NormType::Ref(Some(_))) && current == NormType::Ref(None) {
        return true;
    }
    wanted == current
}

/// V8 type spec for a model type, `None` when it cannot be expressed (a `Ref`
/// whose target object is not in the bundle, or `Any`).
fn build_type_spec(
    ty: &ModelTypeDef,
    name_to_guid: &HashMap<String, String>,
) -> Option<V8Value> {
    let atom = |s: &str| V8Value::Atom(s.to_string());
    // The loader reads the type code with `as_str()`, which only accepts a
    // quoted V8 string, so the code is always a `String`.
    let code = |s: &str| V8Value::String(s.to_string());
    let spec = match ty {
        ModelTypeDef::String => vec![code("S"), atom("0")],
        ModelTypeDef::Number { precision, scale } => {
            vec![code("N"), atom(&precision.to_string()), atom(&scale.to_string()), atom("0")]
        }
        ModelTypeDef::Date => vec![code("D")],
        ModelTypeDef::Bool => vec![code("B")],
        ModelTypeDef::Ref { to } => vec![code("#"), atom(name_to_guid.get(to)?)],
        ModelTypeDef::Any => return None,
    };
    Some(V8Value::List(spec))
}

fn set_attr_type(
    desc: &mut V8Value,
    ty: &ModelTypeDef,
    name_to_guid: &HashMap<String, String>,
) -> Option<bool> {
    let spec = build_type_spec(ty, name_to_guid)?;
    if let Some(V8Value::List(mut pattern)) = desc.get(2).cloned() {
        if pattern.len() >= 2 && pattern[0].as_str() == Some("Pattern") {
            pattern[1] = spec;
            desc.set(2, V8Value::List(pattern));
            return Some(true);
        }
    }
    desc.set(
        2,
        V8Value::List(vec![V8Value::String("Pattern".to_string()), spec]),
    );
    Some(true)
}

/// Required flag at descriptor index 3: `Some(false)` when absent or `0`,
/// `Some(true)` for `1`, `None` when the slot holds something undecoded.
fn attr_required(desc: &V8Value) -> Option<bool> {
    match desc.get(3) {
        None => Some(false),
        Some(V8Value::Atom(text)) if text == "1" => Some(true),
        Some(V8Value::Atom(text)) if text.is_empty() || text == "0" => Some(false),
        Some(_) => None,
    }
}

fn edit_attr_desc(
    desc: &mut V8Value,
    attr: &AttrDef,
    guid_to_name: &HashMap<String, String>,
    name_to_guid: &HashMap<String, String>,
    report: &mut EditReport,
) -> usize {
    let mut changed = 0;
    if let V8Value::List(parts) = desc {
        if let Some(named) = parts.get_mut(1) {
            if named_desc_field_mut(named, 2, &attr.name) {
                changed += 1;
            }
            if effective_synonym(named) != attr.synonym {
                set_synonym(named, &attr.synonym);
                changed += 1;
            }
        }
    }
    if !attr_type_matches(&attr.ty, desc, guid_to_name) {
        match set_attr_type(desc, &attr.ty, name_to_guid) {
            Some(true) => changed += 1,
            Some(false) => {}
            None => report.skipped.push(format!(
                "attribute {}: type {:?} cannot be written (unsupported or unknown reference target)",
                attr.name, attr.ty
            )),
        }
    }
    match attr_required(desc) {
        Some(current) if current != attr.required => {
            desc.set(3, V8Value::Atom(if attr.required { "1" } else { "0" }.to_string()));
            changed += 1;
        }
        Some(_) => {}
        None => {
            if attr.required {
                report.skipped.push(format!(
                    "attribute {}: required not written, descriptor slot 3 holds an undecoded value",
                    attr.name
                ));
            }
        }
    }
    changed
}

/// Add, remove and update the plain attributes of one matched object.
fn edit_object_attributes(
    file: &mut V8Value,
    edit: &ObjectEdit,
    guid_to_name: &HashMap<String, String>,
    name_to_guid: &HashMap<String, String>,
    used_guids: &mut HashSet<String>,
    remove_missing: bool,
    report: &mut EditReport,
) -> usize {
    if edit.enum_values {
        // Enumeration values are plain named descriptors; they are not a
        // `{2,...,{Pattern,...}}` attribute collection. Editing them is
        // reported instead of silently dropping the change.
        if !edit.attributes.is_empty() {
            report.skipped.push(format!(
                "enumeration {}: enumeration values are not rewritten by this editor",
                edit.model_name
            ));
        }
        return 0;
    }
    let create = !edit.preserved && !edit.attributes.is_empty();
    let Some(collection) = attr_collection_mut(file, create) else {
        if !edit.attributes.is_empty() {
            report.skipped.push(format!(
                "{} {}: attribute collection not found",
                edit.kind, edit.model_name
            ));
        }
        return 0;
    };
    let stats = edit_attribute_collection(
        collection,
        &edit.attributes,
        "attribute",
        Some((&edit.model_name, None)),
        guid_to_name,
        name_to_guid,
        used_guids,
        remove_missing,
        report,
    );
    report.added_attributes += stats.added;
    report.removed_attributes += stats.removed;
    report.changed_attributes += stats.changed;
    report.changed_fields += stats.fields;
    stats.fields + stats.added + stats.removed
}

/// Counters of one [`edit_attribute_collection`] call.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct AttrEditStats {
    /// Descriptor fields changed on matched attributes.
    fields: usize,
    /// Attributes appended from the model.
    added: usize,
    /// Attributes removed from CONFIG.
    removed: usize,
    /// Matched attributes with at least one edited field.
    changed: usize,
}

/// Edit one attribute collection `{<guid>,<count>,<item>...}` in place.
///
/// `label` prefixes the report messages (`attribute` for a plain collection,
/// `tabular section <name> attribute` for a tabular one). `owner` records
/// generated attribute descriptors for metadata (PARAMS/DBSCHEMA) updates and
/// the base seed for their stable GUIDs.
fn edit_attribute_collection(
    collection: &mut V8Value,
    attributes: &[AttrDef],
    label: &str,
    owner: Option<(&str, Option<&str>)>,
    guid_to_name: &HashMap<String, String>,
    name_to_guid: &HashMap<String, String>,
    used_guids: &mut HashSet<String>,
    remove_missing: bool,
    report: &mut EditReport,
) -> AttrEditStats {
    let V8Value::List(items) = collection else {
        return AttrEditStats::default();
    };

    // Match CONFIG attributes to model attributes: exact name, then a unique
    // synonym match (keeps the descriptor GUID across a rename).
    let mut matched: Vec<Option<usize>> = vec![None; items.len().saturating_sub(2)];
    let mut claimed = vec![false; attributes.len()];
    for (slot, item) in items.iter().skip(2).enumerate() {
        let Some(desc) = find_attr_desc(item) else {
            continue;
        };
        let Some(name) = attr_desc_name(desc) else {
            continue;
        };
        if let Some(index) = attributes.iter().position(|a| a.name == name) {
            if !claimed[index] {
                matched[slot] = Some(index);
                claimed[index] = true;
            }
        }
    }
    for (slot, item) in items.iter().skip(2).enumerate() {
        if matched[slot].is_some() {
            continue;
        }
        let Some(desc) = find_attr_desc(item) else {
            continue;
        };
        let Some(named) = desc.get(1) else {
            continue;
        };
        let synonym = effective_synonym(named);
        let candidates: Vec<usize> = attributes
            .iter()
            .enumerate()
            .filter(|(index, attr)| !claimed[*index] && attr.synonym == synonym)
            .map(|(index, _)| index)
            .collect();
        if candidates.len() == 1 {
            let index = candidates[0];
            matched[slot] = Some(index);
            claimed[index] = true;
        }
    }

    let mut stats = AttrEditStats::default();
    for (slot, model_index) in matched.iter().enumerate() {
        let Some(model_index) = model_index else {
            continue;
        };
        let item = &mut items[slot + 2];
        let Some(desc) = find_attr_desc_mut(item) else {
            continue;
        };
        let fields = edit_attr_desc(
            desc,
            &attributes[*model_index],
            guid_to_name,
            name_to_guid,
            report,
        );
        if fields > 0 {
            stats.fields += fields;
            stats.changed += 1;
        }
    }

    // Remove CONFIG-only attributes (descending, so lower indices stay valid).
    if remove_missing {
        for slot in (0..matched.len()).rev() {
            if matched[slot].is_none() && find_attr_desc(&items[slot + 2]).is_some() {
                items.remove(slot + 2);
                stats.removed += 1;
            }
        }
    }

    // Add model-only attributes.
    for (index, attr) in attributes.iter().enumerate() {
        if claimed[index] {
            continue;
        }
        let prefix = match owner {
            Some((owner_name, None)) => format!("attribute:{}:{}", owner_name, attr.name),
            Some((owner_name, Some(section))) => {
                format!("attribute:{}:{}:{}", owner_name, section, attr.name)
            }
            None => format!("attribute:{}:{}", attr.name, attr.synonym),
        };
        let Some(desc) = build_attr_desc_seeded(attr, &prefix, name_to_guid, used_guids) else {
            report.skipped.push(format!(
                "{} {}: type {:?} cannot be written (unsupported or unknown reference target)",
                label, attr.name, attr.ty
            ));
            continue;
        };
        if let (Some((owner_name, section)), Some(guid)) =
            (owner, desc.get(1).and_then(named_desc_guid))
        {
            report.added_attributes_info.push(AddedAttributeInfo {
                owner: owner_name.to_string(),
                section: section.map(str::to_string),
                name: attr.name.clone(),
                guid,
            });
        }
        items.push(V8Value::List(vec![desc, V8Value::Atom("0".to_string())]));
        stats.added += 1;
    }

    if stats.added > 0 || stats.removed > 0 {
        set_collection_count(items, stats.added as i64 - stats.removed as i64);
    }
    stats
}

/// Adjust the item count at index 1 of a collection by `delta`, keeping the
/// stored count when it is not a number.
fn set_collection_count(items: &mut Vec<V8Value>, delta: i64) {
    let current = items
        .get(1)
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or((items.len() as i64 - 2).max(0));
    let next = (current + delta).max(0);
    while items.len() < 2 {
        items.push(V8Value::Atom(String::new()));
    }
    items[1] = V8Value::Atom(next.to_string());
}

fn build_attr_desc_seeded(
    attr: &AttrDef,
    seed: &str,
    name_to_guid: &HashMap<String, String>,
    used_guids: &mut HashSet<String>,
) -> Option<V8Value> {
    let spec = build_type_spec(&attr.ty, name_to_guid)?;
    let guid = fresh_guid(seed, used_guids);
    let named = V8Value::List(vec![
        V8Value::Atom("3".to_string()),
        V8Value::List(vec![
            V8Value::Atom("1".to_string()),
            V8Value::Atom("0".to_string()),
            V8Value::Atom(guid),
        ]),
        V8Value::String(attr.name.clone()),
        V8Value::List(vec![
            V8Value::Atom("1".to_string()),
            V8Value::String("ru".to_string()),
            V8Value::String(attr.synonym.clone()),
        ]),
        V8Value::String(String::new()),
        V8Value::Atom("0".to_string()),
        V8Value::Atom("0".to_string()),
        V8Value::Atom("00000000-0000-0000-0000-000000000000".to_string()),
        V8Value::Atom("0".to_string()),
    ]);
    Some(V8Value::List(vec![
        V8Value::Atom("2".to_string()),
        named,
        V8Value::List(vec![
            V8Value::String("Pattern".to_string()),
            spec,
        ]),
        V8Value::Atom(if attr.required { "1" } else { "0" }.to_string()),
    ]))
}

// ---------------------------------------------------------------------------
// Tabular sections of matched objects
// ---------------------------------------------------------------------------

/// Collection GUID of the tabular sections of a catalog/document CONFIG file
/// (observed on the real infobase; modeled the same for catalogs).
const TS_COLLECTION_GUID: &str = "21c53e09-8950-4b5e-a6a0-1054f1bbc274";
/// Collection GUID of the attributes of one tabular section (observed on the
/// real infobase and in the loader sample).
const TS_ATTR_COLLECTION_GUID: &str = "888744e1-b616-11d4-9436-004095e12fc7";

/// `{0,<named desc>}` name container (the loader's `name_container_desc`).
fn name_container(value: &V8Value) -> Option<&V8Value> {
    let list = value.as_list()?;
    if list.len() >= 2 && list[0].as_str().and_then(|s| s.parse::<f64>().ok()) == Some(0.0) {
        Some(&list[1])
    } else {
        None
    }
}

/// `true` when `value` is `{11,<guids>,{0,<name desc>},...}` (the loader's
/// `find_ts_desc` recognizes exactly this shape).
fn is_ts_node(value: &V8Value) -> bool {
    let Some(list) = value.as_list() else {
        return false;
    };
    list.len() > 5
        && list[0].as_str().and_then(|s| s.parse::<f64>().ok()) == Some(11.0)
        && name_container(&list[5]).and_then(named_desc_name).is_some()
}

fn ts_desc(node: &V8Value) -> Option<&V8Value> {
    name_container(node.as_list()?.get(5)?)
}

fn ts_desc_mut(node: &mut V8Value) -> Option<&mut V8Value> {
    let V8Value::List(items) = node else {
        return None;
    };
    let container = items.get_mut(5)?;
    let V8Value::List(parts) = container else {
        return None;
    };
    if parts.len() >= 2 && parts[0].as_str().and_then(|s| s.parse::<f64>().ok()) == Some(0.0) {
        Some(&mut parts[1])
    } else {
        None
    }
}

fn find_ts(value: &V8Value) -> Option<&V8Value> {
    if is_ts_node(value) {
        return Some(value);
    }
    if let V8Value::List(items) = value {
        for item in items {
            if let Some(found) = find_ts(item) {
                return Some(found);
            }
        }
    }
    None
}

fn find_ts_mut(value: &mut V8Value) -> Option<&mut V8Value> {
    if is_ts_node(value) {
        return Some(value);
    }
    if let V8Value::List(items) = value {
        for item in items {
            if let Some(found) = find_ts_mut(item) {
                return Some(found);
            }
        }
    }
    None
}

fn find_collection_mut<'a>(value: &'a mut V8Value, guid: &str) -> Option<&'a mut V8Value> {
    let is_match = value
        .as_list()
        .and_then(|items| items.first())
        .and_then(V8Value::as_atom)
        == Some(guid);
    if is_match {
        return Some(value);
    }
    if let V8Value::List(items) = value {
        for item in items {
            if let Some(found) = find_collection_mut(item, guid) {
                return Some(found);
            }
        }
    }
    None
}

/// Build one tabular-section item `{{2,<section>,9},1,{<attrs>}}` for a model
/// section (the shape observed in the real CONFIG text).
fn build_ts_wrapper(
    section: &TabularDef,
    owner: &str,
    seed_prefix: &str,
    name_to_guid: &HashMap<String, String>,
    used_guids: &mut HashSet<String>,
    report: &mut EditReport,
) -> (V8Value, Option<AddedTabularSectionInfo>) {
    let section_guid = fresh_guid(
        &format!("{}:section:{}:desc", seed_prefix, section.name),
        used_guids,
    );
    let named = V8Value::List(vec![
        V8Value::Atom("3".to_string()),
        V8Value::List(vec![
            V8Value::Atom("1".to_string()),
            V8Value::Atom("0".to_string()),
            V8Value::Atom(section_guid.clone()),
        ]),
        V8Value::String(section.name.clone()),
        V8Value::List(vec![
            V8Value::Atom("1".to_string()),
            V8Value::String("ru".to_string()),
            V8Value::String(section.synonym.clone()),
        ]),
        V8Value::String(String::new()),
        V8Value::Atom("0".to_string()),
        V8Value::Atom("0".to_string()),
        V8Value::Atom("00000000-0000-0000-0000-000000000000".to_string()),
        V8Value::Atom("0".to_string()),
    ]);
    let node = V8Value::List(vec![
        V8Value::Atom("11".to_string()),
        V8Value::Atom(fresh_guid(&format!("{}:section:{}:a", seed_prefix, section.name), used_guids)),
        V8Value::Atom(fresh_guid(&format!("{}:section:{}:b", seed_prefix, section.name), used_guids)),
        V8Value::Atom(fresh_guid(&format!("{}:section:{}:c", seed_prefix, section.name), used_guids)),
        V8Value::Atom(fresh_guid(&format!("{}:section:{}:d", seed_prefix, section.name), used_guids)),
        V8Value::List(vec![V8Value::Atom("0".to_string()), named]),
        V8Value::Atom("0".to_string()),
        V8Value::List(vec![V8Value::Atom("0".to_string())]),
        V8Value::List(vec![V8Value::Atom("0".to_string())]),
    ]);

    let mut attr_items = Vec::new();
    for attr in &section.attributes {
        let seed = format!("{}:section:{}:attr:{}", seed_prefix, section.name, attr.name);
        let Some(desc) = build_attr_desc_seeded(attr, &seed, name_to_guid, used_guids) else {
            report.skipped.push(format!(
                "tabular section {} attribute {}: type {:?} cannot be written \
                 (unsupported or unknown reference target)",
                section.name, attr.name, attr.ty
            ));
            continue;
        };
        let desc_guid = desc.get(1).and_then(named_desc_guid);
        attr_items.push(V8Value::List(vec![desc, V8Value::Atom("0".to_string())]));
        if let Some(guid) = desc_guid {
            report.added_attributes_info.push(AddedAttributeInfo {
                owner: owner.to_string(),
                section: Some(section.name.clone()),
                name: attr.name.clone(),
                guid,
            });
        }
    }
    let mut attr_collection = vec![
        V8Value::Atom(TS_ATTR_COLLECTION_GUID.to_string()),
        V8Value::Atom(attr_items.len().to_string()),
    ];
    attr_collection.extend(attr_items);

    (
        V8Value::List(vec![
            V8Value::List(vec![
                V8Value::Atom("2".to_string()),
                node,
                V8Value::Atom("9".to_string()),
            ]),
            V8Value::Atom("1".to_string()),
            V8Value::List(attr_collection),
        ]),
        Some(AddedTabularSectionInfo {
            owner: owner.to_string(),
            name: section.name.clone(),
            guid: section_guid,
        }),
    )
}

/// Add, remove and update the tabular sections (and their attributes) of one
/// matched object.
fn edit_object_tabular_sections(
    file: &mut V8Value,
    edit: &ObjectEdit,
    guid_to_name: &HashMap<String, String>,
    name_to_guid: &HashMap<String, String>,
    used_guids: &mut HashSet<String>,
    remove_missing: bool,
    report: &mut EditReport,
) -> usize {
    let is_object_file = file
        .as_list()
        .and_then(|top| top.first())
        .and_then(V8Value::as_atom)
        == Some("1");
    if !is_object_file {
        return 0;
    }
    let mut collections: Vec<usize> = file
        .as_list()
        .map(|top| {
            (3..top.len())
                .filter(|&i| {
                    let Some(items) = top[i].as_list() else {
                        return false;
                    };
                    items.first().and_then(V8Value::as_atom) == Some(TS_COLLECTION_GUID)
                        || items.iter().skip(2).any(|item| find_ts(item).is_some())
                })
                .collect()
        })
        .unwrap_or_default();

    if collections.is_empty() {
        if edit.tabular_sections.is_empty() {
            return 0;
        }
        // No section collection yet: append one and bump the collection count
        // at top index 2 when it is a number.
        let V8Value::List(top) = file else {
            return 0;
        };
        let index = top.len();
        top.push(V8Value::List(vec![
            V8Value::Atom(TS_COLLECTION_GUID.to_string()),
            V8Value::Atom("0".to_string()),
        ]));
        let next_count = top
            .get(2)
            .and_then(V8Value::as_atom)
            .and_then(|s| s.parse::<i64>().ok())
            .map(|count| count + 1);
        if let Some(count) = next_count {
            top[2] = V8Value::Atom(count.to_string());
        }
        collections.push(index);
    }

    let V8Value::List(top) = file else {
        return 0;
    };
    let mut claimed = vec![false; edit.tabular_sections.len()];
    let mut changed = 0usize;
    let mut add_remaining = true;

    for &collection_index in &collections {
        let V8Value::List(items) = &mut top[collection_index] else {
            continue;
        };
        // Section items of this collection: slot index, name, effective synonym.
        let slots: Vec<(usize, String, String)> = items
            .iter()
            .enumerate()
            .skip(2)
            .filter_map(|(slot, item)| {
                let desc = ts_desc(find_ts(item)?)?;
                Some((
                    slot,
                    named_desc_name(desc)?.to_string(),
                    effective_synonym(desc),
                ))
            })
            .collect();

        let mut matched: Vec<Option<usize>> = vec![None; slots.len()];
        for (index, (_, name, _)) in slots.iter().enumerate() {
            if let Some(section) = (0..edit.tabular_sections.len())
                .find(|&s| !claimed[s] && edit.tabular_sections[s].name == *name)
            {
                matched[index] = Some(section);
                claimed[section] = true;
            }
        }
        for (index, (_, _, synonym)) in slots.iter().enumerate() {
            if matched[index].is_some() {
                continue;
            }
            let candidates: Vec<usize> = (0..edit.tabular_sections.len())
                .filter(|&s| !claimed[s] && edit.tabular_sections[s].synonym == *synonym)
                .collect();
            if candidates.len() == 1 {
                matched[index] = Some(candidates[0]);
                claimed[candidates[0]] = true;
            }
        }

        for (index, section_index) in matched.iter().enumerate() {
            let Some(section_index) = section_index else {
                continue;
            };
            let section = &edit.tabular_sections[*section_index];
            let item = &mut items[slots[index].0];
            let mut section_changed = false;
            if let Some(desc) = find_ts_mut(item).and_then(ts_desc_mut) {
                let fields = edit_desc_fields(desc, Some(&section.name), &section.synonym);
                if fields > 0 {
                    changed += fields;
                    report.changed_fields += fields;
                    section_changed = true;
                }
            }
            if let Some(collection) = find_collection_mut(item, TS_ATTR_COLLECTION_GUID) {
                let label = format!("tabular section {} attribute", section.name);
                let stats = edit_attribute_collection(
                    collection,
                    &section.attributes,
                    &label,
                    Some((&edit.model_name, Some(&section.name))),
                    guid_to_name,
                    name_to_guid,
                    used_guids,
                    remove_missing,
                    report,
                );
                if stats.fields > 0 || stats.added > 0 || stats.removed > 0 {
                    section_changed = true;
                }
                report.changed_fields += stats.fields;
                report.changed_tabular_attributes += stats.changed;
                report.added_tabular_attributes += stats.added;
                report.removed_tabular_attributes += stats.removed;
                changed += stats.fields + stats.added + stats.removed;
            } else if !section.attributes.is_empty() {
                report.skipped.push(format!(
                    "tabular section {}: attribute collection not found",
                    section.name
                ));
            }
            if section_changed {
                report.changed_tabular_sections += 1;
            }
        }

        // Remove CONFIG-only sections (descending, so lower indices stay valid).
        let mut removed = 0;
        if remove_missing {
            for index in (0..slots.len()).rev() {
                if matched[index].is_none() {
                    items.remove(slots[index].0);
                    removed += 1;
                }
            }
        }

        // Add model-only sections to the first section collection.
        let mut added = 0;
        if add_remaining {
            for (section_index, section) in edit.tabular_sections.iter().enumerate() {
                if claimed[section_index] {
                    continue;
                }
                let (wrapper, info) = build_ts_wrapper(
                    section,
                    &edit.model_name,
                    &edit.model_name,
                    name_to_guid,
                    used_guids,
                    report,
                );
                items.push(wrapper);
                if let Some(info) = info {
                    report.added_tabular_sections_info.push(info);
                }
                claimed[section_index] = true;
                added += 1;
            }
            add_remaining = false;
        }

        if added > 0 || removed > 0 {
            set_collection_count(items, added as i64 - removed as i64);
            report.added_tabular_sections += added;
            report.removed_tabular_sections += removed;
            changed += added + removed;
        }
    }

    for (section_index, section) in edit.tabular_sections.iter().enumerate() {
        if !claimed[section_index] {
            report
                .skipped
                .push(format!("tabular section {}: not in bundle", section.name));
        }
    }
    changed
}

/// Editing mode of [`edit_configuration_text_with_mode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigEditMode {
    /// The model is the whole configuration: objects, forms and modules of
    /// the bundle that the model does not mention are removed.
    Full,
    /// The model is a project on top of the base configuration: objects,
    /// forms and modules the model does not mention are kept unchanged.
    Merged,
}

struct ConfigFileEntry {
    name: String,
    text: String,
    ast: Option<V8Value>,
    changed: bool,
    removed: bool,
}

fn named_desc_value(guid: &str, name: &str, synonym: &str) -> V8Value {
    let synonym = if synonym.is_empty() { name } else { synonym };
    V8Value::List(vec![
        V8Value::Atom("3".to_string()),
        V8Value::List(vec![
            V8Value::Atom("1".to_string()),
            V8Value::Atom("0".to_string()),
            V8Value::Atom(guid.to_string()),
        ]),
        V8Value::String(name.to_string()),
        V8Value::List(vec![
            V8Value::Atom("1".to_string()),
            V8Value::String("ru".to_string()),
            V8Value::String(synonym.to_string()),
        ]),
        V8Value::String(String::new()),
        V8Value::Atom("0".to_string()),
        V8Value::Atom("0".to_string()),
        V8Value::Atom("00000000-0000-0000-0000-000000000000".to_string()),
        V8Value::Atom("0".to_string()),
    ])
}

fn object_header_code_for(kind: &crate::meta::ObjectKind) -> &'static str {
    use crate::meta::ObjectKind;
    match kind {
        ObjectKind::Catalog => "57",
        ObjectKind::Document => "40",
        ObjectKind::AccumulationRegister => "28",
        ObjectKind::InformationRegister => "29",
        ObjectKind::Enumeration => "20",
        ObjectKind::Constant => "16",
        ObjectKind::Report => "19",
        ObjectKind::DataProcessor => "17",
        _ => "57",
    }
}

fn form_collection_guid(kind: &crate::meta::ObjectKind) -> &'static str {
    match kind {
        crate::meta::ObjectKind::Catalog => "fdf816d2-1ead-11d5-b975-0050bae0a95d",
        _ => "fb880e93-47d7-4127-9357-a20e69c17545",
    }
}

fn form_metadata_ast(guid: &str, name: &str, synonym: &str) -> V8Value {
    let desc = named_desc_value(guid, name, synonym);
    let type_ref = |n: &str| {
        V8Value::List(vec![
            V8Value::Atom("#".to_string()),
            V8Value::Atom("1708fdaa-cbce-4289-b373-07a5a74bee91".to_string()),
            V8Value::Atom(n.to_string()),
        ])
    };
    V8Value::List(vec![
        V8Value::Atom("1".to_string()),
        V8Value::List(vec![
            V8Value::Atom("0".to_string()),
            V8Value::List(vec![
                V8Value::Atom("13".to_string()),
                desc,
                V8Value::Atom("0".to_string()),
                V8Value::Atom("1".to_string()),
                V8Value::List(vec![
                    V8Value::Atom("2".to_string()),
                    type_ref("1"),
                    type_ref("2"),
                ]),
            ]),
        ]),
        V8Value::Atom("0".to_string()),
    ])
}

fn looks_like_module_text(text: &str) -> bool {
    const STARTS: &[&str] = &[
        "Процедура",
        "Функция",
        "Перем",
        "//",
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
    ];
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    STARTS.iter().any(|start| trimmed.starts_with(start))
}

fn original_object_module(
    model: &ConfigModel,
    kind: &crate::meta::ObjectKind,
    name: &str,
) -> Option<String> {
    model
        .source_objects
        .iter()
        .find(|p| &p.kind == kind && p.name.eq_ignore_ascii_case(name))
        .and_then(|p| p.to_metadata())
        .map(|meta| meta.module)
}

fn collect_form_refs_in(value: &V8Value, forms_by_guid: &HashMap<String, (usize, String, String)>, out: &mut Vec<String>) {
    match value {
        V8Value::Atom(text) | V8Value::String(text) => {
            let key = text.to_ascii_lowercase();
            if forms_by_guid.contains_key(&key) && !out.contains(&key) {
                out.push(key);
            }
        }
        V8Value::List(items) => {
            for item in items {
                collect_form_refs_in(item, forms_by_guid, out);
            }
        }
    }
}

fn remove_guid_tokens(value: &mut V8Value, guid_lower: &str) -> bool {
    let mut changed = false;
    if let V8Value::List(items) = value {
        let before = items.len();
        items.retain(|item| {
            !matches!(item, V8Value::Atom(t) | V8Value::String(t) if t.eq_ignore_ascii_case(guid_lower))
        });
        changed |= items.len() != before;
        for item in items {
            changed |= remove_guid_tokens(item, guid_lower);
        }
    }
    changed
}

fn add_form_ref(object_ast: &mut V8Value, kind: &crate::meta::ObjectKind, form_guid: &str) -> bool {
    let V8Value::List(top) = object_ast else {
        return false;
    };
    let wanted = form_collection_guid(kind);
    if let Some(index) = top.iter().skip(3).position(|collection| {
        collection
            .as_list()
            .and_then(|items| items.first())
            .and_then(V8Value::as_atom)
            == Some(wanted)
    }) {
        if let V8Value::List(items) = &mut top[index + 3] {
            items.push(V8Value::Atom(form_guid.to_string()));
            set_collection_count(items, 1);
            return true;
        }
    }
    // A new collection with the kind's observed forms GUID is read the same
    // way by the loader (form references are GUID tokens anywhere in the
    // object file).
    let collection = vec![
        V8Value::Atom(wanted.to_string()),
        V8Value::Atom("1".to_string()),
        V8Value::Atom(form_guid.to_string()),
    ];
    top.push(V8Value::List(collection));
    if let Some(count) = top
        .get(2)
        .and_then(V8Value::as_atom)
        .and_then(|s| s.parse::<i64>().ok())
    {
        top[2] = V8Value::Atom((count + 1).to_string());
    }
    true
}

fn generate_new_object(
    edit: &ObjectEdit,
    desc_guid: &str,
    type_guid: &str,
    name_to_guid: &HashMap<String, String>,
    used_guids: &mut HashSet<String>,
    report: &mut EditReport,
    new_files: &mut Vec<(String, String)>,
) -> V8Value {
    let seed = format!("object:{}:{}", edit.kind, edit.model_name);
    let mut attr_items = Vec::new();
    for attr in &edit.attributes {
        let Some(desc) = build_attr_desc_seeded(
            attr,
            &format!("{}:attr:{}", seed, attr.name),
            name_to_guid,
            used_guids,
        ) else {
            report.skipped.push(format!(
                "{} {}: attribute {} type {:?} cannot be written (unsupported or unknown reference target)",
                edit.kind, edit.model_name, attr.name, attr.ty
            ));
            continue;
        };
        let attr_guid = desc.get(1).and_then(named_desc_guid);
        attr_items.push(V8Value::List(vec![desc, V8Value::Atom("0".to_string())]));
        if let Some(guid) = attr_guid {
            report.added_attributes_info.push(AddedAttributeInfo {
                owner: edit.model_name.clone(),
                section: None,
                name: attr.name.clone(),
                guid,
            });
        }
    }
    let mut attr_collection = vec![
        V8Value::Atom(ATTR_COLLECTION_GUID.to_string()),
        V8Value::Atom(attr_items.len().to_string()),
    ];
    attr_collection.extend(attr_items);

    let mut collections: Vec<V8Value> = vec![V8Value::List(attr_collection)];

    if !edit.tabular_sections.is_empty() {
        let mut ts_items = Vec::new();
        for section in &edit.tabular_sections {
            let (wrapper, info) = build_ts_wrapper(
                section,
                &edit.model_name,
                &seed,
                name_to_guid,
                used_guids,
                report,
            );
            if let Some(info) = info {
                report.added_tabular_sections_info.push(info);
            }
            ts_items.push(wrapper);
        }
        let mut ts_collection = vec![
            V8Value::Atom(TS_COLLECTION_GUID.to_string()),
            V8Value::Atom(ts_items.len().to_string()),
        ];
        ts_collection.extend(ts_items);
        collections.push(V8Value::List(ts_collection));
    }

    if !edit.forms.is_empty() {
        let mut form_refs = Vec::new();
        for form in &edit.forms {
            if inferred_form_kind(&form.name) != form.kind {
                report.skipped.push(format!(
                    "form {} of {}: form kind {:?} is not stored in CONFIG (inferred from the form name)",
                    form.name, edit.model_name, form.kind
                ));
            }
            let form_guid = fresh_guid(
                &format!("{}:form:{}", seed, form.name),
                used_guids,
            );
            let synonym = if form.synonym.is_empty() {
                &form.name
            } else {
                &form.synonym
            };
            let ast = form_metadata_ast(&form_guid, &form.name, synonym);
            new_files.push((form_guid.clone(), v8text::write(&ast)));
            push_new_form_resource(
                form,
                &form_guid,
                &format!("{} {}", edit.kind, edit.model_name),
                report,
                new_files,
            );
            report.added_forms += 1;
            form_refs.push(V8Value::Atom(form_guid));
        }
        let mut forms_collection = vec![
            V8Value::Atom(form_collection_guid(&edit.object_kind).to_string()),
            V8Value::Atom(form_refs.len().to_string()),
        ];
        forms_collection.extend(form_refs);
        collections.push(V8Value::List(forms_collection));
    }

    if !edit.module.is_empty() {
        new_files.push((format!("{}.0", desc_guid), edit.module.clone()));
        report.changed_modules += 1;
    }

    let desc = named_desc_value(desc_guid, &edit.model_name, &edit.synonym);
    let mut top = vec![
        V8Value::Atom("1".to_string()),
        V8Value::List(vec![
            V8Value::Atom(object_header_code_for(&edit.object_kind).to_string()),
            V8Value::Atom(desc_guid.to_string()),
            V8Value::Atom("00000000-0000-0000-0000-000000000000".to_string()),
            V8Value::Atom(type_guid.to_string()),
            V8Value::List(vec![V8Value::Atom("0".to_string()), desc]),
            V8Value::Atom("2".to_string()),
            V8Value::Atom("1".to_string()),
            V8Value::List(vec![
                V8Value::Atom("0".to_string()),
                V8Value::Atom("0".to_string()),
            ]),
            V8Value::Atom("1".to_string()),
            V8Value::Atom("1".to_string()),
            V8Value::Atom("1".to_string()),
            V8Value::Atom("0".to_string()),
            V8Value::Atom("9".to_string()),
            V8Value::Atom("1".to_string()),
            V8Value::Atom("25".to_string()),
            V8Value::Atom("1".to_string()),
        ]),
        V8Value::Atom(collections.len().to_string()),
    ];
    top.extend(collections);
    report.added_objects += 1;
    report.added_object_info.push(AddedObjectInfo {
        kind: match edit.object_kind {
            crate::meta::ObjectKind::Catalog => "Catalog",
            crate::meta::ObjectKind::Document => "Document",
            crate::meta::ObjectKind::AccumulationRegister => "AccumulationRegister",
            crate::meta::ObjectKind::InformationRegister => "InformationRegister",
            _ => "Other",
        }
        .to_string(),
        name: edit.model_name.clone(),
        descriptor_guid: desc_guid.to_string(),
        type_guid: type_guid.to_string(),
    });
    V8Value::List(top)
}

// ---------------------------------------------------------------------------
// Form layout writer (form `.0` resource)
//
// In real CONFIG form metadata descriptors carry only the form name/synonym.
// Form attributes, commands and elements live in the form's layout resource
// (`<form guid>.0`), a V8 text tree decoded by `meta::form_layout`. The writer
// below edits that layout AST losslessly: attributes/commands are rebuilt in
// their observed record shapes and existing UI element records are updated in
// place (preserving geometry, events, columns, helper elements and conditional
// appearance). Kinds the model cannot express faithfully are reported in
// `EditReport::skipped` instead of being silently dropped.
// ---------------------------------------------------------------------------

/// Observed namespace GUID stored next to generated element ids in layouts.
const LAYOUT_ELEMENT_ID_NAMESPACE: &str = "02023637-7868-4a5f-8576-835a76e0c9ba";

fn v8_atom(text: impl Into<String>) -> V8Value {
    V8Value::Atom(text.into())
}

fn v8_pair_zero() -> V8Value {
    V8Value::List(vec![v8_atom("0"), v8_atom("0")])
}

fn v8_synonym_ru(text: &str) -> V8Value {
    if text.is_empty() {
        V8Value::List(vec![v8_atom("1"), v8_atom("0")])
    } else {
        V8Value::List(vec![
            v8_atom("1"),
            v8_atom("1"),
            V8Value::List(vec![V8Value::String("ru".to_string()), V8Value::String(text.to_string())]),
        ])
    }
}

fn v8_type_pattern(hint: Option<&str>) -> V8Value {
    let Some(hint) = hint.filter(|hint| !hint.is_empty()) else {
        return v8_atom("");
    };
    let pattern = |code: &str, len: Option<i64>| {
        let mut spec = vec![V8Value::String(code.to_string())];
        if let Some(len) = len {
            spec.push(v8_atom(len.to_string()));
        }
        V8Value::List(vec![v8_atom("Pattern"), V8Value::List(spec)])
    };
    if hint == "String" {
        return pattern("S", None);
    }
    if hint == "Number" {
        return pattern("N", None);
    }
    if let Some(len) = hint
        .strip_prefix("String(")
        .and_then(|rest| rest.strip_suffix(')'))
        .and_then(|rest| rest.parse::<i64>().ok())
    {
        return pattern("S", Some(len));
    }
    if let Some(len) = hint
        .strip_prefix("Number(")
        .and_then(|rest| rest.strip_suffix(')'))
        .and_then(|rest| rest.parse::<i64>().ok())
    {
        return pattern("N", Some(len));
    }
    match hint {
        "Boolean" => pattern("B", None),
        "Date" => pattern("D", None),
        "UUID" => pattern("U", None),
        _ => V8Value::List(vec![
            v8_atom("Pattern"),
            V8Value::List(vec![V8Value::String(hint.to_string())]),
        ]),
    }
}

fn is_layout_attr_record(value: &V8Value) -> Option<String> {
    let items = value.as_list()?;
    if items.first().and_then(V8Value::as_atom).and_then(|s| s.parse::<i64>().ok()) != Some(9) {
        return None;
    }
    match items.get(3) {
        Some(V8Value::String(name)) if !name.is_empty() => Some(name.clone()),
        _ => None,
    }
}

fn is_layout_command_record(value: &V8Value) -> Option<String> {
    let items = value.as_list()?;
    let tag = items.first().and_then(V8Value::as_atom).and_then(|s| s.parse::<i64>().ok())?;
    if !matches!(tag, 8 | 9) {
        return None;
    }
    match items.get(2) {
        Some(V8Value::String(name)) if !name.is_empty() => Some(name.clone()),
        _ => None,
    }
}

fn collect_layout_attr_records(value: &V8Value, out: &mut Vec<V8Value>) -> bool {
    if is_layout_attr_record(value).is_some() {
        out.push(value.clone());
        return true;
    }
    let Some(items) = value.as_list() else {
        return false;
    };
    let mut found = false;
    for item in items {
        if collect_layout_attr_records(item, out) {
            found = true;
        }
    }
    found
}

fn collect_layout_command_records(value: &V8Value, out: &mut Vec<V8Value>) -> bool {
    if is_layout_command_record(value).is_some() {
        out.push(value.clone());
        return true;
    }
    let Some(items) = value.as_list() else {
        return false;
    };
    let mut found = false;
    for item in items {
        if collect_layout_command_records(item, out) {
            found = true;
        }
    }
    found
}

fn layout_record_id(record: &V8Value) -> Option<i64> {
    let items = record.as_list()?;
    match items.get(1)? {
        V8Value::List(list) => list
            .iter()
            .find_map(|item| item.as_atom().and_then(|s| s.parse::<i64>().ok())),
        V8Value::Atom(text) => text.parse::<i64>().ok(),
        _ => None,
    }
}

fn layout_attr_record_new(attr: &FormAttrDef, id: i64) -> V8Value {
    V8Value::List(vec![
        v8_atom("9"),
        V8Value::List(vec![v8_atom(id.to_string())]),
        v8_atom("0"),
        V8Value::String(attr.name.clone()),
        v8_synonym_ru(&attr.title),
        v8_type_pattern(attr.ty_hint.as_deref()),
        v8_pair_zero(),
        v8_pair_zero(),
        v8_pair_zero(),
        v8_pair_zero(),
        v8_atom(if attr.main { "1" } else { "0" }),
        v8_atom("0"),
        v8_atom("0"),
        v8_atom("0"),
        v8_pair_zero(),
        v8_pair_zero(),
    ])
}

fn update_layout_attr_record(record: &mut V8Value, attr: &FormAttrDef) {
    let V8Value::List(items) = record else {
        return;
    };
    while items.len() < 16 {
        items.push(v8_atom("0"));
    }
    items[0] = v8_atom("9");
    items[3] = V8Value::String(attr.name.clone());
    items[4] = v8_synonym_ru(&attr.title);
    items[5] = v8_type_pattern(attr.ty_hint.as_deref());
    items[10] = v8_atom(if attr.main { "1" } else { "0" });
}

/// Ensures a layout root has the canonical top-level slots (attributes,
/// parameters, commands, trailing flags).
fn ensure_layout_top(ast: &mut V8Value) {
    if let V8Value::List(top) = ast {
        while top.len() < 10 {
            top.push(v8_atom("0"));
        }
    }
}

fn rebuild_layout_attributes(ast: &mut V8Value, attrs: &[FormAttrDef]) {
    ensure_layout_top(ast);
    let V8Value::List(top) = ast else {
        return;
    };
    let old_block = top.get(3).cloned();
    let mut records = Vec::new();
    let mut extras = Vec::new();
    if let Some(block) = &old_block {
        if let Some(items) = block.as_list() {
            for item in items.iter().skip(2) {
                if is_layout_attr_record(item).is_some() {
                    continue;
                }
                let mut nested = Vec::new();
                if collect_layout_attr_records(item, &mut nested) && !nested.is_empty() {
                    continue;
                }
                extras.push(item.clone());
            }
        }
        collect_layout_attr_records(block, &mut records);
    }
    let mut max_id = records
        .iter()
        .filter_map(layout_record_id)
        .max()
        .unwrap_or(0)
        .max(0);
    let mut by_name: HashMap<String, V8Value> = HashMap::new();
    for record in records {
        if let Some(name) = is_layout_attr_record(&record) {
            by_name.entry(name.to_lowercase()).or_insert(record);
        }
    }
    let mut new_records = Vec::with_capacity(attrs.len());
    for attr in attrs {
        let key = attr.name.to_lowercase();
        let mut record = if let Some(existing) = by_name.remove(&key) {
            existing
        } else {
            max_id += 1;
            layout_attr_record_new(attr, max_id)
        };
        update_layout_attr_record(&mut record, attr);
        new_records.push(record);
    }
    let mut block = vec![v8_atom("4"), v8_atom(attrs.len().to_string())];
    block.extend(new_records);
    block.extend(extras);
    top[3] = V8Value::List(block);
}

fn layout_command_record_new(command: &FormCommandDef, id: i64) -> V8Value {
    V8Value::List(vec![
        v8_atom("9"),
        V8Value::List(vec![
            v8_atom(id.to_string()),
            v8_atom(form_layout::FORM_COMMAND_NAMESPACE.to_string()),
        ]),
        V8Value::String(command.name.clone()),
        v8_synonym_ru(&command.title),
        v8_synonym_ru(&command.title),
        v8_pair_zero(),
        V8Value::List(vec![v8_atom("0"), v8_atom("0"), v8_atom("0")]),
        v8_atom("0"),
        V8Value::String(command.action.clone().unwrap_or_default()),
        v8_atom("0"),
        v8_atom("0"),
        v8_pair_zero(),
        v8_atom("1"),
        v8_atom("0"),
        v8_atom("1"),
        v8_atom("0"),
        v8_atom("0"),
        v8_atom("1"),
    ])
}

fn looks_like_bsl_identifier(text: &str) -> bool {
    if text.is_empty() || text.len() > 160 {
        return false;
    }
    if text.len() == 36
        && text.as_bytes().iter().enumerate().all(|(index, &byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
    {
        return false;
    }
    let mut has_letter = false;
    for ch in text.chars() {
        if ch.is_alphabetic() {
            has_letter = true;
        } else if !(ch.is_numeric() || ch == '_') {
            return false;
        }
    }
    has_letter
}

fn update_layout_command_record(record: &mut V8Value, command: &FormCommandDef) {
    let V8Value::List(items) = record else {
        return;
    };
    while items.len() < 9 {
        items.push(v8_atom("0"));
    }
    items[0] = v8_atom("9");
    items[2] = V8Value::String(command.name.clone());
    items[3] = v8_synonym_ru(&command.title);
    if !matches!(items.get(4), Some(V8Value::List(_))) {
        items[4] = v8_synonym_ru(&command.title);
    }
    items[8] = V8Value::String(command.action.clone().unwrap_or_default());
    for item in items.iter_mut().skip(9) {
        if let V8Value::String(text) = item {
            if looks_like_bsl_identifier(text) {
                *item = v8_atom("0");
            }
        }
    }
}

fn rebuild_layout_commands(ast: &mut V8Value, commands: &[FormCommandDef]) {
    ensure_layout_top(ast);
    let V8Value::List(top) = ast else {
        return;
    };
    let old_block = top.get(5).cloned();
    let mut records = Vec::new();
    let mut extras = Vec::new();
    let mut block_tag = "0".to_string();
    if let Some(block) = &old_block {
        if let Some(items) = block.as_list() {
            if let Some(tag) = items.first().and_then(V8Value::as_atom) {
                block_tag = tag.to_string();
            }
            for item in items.iter().skip(2) {
                if is_layout_command_record(item).is_some() {
                    continue;
                }
                let mut nested = Vec::new();
                if collect_layout_command_records(item, &mut nested) && !nested.is_empty() {
                    continue;
                }
                extras.push(item.clone());
            }
        }
        collect_layout_command_records(block, &mut records);
    }
    let mut max_id = records
        .iter()
        .filter_map(layout_record_id)
        .max()
        .unwrap_or(0)
        .max(0);
    let mut by_name: HashMap<String, V8Value> = HashMap::new();
    for record in records {
        if let Some(name) = is_layout_command_record(&record) {
            by_name.entry(name.to_lowercase()).or_insert(record);
        }
    }
    let mut new_records = Vec::with_capacity(commands.len());
    for command in commands {
        let key = command.name.to_lowercase();
        let mut record = if let Some(existing) = by_name.remove(&key) {
            existing
        } else {
            max_id += 1;
            layout_command_record_new(command, max_id)
        };
        update_layout_command_record(&mut record, command);
        new_records.push(record);
    }
    let mut block = vec![v8_atom(block_tag), v8_atom(commands.len().to_string())];
    block.extend(new_records);
    block.extend(extras);
    top[5] = V8Value::List(block);
}

fn layout_attribute_ids(ast: &V8Value) -> HashMap<String, i64> {
    let mut out = HashMap::new();
    let Some(top) = ast.as_list() else {
        return out;
    };
    let Some(block) = top.get(3) else {
        return out;
    };
    let mut records = Vec::new();
    collect_layout_attr_records(block, &mut records);
    for record in records {
        if let (Some(name), Some(id)) = (is_layout_attr_record(&record), layout_record_id(&record)) {
            out.insert(name, id);
        }
    }
    out
}

fn v8_path_record(
    path: Option<&str>,
    element_name: &str,
    attr_ids: &HashMap<String, i64>,
) -> V8Value {
    let Some(path) = path.map(str::trim).filter(|path| !path.is_empty()) else {
        return V8Value::List(vec![v8_atom("NoPath")]);
    };
    if path == element_name {
        return V8Value::List(vec![v8_atom("0")]);
    }
    if let Some(id) = attr_ids.get(path) {
        return V8Value::List(vec![
            v8_atom("1"),
            V8Value::List(vec![v8_atom(id.to_string())]),
        ]);
    }
    V8Value::List(vec![v8_atom("Path"), V8Value::String(path.to_string())])
}

fn v8_element_id(id: i64) -> V8Value {
    V8Value::List(vec![
        v8_atom(id.to_string()),
        v8_atom(LAYOUT_ELEMENT_ID_NAMESPACE.to_string()),
    ])
}

fn layout_kind_subtype(kind: form_layout::FormLayoutElementKind) -> i64 {
    use form_layout::FormLayoutElementKind as K;
    match kind {
        K::ButtonGroup => 6,
        K::Pages => 3,
        K::Page => 4,
        K::CommandBar => 9,
        _ => 0,
    }
}

fn v8_element_record_new(
    id: i64,
    element: &FormElementDef,
    attrs: &[FormAttrDef],
    attr_ids: &HashMap<String, i64>,
    report: &mut EditReport,
    form_label: &str,
) -> Option<V8Value> {
    let (kind, tag) = crate::designer::model::model_element_kind_to_layout(&element.kind)?;
    use form_layout::FormLayoutElementKind as K;
    if element.data_path.is_some()
        && !crate::designer::model::form_element_kind_supports_data_path(&element.kind)
    {
        report.skipped.push(format!(
            "{}: element {}: data_path {:?} is not stored in CONFIG layout for kind {:?}",
            form_label, element.name, element.data_path, element.kind
        ));
    }
    let title = v8_synonym_ru(element.title.as_deref().unwrap_or(""));
    let path = if crate::designer::model::form_element_kind_supports_data_path(&element.kind) {
        v8_path_record(element.data_path.as_deref(), &element.name, attr_ids)
    } else {
        v8_atom("")
    };
    let record = match (kind, tag) {
        (K::Field | K::CheckBox, 37) => V8Value::List(vec![
            v8_atom("37"),
            v8_element_id(id),
            v8_atom("0"),
            v8_atom("0"),
            v8_atom("0"),
            v8_atom("1"),
            V8Value::String(element.name.clone()),
            v8_atom("0"),
            v8_atom("0"),
            title,
            v8_synonym_ru(""),
            path,
            V8Value::List(vec![v8_atom("0")]),
            v8_atom("1"),
            v8_atom("0"),
            v8_atom("2"),
            v8_atom("0"),
            v8_atom("2"),
            v8_synonym_ru(""),
            v8_synonym_ru(""),
            v8_atom("1"),
            v8_atom("1"),
            v8_atom("0"),
            v8_atom("3"),
            v8_atom("0"),
            v8_atom("3"),
            v8_atom("1"),
            v8_atom("3"),
            v8_atom("0"),
        ]),
        (K::Table, 55) => V8Value::List(vec![
            v8_atom("55"),
            v8_element_id(id),
            v8_atom("0"),
            v8_atom("0"),
            v8_atom("0"),
            V8Value::String(element.name.clone()),
            title,
            v8_atom("0"),
            v8_atom("0"),
            v8_synonym_ru(""),
            v8_synonym_ru(""),
            path,
            v8_atom("0"),
            v8_atom("1"),
            v8_atom("0"),
            v8_atom("0"),
            v8_atom("1"),
            v8_atom("1"),
            v8_atom("1"),
            v8_atom("0"),
        ]),
        (K::Button, 31) => V8Value::List(vec![
            v8_atom("31"),
            v8_element_id(id),
            v8_atom("0"),
            v8_atom("0"),
            v8_atom("0"),
            V8Value::String(element.name.clone()),
            title,
            v8_atom("1"),
            V8Value::List(vec![v8_atom("0")]),
            v8_atom("0"),
            v8_atom("0"),
            v8_atom("0"),
            v8_atom("2"),
            v8_atom("2"),
            v8_atom("0"),
            v8_atom("0"),
            v8_atom("0"),
        ]),
        (K::Group | K::ButtonGroup | K::Pages | K::Page | K::CommandBar, 22) => {
            let subtype = layout_kind_subtype(kind);
            V8Value::List(vec![
                v8_atom("22"),
                v8_element_id(id),
                v8_atom("0"),
                v8_atom("0"),
                v8_atom("0"),
                v8_atom(subtype.to_string()),
                V8Value::String(element.name.clone()),
                title,
                v8_synonym_ru(""),
                v8_synonym_ru(""),
                v8_atom("0"),
                v8_atom("1"),
                v8_atom("0"),
                v8_atom("0"),
                v8_atom("0"),
                v8_atom("2"),
                v8_atom("2"),
                V8Value::List(vec![v8_atom("3"), v8_atom("4"), V8Value::List(vec![v8_atom("0")])]),
                V8Value::List(vec![v8_atom("7"), v8_atom("3"), v8_atom("0"), v8_atom("1"), v8_atom("100")]),
                V8Value::List(vec![v8_atom("0"), v8_atom("0"), v8_atom("0")]),
                v8_atom("1"),
            ])
        }
        (K::Label | K::Decoration, 10) => {
            let subtype = if kind == K::Decoration { "1" } else { "0" };
            V8Value::List(vec![
                v8_atom("10"),
                v8_element_id(id),
                v8_atom("0"),
                v8_atom("0"),
                v8_atom("0"),
                v8_atom(subtype),
                V8Value::String(element.name.clone()),
                title,
                v8_synonym_ru(""),
                v8_synonym_ru(""),
                v8_atom("1"),
                v8_atom("0"),
                v8_atom("0"),
            ])
        }
        _ => return None,
    };
    let _ = attrs;
    Some(record)
}

/// Classifies a layout element record into `(name, model kind token, tag)`.
fn layout_element_record_model_kind(value: &V8Value) -> Option<(String, String, i64)> {
    let items = value.as_list()?;
    let tag = items.first()?.as_atom()?.parse::<i64>().ok()?;
    let id = items.get(1)?;
    match id {
        V8Value::List(list)
            if list
                .first()
                .and_then(V8Value::as_atom)
                .and_then(|s| s.parse::<i64>().ok())
                .is_some() => {}
        _ => return None,
    }
    let name_at = |index: usize| -> Option<&str> {
        match items.get(index) {
            Some(V8Value::String(name)) if !name.is_empty() && name != "Pattern" => {
                Some(name.as_str())
            }
            _ => None,
        }
    };
    let subtype = items
        .get(5)
        .and_then(V8Value::as_atom)
        .and_then(|s| s.parse::<i64>().ok());
    match tag {
        17..=22 => {
            let name = name_at(6)?;
            let lower = name.to_lowercase();
            let kind = match subtype {
                Some(3) => "pages",
                Some(4) => "page",
                Some(6) => "button_group",
                Some(9) => "command_bar",
                Some(8) => return None,
                Some(0)
                    if lower.ends_with("команднаяпанель") || lower.ends_with("компанель") =>
                {
                    "command_bar"
                }
                _ if lower.ends_with("контекстноеменю") => return None,
                _ if lower.ends_with("команднаяпанель") || lower.ends_with("компанель") => {
                    "command_bar"
                }
                _ => "group",
            };
            Some((name.to_string(), kind.to_string(), tag))
        }
        8 | 10 | 11 | 12 => {
            let name = name_at(6)?;
            let lower = name.to_lowercase();
            if lower.ends_with("расширеннаяподсказка") || lower.ends_with("extendedtooltip") {
                return None;
            }
            let kind = if subtype == Some(1) { "decoration" } else { "label" };
            Some((name.to_string(), kind.to_string(), tag))
        }
        32 | 33 | 34 | 35 | 37 => Some((name_at(6)?.to_string(), "field".to_string(), tag)),
        47 | 48 | 49 | 50 | 51 | 53 | 54 | 55 => {
            let name = name_at(5).or_else(|| name_at(6))?;
            Some((name.to_string(), "table".to_string(), tag))
        }
        28 | 29 | 30 | 31 => {
            let name = name_at(5).or_else(|| name_at(6))?;
            Some((name.to_string(), "button".to_string(), tag))
        }
        _ => None,
    }
}

fn max_layout_element_id(value: &V8Value) -> i64 {
    let mut max = 0i64;
    if let Some(items) = value.as_list() {
        let tag = items
            .first()
            .and_then(V8Value::as_atom)
            .and_then(|s| s.parse::<i64>().ok());
        if let Some(tag) = tag {
            if matches!(
                tag,
                3 | 4 | 5 | 8 | 10 | 11 | 12 | 17..=22 | 28..=35 | 37 | 47..=51 | 53..=55
            ) {
                if let Some(id) = layout_record_id(value) {
                    max = max.max(id);
                }
            }
        }
        for item in items {
            max = max.max(max_layout_element_id(item));
        }
    }
    max
}

fn update_layout_element_record(
    record: &mut V8Value,
    wanted: &FormElementDef,
    attrs: &[FormAttrDef],
    attr_ids: &HashMap<String, i64>,
    next_id: &mut i64,
    report: &mut EditReport,
    form_label: &str,
) {
    let Some((_, current_kind, current_tag)) = layout_element_record_model_kind(record) else {
        return;
    };
    let Some((desired_layout_kind, desired_tag)) =
        crate::designer::model::model_element_kind_to_layout(&wanted.kind)
    else {
        report.skipped.push(format!(
            "{}: element {} kind {:?} is not written to CONFIG layout (unsupported kind)",
            form_label, wanted.name, wanted.kind
        ));
        return;
    };
    if wanted.data_path.is_some()
        && !crate::designer::model::form_element_kind_supports_data_path(&wanted.kind)
    {
        report.skipped.push(format!(
            "{}: element {}: data_path {:?} is not stored in CONFIG layout for kind {:?}",
            form_label, wanted.name, wanted.data_path, wanted.kind
        ));
    }
    let same_category = matches!(
        (current_kind.as_str(), desired_layout_kind),
        ("field", form_layout::FormLayoutElementKind::Field | form_layout::FormLayoutElementKind::CheckBox)
            | ("table", form_layout::FormLayoutElementKind::Table)
            | ("button", form_layout::FormLayoutElementKind::Button)
            | ("group" | "button_group" | "pages" | "page" | "command_bar", form_layout::FormLayoutElementKind::Group | form_layout::FormLayoutElementKind::ButtonGroup | form_layout::FormLayoutElementKind::Pages | form_layout::FormLayoutElementKind::Page | form_layout::FormLayoutElementKind::CommandBar)
            | ("label" | "decoration", form_layout::FormLayoutElementKind::Label | form_layout::FormLayoutElementKind::Decoration)
    );
    let id = layout_record_id(record).unwrap_or_else(|| {
        *next_id += 1;
        *next_id
    });
    let replace = !same_category
        || (matches!(current_tag, 28..=31) && desired_tag != current_tag)
        || (matches!(current_tag, 47..=55) && desired_tag != current_tag);
    if replace {
        let nested_elements = {
            let mut count = 0usize;
            fn count_children(value: &V8Value, count: &mut usize) {
                if let Some(items) = value.as_list() {
                    for item in items {
                        if layout_element_record_model_kind(item).is_some() {
                            *count += 1;
                        } else {
                            count_children(item, count);
                        }
                    }
                }
            }
            count_children(record, &mut count);
            count
        };
        if nested_elements > 0 {
            report.skipped.push(format!(
                "{}: element {}: changing kind from {:?} to {:?} would drop nested controls (skipped)",
                form_label, wanted.name, current_kind, wanted.kind
            ));
            return;
        }
        if let Some(new_record) = v8_element_record_new(
            id, wanted, attrs, attr_ids, report, form_label,
        ) {
            *record = new_record;
        }
        return;
    }

    let V8Value::List(items) = record else {
        return;
    };
    while items.len() < 13 {
        items.push(v8_atom("0"));
    }
    // Determine shape-dependent name/title/path indexes for real records.
    let name_is_at5 = matches!(items.get(5), Some(V8Value::String(name)) if !name.is_empty() && name != "Pattern");
    let name_is_at6 = matches!(items.get(6), Some(V8Value::String(name)) if !name.is_empty() && name != "Pattern");
    let (name_idx, title_idx, path_idx, subtype_idx) = match current_tag {
        17..=22 => (6, 7, None, Some(5)),
        8 | 10 | 11 | 12 => (6, 7, None, Some(5)),
        32..=37 => (6, 9, Some(11), None),
        47..=55 => {
            if name_is_at5 {
                (5, 6, Some(11), None)
            } else if name_is_at6 {
                (6, 7, Some(12), None)
            } else {
                (5, 6, Some(11), None)
            }
        }
        28..=31 => {
            if name_is_at5 {
                (5, 6, None, None)
            } else if name_is_at6 {
                (6, 7, None, None)
            } else if items.get(5).and_then(V8Value::as_atom).is_some() {
                (6, 7, None, None)
            } else {
                (6, 7, None, None)
            }
        }
        _ => return,
    };
    items[name_idx] = V8Value::String(wanted.name.clone());
    items[title_idx] = v8_synonym_ru(wanted.title.as_deref().unwrap_or(""));
    if let Some(subtype_idx) = subtype_idx {
        items[subtype_idx] = v8_atom(layout_kind_subtype(desired_layout_kind).to_string());
    }
    if let Some(path_idx) = path_idx {
        if path_idx >= items.len() {
            items.resize(path_idx + 1, v8_atom("0"));
        }
        items[path_idx] =
            v8_path_record(wanted.data_path.as_deref(), &wanted.name, attr_ids);
    }
}

fn sync_layout_elements_recursive(
    value: &mut V8Value,
    wanted: &HashMap<String, FormElementDef>,
    keep_names: &HashSet<String>,
    unchanged: &HashSet<String>,
    seen: &mut HashSet<String>,
    next_id: &mut i64,
    attrs: &[FormAttrDef],
    attr_ids: &HashMap<String, i64>,
    report: &mut EditReport,
    form_label: &str,
) -> bool {
    // Returns true when this value is a supported element record removed from
    // the model (the parent list drops it).
    let record_info = layout_element_record_model_kind(value);
    if let Some((name, _kind, _tag)) = record_info {
        let key = name.to_lowercase();
        if let Some(target) = wanted.get(&key) {
            if seen.insert(key.clone()) && !unchanged.contains(&key) {
                update_layout_element_record(
                    value,
                    target,
                    attrs,
                    attr_ids,
                    next_id,
                    report,
                    form_label,
                );
            }
        } else if keep_names.contains(&key) {
            // Model carries an unsupported kind with this name: keep the
            // original record untouched.
        } else {
            return true;
        }
    }
    if let V8Value::List(items) = value {
        let mut new_items = Vec::with_capacity(items.len());
        for mut item in std::mem::take(items) {
            if !sync_layout_elements_recursive(
                &mut item,
                wanted,
                keep_names,
                unchanged,
                seen,
                next_id,
                attrs,
                attr_ids,
                report,
                form_label,
            ) {
                new_items.push(item);
            }
        }
        *items = new_items;
    }
    false
}

fn sync_layout_elements(
    ast: &mut V8Value,
    elements: &[FormElementDef],
    attrs: &[FormAttrDef],
    attr_ids: &HashMap<String, i64>,
    unchanged: &HashSet<String>,
    report: &mut EditReport,
    form_label: &str,
) {
    let mut wanted: HashMap<String, FormElementDef> = HashMap::new();
    let mut keep_names: HashSet<String> = HashSet::new();
    for element in elements {
        if crate::designer::model::model_element_kind_to_layout(&element.kind).is_some() {
            wanted
                .entry(element.name.to_lowercase())
                .or_insert_with(|| element.clone());
        } else {
            report.skipped.push(format!(
                "{}: element {} kind {:?} is not written to CONFIG layout (unsupported kind)",
                form_label, element.name, element.kind
            ));
            keep_names.insert(element.name.to_lowercase());
        }
    }
    let mut next_id = max_layout_element_id(ast) + 1;
    let mut seen: HashSet<String> = HashSet::new();
    let mut root = std::mem::replace(ast, v8_atom(""));
    let removed = sync_layout_elements_recursive(
        &mut root,
        &wanted,
        &keep_names,
        unchanged,
        &mut seen,
        &mut next_id,
        attrs,
        attr_ids,
        report,
        form_label,
    );
    let _ = removed;
    *ast = root;
    // Append newly added model elements as root children (the parser walks the
    // whole root tree; real nested elements keep their original positions).
    let mut appended: Vec<(String, V8Value)> = Vec::new();
    if let V8Value::List(top) = ast {
        for element in elements {
            let key = element.name.to_lowercase();
            if seen.contains(&key) || keep_names.contains(&key) {
                continue;
            }
            if crate::designer::model::model_element_kind_to_layout(&element.kind).is_none() {
                continue;
            }
            let mut id = next_id;
            next_id += 1;
            if let Some(record) = v8_element_record_new(
                id, element, attrs, attr_ids, report, form_label,
            ) {
                appended.push((key, record));
            }
            let _ = &mut id;
        }
        if !appended.is_empty() {
            if top.get(1).and_then(V8Value::as_list).is_some() {
                if let Some(V8Value::List(root_items)) = top.get_mut(1) {
                    root_items.extend(appended.into_iter().map(|(_, record)| record));
                }
            } else {
                top.extend(appended.into_iter().map(|(_, record)| record));
            }
        }
    }
}

fn replace_layout_module_strings(
    value: &mut V8Value,
    old_module: &str,
    new_module: &str,
) -> bool {
    let mut changed = false;
    match value {
        V8Value::String(text) | V8Value::Atom(text) => {
            let trimmed = text.trim_start_matches('\u{feff}').trim_start();
            if trimmed == old_module || text == old_module {
                *text = new_module.to_string();
                changed = true;
            }
        }
        V8Value::List(items) => {
            for item in items {
                changed |= replace_layout_module_strings(item, old_module, new_module);
            }
        }
    }
    changed
}

fn set_layout_module_slot(ast: &mut V8Value, module: &str) -> bool {
    let V8Value::List(top) = ast else {
        return false;
    };
    if top.len() > 2 {
        let empty = matches!(&top[2], V8Value::String(s) | V8Value::Atom(s) if s.is_empty());
        if empty {
            top[2] = V8Value::String(module.to_string());
            return true;
        }
    }
    top.push(V8Value::String(module.to_string()));
    true
}

fn update_layout_module(ast: &mut V8Value, old_module: &str, new_module: &str) -> bool {
    if old_module == new_module {
        return false;
    }
    let mut changed = false;
    if !old_module.is_empty() {
        changed = replace_layout_module_strings(ast, old_module, new_module);
    }
    if !changed && !new_module.is_empty() {
        changed = set_layout_module_slot(ast, new_module);
    }
    changed
}

/// `true` when the configurator's layout writer supports an element kind.
pub fn form_element_kind_written_to_config(kind: &str) -> bool {
    crate::designer::model::model_element_kind_to_layout(kind).is_some()
}

/// `true` when a data path is stored in the layout for an element kind.
pub fn form_element_data_path_written_to_config(kind: &str) -> bool {
    crate::designer::model::form_element_kind_supports_data_path(kind)
}

fn form_layout_label(object_label: &str, form_name: &str) -> String {
    format!("{}: form {}", object_label, form_name)
}

/// Creates a complete synthetic layout AST for a new form (or for a form whose
/// plain module resource is upgraded to a layout resource).
fn build_form_layout_ast(
    form: &FormEdit,
    module: &str,
    report: &mut EditReport,
    form_label: &str,
) -> V8Value {
    let root = V8Value::List(vec![
        v8_atom("50"),
        v8_atom("0"),
        v8_atom("0"),
        v8_atom("0"),
        v8_atom("0"),
        v8_atom("1"),
        v8_atom("0"),
        v8_atom("0"),
        v8_atom("00000000-0000-0000-0000-000000000000"),
        v8_atom("1"),
        v8_pair_zero(),
        v8_atom("0"),
        v8_atom("0"),
        v8_atom("1"),
        v8_atom("1"),
        v8_atom("1"),
        v8_atom("0"),
        v8_atom("1"),
        v8_atom("0"),
        V8Value::List(vec![v8_atom("0"), v8_atom("1"), v8_atom("0")]),
        V8Value::List(vec![v8_atom("0")]),
        v8_atom("1"),
    ]);
    let mut ast = V8Value::List(vec![
        v8_atom("4"),
        root,
        V8Value::String(module.to_string()),
        v8_pair_zero(),
        v8_pair_zero(),
        v8_pair_zero(),
        v8_pair_zero(),
        v8_pair_zero(),
        v8_atom("0"),
        v8_atom("0"),
    ]);
    rebuild_layout_attributes(&mut ast, &form.attributes);
    rebuild_layout_commands(&mut ast, &form.commands);
    let attr_ids = layout_attribute_ids(&ast);
    let unchanged = HashSet::new();
    sync_layout_elements(
        &mut ast,
        &form.elements,
        &form.attributes,
        &attr_ids,
        &unchanged,
        report,
        form_label,
    );
    ast
}

/// Queues the `.0` resource of a newly created form (layout JSON when the
/// form carries attributes/commands/elements, otherwise a plain module file).
fn push_new_form_resource(
    form: &FormEdit,
    form_guid: &str,
    object_label: &str,
    report: &mut EditReport,
    new_files: &mut Vec<(String, String)>,
) {
    let has_layout = !form.attributes.is_empty()
        || !form.commands.is_empty()
        || !form.elements.is_empty();
    if has_layout && form.layout_editable {
        let label = form_layout_label(object_label, &form.name);
        let ast = build_form_layout_ast(form, &form.module, report, &label);
        new_files.push((format!("{}.0", form_guid), v8text::write(&ast)));
        report.changed_form_layouts += 1;
        if !form.module.is_empty() {
            report.changed_modules += 1;
        }
    } else if !form.module.is_empty() {
        new_files.push((format!("{}.0", form_guid), form.module.clone()));
        report.changed_modules += 1;
    }
}

struct FormLayoutChanges {
    attributes: bool,
    commands: bool,
    elements: bool,
}

impl FormLayoutChanges {
    fn any(&self) -> bool {
        self.attributes || self.commands || self.elements
    }
}

fn layout_changes_against(
    form: &FormEdit,
    baseline: &crate::designer::model::FormDef,
) -> FormLayoutChanges {
    FormLayoutChanges {
        attributes: form.attributes != baseline.attributes,
        commands: form.commands != baseline.commands,
        elements: form.elements != baseline.elements,
    }
}

fn baseline_form_from_layout(
    form: &FormEdit,
    layout: Option<&form_layout::FormLayout>,
    module: &str,
) -> crate::designer::model::FormDef {
    let meta_form = crate::meta::FormMeta {
        name: form.name.clone(),
        kind: crate::meta::FormKind::Item,
        module: module.to_string(),
        layout: layout.cloned(),
    };
    crate::designer::model::form_from_meta(&meta_form)
}

/// Applies the model form's layout/module data to its CONFIG resource.
///
/// Returns `true` when the resource was changed (existing entry edited,
/// removed or a new resource queued in `new_files`).
fn apply_form_resource_change(
    entries: &mut [ConfigFileEntry],
    form_guid: &str,
    form: &FormEdit,
    object_label: &str,
    form_name: &str,
    mode: ConfigEditMode,
    report: &mut EditReport,
    new_files: &mut Vec<(String, String)>,
) -> bool {
    if !form.layout_editable {
        let original = original_form_module_from_entries(entries, form_guid);
        let before_modules = report.changed_modules;
        apply_form_module_change(
            entries,
            form_guid,
            &form.module,
            original.as_deref(),
            mode,
            report,
            new_files,
        );
        let changed_resource = entries
            .iter()
            .any(|entry| entry.changed && entry.name.eq_ignore_ascii_case(&format!("{}.0", form_guid)));
        return report.changed_modules != before_modules || changed_resource;
    }
    let resource_name = format!("{}.0", form_guid);
    let form_label = form_layout_label(object_label, form_name);
    let resource_index = entries
        .iter()
        .position(|entry| entry.name.eq_ignore_ascii_case(&resource_name) && !entry.removed);
    let existing_text = resource_index.map(|index| entries[index].text.clone());
    let is_module_text = existing_text
        .as_deref()
        .map(looks_like_module_text)
        .unwrap_or(false);
    let is_layout_text = existing_text
        .as_deref()
        .map(|text| {
            !looks_like_module_text(text)
                && text.trim_start_matches('\u{feff}').trim_start().starts_with('{')
        })
        .unwrap_or(false);
    let existing_layout = if is_layout_text {
        existing_text
            .as_deref()
            .and_then(|text| form_layout::parse_form_layout_text(text).ok())
    } else {
        None
    };
    if existing_text.is_some() && !is_module_text && existing_layout.is_none() {
        if !form.attributes.is_empty()
            || !form.commands.is_empty()
            || !form.elements.is_empty()
            || !form.module.is_empty()
        {
            report.skipped.push(format!(
                "{}: resource {} is not a V8 layout or BSL module text; layout/module edits were not written",
                form_label, resource_name
            ));
        }
        return false;
    }
    let existing_module_text = if is_module_text {
        existing_text
            .as_deref()
            .map(|text| text.trim_start_matches('\u{feff}').to_string())
    } else {
        None
    };
    let original_module = existing_layout
        .as_ref()
        .map(|layout| layout.module.clone())
        .or_else(|| existing_module_text.clone())
        .unwrap_or_default();
    let desired_module = match mode {
        ConfigEditMode::Merged if form.module.is_empty() => original_module.clone(),
        _ => form.module.clone(),
    };
    let module_changed = desired_module != original_module;
    let changes = if let Some(layout) = &existing_layout {
        let baseline = baseline_form_from_layout(form, Some(layout), &original_module);
        layout_changes_against(form, &baseline)
    } else {
        let baseline = baseline_form_from_layout(form, None, &original_module);
        layout_changes_against(form, &baseline)
    };

    if let Some(layout) = &existing_layout {
        if !changes.any() && !module_changed {
            return false;
        }
        let Some(mut ast) = existing_text.as_deref().and_then(|text| v8text::parse(text).ok())
        else {
            report.skipped.push(format!(
                "{}: layout resource {} cannot be parsed as V8 text; edits were not written",
                form_label, resource_name
            ));
            return false;
        };
        if changes.attributes {
            rebuild_layout_attributes(&mut ast, &form.attributes);
        }
        if changes.commands {
            rebuild_layout_commands(&mut ast, &form.commands);
        }
        if changes.elements {
            let attr_ids = layout_attribute_ids(&ast);
            let mut unchanged = HashSet::new();
            for original_element in &layout.elements {
                if let Some(model_element) =
                    crate::designer::model::layout_element_to_model(original_element)
                {
                    if form.elements.iter().any(|element| {
                        element.name.eq_ignore_ascii_case(&model_element.name)
                            && *element == model_element
                    }) {
                        unchanged.insert(model_element.name.to_lowercase());
                    }
                }
            }
            sync_layout_elements(
                &mut ast,
                &form.elements,
                &form.attributes,
                &attr_ids,
                &unchanged,
                report,
                &form_label,
            );
        }
        if module_changed {
            if !update_layout_module(&mut ast, &layout.module, &desired_module) {
                report.skipped.push(format!(
                    "{}: form module location was not found in layout resource {}",
                    form_label, resource_name
                ));
            }
        }
        let new_text = v8text::write(&ast);
        let old_text = existing_text.unwrap_or_default();
        if new_text != old_text {
            if let Some(index) = resource_index {
                entries[index].text = new_text;
                entries[index].changed = true;
            }
            if changes.any() {
                report.changed_form_layouts += 1;
            }
            if module_changed {
                report.changed_modules += 1;
            }
            return true;
        }
        if changes.any() || module_changed {
            report.changed_form_layouts += 1;
        }
        return false;
    }

    // No existing layout resource: either no resource, or a plain BSL module.
    if !changes.any() && !module_changed {
        return false;
    }
    if changes.any() {
        let module = if desired_module.is_empty() && !existing_module_text.as_deref().unwrap_or("").is_empty() {
            existing_module_text.clone().unwrap_or_default()
        } else {
            desired_module.clone()
        };
        let ast = build_form_layout_ast(form, &module, report, &form_label);
        let text = v8text::write(&ast);
        match resource_index {
            Some(index) => {
                entries[index].text = text;
                entries[index].changed = true;
            }
            None => {
                new_files.push((resource_name.clone(), text));
            }
        }
        report.changed_form_layouts += 1;
        if module_changed {
            report.changed_modules += 1;
        }
        return true;
    }
    // Module-only change on a plain module resource / absent resource.
    match resource_index {
        Some(index) => {
            if desired_module.is_empty() {
                if mode == ConfigEditMode::Merged {
                    return false;
                }
                entries[index].removed = true;
            } else {
                entries[index].text = desired_module;
                entries[index].changed = true;
            }
            report.changed_modules += 1;
            true
        }
        None => {
            if !desired_module.is_empty() {
                new_files.push((resource_name, desired_module));
                report.changed_modules += 1;
                true
            } else {
                false
            }
        }
    }
}

/// Original BSL module text of a form resource, if the resource is plain text.
fn original_form_module_from_entries(entries: &[ConfigFileEntry], form_guid: &str) -> Option<String> {
    let name = format!("{}.0", form_guid);
    let entry = entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(&name) && !entry.removed)?;
    if looks_like_module_text(&entry.text) {
        Some(entry.text.trim_start_matches('\u{feff}').to_string())
    } else {
        None
    }
}

fn apply_form_module_change(
    entries: &mut [ConfigFileEntry],
    form_guid: &str,
    desired: &str,
    original: Option<&str>,
    mode: ConfigEditMode,
    report: &mut EditReport,
    new_files: &mut Vec<(String, String)>,
) {
    let resource_name = format!("{}.0", form_guid);
    let resource_index = entries
        .iter()
        .position(|e| e.name.eq_ignore_ascii_case(&resource_name) && !e.removed);
    let existing_module = resource_index.and_then(|i| {
        if looks_like_module_text(&entries[i].text) {
            Some(entries[i].text.trim_start_matches('\u{feff}').to_string())
        } else {
            None
        }
    });
    let is_layout = resource_index.is_some() && existing_module.is_none();
    let reference = original
        .map(str::to_string)
        .or_else(|| existing_module.clone())
        .unwrap_or_default();
    if desired == reference {
        return;
    }
    if mode == ConfigEditMode::Merged && desired.is_empty() {
        return;
    }
    if is_layout {
        if !desired.is_empty() || !reference.is_empty() {
            report.skipped.push(format!(
                "form {}: module change not written, the form has a layout resource {}",
                form_guid, resource_name
            ));
        }
        return;
    }
    match resource_index {
        Some(index) => {
            if desired.is_empty() {
                entries[index].removed = true;
            } else {
                entries[index].text = desired.to_string();
                entries[index].changed = true;
            }
            report.changed_modules += 1;
        }
        None => {
            if !desired.is_empty() {
                new_files.push((resource_name, desired.to_string()));
                report.changed_modules += 1;
            }
        }
    }
}

fn apply_object_module_change(
    entries: &mut [ConfigFileEntry],
    object_entry_index: usize,
    object_guid: &str,
    edit: &ObjectEdit,
    model: &ConfigModel,
    mode: ConfigEditMode,
    report: &mut EditReport,
    new_files: &mut Vec<(String, String)>,
) {
    if edit.object_kind == crate::meta::ObjectKind::AccumulationRegister
        || edit.object_kind == crate::meta::ObjectKind::InformationRegister
    {
        return;
    }
    let resource_name = format!("{}.0", object_guid);
    let resource_index = entries
        .iter()
        .position(|e| e.name.eq_ignore_ascii_case(&resource_name) && !e.removed);
    let existing_module = resource_index.and_then(|i| {
        if looks_like_module_text(&entries[i].text) {
            Some(entries[i].text.trim_start_matches('\u{feff}').to_string())
        } else {
            None
        }
    });
    let is_layout = resource_index.is_some() && existing_module.is_none();
    if is_layout && !edit.module.is_empty() {
        let original = original_object_module(model, &edit.object_kind, &edit.model_name);
        if original.as_deref() != Some(edit.module.as_str()) {
            report.skipped.push(format!(
                "{} {}: module change not written, resource {} is not plain BSL text",
                edit.kind, edit.model_name, resource_name
            ));
        }
        return;
    }
    apply_form_module_change(
        entries,
        object_guid,
        &edit.module,
        original_object_module(model, &edit.object_kind, &edit.model_name).as_deref(),
        mode,
        report,
        new_files,
    );
    let _ = object_entry_index;
}

fn edit_existing_forms(
    entries: &mut [ConfigFileEntry],
    object_entry_index: usize,
    edit: &ObjectEdit,
    _model: &ConfigModel,
    mode: ConfigEditMode,
    forms_by_guid: &HashMap<String, (usize, String, String)>,
    name_to_guid: &HashMap<String, String>,
    used_guids: &mut HashSet<String>,
    report: &mut EditReport,
    new_files: &mut Vec<(String, String)>,
) -> usize {
    let mut changed = 0usize;
    let Some(object_ast) = entries[object_entry_index].ast.as_ref() else {
        return 0;
    };
    let mut existing_guids = Vec::new();
    collect_form_refs_in(object_ast, forms_by_guid, &mut existing_guids);
    // Existing form (guid, entry index, current name, effective synonym).
    let existing: Vec<(String, usize, String, String)> = existing_guids
        .iter()
        .filter_map(|guid| {
            let (fi, name, syn) = forms_by_guid.get(guid)?;
            Some((guid.clone(), *fi, name.clone(), syn.clone()))
        })
        .collect();
    if existing.is_empty() && edit.forms.is_empty() {
        return 0;
    }

    let mut existing_matched = vec![None; existing.len()];
    let mut model_matched = vec![false; edit.forms.len()];
    for (ei, (_, _, name, _)) in existing.iter().enumerate() {
        if let Some(mi) = edit
            .forms
            .iter()
            .enumerate()
            .find(|(mi, f)| !model_matched[*mi] && f.name.eq_ignore_ascii_case(name))
            .map(|(mi, _)| mi)
        {
            existing_matched[ei] = Some(mi);
            model_matched[mi] = true;
        }
    }
    // A single unmatched existing form plus a single unmatched model form is
    // treated as a rename so the form GUID/layout survives.
    let unmatched_existing: Vec<usize> = (0..existing.len())
        .filter(|ei| existing_matched[*ei].is_none())
        .collect();
    let unmatched_model: Vec<usize> = (0..edit.forms.len())
        .filter(|mi| !model_matched[*mi])
        .collect();
    if unmatched_existing.len() == 1 && unmatched_model.len() == 1 {
        existing_matched[unmatched_existing[0]] = Some(unmatched_model[0]);
        model_matched[unmatched_model[0]] = true;
    }

    // Edit matched forms.
    for (ei, mi) in existing.iter().zip(existing_matched.iter()) {
        let Some(mi) = mi else {
            continue;
        };
        let (guid, fi, old_name, old_syn) = ei;
        let wanted = &edit.forms[*mi];
        if inferred_form_kind(&wanted.name) != wanted.kind {
            report.skipped.push(format!(
                "form {} of {}: form kind {:?} is not stored in CONFIG (inferred from the form name)",
                wanted.name, edit.model_name, wanted.kind
            ));
        }
        let rename = (wanted.name != *old_name).then_some(wanted.name.as_str());
        let wanted_syn = if wanted.synonym.is_empty() {
            old_syn.clone()
        } else {
            wanted.synonym.clone()
        };
        if rename.is_some() || wanted_syn != *old_syn {
            if let Some(ast) = entries[*fi].ast.as_mut() {
                if let Some(desc) = find_named_desc_mut(ast, &mut |v| {
                    is_named_desc(v) && named_desc_name(v) == Some(old_name.as_str())
                }) {
                    let fields = edit_desc_fields(desc, rename, &wanted_syn);
                    if fields > 0 {
                        entries[*fi].changed = true;
                        report.changed_fields += fields;
                        changed += fields;
                    }
                }
            }
        }
        let before_modules = report.changed_modules;
        let object_label = format!("{} {}", edit.kind, edit.model_name);
        apply_form_resource_change(
            entries,
            guid,
            wanted,
            &object_label,
            old_name,
            mode,
            report,
            new_files,
        );
        if report.changed_modules != before_modules {
            changed += 1;
        }
    }

    // Remove CONFIG-only forms in full mode.
    for (ei, matched) in existing.iter().zip(existing_matched.iter()) {
        if matched.is_some() {
            continue;
        }
        let (guid, fi, name, _) = ei;
        if mode == ConfigEditMode::Merged {
            report.skipped.push(format!(
                "{} {}: form {} is not in the model (kept)",
                edit.kind, edit.model_name, name
            ));
            continue;
        }
        entries[*fi].removed = true;
        let resource = format!("{}.0", guid);
        if let Some(ri) = entries
            .iter()
            .position(|e| e.name.eq_ignore_ascii_case(&resource))
        {
            entries[ri].removed = true;
        }
        if let Some(ast) = entries[object_entry_index].ast.as_mut() {
            if remove_guid_tokens(ast, guid) {
                entries[object_entry_index].changed = true;
                changed += 1;
            }
        }
        report.removed_forms += 1;
    }

    // Add new model forms.
    for (mi, form) in edit.forms.iter().enumerate() {
        if model_matched[mi] {
            continue;
        }
        if inferred_form_kind(&form.name) != form.kind {
            report.skipped.push(format!(
                "form {} of {}: form kind {:?} is not stored in CONFIG (inferred from the form name)",
                form.name, edit.model_name, form.kind
            ));
        }
        let form_guid = fresh_guid(
            &format!(
                "object:{}:{}:form:{}",
                edit.kind, edit.model_name, form.name
            ),
            used_guids,
        );
        let synonym = if form.synonym.is_empty() {
            &form.name
        } else {
            &form.synonym
        };
        let ast = form_metadata_ast(&form_guid, &form.name, synonym);
        new_files.push((form_guid.clone(), v8text::write(&ast)));
        push_new_form_resource(
            form,
            &form_guid,
            &format!("{} {}", edit.kind, edit.model_name),
            report,
            new_files,
        );
        report.added_forms += 1;
        if let Some(ast) = entries[object_entry_index].ast.as_mut() {
            if add_form_ref(ast, &edit.object_kind, &form_guid) {
                entries[object_entry_index].changed = true;
                changed += 1;
            }
        }
    }
    let _ = name_to_guid;
    changed
}

/// Edit the CONFIG metadata text `bundle` with the fields of `model`.
///
/// Files whose descriptor fields did not change keep their original text byte
/// for byte, so an unchanged model returns the input bundle unchanged.
pub fn edit_configuration_text(
    bundle: &str,
    model: &ConfigModel,
) -> Result<(String, EditReport), ConfigEditError> {
    edit_configuration_text_with_mode(bundle, model, ConfigEditMode::Full)
}

/// Like [`edit_configuration_text`] but keeps base objects/forms/modules the
/// model does not mention ([`ConfigEditMode::Merged`]).
pub fn edit_configuration_text_merged(
    bundle: &str,
    model: &ConfigModel,
) -> Result<(String, EditReport), ConfigEditError> {
    edit_configuration_text_with_mode(bundle, model, ConfigEditMode::Merged)
}

/// Edit the CONFIG metadata text `bundle` in the given mode.
pub fn edit_configuration_text_with_mode(
    bundle_text: &str,
    model: &ConfigModel,
    mode: ConfigEditMode,
) -> Result<(String, EditReport), ConfigEditError> {
    let bundle = ConfigBundle::parse(bundle_text).map_err(ConfigEditError::Bundle)?;
    let mut entries: Vec<ConfigFileEntry> = Vec::with_capacity(bundle.files().len());
    for (name, text) in bundle.files() {
        let ast = if name.contains('.') {
            None
        } else {
            Some(v8text::parse(text).map_err(|error| ConfigEditError::V8 {
                file: name.clone(),
                error,
            })?)
        };
        entries.push(ConfigFileEntry {
            name: name.clone(),
            text: text.clone(),
            ast,
            changed: false,
            removed: false,
        });
    }

    // Form metadata files (plain CONFIG files whose descriptor is a form).
    let mut forms_by_guid: HashMap<String, (usize, String, String)> = HashMap::new();
    for (i, entry) in entries.iter().enumerate() {
        let Some(ast) = entry.ast.as_ref() else {
            continue;
        };
        if let Some((guid, name, synonym)) = form_metadata_desc(ast) {
            forms_by_guid
                .entry(guid.to_ascii_lowercase())
                .or_insert((i, name, synonym));
        }
    }

    // Object descriptors by (file index, descriptor name, classified kind).
    let mut objects: Vec<(usize, String, Option<crate::meta::ObjectKind>)> = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let Some(ast) = entry.ast.as_ref() else {
            continue;
        };
        if let Some(name) = object_desc(ast).and_then(|d| d.get(2)).and_then(|v| v.as_str()) {
            objects.push((i, name.to_string(), bundle_object_kind(ast)));
        }
    }
    let edits = plan_object_edits(model, &objects, &{
        // `plan_object_edits` expects (name, ast) pairs indexed by parsed index.
        entries
            .iter()
            .map(|e| {
                (
                    e.name.clone(),
                    e.ast.clone().unwrap_or_else(|| V8Value::List(Vec::new())),
                )
            })
            .collect::<Vec<_>>()
    });

    let mut parsed_for_maps: Vec<(String, V8Value)> = entries
        .iter()
        .filter_map(|e| e.ast.as_ref().map(|ast| (e.name.clone(), ast.clone())))
        .collect();
    let (mut guid_to_name, mut name_to_guid) = object_guid_maps(&parsed_for_maps);
    for (index, (file_index, _, _)) in objects.iter().enumerate() {
        if let Some(edit) = &edits[index] {
            if let Some(ast) = entries[*file_index].ast.as_ref() {
                if let Some(guid) = object_type_guid(ast) {
                    name_to_guid.insert(edit.model_name.clone(), guid.to_string());
                    guid_to_name.insert(guid.to_ascii_lowercase(), edit.model_name.clone());
                }
            }
        }
    }
    let mut used_guids = collect_used_guids(&parsed_for_maps);
    parsed_for_maps.clear();

    // Pre-assign GUIDs for typed model objects that need a new CONFIG file so
    // references between new objects and edited attributes resolve.
    let mut new_objects: Vec<(&'static str, String, String, String, ObjectEdit)> = Vec::new();
    {
        let mut matched_names: HashSet<(&'static str, String)> = HashSet::new();
        for edit in edits.iter().flatten() {
            matched_names.insert((kind_label(&edit.object_kind), edit.model_name.clone()));
        }
        for candidate in model_objects(model) {
            if matched_names.contains(&(kind_label(candidate.kind()), candidate.name().to_string())) {
                continue;
            }
            if matches!(candidate, ModelObject::Preserved(_)) {
                if !model.source_objects.iter().any(|p| p.name == candidate.name()) {
                    // Adding an opaque preserved object has no CONFIG template.
                }
                continue;
            }
            let edit = candidate.to_edit();
            let seed_kind = kind_label(&edit.object_kind);
            let descriptor_guid = fresh_guid(
                &format!("object:{}:{}:desc", seed_kind, edit.model_name),
                &mut used_guids,
            );
            let type_guid = fresh_guid(
                &format!("object:{}:{}:type", seed_kind, edit.model_name),
                &mut used_guids,
            );
            name_to_guid.insert(edit.model_name.clone(), type_guid.clone());
            guid_to_name.insert(type_guid.to_ascii_lowercase(), edit.model_name.clone());
            guid_to_name.insert(descriptor_guid.to_ascii_lowercase(), edit.model_name.clone());
            let info_kind = match edit.object_kind {
                crate::meta::ObjectKind::Catalog => "Catalog",
                crate::meta::ObjectKind::Document => "Document",
                crate::meta::ObjectKind::AccumulationRegister => "AccumulationRegister",
                crate::meta::ObjectKind::InformationRegister => "InformationRegister",
                _ => "Other",
            };
            let _ = info_kind;
            new_objects.push((kind_label(&edit.object_kind), edit.model_name.clone(), descriptor_guid, type_guid, edit));
        }
    }

    let mut report = EditReport::default();
    let mut new_files: Vec<(String, String)> = Vec::new();
    let mut config_seen = false;

    for index in 0..entries.len() {
        let Some(ast_snapshot) = entries[index].ast.clone() else {
            continue;
        };
        let mut ast = ast_snapshot;
        let mut changed = 0usize;

        if !config_seen {
            if let Some(desc) = find_named_desc_mut(&mut ast, &mut |value| {
                named_desc_name(value) == Some("Конфигурация")
            }) {
                config_seen = true;
                changed += edit_config_desc(desc, model, &mut report);
            }
        }

        if let Some(object_position) = objects.iter().position(|(i, _, _)| *i == index) {
            let old_name = objects[object_position].1.clone();
            if let Some(edit) = &edits[object_position] {
                if let Some(desc) = object_desc_mut(&mut ast) {
                    let rename = if edit.model_name == old_name {
                        None
                    } else if model_references(model, &old_name) {
                        report.skipped.push(format!(
                            "{} {}: rename to {:?} skipped, the name is referenced by model attributes",
                            edit.kind, old_name, edit.model_name
                        ));
                        None
                    } else {
                        Some(edit.model_name.as_str())
                    };
                    changed += edit_desc_fields(desc, rename, &edit.synonym);
                }
                changed += edit_object_attributes(
                    &mut ast,
                    edit,
                    &guid_to_name,
                    &name_to_guid,
                    &mut used_guids,
                    mode == ConfigEditMode::Full,
                    &mut report,
                );
                changed += edit_object_tabular_sections(
                    &mut ast,
                    edit,
                    &guid_to_name,
                    &name_to_guid,
                    &mut used_guids,
                    mode == ConfigEditMode::Full,
                    &mut report,
                );
            } else {
                let bundle_kind = objects[object_position].2.clone();
                let ambiguous = {
                    let Some(desc) = object_desc(&ast) else {
                        continue;
                    };
                    let synonym = effective_synonym(desc);
                    let matching = model_objects(model)
                        .iter()
                        .filter(|candidate| match &bundle_kind {
                            Some(k) => candidate.kind() == k && candidate.synonym() == synonym,
                            None => candidate.synonym() == synonym,
                        })
                        .count();
                    matching > 1
                };
                if ambiguous {
                    report.skipped.push(format!(
                        "object {}: not in model (ambiguous synonym match, kept)",
                        old_name
                    ));
                } else if mode == ConfigEditMode::Full && bundle_kind.is_some() {
                    // Remove the object metadata file and its own resources.
                    entries[index].removed = true;
                    report.removed_objects += 1;
                } else {
                    report.skipped.push(format!(
                        "object {}: not in model (removal unsupported in merged mode, kept)",
                        old_name
                    ));
                }
            }
        }
        entries[index].ast = Some(ast);
        if changed > 0 {
            entries[index].changed = true;
            report.changed_fields += changed;
        }
    }

    // Forms and modules of matched objects.
    for (object_position, object) in objects.iter().enumerate() {
        let Some(edit) = &edits[object_position] else {
            continue;
        };
        let file_index = object.0;
        if entries[file_index].removed {
            continue;
        }
        let before_changed = entries[file_index].changed;
        let _ = before_changed;
        let form_changes = edit_existing_forms(
            &mut entries,
            file_index,
            edit,
            model,
            mode,
            &forms_by_guid,
            &name_to_guid,
            &mut used_guids,
            &mut report,
            &mut new_files,
        );
        if form_changes > 0 {
            entries[file_index].changed = true;
        }
        let object_guid = entries[file_index].name.clone();
        apply_object_module_change(
            &mut entries,
            file_index,
            &object_guid,
            edit,
            model,
            mode,
            &mut report,
            &mut new_files,
        );
    }

    // Remove orphan form metadata/layout files of removed objects, and the
    // removed objects' own numeric resource files (`<guid>.0`, ...).
    if mode == ConfigEditMode::Full {
        let mut candidate_forms: Vec<String> = Vec::new();
        let count = entries.len();
        for i in 0..count {
            if !entries[i].removed {
                continue;
            }
            let mut refs = Vec::new();
            if let Some(ast) = entries[i].ast.as_ref() {
                collect_form_refs_in(ast, &forms_by_guid, &mut refs);
            }
            for guid in refs {
                if !candidate_forms.contains(&guid) {
                    candidate_forms.push(guid);
                }
            }
            let base = entries[i].name.clone();
            let prefix = format!("{}.", base);
            for other in entries.iter_mut() {
                if other.name == base {
                    continue;
                }
                if let Some(rest) = other.name.strip_prefix(&prefix) {
                    if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                        other.removed = true;
                    }
                }
            }
        }
        for guid in candidate_forms {
            let still_used = entries.iter().any(|entry| {
                if entry.removed {
                    return false;
                }
                let Some(ast) = entry.ast.as_ref() else {
                    return false;
                };
                if form_metadata_desc(ast).is_some() {
                    return false;
                }
                let mut refs = Vec::new();
                collect_form_refs_in(ast, &forms_by_guid, &mut refs);
                refs.contains(&guid)
            });
            if still_used {
                continue;
            }
            if let Some((fi, _, _)) = forms_by_guid.get(&guid) {
                entries[*fi].removed = true;
            }
            let resource = format!("{}.0", guid);
            for entry in entries.iter_mut() {
                if entry.name.eq_ignore_ascii_case(&resource) {
                    entry.removed = true;
                }
            }
        }
    }

    // Generate CONFIG files for new typed objects.
    for (_label, _name, descriptor_guid, type_guid, edit) in &new_objects {
        let ast = generate_new_object(
            edit,
            descriptor_guid,
            type_guid,
            &name_to_guid,
            &mut used_guids,
            &mut report,
            &mut new_files,
        );
        let text = v8text::write(&ast);
        entries.push(ConfigFileEntry {
            name: descriptor_guid.clone(),
            text,
            ast: Some(ast),
            changed: true,
            removed: false,
        });
    }
    for candidate in model_objects(model) {
        if let ModelObject::Preserved(p) = candidate {
            let matched = edits
                .iter()
                .flatten()
                .any(|e| e.model_name == p.name && e.object_kind == p.kind);
            if !matched {
                report.skipped.push(format!(
                    "{} {}: adding preserved objects is not supported",
                    kind_label(&p.kind),
                    p.name
                ));
            }
        }
    }

    if !config_seen {
        report
            .skipped
            .push("configuration: descriptor not found in bundle".to_string());
    }

    // Rebuild the bundle: surviving entries in order, then new files.
    let mut files: Vec<(String, String)> = Vec::new();
    for entry in entries {
        if entry.removed {
            report.removed_files.push(entry.name);
            continue;
        }
        let text = if entry.changed {
            match entry.ast {
                Some(ast) => v8text::write(&ast),
                None => entry.text.clone(),
            }
        } else {
            entry.text.clone()
        };
        if entry.changed {
            report.changed_files.push(entry.name.clone());
        }
        files.push((entry.name, text));
    }
    for (name, text) in new_files {
        if files.iter().any(|(n, _)| n == &name) {
            continue;
        }
        report.added_files.push(name.clone());
        files.push((name, text));
    }

    Ok((ConfigBundle::from_files(files).serialize(), report))
}

/// Export the CONFIG bundle of `source`, apply [`edit_configuration_text`] with
/// `model` and save the result as `target`.
///
/// The copy is schema-aware: the CONFIG metadata rows (including added/removed
/// files), `PARAMS/DBNames`, `PARAMS/*.si` name mappings and `DBSCHEMA` are
/// updated together, and physical tables/columns needed by new objects or
/// attributes are created when they are missing. `target` must not resolve to
/// `source`; the source file is only read.
pub fn save_model_to_copy(
    source: &Path,
    target: &Path,
    model: &ConfigModel,
) -> Result<EditReport, ConfigEditError> {
    if crate::core::persist::same_path(source, target) {
        return Err(ConfigEditError::Persist(DbError::Storage(format!(
            "refusing to overwrite the source infobase {}",
            source.display()
        ))));
    }
    let bundle = crate::core::persist::configuration_text_from_cd1(source)
        .map_err(ConfigEditError::Persist)?;
    let (edited, report) =
        edit_configuration_text_with_mode(&bundle, model, ConfigEditMode::Full)?;
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    let tmp = dir.join(format!(
        ".{}.{}.config.tmp",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("target.1CD"),
        std::process::id()
    ));
    let result = write_configuration_bundle(
        source,
        &tmp,
        &bundle,
        &edited,
        model,
        &report,
        ConfigEditMode::Full,
    )
    .and_then(|()| {
        replace_target_file(&tmp, target).map_err(|e| {
            ConfigEditError::Persist(DbError::Storage(format!(
                "renaming the edited infobase: {}",
                e
            )))
        })
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map(|()| report)
}

// ---------------------------------------------------------------------------
// CONFIG/PARAMS/DBSCHEMA write-back for edited CONFIG bundles
// ---------------------------------------------------------------------------

use crate::meta::loader::{load_params, ParamPayload};
use crate::storage::cd1::{FieldSpec, FieldType};

fn decode_param_text(bytes: &[u8]) -> Option<(String, bool)> {
    // Returns (text, was_inflated).
    let strip = |b: &[u8]| -> Option<String> {
        let text = std::str::from_utf8(b).ok()?;
        Some(
            text.strip_prefix('\u{feff}')
                .unwrap_or(text)
                .to_string(),
        )
    };
    if let Some(text) = strip(bytes) {
        if text.trim_start().starts_with('{') {
            return Some((text, false));
        }
    }
    if let Ok(inflated) = crate::storage::deflate::inflate_raw(bytes) {
        if let Some(text) = strip(&inflated) {
            if text.trim_start().starts_with('{') {
                return Some((text, true));
            }
        }
    }
    None
}

fn row_filename(file: &Cd1File, table: &crate::storage::Cd1Table, row: &crate::storage::Cd1Row) -> Option<String> {
    match file.value(table, row, "FILENAME").ok()? {
        crate::storage::Cd1Value::Text(text) => Some(text),
        _ => None,
    }
}

fn fixed_creation_datetime() -> crate::storage::DateTime {
    crate::storage::DateTime {
        year: 2026,
        month: 1,
        day: 1,
        hour: 0,
        minute: 0,
        second: 0,
    }
}

fn mark_slot_empty(row: &mut crate::storage::Cd1Row) {
    for byte in row.bytes.iter_mut() {
        *byte = 0;
    }
    if !row.bytes.is_empty() {
        row.bytes[0] = 1;
    }
}

fn model_field_spec(ty: &ModelTypeDef) -> (FieldType, u32, u32) {
    match ty {
        ModelTypeDef::String => (FieldType::TextVar, 150, 0),
        ModelTypeDef::Number { precision, scale } => (FieldType::Numeric, *precision, *scale),
        ModelTypeDef::Date => (FieldType::DateTime, 0, 0),
        ModelTypeDef::Bool => (FieldType::Bool, 0, 0),
        ModelTypeDef::Ref { .. } => (FieldType::Binary, 16, 0),
        ModelTypeDef::Any => (FieldType::TextVar, 100, 0),
    }
}

fn model_attr_column(id: u32, ty: &ModelTypeDef) -> (String, FieldSpec) {
    let (ftype, length, precision) = model_field_spec(ty);
    let column = if matches!(ty, ModelTypeDef::Ref { .. }) {
        format!("_FLD{}RREF", id)
    } else {
        format!("_FLD{}", id)
    };
    (column.clone(), FieldSpec::new(column, ftype, length, precision))
}

fn schema_type_v8(ty: &ModelTypeDef, ref_table: &str) -> V8Value {
    let (code, size, precision, ref_name, ref_kind) = match ty {
        ModelTypeDef::String => ("S", 0x8000_0000u32 | 150, 0u32, "", 0i64),
        ModelTypeDef::Number { precision, scale } => ("N", *precision, *scale, "", 0),
        ModelTypeDef::Date => ("T", 0, 0, "", 0),
        ModelTypeDef::Bool => ("L", 0, 0, "", 0),
        ModelTypeDef::Ref { .. } => ("R", 0, 0, ref_table, 3),
        ModelTypeDef::Any => ("S", 0x8000_0000u32 | 100, 0, "", 0),
    };
    V8Value::List(vec![
        V8Value::String(code.to_string()),
        V8Value::Atom(size.to_string()),
        V8Value::Atom(precision.to_string()),
        V8Value::String(ref_name.to_string()),
        V8Value::Atom(ref_kind.to_string()),
    ])
}

fn schema_field_v8(name: &str, ty: &ModelTypeDef, ref_table: &str) -> V8Value {
    V8Value::List(vec![
        V8Value::String(name.to_string()),
        V8Value::Atom("0".to_string()),
        V8Value::List(vec![
            V8Value::Atom("1".to_string()),
            schema_type_v8(ty, ref_table),
        ]),
        V8Value::String(String::new()),
        V8Value::Atom("0".to_string()),
    ])
}

fn schema_field_raw(name: &str, code: &str, size: u32, precision: u32, ref_table: &str) -> V8Value {
    V8Value::List(vec![
        V8Value::String(name.to_string()),
        V8Value::Atom("0".to_string()),
        V8Value::List(vec![
            V8Value::Atom("1".to_string()),
            V8Value::List(vec![
                V8Value::String(code.to_string()),
                V8Value::Atom(size.to_string()),
                V8Value::Atom(precision.to_string()),
                V8Value::String(ref_table.to_string()),
                V8Value::Atom(if ref_table.is_empty() { "0" } else { "3" }.to_string()),
            ]),
        ]),
        V8Value::String(String::new()),
        V8Value::Atom("0".to_string()),
    ])
}

fn schema_table_v8(
    name: &str,
    kind: &str,
    id: u32,
    owner: &str,
    fields: Vec<V8Value>,
    sub_tables: Vec<V8Value>,
) -> V8Value {
    let mut field_list = vec![V8Value::Atom(fields.len().to_string())];
    field_list.extend(fields);
    let mut sub_list = vec![V8Value::Atom(sub_tables.len().to_string())];
    sub_list.extend(sub_tables);
    V8Value::List(vec![
        V8Value::String(name.to_string()),
        V8Value::String(kind.to_string()),
        V8Value::Atom(id.to_string()),
        V8Value::String(owner.to_string()),
        V8Value::List(field_list),
        V8Value::List(sub_list),
        V8Value::List(vec![V8Value::Atom("0".to_string())]),
        V8Value::Atom("1".to_string()),
        V8Value::String("R".to_string()),
        V8Value::List(vec![V8Value::Atom("0".to_string())]),
        V8Value::List(vec![V8Value::Atom("0".to_string())]),
        V8Value::String(String::new()),
        V8Value::Atom("0".to_string()),
        V8Value::Atom("0".to_string()),
    ])
}

fn find_flat_mapping_list_mut(value: &mut V8Value, depth: usize) -> Option<&mut V8Value> {
    if depth > 32 {
        return None;
    }
    let is_candidate = {
        let Some(items) = value.as_list() else {
            return None;
        };
        if items.len() >= 9 && (items.len() - 1) % 8 == 0 {
            if let Some(count) = items[0].as_str().and_then(|s| s.parse::<i64>().ok()) {
                count > 0 && count as usize == (items.len() - 1) / 8
            } else {
                false
            }
        } else {
            false
        }
    };
    if is_candidate {
        return Some(value);
    }
    if let V8Value::List(items) = value {
        for item in items {
            if let Some(found) = find_flat_mapping_list_mut(item, depth + 1) {
                return Some(found);
            }
        }
    }
    None
}

trait ListMutExt {
    fn as_list_mut(&mut self) -> Option<&mut Vec<V8Value>>;
}

impl ListMutExt for V8Value {
    fn as_list_mut(&mut self) -> Option<&mut Vec<V8Value>> {
        match self {
            V8Value::List(items) => Some(items),
            _ => None,
        }
    }
}

fn add_db_name_entry(db_names: &mut V8Value, guid: &str, name: &str, id: u32) {
    let Some(outer) = db_names.as_list_mut() else {
        return;
    };
    if outer.len() < 2 {
        return;
    }
    let Some(body) = outer[1].as_list_mut() else {
        return;
    };
    let count = body
        .first()
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or((body.len() as i64 - 1).max(0));
    body[0] = V8Value::Atom((count + 1).to_string());
    body.push(V8Value::List(vec![
        V8Value::Atom(guid.to_string()),
        V8Value::String(name.to_string()),
        V8Value::Atom(id.to_string()),
    ]));
}

/// Whether an edited CONFIG file's text differs from the original bundle.
fn bundle_files_by_name(bundle: &str) -> Result<ConfigBundle, ConfigEditError> {
    ConfigBundle::parse(bundle).map_err(ConfigEditError::Bundle)
}

#[derive(Debug, Clone)]
struct AttrPlan {
    owner: String,
    section: Option<String>,
    name: String,
    guid: String,
    field_id: u32,
    ty: ModelTypeDef,
    table_name: String,
}

#[derive(Debug, Clone)]
struct SectionPlan {
    owner: String,
    owner_table: String,
    name: String,
    guid: String,
    vt_id: u32,
    table_name: String,
}

#[derive(Debug, Clone)]
struct NewObjectPlan {
    kind: String,
    name: String,
    descriptor_guid: String,
    type_guid: String,
    table_name: String,
    table_id: u32,
    attr_field_ids: HashMap<String, u32>,
    section_vts: HashMap<String, u32>,
}

fn model_object_for_report<'a>(
    model: &'a ConfigModel,
    kind: &str,
    name: &str,
) -> Option<ModelObject<'a>> {
    model_objects(model).into_iter().find(|candidate| {
        candidate.name() == name
            && match kind {
                "Catalog" => candidate.kind() == &crate::meta::ObjectKind::Catalog,
                "Document" => candidate.kind() == &crate::meta::ObjectKind::Document,
                "AccumulationRegister" => {
                    candidate.kind() == &crate::meta::ObjectKind::AccumulationRegister
                }
                "InformationRegister" => {
                    candidate.kind() == &crate::meta::ObjectKind::InformationRegister
                }
                _ => true,
            }
    })
}

fn model_attr_type(
    model: &ConfigModel,
    owner: &str,
    section: Option<&str>,
    attr: &str,
) -> Option<ModelTypeDef> {
    let candidate = model_objects(model)
        .into_iter()
        .find(|candidate| candidate.name() == owner)?;
    let edit = candidate.to_edit();
    match section {
        Some(section) => edit
            .tabular_sections
            .iter()
            .find(|s| s.name == section)?
            .attributes
            .iter()
            .find(|a| a.name == attr)
            .map(|a| a.ty.clone()),
        None => edit
            .attributes
            .iter()
            .find(|a| a.name == attr)
            .map(|a| a.ty.clone()),
    }
}

fn model_attr_position(
    model: &ConfigModel,
    owner: &str,
    section: Option<&str>,
    attr: &str,
) -> u32 {
    let Some(candidate) = model_objects(model)
        .into_iter()
        .find(|candidate| candidate.name() == owner)
    else {
        return 1;
    };
    let edit = candidate.to_edit();
    let attrs = match section {
        Some(section) => edit
            .tabular_sections
            .iter()
            .find(|s| s.name == section)
            .map(|s| s.attributes.as_slice())
            .unwrap_or(&[]),
        None => edit.attributes.as_slice(),
    };
    attrs
        .iter()
        .position(|a| a.name == attr)
        .map(|i| i as u32 + 1)
        .unwrap_or(1)
}

fn note_name_id(name: &str, prefix: &str, used: &mut std::collections::BTreeSet<u32>) {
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

fn next_after(used: &std::collections::BTreeSet<u32>) -> u32 {
    used.iter().next_back().copied().unwrap_or(0) + 1
}

fn append_schema_table(root: &mut V8Value, table: V8Value) {
    if let Some(items) = root.as_list_mut() {
        if let Some(body) = items.get_mut(1).and_then(|b| b.as_list_mut()) {
            let count = body
                .first()
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or((body.len() as i64 - 1).max(0));
            body[0] = V8Value::Atom((count + 1).to_string());
            body.push(table);
        }
    }
}

fn find_schema_table_node_mut<'a>(value: &'a mut V8Value, name: &str) -> Option<&'a mut V8Value> {
    fn walk_mut<'a>(value: &'a mut V8Value, name: &str) -> Option<&'a mut V8Value> {
        let items = value.as_list_mut()?;
        // Sub-tables live in the counted list at index 5.
        if let Some(subs) = items.get_mut(5).and_then(|s| s.as_list_mut()) {
            if subs.len() > 1 {
                if let Some(found) = walk_from(subs, 1, name) {
                    return Some(found);
                }
            }
        }
        None
    }
    fn walk_from<'a>(items: &'a mut [V8Value], start: usize, name: &str) -> Option<&'a mut V8Value> {
        for item in items.iter_mut().skip(start) {
            let is_match = item
                .as_list()
                .and_then(|l| l.first())
                .and_then(|v| v.as_str())
                .map(|n| n.eq_ignore_ascii_case(name))
                .unwrap_or(false);
            if is_match {
                return Some(item);
            }
            if let Some(found) = walk_mut(item, name) {
                return Some(found);
            }
        }
        None
    }
    let root = value.as_list_mut()?;
    let body = root.get_mut(1)?.as_list_mut()?;
    walk_from(body, 1, name)
}

fn append_schema_field(table_node: &mut V8Value, field: V8Value) {
    if let Some(items) = table_node.as_list_mut() {
        if let Some(fields) = items.get_mut(4).and_then(|f| f.as_list_mut()) {
            let count = fields
                .first()
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or((fields.len() as i64 - 1).max(0));
            let name = field.get(0).and_then(|v| v.as_str()).unwrap_or("");
            if fields
                .iter()
                .skip(1)
                .any(|f| f.get(0).and_then(|v| v.as_str()) == Some(name))
            {
                return;
            }
            fields[0] = V8Value::Atom((count + 1).to_string());
            fields.push(field);
        }
    }
}

fn append_schema_subtable(table_node: &mut V8Value, subtable: V8Value) {
    if let Some(items) = table_node.as_list_mut() {
        if let Some(subs) = items.get_mut(5).and_then(|s| s.as_list_mut()) {
            let count = subs
                .first()
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or((subs.len() as i64 - 1).max(0));
            subs[0] = V8Value::Atom((count + 1).to_string());
            subs.push(subtable);
        }
    }
}

fn ensure_physical_table(
    writer: &mut crate::storage::Cd1Writer,
    tables: &mut HashMap<String, crate::storage::Cd1Table>,
    name: &str,
    specs: &[FieldSpec],
) -> Result<(), DbError> {
    if tables.contains_key(name) {
        return Ok(());
    }
    let table = writer
        .create_table_with_schema(name, specs)
        .map_err(|e| DbError::Storage(format!("creating table {}: {}", name, e)))?;
    tables.insert(name.to_string(), table);
    Ok(())
}

fn ensure_physical_field(
    writer: &mut crate::storage::Cd1Writer,
    tables: &mut HashMap<String, crate::storage::Cd1Table>,
    table_name: &str,
    field_name: &str,
    spec: FieldSpec,
) -> Result<(), DbError> {
    let Some(table) = tables.get(table_name).cloned() else {
        return Ok(());
    };
    if table.field(field_name).is_some() {
        return Ok(());
    }
    let updated = writer
        .add_field(table_name, spec)
        .map_err(|e| DbError::Storage(format!("adding field {} to {}: {}", field_name, table_name, e)))?;
    tables.insert(table_name.to_string(), updated);
    Ok(())
}

fn attr_ref_table_name(
    ty: &ModelTypeDef,
    mappings: &[crate::meta::loader::MetaObjectMapping],
    new_plans: &[NewObjectPlan],
) -> String {
    match ty {
        ModelTypeDef::Ref { to } => new_plans
            .iter()
            .find(|p| &p.name == to)
            .map(|p| p.table_name.clone())
            .or_else(|| {
                mappings
                    .iter()
                    .find(|m| &m.name == to)
                    .map(|m| m.table_name.clone())
            })
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn update_metadata_and_schema(
    file: &Cd1File,
    writer: &mut crate::storage::Cd1Writer,
    model: &ConfigModel,
    report: &EditReport,
    mode: ConfigEditMode,
) -> Result<(), DbError> {
    let params = load_params(file).map_err(DbError::Storage)?;
    let mut mappings: Vec<crate::meta::loader::MetaObjectMapping> = Vec::new();
    for param in &params {
        if param.filename.to_ascii_lowercase().ends_with(".si") {
            if let ParamPayload::V8(value) = &param.payload {
                mappings.extend(crate::meta::loader::parse_name_mapping(
                    &param.filename,
                    value,
                ));
            }
        }
    }
    let db_names_entries: Vec<crate::meta::loader::DbNameEntry> = params
        .iter()
        .find(|p| p.filename.eq_ignore_ascii_case("DBNames"))
        .and_then(|p| match &p.payload {
            ParamPayload::V8(value) => crate::meta::loader::parse_db_names(value).ok(),
            _ => None,
        })
        .unwrap_or_default();
    let max_old_fld = db_names_entries
        .iter()
        .filter(|e| e.name.eq_ignore_ascii_case("Fld"))
        .map(|e| e.id)
        .max()
        .unwrap_or(0);
    let schema_text = crate::meta::loader::load_dbschema(file).map_err(DbError::Storage)?;
    let parsed_schema =
        crate::meta::loader::parse_db_schema(&schema_text).map_err(DbError::Storage)?;
    let mut schema_ast = v8text::parse(&schema_text)
        .map_err(|e| DbError::Storage(format!("DBSCHEMA parse: {}", e)))?;
    let config_guids = crate::meta::loader::load_config_object_guids(file).unwrap_or_default();
    let base_config = crate::meta::loader::load_configuration(file).ok();

    let mut reference_ids = std::collections::BTreeSet::new();
    let mut document_ids = std::collections::BTreeSet::new();
    let mut vt_ids = std::collections::BTreeSet::new();
    for table in &parsed_schema.tables {
        note_name_id(&table.name, "Reference", &mut reference_ids);
        note_name_id(&table.name, "Document", &mut document_ids);
        note_name_id(&table.name, "VT", &mut vt_ids);
        for sub in &table.sub_tables {
            note_name_id(&sub.name, "VT", &mut vt_ids);
        }
    }
    for mapping in &mappings {
        note_name_id(&mapping.table_name, "Reference", &mut reference_ids);
        note_name_id(&mapping.table_name, "Document", &mut document_ids);
        note_name_id(&mapping.table_name, "VT", &mut vt_ids);
    }

    // Target configuration object order (used to name register tables the
    // same way `persist` does: `_AccumRg<n>`/`_InfoRg<n>` by register order).
    let mut target_order: Vec<(crate::meta::ObjectKind, String)> = Vec::new();
    match mode {
        ConfigEditMode::Merged => {
            if let Some(base) = &base_config {
                for obj in &base.objects {
                    target_order.push((obj.kind.clone(), obj.name.clone()));
                }
            }
            for obj in &model.to_configuration().objects {
                if !target_order.iter().any(|(_, n)| n == &obj.name) {
                    target_order.push((obj.kind.clone(), obj.name.clone()));
                }
            }
        }
        ConfigEditMode::Full => {
            for obj in &model.to_configuration().objects {
                target_order.push((obj.kind.clone(), obj.name.clone()));
            }
        }
    }

    let new_names: HashSet<(String, String)> = report
        .added_object_info
        .iter()
        .map(|o| (o.kind.clone(), o.name.clone()))
        .collect();
    let new_sections_names: HashSet<(String, String)> = report
        .added_tabular_sections_info
        .iter()
        .map(|s| (s.owner.clone(), s.name.clone()))
        .collect();

    let mut new_plans: Vec<NewObjectPlan> = Vec::new();
    let mut section_plans: Vec<SectionPlan> = Vec::new();
    let mut attr_plans: Vec<AttrPlan> = Vec::new();
    let mut new_object_specs: Vec<(String, Vec<FieldSpec>)> = Vec::new();
    let mut new_section_specs: Vec<(String, Vec<FieldSpec>)> = Vec::new();
    let mut new_db_names: HashMap<String, Vec<(String, String, u32)>> = HashMap::new();
    let mut existing_physical_adds: Vec<(String, String, FieldSpec)> = Vec::new();
    let mut next_fld_by_table: HashMap<String, u32> = HashMap::new();
    let mut next_fld_for = |table: &str| -> u32 {
        let next = next_fld_by_table
            .entry(table.to_string())
            .or_insert(max_old_fld + 1);
        let id = *next;
        *next += 1;
        id
    };

    // Assign table ids/VT ids in target config order.
    for (kind, name) in &target_order {
        let info = report
            .added_object_info
            .iter()
            .find(|o| &o.name == name && o.kind == kind_name(kind));
        if let Some(info) = info {
            match kind {
                crate::meta::ObjectKind::Catalog | crate::meta::ObjectKind::Document => {
                    let is_catalog = kind == &crate::meta::ObjectKind::Catalog;
                    let (prefix, ids) = if is_catalog {
                        ("Reference", &mut reference_ids)
                    } else {
                        ("Document", &mut document_ids)
                    };
                    let table_id = next_after(ids);
                    ids.insert(table_id);
                    let table_name = format!("{}{}", prefix, table_id);
                    let edit = model_object_for_report(model, &kind_name(kind), name)
                        .map(|o| o.to_edit());
                    let mut attr_field_ids = HashMap::new();
                    if let Some(edit) = &edit {
                        for (i, attr) in edit.attributes.iter().enumerate() {
                            attr_field_ids.insert(attr.name.clone(), i as u32 + 1);
                        }
                    }
                    let mut section_vts = HashMap::new();
                    if let Some(edit) = &edit {
                        for section in &edit.tabular_sections {
                            if is_catalog {
                                continue;
                            }
                            let vt_id = next_after(&vt_ids);
                            vt_ids.insert(vt_id);
                            section_vts.insert(section.name.clone(), vt_id);
                            section_plans.push(SectionPlan {
                                owner: name.clone(),
                                owner_table: table_name.clone(),
                                name: section.name.clone(),
                                guid: report
                                    .added_tabular_sections_info
                                    .iter()
                                    .find(|s| &s.owner == name && s.name == section.name)
                                    .map(|s| s.guid.clone())
                                    .unwrap_or_default(),
                                vt_id,
                                table_name: format!("VT{}", vt_id),
                            });
                        }
                    }
                    new_plans.push(NewObjectPlan {
                        kind: kind_name(kind),
                        name: name.clone(),
                        descriptor_guid: info.descriptor_guid.clone(),
                        type_guid: info.type_guid.clone(),
                        table_name: table_name.clone(),
                        table_id,
                        attr_field_ids,
                        section_vts,
                    });
                }
                crate::meta::ObjectKind::AccumulationRegister
                | crate::meta::ObjectKind::InformationRegister => {
                    let index = target_order
                        .iter()
                        .take_while(|(k, n)| !(k == kind && n == name))
                        .filter(|(k, _)| k == kind)
                        .count() as u32;
                    let table_id = index + 1;
                    let prefix = if kind == &crate::meta::ObjectKind::AccumulationRegister {
                        "AccumRg"
                    } else {
                        "InfoRg"
                    };
                    let table_name = format!("{}{}", prefix, table_id);
                    let edit = model_object_for_report(model, &kind_name(kind), name)
                        .map(|o| o.to_edit());
                    let mut attr_field_ids = HashMap::new();
                    if let Some(edit) = &edit {
                        for (i, attr) in edit.attributes.iter().enumerate() {
                            attr_field_ids.insert(attr.name.clone(), i as u32 + 1);
                        }
                    }
                    new_plans.push(NewObjectPlan {
                        kind: kind_name(kind),
                        name: name.clone(),
                        descriptor_guid: info.descriptor_guid.clone(),
                        type_guid: info.type_guid.clone(),
                        table_name,
                        table_id,
                        attr_field_ids,
                        section_vts: HashMap::new(),
                    });
                }
                _ => {}
            }
        } else if kind == &crate::meta::ObjectKind::Document {
            // New tabular sections on an existing document.
            if let Some(edit) = model_object_for_report(model, "Document", name).map(|o| o.to_edit()) {
                let doc_table = mappings
                    .iter()
                    .find(|m| m.kind == "Document" && m.name == *name)
                    .map(|m| m.table_name.clone())
                    .unwrap_or_default();
                for section in &edit.tabular_sections {
                    if !new_sections_names.contains(&(name.clone(), section.name.clone())) {
                        continue;
                    }
                    let vt_id = next_after(&vt_ids);
                    vt_ids.insert(vt_id);
                    let guid = report
                        .added_tabular_sections_info
                        .iter()
                        .find(|s| &s.owner == name && s.name == section.name)
                        .map(|s| s.guid.clone())
                        .unwrap_or_default();
                    section_plans.push(SectionPlan {
                        owner: name.clone(),
                        owner_table: doc_table.clone(),
                        name: section.name.clone(),
                        guid,
                        vt_id,
                        table_name: format!("VT{}", vt_id),
                    });
                }
            }
        }
    }

    // Attribute plans: new-section and new-object attributes use their model
    // position + 1 (the persist planner's convention); existing table columns
    // allocate after the largest known `Fld<id>`.
    for info in &report.added_attributes_info {
        let is_new_object = report
            .added_object_info
            .iter()
            .any(|o| o.name == info.owner);
        let is_new_section = info
            .section
            .as_ref()
            .map(|s| new_sections_names.contains(&(info.owner.clone(), s.clone())))
            .unwrap_or(false);
        let ty = model_attr_type(model, &info.owner, info.section.as_deref(), &info.name)
            .unwrap_or(ModelTypeDef::String);
        let (table_name, field_id) = if is_new_object {
            let Some(plan) = new_plans.iter().find(|p| p.name == info.owner) else {
                continue;
            };
            let (table, id) = match &info.section {
                Some(section) => {
                    let vt = plan.section_vts.get(section).copied().unwrap_or(1);
                    (
                        format!("VT{}", vt),
                        model_attr_position(model, &info.owner, Some(section), &info.name),
                    )
                }
                None => (
                    plan.table_name.clone(),
                    plan.attr_field_ids.get(&info.name).copied().unwrap_or_else(|| {
                        model_attr_position(model, &info.owner, None, &info.name)
                    }),
                ),
            };
            (table, id)
        } else if is_new_section {
            let Some(section_plan) = section_plans
                .iter()
                .find(|s| s.owner == info.owner && info.section.as_deref() == Some(s.name.as_str()))
            else {
                continue;
            };
            (
                section_plan.table_name.clone(),
                model_attr_position(model, &info.owner, info.section.as_deref(), &info.name),
            )
        } else {
            let table = match &info.section {
                Some(section) => {
                    // Existing document tabular section: locate its VT table
                    // via the CONFIG tabular-section GUID and DBNames.
                    let ts_guid = config_guids
                        .iter()
                        .find(|g| g.object_name == info.owner)
                        .and_then(|g| g.tabular_sections.iter().find(|t| &t.name == section))
                        .map(|t| t.guid.to_ascii_lowercase());
                    ts_guid
                        .and_then(|guid| {
                            db_names_entries.iter().find_map(|e| {
                                (e.name.eq_ignore_ascii_case("VT")
                                    && e.guid.eq_ignore_ascii_case(&guid))
                                .then(|| format!("VT{}", e.id))
                            })
                        })
                        .unwrap_or_default()
                }
                None => {
                    let kind = model_objects(model)
                        .into_iter()
                        .find(|c| c.name() == info.owner)
                        .map(|c| c.kind().clone());
                    let prefix = match kind {
                        Some(crate::meta::ObjectKind::Catalog) => Some("Catalog"),
                        Some(crate::meta::ObjectKind::Document) => Some("Document"),
                        Some(crate::meta::ObjectKind::AccumulationRegister) => {
                            Some("AccumulationRegister")
                        }
                        Some(crate::meta::ObjectKind::InformationRegister) => {
                            Some("InformationRegister")
                        }
                        _ => None,
                    };
                    let kind_suffix = match kind {
                        Some(crate::meta::ObjectKind::AccumulationRegister) => Some("AccumRg"),
                        Some(crate::meta::ObjectKind::InformationRegister) => Some("InfoRg"),
                        _ => None,
                    };
                    mappings
                        .iter()
                        .find(|m| Some(m.kind.as_str()) == prefix && m.name == info.owner)
                        .map(|m| m.table_name.clone())
                        .or_else(|| {
                            let prefix = kind_suffix?;
                            let idx = target_order
                                .iter()
                                .take_while(|(_, n)| n != &info.owner)
                                .filter(|(k, _)| kind_name(k).starts_with(if prefix == "AccumRg" {
                                    "Accumulation"
                                } else {
                                    "Information"
                                }))
                                .count() as u32;
                            Some(format!("{}{}", prefix, idx + 1))
                        })
                        .unwrap_or_default()
                }
            };
            let id = next_fld_for(&table);
            (table, id)
        };
        attr_plans.push(AttrPlan {
            owner: info.owner.clone(),
            section: info.section.clone(),
            name: info.name.clone(),
            guid: info.guid.clone(),
            field_id,
            ty,
            table_name,
        });
    }
    let _ = new_names;

    // ---- build DBSCHEMA AST updates --------------------------------------
    let mut new_table_nodes: Vec<(String, V8Value)> = Vec::new();
    let mut existing_field_adds: HashMap<String, Vec<(String, ModelTypeDef, String)>> =
        HashMap::new();
    let mut existing_subtables: HashMap<String, Vec<V8Value>> = HashMap::new();

    for plan in &new_plans {
        let ref_name = |ty: &ModelTypeDef| attr_ref_table_name(ty, &mappings, &new_plans);
        let mut fields: Vec<V8Value> = Vec::new();
        let mut specs: Vec<FieldSpec> = Vec::new();
        let mut subs: Vec<V8Value> = Vec::new();
        let mut db_name_entries: Vec<(String, String, u32)> = Vec::new();
        db_name_entries.push((
            plan.descriptor_guid.clone(),
            match plan.kind.as_str() {
                "Catalog" => "Reference",
                "Document" => "Document",
                "AccumulationRegister" => "AccumRg",
                "InformationRegister" => "InfoRg",
                _ => "Reference",
            }
            .to_string(),
            plan.table_id,
        ));
        let edit = model_object_for_report(
            model,
            &plan.kind,
            &plan.name,
        )
        .map(|o| o.to_edit());
        let model_attrs = edit
            .as_ref()
            .map(|e| e.attributes.clone())
            .unwrap_or_default();
        match plan.kind.as_str() {
            "Catalog" => {
                let table = &plan.table_name;
                fields.push(schema_field_raw("ID", "R", 0, 0, table));
                fields.push(schema_field_raw("Marked", "L", 0, 0, ""));
                fields.push(schema_field_raw("Code", "S", 0x8000_0000 | 50, 0, ""));
                fields.push(schema_field_raw("Description", "S", 0x8000_0000 | 150, 0, ""));
                specs.push(FieldSpec::new("_IDRREF", FieldType::Binary, 16, 0));
                specs.push(FieldSpec::new("_MARKED", FieldType::Bool, 0, 0));
                specs.push(FieldSpec::new("_CODE", FieldType::TextVar, 50, 0));
                specs.push(FieldSpec::new("_DESCRIPTION", FieldType::TextVar, 150, 0));
            }
            "Document" => {
                let table = &plan.table_name;
                let num_len = match model_object_for_report(model, "Document", &plan.name) {
                    Some(ModelObject::Document(d)) if d.number_length > 0 => d.number_length as u32,
                    _ => 20,
                };
                fields.push(schema_field_raw("ID", "R", 0, 0, table));
                fields.push(schema_field_raw("Marked", "L", 0, 0, ""));
                fields.push(schema_field_raw("Date_Time", "T", 0, 0, ""));
                fields.push(schema_field_raw("Number", "S", 0x8000_0000 | num_len, 0, ""));
                fields.push(schema_field_raw("Posted", "L", 0, 0, ""));
                specs.push(FieldSpec::new("_IDRREF", FieldType::Binary, 16, 0));
                specs.push(FieldSpec::new("_MARKED", FieldType::Bool, 0, 0));
                specs.push(FieldSpec::new("_DATE_TIME", FieldType::DateTime, 0, 0));
                specs.push(FieldSpec::new("_NUMBER", FieldType::TextVar, 20, 0));
                specs.push(FieldSpec::new("_POSTED", FieldType::Bool, 0, 0));
            }
            "AccumulationRegister" => {
                fields.push(schema_field_raw("Period", "T", 0, 0, ""));
                fields.push(schema_field_raw("Recorder", "R", 0, 0, ""));
                fields.push(schema_field_raw("LineNo", "N", 9, 0, ""));
                fields.push(schema_field_raw("Active", "L", 0, 0, ""));
                fields.push(schema_field_raw("RecordKind", "N", 1, 0, ""));
                specs.push(FieldSpec::new("_PERIOD", FieldType::DateTime, 0, 0));
                specs.push(FieldSpec::new("_RECORDER", FieldType::Binary, 16, 0));
                specs.push(FieldSpec::new("_LINENO", FieldType::Numeric, 9, 0));
                specs.push(FieldSpec::new("_ACTIVE", FieldType::Bool, 0, 0));
                specs.push(FieldSpec::new("_RECORDKIND", FieldType::Numeric, 1, 0));
            }
            "InformationRegister" => {
                let periodic = model_object_for_report(model, "InformationRegister", &plan.name)
                    .map(|o| match o {
                        ModelObject::Information(r) => r.periodic,
                        _ => false,
                    })
                    .unwrap_or(false);
                if periodic {
                    fields.push(schema_field_raw("Period", "T", 0, 0, ""));
                    specs.push(FieldSpec::new("_PERIOD", FieldType::DateTime, 0, 0));
                }
                fields.push(schema_field_raw("Active", "L", 0, 0, ""));
                specs.push(FieldSpec::new("_ACTIVE", FieldType::Bool, 0, 0));
            }
            _ => {}
        }
        // Attributes of the new object.
        for (i, attr) in model_attrs.iter().enumerate() {
            let id = i as u32 + 1;
            if let Some(attr_plan) = attr_plans
                .iter()
                .find(|a| a.owner == plan.name && a.section.is_none() && a.name == attr.name)
            {
                let rt = ref_name(&attr.ty);
                fields.push(schema_field_v8(&format!("Fld{}", id), &attr.ty, &rt));
                db_name_entries.push((attr_plan.guid.clone(), "Fld".to_string(), id));
                let (column, spec) = model_attr_column(id, &attr.ty);
                let _ = column;
                specs.push(spec);
            }
        }
        // Tabular sections of a new document.
        if plan.kind == "Document" {
            if let Some(edit) = &edit {
                for section in &edit.tabular_sections {
                    let Some(&vt_id) = plan.section_vts.get(&section.name) else {
                        continue;
                    };
                    let owner_col = format!("_{}_IDRREF", plan.table_name.to_ascii_uppercase());
                    let mut sub_fields =
                        vec![schema_field_raw("LineNo", "N", 9, 0, "")];
                    let mut sub_specs = vec![
                        FieldSpec::new(owner_col.clone(), FieldType::Binary, 16, 0),
                        FieldSpec::new("_LINENO", FieldType::Numeric, 9, 0),
                    ];
                    for (i, attr) in section.attributes.iter().enumerate() {
                        let id = i as u32 + 1;
                        if let Some(attr_plan) = attr_plans.iter().find(|a| {
                            a.owner == plan.name
                                && a.section.as_deref() == Some(section.name.as_str())
                                && a.name == attr.name
                        }) {
                            let rt = ref_name(&attr.ty);
                            sub_fields
                                .push(schema_field_v8(&format!("Fld{}", id), &attr.ty, &rt));
                            db_name_entries
                                .push((attr_plan.guid.clone(), "Fld".to_string(), id));
                            let (_, spec) = model_attr_column(id, &attr.ty);
                            sub_specs.push(spec);
                        }
                    }
                    let sub_node = schema_table_v8(
                        &format!("VT{}", vt_id),
                        "I",
                        0,
                        &plan.table_name,
                        sub_fields,
                        Vec::new(),
                    );
                    subs.push(sub_node);
                    let sub_physical = format!("_{}_VT{}", plan.table_name, vt_id);
                    new_section_specs.push((sub_physical, sub_specs));
                    if let Some(section_plan) = section_plans
                        .iter()
                        .find(|s| s.owner == plan.name && s.name == section.name)
                    {
                        db_name_entries.push((
                            section_plan.guid.clone(),
                            "VT".to_string(),
                            vt_id,
                        ));
                    }
                }
            }
        }
        // Remember physical specs and db name entries for later.
        new_object_specs.push((format!("_{}", plan.table_name), specs));
        new_db_names
            .entry(plan.name.clone())
            .or_default()
            .extend(db_name_entries);
        let node = schema_table_v8(
            &plan.table_name,
            "N",
            plan.table_id,
            "",
            fields,
            subs,
        );
        new_table_nodes.push((plan.table_name.clone(), node));
    }

    // Existing table new attributes.
    for attr in &attr_plans {
        let is_new_object = new_plans.iter().any(|p| p.name == attr.owner);
        let is_new_section = attr.section.as_ref().is_some_and(|s| {
            section_plans
                .iter()
                .any(|sp| sp.owner == attr.owner && sp.name == *s)
        });
        if is_new_object || is_new_section {
            continue;
        }
        // Only add to existing tables that the source infobase/metadata knows.
        let table = attr.table_name.clone();
        if table.is_empty() {
            continue;
        }
        let rt = attr_ref_table_name(&attr.ty, &mappings, &new_plans);
        existing_field_adds
            .entry(table.clone())
            .or_default()
            .push((
                format!("Fld{}", attr.field_id),
                attr.ty.clone(),
                rt,
            ));
        new_db_names
            .entry("__existing__".to_string())
            .or_default()
            .push((attr.guid.clone(), "Fld".to_string(), attr.field_id));
        let (_, spec) = model_attr_column(attr.field_id, &attr.ty);
        // Physical column added below by table name lookup.
        existing_physical_adds.push((table, attr.field_id.to_string(), spec));
    }

    // New sections on existing documents.
    for section in &section_plans {
        let is_new_doc = new_plans.iter().any(|p| p.name == section.owner);
        if is_new_doc {
            continue;
        }
        let edit = model_object_for_report(model, "Document", &section.owner)
            .map(|o| o.to_edit());
        let attrs = edit
            .as_ref()
            .and_then(|e| e.tabular_sections.iter().find(|s| s.name == section.name))
            .map(|s| s.attributes.clone())
            .unwrap_or_default();
        let owner_col = format!("_{}_IDRREF", section.owner_table.to_ascii_uppercase());
        let mut sub_fields = vec![schema_field_raw("LineNo", "N", 9, 0, "")];
        let mut sub_specs = vec![
            FieldSpec::new(owner_col, FieldType::Binary, 16, 0),
            FieldSpec::new("_LINENO", FieldType::Numeric, 9, 0),
        ];
        for (i, attr) in attrs.iter().enumerate() {
            let id = i as u32 + 1;
            if let Some(attr_plan) = attr_plans.iter().find(|a| {
                a.owner == section.owner
                    && a.section.as_deref() == Some(section.name.as_str())
                    && a.name == attr.name
            }) {
                let rt = attr_ref_table_name(&attr.ty, &mappings, &new_plans);
                sub_fields.push(schema_field_v8(&format!("Fld{}", id), &attr.ty, &rt));
                new_db_names
                    .entry("__existing__".to_string())
                    .or_default()
                    .push((attr_plan.guid.clone(), "Fld".to_string(), id));
                let (_, spec) = model_attr_column(id, &attr.ty);
                sub_specs.push(spec);
            }
        }
        let sub_node = schema_table_v8(
            &section.table_name,
            "I",
            0,
            &section.owner_table,
            sub_fields,
            Vec::new(),
        );
        existing_subtables
            .entry(section.owner_table.clone())
            .or_default()
            .push(sub_node);
        new_db_names
            .entry("__existing__".to_string())
            .or_default()
            .push((section.guid.clone(), "VT".to_string(), section.vt_id));
        let physical = format!("_{}_{}", section.owner_table, section.table_name);
        new_section_specs.push((physical, sub_specs));
    }

    // Physical schema creation/extension first so newly created columns exist
    // before physical rows are touched elsewhere.
    let mut tables_map: HashMap<String, crate::storage::Cd1Table> = file
        .tables
        .iter()
        .map(|t| (t.name.clone(), t.clone()))
        .collect();
    for (name, specs) in &new_object_specs {
        ensure_physical_table(writer, &mut tables_map, name, specs)?;
    }
    for (name, specs) in &new_section_specs {
        ensure_physical_table(writer, &mut tables_map, name, specs)?;
    }
    for (schema_table, _field, spec) in &existing_physical_adds {
        // Resolve the physical table name from DBSCHEMA (.physical_name()).
        let physical = parsed_schema
            .table(schema_table)
            .map(|t| t.physical_name())
            .or_else(|| {
                parsed_schema.tables.iter().find_map(|t| {
                    t.sub_tables
                        .iter()
                        .find(|s| s.name.eq_ignore_ascii_case(schema_table))
                        .map(|s| s.physical_name())
                })
            })
            .unwrap_or_else(|| format!("_{}", schema_table));
        ensure_physical_field(
            writer,
            &mut tables_map,
            &physical,
            &spec.name,
            spec.clone(),
        )?;
    }

    // Append schema tables/fields/subtables to the DBSCHEMA AST.
    for (_, node) in new_table_nodes {
        append_schema_table(&mut schema_ast, node);
    }
    for (table_name, field_list) in existing_field_adds {
        if let Some(node) = find_schema_table_node_mut(&mut schema_ast, &table_name) {
            for (field_name, ty, rt) in field_list {
                append_schema_field(node, schema_field_v8(&field_name, &ty, &rt));
            }
        }
    }
    for (table_name, subs) in existing_subtables {
        if table_name.starts_with("__new__") {
            continue;
        }
        if let Some(node) = find_schema_table_node_mut(&mut schema_ast, &table_name) {
            for sub in subs {
                append_schema_subtable(node, sub);
            }
        }
    }

    // ---- PARAMS rows (DBNames and a .si mapping list) ---------------------
    let params_table = file
        .table("PARAMS")
        .ok_or_else(|| DbError::Storage("PARAMS table not found".into()))?
        .clone();
    let mut param_rows = writer
        .table_rows(&params_table)
        .map_err(|e| DbError::Storage(format!("PARAMS rows: {}", e)))?;
    let mut db_names_row_idx: Option<usize> = None;
    let mut db_names_ast: Option<V8Value> = None;
    let mut si_row_idx: Option<usize> = None;
    let mut si_ast: Option<V8Value> = None;
    for (idx, row) in param_rows.iter().enumerate() {
        if row.is_empty() {
            continue;
        }
        let Some(name) = row_filename(file, &params_table, row) else {
            continue;
        };
        if name.eq_ignore_ascii_case("DBNames") {
            if let Some(Ok(bytes)) = file
                .value(&params_table, row, "BINARYDATA")
                .ok()
                .and_then(|v| file.resolve_blob(&params_table, &v))
            {
                if let Some((text, _)) = decode_param_text(&bytes) {
                    if let Ok(ast) = v8text::parse(&text) {
                        db_names_row_idx = Some(idx);
                        db_names_ast = Some(ast);
                    }
                }
            }
        } else if si_ast.is_none() && name.to_ascii_lowercase().ends_with(".si") {
            if let Some(Ok(bytes)) = file
                .value(&params_table, row, "BINARYDATA")
                .ok()
                .and_then(|v| file.resolve_blob(&params_table, &v))
            {
                if let Some((text, _)) = decode_param_text(&bytes) {
                    if let Ok(mut ast) = v8text::parse(&text) {
                        if find_flat_mapping_list_mut(&mut ast, 0).is_some() {
                            si_row_idx = Some(idx);
                            si_ast = Some(ast);
                        }
                    }
                }
            }
        }
    }
    let mut db_names_ast = db_names_ast.unwrap_or_else(|| {
        V8Value::List(vec![
            V8Value::Atom("0".to_string()),
            V8Value::List(vec![V8Value::Atom("0".to_string())]),
        ])
    });
    let mut db_names_changed = false;
    for (guid, name, id) in new_db_names.values().flatten() {
        add_db_name_entry(&mut db_names_ast, guid, name, *id);
        db_names_changed = true;
    }
    if db_names_changed {
        let payload = format!("\u{feff}{}", v8text::write(&db_names_ast)).into_bytes();
        let idx = match db_names_row_idx {
            Some(idx) => idx,
            None => {
                let slot = param_rows
                    .iter()
                    .position(|r| r.is_empty())
                    .unwrap_or_else(|| {
                        param_rows.push(crate::storage::Cd1Row {
                            bytes: vec![0u8; params_table.row_length],
                        });
                        param_rows.len() - 1
                    });
                let row = &mut param_rows[slot];
                writer
                    .set_row_value(
                        &params_table,
                        row,
                        "FILENAME",
                        &crate::storage::Cd1Value::Text("DBNames".to_string()),
                    )
                    .map_err(|e| DbError::Storage(format!("PARAMS.FILENAME: {}", e)))?;
                if params_table.field("CREATION").is_some() {
                    let _ = writer.set_row_value(
                        &params_table,
                        row,
                        "CREATION",
                        &crate::storage::Cd1Value::DateTime(fixed_creation_datetime()),
                    );
                }
                if params_table.field("MODIFIED").is_some() {
                    let _ = writer.set_row_value(
                        &params_table,
                        row,
                        "MODIFIED",
                        &crate::storage::Cd1Value::DateTime(fixed_creation_datetime()),
                    );
                }
                slot
            }
        };
        let row = &mut param_rows[idx];
        writer
            .rewrite_blob_field(&params_table, row, "BINARYDATA", &payload)
            .map_err(|e| DbError::Storage(format!("PARAMS DBNames: {}", e)))?;
        if params_table.field("DATASIZE").is_some() {
            let _ = writer.set_row_value(
                &params_table,
                row,
                "DATASIZE",
                &crate::storage::Cd1Value::Number(payload.len() as f64),
            );
        }
    }
    // `.si` mapping records for new objects.
    let mapping_records: Vec<(String, String, String, String, u32, String)> = new_plans
        .iter()
        .map(|plan| {
            let (kind, display) = match plan.kind.as_str() {
                "Catalog" => ("Catalog", "Справочник"),
                "Document" => ("Document", "Документ"),
                "AccumulationRegister" => ("AccumulationRegister", "РегистрНакопления"),
                "InformationRegister" => ("InformationRegister", "РегистрСведений"),
                other => (other, other),
            };
            (
                format!("{}.{}", kind, plan.name),
                format!("{}.{}", display, plan.name),
                plan.descriptor_guid.clone(),
                plan.table_name.clone(),
                plan.table_id,
                plan.type_guid.clone(),
            )
        })
        .collect();
    if !mapping_records.is_empty() {
        if let (Some(idx), Some(mut ast)) = (si_row_idx, si_ast.take()) {
            if let Some(list) = find_flat_mapping_list_mut(&mut ast, 0) {
                if let Some(items) = list.as_list_mut() {
                    let count = items
                        .first()
                        .and_then(|v| v.as_str())
                        .and_then(|s| s.parse::<i64>().ok())
                        .unwrap_or(0);
                    for (canonical, display, desc_guid, table_name, table_id, type_guid) in
                        &mapping_records
                    {
                        if items.iter().skip(1).step_by(8).any(|v| {
                            v.as_str() == Some(canonical.as_str())
                        }) {
                            continue;
                        }
                        items.push(V8Value::String(canonical.clone()));
                        items.push(V8Value::String(display.clone()));
                        items.push(V8Value::Atom(desc_guid.clone()));
                        items.push(V8Value::Atom("1".to_string()));
                        items.push(V8Value::Atom("0".to_string()));
                        items.push(V8Value::String(table_name.clone()));
                        items.push(V8Value::Atom(table_id.to_string()));
                        items.push(V8Value::Atom(type_guid.clone()));
                    }
                    let new_count = ((items.len() - 1) / 8) as i64;
                    let _ = count;
                    items[0] = V8Value::Atom(new_count.to_string());
                }
            }
            let payload = format!("\u{feff}{}", v8text::write(&ast)).into_bytes();
            let row = &mut param_rows[idx];
            writer
                .rewrite_blob_field(&params_table, row, "BINARYDATA", &payload)
                .map_err(|e| DbError::Storage(format!("PARAMS .si: {}", e)))?;
            if params_table.field("DATASIZE").is_some() {
                let _ = writer.set_row_value(
                    &params_table,
                    row,
                    "DATASIZE",
                    &crate::storage::Cd1Value::Number(payload.len() as f64),
                );
            }
        }
    }
    if db_names_changed || !mapping_records.is_empty() {
        writer
            .write_table_rows(&params_table, &param_rows)
            .map_err(|e| DbError::Storage(format!("PARAMS write: {}", e)))?;
    }

    // ---- DBSCHEMA row -----------------------------------------------------
    let schema_table = file
        .table("DBSCHEMA")
        .ok_or_else(|| DbError::Storage("DBSCHEMA table not found".into()))?
        .clone();
    let mut schema_rows = writer
        .table_rows(&schema_table)
        .map_err(|e| DbError::Storage(format!("DBSCHEMA rows: {}", e)))?;
    if let Some(row) = schema_rows.iter_mut().find(|r| !r.is_empty()) {
        let payload = v8text::write(&schema_ast).into_bytes();
        writer
            .rewrite_blob_field(&schema_table, row, "SERIALIZEDDATA", &payload)
            .map_err(|e| DbError::Storage(format!("DBSCHEMA SERIALIZEDDATA: {}", e)))?;
        writer
            .write_table_rows(&schema_table, &schema_rows)
            .map_err(|e| DbError::Storage(format!("DBSCHEMA write: {}", e)))?;
    }
    Ok(())
}

fn kind_name(kind: &crate::meta::ObjectKind) -> String {
    match kind {
        crate::meta::ObjectKind::Catalog => "Catalog",
        crate::meta::ObjectKind::Document => "Document",
        crate::meta::ObjectKind::AccumulationRegister => "AccumulationRegister",
        crate::meta::ObjectKind::InformationRegister => "InformationRegister",
        crate::meta::ObjectKind::Enumeration => "Enumeration",
        crate::meta::ObjectKind::Constant => "Constant",
        crate::meta::ObjectKind::Report => "Report",
        crate::meta::ObjectKind::DataProcessor => "DataProcessor",
        other => {
            let _ = other;
            "Other"
        }
    }
    .to_string()
}

/// Write `edited_bundle` (and matching PARAMS/DBSCHEMA/physical schema for
/// new objects and attributes) from `source` to `target`.
///
/// `source` is never modified. The caller writes to a temporary target and
/// renames it into place atomically.
pub fn write_configuration_bundle(
    source: &Path,
    target: &Path,
    original_bundle: &str,
    edited_bundle: &str,
    model: &ConfigModel,
    report: &EditReport,
    mode: ConfigEditMode,
) -> Result<(), ConfigEditError> {
    let file = Cd1File::open(source).map_err(|e| {
        ConfigEditError::Persist(DbError::Storage(format!(
            "opening source infobase {}: {}",
            source.display(),
            e
        )))
    })?;
    let mut writer = crate::storage::Cd1Writer::new(&file);

    let original = bundle_files_by_name(original_bundle)?;
    let edited = bundle_files_by_name(edited_bundle)?;
    let original_map: HashMap<&str, &str> = original
        .files()
        .iter()
        .map(|(n, t)| (n.as_str(), t.as_str()))
        .collect();
    let edited_map: HashMap<&str, &str> = edited
        .files()
        .iter()
        .map(|(n, t)| (n.as_str(), t.as_str()))
        .collect();

    // ---- CONFIG rows ------------------------------------------------------
    let config_table = file
        .table("CONFIG")
        .ok_or_else(|| {
            ConfigEditError::Persist(DbError::Storage("CONFIG table not found".into()))
        })?
        .clone();
    let mut config_rows = writer.table_rows(&config_table).map_err(|e| {
        ConfigEditError::Persist(DbError::Storage(format!("CONFIG rows: {}", e)))
    })?;
    let mut live_index: HashMap<String, usize> = HashMap::new();
    for (idx, row) in config_rows.iter().enumerate() {
        if row.is_empty() {
            continue;
        }
        if let Some(name) = row_filename(&file, &config_table, row) {
            live_index.entry(name).or_insert(idx);
        }
    }
    let mut config_modified = false;
    for (name, text) in edited.files() {
        let old_text = original_map.get(name.as_str()).copied();
        let row_index = match live_index.get(name) {
            Some(index) => {
                if old_text == Some(text.as_str()) {
                    continue;
                }
                *index
            }
            None => {
                // Reuse an empty slot or append a fresh row.
                let idx = if let Some(slot) = config_rows.iter().position(|r| r.is_empty()) {
                    config_rows[slot] = crate::storage::Cd1Row {
                        bytes: vec![0u8; config_table.row_length],
                    };
                    slot
                } else {
                    config_rows.push(crate::storage::Cd1Row {
                        bytes: vec![0u8; config_table.row_length],
                    });
                    config_rows.len() - 1
                };
                let row = &mut config_rows[idx];
                writer
                    .set_row_value(
                        &config_table,
                        row,
                        "FILENAME",
                        &crate::storage::Cd1Value::Text(name.clone()),
                    )
                    .map_err(|e| {
                        ConfigEditError::Persist(DbError::Storage(format!(
                            "CONFIG.FILENAME: {}",
                            e
                        )))
                    })?;
                if config_table.field("CREATION").is_some() {
                    let _ = writer.set_row_value(
                        &config_table,
                        row,
                        "CREATION",
                        &crate::storage::Cd1Value::DateTime(fixed_creation_datetime()),
                    );
                }
                if config_table.field("MODIFIED").is_some() {
                    let _ = writer.set_row_value(
                        &config_table,
                        row,
                        "MODIFIED",
                        &crate::storage::Cd1Value::DateTime(fixed_creation_datetime()),
                    );
                }
                if config_table.field("ATTRIBUTES").is_some() {
                    let _ = writer.set_row_value(
                        &config_table,
                        row,
                        "ATTRIBUTES",
                        &crate::storage::Cd1Value::Number(0.0),
                    );
                }
                if config_table.field("PARTNO").is_some() {
                    let _ = writer.set_row_value(
                        &config_table,
                        row,
                        "PARTNO",
                        &crate::storage::Cd1Value::Number(0.0),
                    );
                }
                live_index.insert(name.clone(), idx);
                idx
            }
        };
        let payload_text = format!("\u{feff}{}", text);
        let payload = crate::storage::deflate::encode(payload_text.as_bytes());
        {
            let row = &mut config_rows[row_index];
            writer
                .rewrite_blob_field(&config_table, row, "BINARYDATA", &payload)
                .map_err(|e| {
                    ConfigEditError::Persist(DbError::Storage(format!(
                        "CONFIG {} BINARYDATA: {}",
                        name, e
                    )))
                })?;
            if config_table.field("DATASIZE").is_some() {
                let _ = writer.set_row_value(
                    &config_table,
                    row,
                    "DATASIZE",
                    &crate::storage::Cd1Value::Number(payload.len() as f64),
                );
            }
        }
        config_modified = true;
    }
    for (name, _) in original.files() {
        if edited_map.contains_key(name.as_str()) {
            continue;
        }
        if let Some(&idx) = live_index.get(name) {
            mark_slot_empty(&mut config_rows[idx]);
            config_modified = true;
        }
    }
    if config_modified {
        writer
            .write_table_rows(&config_table, &config_rows)
            .map_err(|e| {
                ConfigEditError::Persist(DbError::Storage(format!("CONFIG write: {}", e)))
            })?;
    }

    // ---- PARAMS / DBSCHEMA / physical schema ------------------------------
    let has_metadata_changes = !report.added_object_info.is_empty()
        || !report.added_attributes_info.is_empty()
        || !report.added_tabular_sections_info.is_empty();
    if has_metadata_changes {
        update_metadata_and_schema(
            &file,
            &mut writer,
            model,
            report,
            mode,
        )
        .map_err(ConfigEditError::Persist)?;
    }

    writer
        .save(target)
        .map_err(|e| ConfigEditError::Persist(DbError::Storage(format!("saving 1CD: {}", e))))?;
    Ok(())
}

/// Replace `target` with `tmp` (on Windows a rename cannot overwrite, so an
/// existing target is removed and the rename retried, like the writer in
/// [`crate::core::persist`]).
fn replace_target_file(tmp: &Path, target: &Path) -> std::io::Result<()> {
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

/// Rewrite the CONFIG bundle of the infobase `target` in place with the fields
/// of `model`.
///
/// `original_source` is the user's real infobase: `target` must not resolve to
/// it, because the source is never modified. The target's bundle is read with
/// [`crate::core::persist::configuration_text_from_cd1`], edited with
/// [`edit_configuration_text`] and written back through
/// [`crate::core::persist::save_configuration_to_copy`] into a temporary file
/// next to `target`, which is renamed into place on success. A failure
/// therefore leaves `target` unchanged.
pub fn rewrite_configuration_in_file(
    target: &Path,
    model: &ConfigModel,
    original_source: &Path,
) -> Result<EditReport, ConfigEditError> {
    if crate::core::persist::same_path(target, original_source) {
        return Err(ConfigEditError::Persist(DbError::Storage(format!(
            "refusing to overwrite the source infobase {}; choose a copy",
            original_source.display()
        ))));
    }
    let bundle = crate::core::persist::configuration_text_from_cd1(target)
        .map_err(ConfigEditError::Persist)?;
    let mode = ConfigEditMode::Full;
    let (edited, report) = edit_configuration_text_with_mode(&bundle, model, mode)?;

    let target_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("target.1CD");
    let tmp = target.with_file_name(format!(
        ".{}.{}.rewrite.tmp",
        target_name,
        std::process::id()
    ));
    let result = write_configuration_bundle(target, &tmp, &bundle, &edited, model, &report, mode)
        .and_then(|()| {
            replace_target_file(&tmp, target).map_err(|e| {
                ConfigEditError::Persist(DbError::Storage(format!(
                    "renaming the edited infobase: {}",
                    e
                )))
            })
        });
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map(|()| report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::designer::model::{
        AccKind, AttrDef, ConfigModel, RegisterRef, TypeDef as ModelTypeDef,
    };
    use crate::meta::loader::load_configuration;
    use crate::storage::Cd1File;

    // -------------------------------------------------------------------
    // Synthetic bundles (no real infobase needed)
    // -------------------------------------------------------------------

    fn sample_bundle() -> String {
        let config = "{2,\r\n{11111111-1111-1111-1111-111111111111},7,\r\n\
            {9cd510cd-abfc-11d4-9434-004095e12fc7,\r\n{1,\r\n{68,\r\n{0,\r\n\
            {3,\r\n{1,0,11111111-1111-1111-1111-111111111111},\"Конфигурация\",{0},\"\",\
            0,0,00000000-0000-0000-0000-000000000000,0}\r\n}\r\n}\r\n}\r\n}\r\n}";
        let catalog = "{1,\r\n{57,c0000001,c0000002,c0000003,\r\n{0,\r\n\
            {3,\r\n{1,0,c0000004},\"Товары\",\r\n{1,\"ru\",\"Товары синоним\"},\"\",\
            0,0,00000000-0000-0000-0000-000000000000,0}\r\n},\
            2,1,\r\n{0,0},1,1,1,0,9,1,25,1},5,\
            {3daea016-69b7-4ed4-9453-127911372fe6,0},\
            {4fe87c89-9ad4-43f6-9fdb-9dc83b3879c6,0},\
            {932159f9-95b2-4e76-a8dd-8849fe5c5ded,0},\
            {cf4abea7-37b2-11d4-940f-008048da11f9,0},\
            {fdf816d2-1ead-11d5-b975-0050bae0a95d,0}}";
        let document = "{1,\r\n{40,d0000001,d0000002,d0000003,\r\n{0,\r\n\
            {3,\r\n{1,0,d0000004},\"Заказы\",\r\n{1,\"ru\",\"Заказы синоним\"},\"\",\
            0,0,00000000-0000-0000-0000-000000000000,0}\r\n},\
            0,1,9,0,1,1},5,\
            {21c53e09-8950-4b5e-a6a0-1054f1bbc274,0},\
            {3daea016-69b7-4ed4-9453-127911372fe6,0},\
            {45e46cbc-3e24-4165-8b7b-cc98a6f80211,0},\
            {b544fc6a-2ba3-4885-8fb2-cb289fb6d65e,0},\
            {fb880e93-47d7-4127-9357-a20e69c17545,0}}";
        ConfigBundle::from_files(vec![
            ("cfg".to_string(), config.to_string()),
            ("cat".to_string(), catalog.to_string()),
            ("doc".to_string(), document.to_string()),
        ])
        .serialize()
    }

    fn sample_model() -> ConfigModel {
        let mut model = ConfigModel::new("Конфигурация", "Конфигурация");
        model.add_catalog("Товары", "Товары синоним").unwrap();
        model.add_document("Заказы", "Заказы синоним").unwrap();
        model
    }

    fn bundle_file(bundle: &str, name: &str) -> String {
        ConfigBundle::parse(bundle)
            .unwrap()
            .get(name)
            .unwrap_or_else(|| panic!("bundle has no {:?}", name))
            .to_string()
    }

    fn find_named_desc<'a>(value: &'a V8Value, name: &str) -> Option<&'a V8Value> {
        if is_named_desc(value) {
            return (named_desc_name(value) == Some(name)).then_some(value);
        }
        if let V8Value::List(items) = value {
            for item in items {
                if let Some(found) = find_named_desc(item, name) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn desc_in_file(bundle: &str, file: &str, name: &str) -> V8Value {
        let text = bundle_file(bundle, file);
        let ast = v8text::parse(&text).unwrap();
        find_named_desc(&ast, name)
            .unwrap_or_else(|| panic!("no descriptor {:?} in {:?}", name, file))
            .clone()
    }

    fn synonym_of(desc: &V8Value) -> String {
        effective_synonym(desc)
    }

    fn collect_attr_descs(value: &V8Value, out: &mut Vec<V8Value>) {
        if is_attr_desc(value) {
            out.push(value.clone());
            return;
        }
        if let V8Value::List(items) = value {
            for item in items {
                collect_attr_descs(item, out);
            }
        }
    }

    fn attr_descs(bundle: &str, file: &str) -> Vec<V8Value> {
        let ast = v8text::parse(&bundle_file(bundle, file)).unwrap();
        let mut out = Vec::new();
        collect_attr_descs(&ast, &mut out);
        out
    }

    fn find_attr_collection(value: &V8Value) -> Option<&V8Value> {
        if let V8Value::List(items) = value {
            for item in items {
                if item
                    .as_list()
                    .and_then(|list| list.first())
                    .and_then(V8Value::as_atom)
                    == Some(ATTR_COLLECTION_GUID)
                {
                    return Some(item);
                }
                if let Some(found) = find_attr_collection(item) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn attr_collection_count(bundle: &str, file: &str) -> Option<String> {
        let ast = v8text::parse(&bundle_file(bundle, file)).unwrap();
        find_attr_collection(&ast)
            .and_then(|collection| collection.get(1))
            .and_then(|v| v.as_str())
            .map(str::to_string)
    }

    fn catalog_with_attribute(attr: AttrDef) -> String {
        let mut model = sample_model();
        model.catalogs[0].attributes.push(attr);
        edit_configuration_text(&sample_bundle(), &model).unwrap().0
    }

    fn attr_spec(desc: &V8Value) -> &V8Value {
        desc.get(2).unwrap().get(1).unwrap()
    }

    #[test]
    fn config_bundle_parse_serialize_round_trip() {
        let files = vec![
            ("root".to_string(), "{2,guid,}".to_string()),
            (
                "weird".to_string(),
                "line1\r\nline2\nback\\slash\u{feff}".to_string(),
            ),
            ("empty".to_string(), String::new()),
        ];
        let text = ConfigBundle::from_files(files.clone()).serialize();
        let parsed = ConfigBundle::parse(&text).unwrap();
        assert_eq!(parsed.clone().into_files(), files);
        assert_eq!(parsed.serialize(), text);
        assert_eq!(parsed.get("weird"), Some("line1\r\nline2\nback\\slash\u{feff}"));
        assert!(parsed.get("missing").is_none());
    }

    #[test]
    fn config_bundle_rejects_malformed_text() {
        assert!(ConfigBundle::parse("").is_err());
        assert!(ConfigBundle::parse("#CONFIG-BUNDLE 1\n#DATA x\n").is_err());
        assert!(ConfigBundle::parse("#CONFIG-BUNDLE 1\n#FILE root\n").is_err());
        assert!(ConfigBundle::parse("#CONFIG-BUNDLE 1\n#FILE root\n#DATA bad\\q\n").is_err());
        assert!(ConfigBundle::parse("#CONFIG-BUNDLE 1\njunk\n").is_err());
        assert!(ConfigBundle::parse(
            "#CONFIG-BUNDLE 1\n#FILE root\n#DATA a\n#FILE root\n#DATA b\n"
        )
        .is_err());
    }

    #[test]
    fn unchanged_model_changes_nothing() {
        let bundle = sample_bundle();
        let (edited, report) = edit_configuration_text(&bundle, &sample_model()).unwrap();
        assert_eq!(edited, bundle);
        assert!(report.changed_files.is_empty());
        assert_eq!(report.changed_fields, 0);
        assert!(report.skipped.is_empty(), "skipped: {:?}", report.skipped);
    }

    #[test]
    fn configuration_synonym_is_edited() {
        let mut model = sample_model();
        model.synonym = "Учёт".to_string();
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert_eq!(report.changed_files, vec!["cfg".to_string()]);
        assert_eq!(report.changed_fields, 1);
        let desc = desc_in_file(&edited, "cfg", "Конфигурация");
        assert_eq!(synonym_of(&desc), "Учёт");
        assert_eq!(
            desc.get(3).unwrap().get(2).unwrap().as_str(),
            Some("Учёт")
        );
    }

    #[test]
    fn catalog_synonym_is_edited() {
        let mut model = sample_model();
        model.catalogs[0].synonym = "Новые товары".to_string();
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert_eq!(report.changed_files, vec!["cat".to_string()]);
        assert_eq!(report.changed_fields, 1);
        assert_eq!(synonym_of(&desc_in_file(&edited, "cat", "Товары")), "Новые товары");
    }

    #[test]
    fn document_rename_is_skipped_when_referenced() {
        let mut model = sample_model();
        model.catalogs[0].attributes.push(AttrDef::new(
            "Заказ",
            "Заказ",
            ModelTypeDef::Ref {
                to: "Заказы".to_string(),
            },
        ));
        model.documents[0].name = "ЗаказыНовые".to_string();
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.contains("document Заказы") && s.contains("referenced")),
            "skipped: {:?}",
            report.skipped
        );
        assert!(edited.contains("\"Заказы\""));
        assert!(!edited.contains("ЗаказыНовые"));
    }

    #[test]
    fn document_rename_is_applied_without_references() {
        let mut model = sample_model();
        model.documents[0].name = "ЗаказыНовые".to_string();
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert!(!report.skipped.iter().any(|s| s.contains("rename")));
        assert_eq!(
            desc_in_file(&edited, "doc", "ЗаказыНовые")
                .get(2)
                .unwrap()
                .as_str(),
            Some("ЗаказыНовые")
        );
        assert!(find_named_desc(
            &v8text::parse(&bundle_file(&edited, "doc")).unwrap(),
            "Заказы"
        )
        .is_none());
    }

    #[test]
    fn missing_model_objects_are_added() {
        let mut model = sample_model();
        model.add_catalog("НетВБандле", "Нет").unwrap();
        model
            .add_information_register("Курсы", "Курсы", true)
            .unwrap();
        model
            .add_accumulation_register("Остатки", "Остатки", AccKind::Balances)
            .unwrap();
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert_eq!(report.added_objects, 3, "skipped: {:?}", report.skipped);
        let kinds: Vec<(&str, &str)> = report
            .added_object_info
            .iter()
            .map(|o| (o.kind.as_str(), o.name.as_str()))
            .collect();
        assert!(kinds.contains(&("Catalog", "НетВБандле")), "{:?}", kinds);
        assert!(kinds.contains(&("InformationRegister", "Курсы")), "{:?}", kinds);
        assert!(
            kinds.contains(&("AccumulationRegister", "Остатки")),
            "{:?}",
            kinds
        );
        assert!(
            !report.skipped.iter().any(|s| s.contains("НетВБандле")),
            "skipped: {:?}",
            report.skipped
        );
        assert!(edited.contains("\"НетВБандле\""));
        assert!(edited.contains("\"Курсы\""));
        assert!(edited.contains("\"Остатки\""));
        let parsed = ConfigBundle::parse(&edited).unwrap();
        assert_eq!(parsed.files().len(), 6);
        // The generated files are valid V8 text with an object descriptor per
        // added object.
        for (_, text) in parsed.files() {
            if text.contains("\"НетВБандле\"") || text.contains("\"Курсы\"") || text.contains("\"Остатки\"") {
                let ast = v8text::parse(text).unwrap();
                assert!(object_desc(&ast).is_some());
            }
        }
    }

    #[test]
    fn configuration_name_is_reported_not_written() {
        let mut model = sample_model();
        model.name = "Учёт".to_string();
        model.synonym = "Учёт".to_string();
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.starts_with("configuration name")),
            "skipped: {:?}",
            report.skipped
        );
        // The descriptor keeps the name the loader keys on, but the synonym
        // (which the loader reads from the same descriptor) is applied.
        let desc = desc_in_file(&edited, "cfg", "Конфигурация");
        assert_eq!(desc.get(2).unwrap().as_str(), Some("Конфигурация"));
        assert_eq!(synonym_of(&desc), "Учёт");
    }

    #[test]
    fn invalid_file_text_is_an_error() {
        let bundle = "#CONFIG-BUNDLE 1\n#FILE root\n#DATA {1,2\n";
        match edit_configuration_text(bundle, &sample_model()) {
            Err(ConfigEditError::V8 { file, .. }) => assert_eq!(file, "root"),
            other => panic!("unexpected {:?}", other),
        }
        assert!(matches!(
            edit_configuration_text("not a bundle", &sample_model()),
            Err(ConfigEditError::Bundle(_))
        ));
    }

    // -------------------------------------------------------------------
    // Attributes of matched objects
    // -------------------------------------------------------------------

    #[test]
    fn catalog_attribute_is_added() {
        let mut model = sample_model();
        model.catalogs[0]
            .attributes
            .push(AttrDef::new("Артикул", "Артикул", ModelTypeDef::String));
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert_eq!(report.added_attributes, 1);
        assert_eq!(report.removed_attributes, 0);
        assert_eq!(attr_collection_count(&edited, "cat").as_deref(), Some("1"));

        let descs = attr_descs(&edited, "cat");
        assert_eq!(descs.len(), 1);
        assert_eq!(attr_desc_name(&descs[0]), Some("Артикул"));
        assert_eq!(synonym_of(descs[0].get(1).unwrap()), "Артикул");
        assert_eq!(attr_spec(&descs[0]), &V8Value::List(vec![
            V8Value::String("S".into()),
            V8Value::Atom("0".into()),
        ]));
        assert_eq!(descs[0].get(3).and_then(|v| v.as_atom()), Some("0"));
    }

    #[test]
    fn catalog_attribute_is_removed() {
        let bundle = catalog_with_attribute(AttrDef::new("Артикул", "Артикул", ModelTypeDef::String));
        assert_eq!(attr_descs(&bundle, "cat").len(), 1);
        let (edited, report) = edit_configuration_text(&bundle, &sample_model()).unwrap();
        assert_eq!(report.removed_attributes, 1);
        assert_eq!(report.added_attributes, 0);
        assert!(attr_descs(&edited, "cat").is_empty());
        assert_eq!(attr_collection_count(&edited, "cat").as_deref(), Some("0"));
    }

    #[test]
    fn catalog_attribute_rename_keeps_the_descriptor_guid() {
        let bundle = catalog_with_attribute(AttrDef::new("Старое", "Общий синоним", ModelTypeDef::String));
        let before = attr_descs(&bundle, "cat").pop().unwrap();
        let before_guid = before
            .get(1)
            .and_then(|named| named.get(1))
            .and_then(|ids| ids.get(2))
            .unwrap()
            .clone();

        let mut model = sample_model();
        model.catalogs[0]
            .attributes
            .push(AttrDef::new("Новое", "Общий синоним", ModelTypeDef::String));
        let (edited, report) = edit_configuration_text(&bundle, &model).unwrap();
        assert_eq!(report.changed_attributes, 1);
        assert_eq!(report.added_attributes, 0);
        assert_eq!(report.removed_attributes, 0);

        let after = attr_descs(&edited, "cat").pop().unwrap();
        assert_eq!(attr_desc_name(&after), Some("Новое"));
        assert_eq!(
            after
                .get(1)
                .and_then(|named| named.get(1))
                .and_then(|ids| ids.get(2))
                .unwrap(),
            &before_guid
        );
    }

    #[test]
    fn catalog_attribute_type_string_to_number() {
        let bundle = catalog_with_attribute(AttrDef::new("Цена", "Цена", ModelTypeDef::String));
        let mut model = sample_model();
        model.catalogs[0].attributes.push(AttrDef::new(
            "Цена",
            "Цена",
            ModelTypeDef::Number {
                precision: 10,
                scale: 2,
            },
        ));
        let (edited, report) = edit_configuration_text(&bundle, &model).unwrap();
        assert_eq!(report.changed_attributes, 1);
        let desc = attr_descs(&edited, "cat").pop().unwrap();
        assert_eq!(attr_spec(&desc), &V8Value::List(vec![
            V8Value::String("N".into()),
            V8Value::Atom("10".into()),
            V8Value::Atom("2".into()),
            V8Value::Atom("0".into()),
        ]));
    }

    #[test]
    fn catalog_attribute_required_is_written() {
        let bundle = catalog_with_attribute(AttrDef::new("Артикул", "Артикул", ModelTypeDef::String));
        let mut model = sample_model();
        let mut attr = AttrDef::new("Артикул", "Артикул", ModelTypeDef::String);
        attr.required = true;
        model.catalogs[0].attributes.push(attr);
        let (edited, report) = edit_configuration_text(&bundle, &model).unwrap();
        assert_eq!(report.changed_attributes, 1);
        let desc = attr_descs(&edited, "cat").pop().unwrap();
        assert_eq!(desc.get(3).and_then(|v| v.as_atom()), Some("1"));
    }

    #[test]
    fn catalog_attribute_synonym_is_edited() {
        let bundle = catalog_with_attribute(AttrDef::new("Артикул", "Артикул", ModelTypeDef::String));
        let mut model = sample_model();
        model.catalogs[0]
            .attributes
            .push(AttrDef::new("Артикул", "Новый артикул", ModelTypeDef::String));
        let (edited, report) = edit_configuration_text(&bundle, &model).unwrap();
        assert_eq!(report.changed_attributes, 1);
        let desc = attr_descs(&edited, "cat").pop().unwrap();
        assert_eq!(synonym_of(desc.get(1).unwrap()), "Новый артикул");
    }

    #[test]
    fn multiple_catalog_attributes_are_added() {
        let mut model = sample_model();
        model.catalogs[0]
            .attributes
            .push(AttrDef::new("Первый", "Первый", ModelTypeDef::String));
        model.catalogs[0]
            .attributes
            .push(AttrDef::new("Второй", "Второй", ModelTypeDef::Bool));
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert_eq!(report.added_attributes, 2);
        assert_eq!(attr_collection_count(&edited, "cat").as_deref(), Some("2"));
        let names: Vec<String> = attr_descs(&edited, "cat")
            .iter()
            .filter_map(|d| attr_desc_name(d).map(str::to_string))
            .collect();
        assert_eq!(names, vec!["Первый".to_string(), "Второй".to_string()]);
    }

    #[test]
    fn unchanged_attributes_keep_the_bundle_identical() {
        let attr = AttrDef::new("Артикул", "Артикул", ModelTypeDef::String);
        let bundle = catalog_with_attribute(attr.clone());
        let mut model = sample_model();
        model.catalogs[0].attributes.push(attr);
        let (edited, report) = edit_configuration_text(&bundle, &model).unwrap();
        assert_eq!(edited, bundle);
        assert_eq!(report.changed_attributes, 0);
        assert_eq!(report.changed_fields, 0);
    }

    #[test]
    fn ambiguous_object_match_skips_attribute_edits() {
        let mut model = ConfigModel::new("Конфигурация", "Конфигурация");
        model.add_catalog("Первый", "Товары синоним").unwrap();
        model.add_catalog("Второй", "Товары синоним").unwrap();
        model.catalogs[0]
            .attributes
            .push(AttrDef::new("А", "А", ModelTypeDef::String));
        model.catalogs[1]
            .attributes
            .push(AttrDef::new("Б", "Б", ModelTypeDef::String));
        model.add_document("Заказы", "Заказы синоним").unwrap();

        let bundle = sample_bundle();
        let (edited, report) = edit_configuration_text(&bundle, &model).unwrap();
        assert_eq!(attr_descs(&edited, "cat").len(), 0);
        assert_eq!(report.added_attributes, 0);
        assert_eq!(report.added_objects, 2);
        assert!(report
            .skipped
            .iter()
            .any(|s| s.starts_with("object Товары") && s.contains("not in model")));
        // The ambiguous base catalog is kept unchanged and the two model
        // catalogs are added as new CONFIG files.
        assert!(edited.contains("\"Товары\""));
        assert!(edited.contains("\"Первый\""));
        assert!(edited.contains("\"Второй\""));
    }

    #[test]
    fn attribute_ref_to_an_object_missing_from_the_bundle_is_reported() {
        let mut model = sample_model();
        model.catalogs[0].attributes.push(AttrDef::new(
            "Ссылка",
            "Ссылка",
            ModelTypeDef::Ref {
                to: "НетВБандле".to_string(),
            },
        ));
        let bundle = sample_bundle();
        let (edited, report) = edit_configuration_text(&bundle, &model).unwrap();
        assert_eq!(edited, bundle);
        assert_eq!(report.added_attributes, 0);
        assert!(report
            .skipped
            .iter()
            .any(|s| s.starts_with("attribute Ссылка") && s.contains("cannot be written")));
    }

    #[test]
    fn attribute_ref_to_an_object_in_the_bundle_is_written() {
        let mut model = sample_model();
        model.catalogs[0].attributes.push(AttrDef::new(
            "Ссылка",
            "Ссылка",
            ModelTypeDef::Ref {
                to: "Заказы".to_string(),
            },
        ));
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert_eq!(report.added_attributes, 1);
        let desc = attr_descs(&edited, "cat").pop().unwrap();
        assert_eq!(attr_spec(&desc), &V8Value::List(vec![
            V8Value::String("#".into()),
            V8Value::Atom("d0000003".into()),
        ]));
    }

    // -------------------------------------------------------------------
    // Tabular sections of matched objects
    // -------------------------------------------------------------------

    fn ts_model(sections: Vec<TabularDef>) -> ConfigModel {
        let mut model = sample_model();
        model.documents[0].tabular_sections = sections;
        model
    }

    fn bundle_with_tabular_sections(sections: &[TabularDef]) -> String {
        edit_configuration_text(&sample_bundle(), &ts_model(sections.to_vec()))
            .unwrap()
            .0
    }

    fn find_collection_ref<'a>(value: &'a V8Value, guid: &str) -> Option<&'a V8Value> {
        if let V8Value::List(items) = value {
            if items.first().and_then(V8Value::as_atom) == Some(guid) {
                return Some(value);
            }
            for item in items {
                if let Some(found) = find_collection_ref(item, guid) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// Items of the tabular-section collection: each holds one section.
    fn ts_wrappers(bundle: &str, file: &str) -> Vec<V8Value> {
        fn walk(value: &V8Value, out: &mut Vec<V8Value>) {
            let V8Value::List(items) = value else {
                return;
            };
            if items.first().and_then(V8Value::as_atom) == Some(TS_COLLECTION_GUID) {
                for item in items.iter().skip(2) {
                    if find_ts(item).is_some() {
                        out.push(item.clone());
                    }
                }
                return;
            }
            for item in items {
                walk(item, out);
            }
        }
        let ast = v8text::parse(&bundle_file(bundle, file)).unwrap();
        let mut out = Vec::new();
        walk(&ast, &mut out);
        out
    }

    fn ts_desc_of(wrapper: &V8Value) -> V8Value {
        ts_desc(find_ts(wrapper).expect("tabular section")).unwrap().clone()
    }

    fn ts_names(bundle: &str, file: &str) -> Vec<String> {
        ts_wrappers(bundle, file)
            .iter()
            .filter_map(|wrapper| named_desc_name(&ts_desc_of(wrapper)).map(str::to_string))
            .collect()
    }

    fn ts_synonyms(bundle: &str, file: &str) -> Vec<String> {
        ts_wrappers(bundle, file)
            .iter()
            .map(|wrapper| effective_synonym(&ts_desc_of(wrapper)))
            .collect()
    }

    fn ts_attr_descs(bundle: &str, file: &str) -> Vec<Vec<V8Value>> {
        ts_wrappers(bundle, file)
            .iter()
            .map(|wrapper| {
                let mut out = Vec::new();
                if let Some(collection) =
                    find_collection_ref(wrapper, TS_ATTR_COLLECTION_GUID)
                {
                    collect_attr_descs(collection, &mut out);
                }
                out
            })
            .collect()
    }

    fn ts_attr_names(bundle: &str, file: &str) -> Vec<Vec<String>> {
        ts_attr_descs(bundle, file)
            .iter()
            .map(|descs| {
                descs
                    .iter()
                    .filter_map(|desc| attr_desc_name(desc).map(str::to_string))
                    .collect()
            })
            .collect()
    }

    fn ts_attr_collection_count(bundle: &str, file: &str) -> Option<String> {
        let wrapper = ts_wrappers(bundle, file).into_iter().next()?;
        find_collection_ref(&wrapper, TS_ATTR_COLLECTION_GUID)
            .and_then(|collection| collection.get(1))
            .and_then(|v| v.as_str())
            .map(str::to_string)
    }

    fn ts_collection_count(bundle: &str, file: &str) -> Option<String> {
        let ast = v8text::parse(&bundle_file(bundle, file)).unwrap();
        find_collection_ref(&ast, TS_COLLECTION_GUID)
            .and_then(|collection| collection.get(1))
            .and_then(|v| v.as_str())
            .map(str::to_string)
    }

    #[test]
    fn tabular_section_is_added() {
        let mut model = sample_model();
        model.documents[0]
            .tabular_sections
            .push(TabularDef::new("Строки", "Строки"));
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert_eq!(report.added_tabular_sections, 1);
        assert_eq!(report.removed_tabular_sections, 0);
        assert_eq!(report.changed_tabular_sections, 0);
        assert_eq!(report.changed_files, vec!["doc".to_string()]);
        assert_eq!(ts_names(&edited, "doc"), vec!["Строки".to_string()]);
        assert_eq!(ts_collection_count(&edited, "doc").as_deref(), Some("1"));
    }

    #[test]
    fn tabular_section_added_to_a_catalog_creates_the_collection() {
        let mut model = sample_model();
        model.catalogs[0]
            .tabular_sections
            .push(TabularDef::new("Состав", "Состав"));
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert_eq!(report.added_tabular_sections, 1);
        assert_eq!(ts_names(&edited, "cat"), vec!["Состав".to_string()]);
        assert_eq!(ts_collection_count(&edited, "cat").as_deref(), Some("1"));
        // The appended collection bumps the collection count of the file
        // (the sample catalog has 5 collections).
        let ast = v8text::parse(&bundle_file(&edited, "cat")).unwrap();
        assert_eq!(
            ast.get(2).and_then(|v| v.as_atom()),
            Some("6"),
            "collection count"
        );
    }

    #[test]
    fn tabular_section_is_removed() {
        let bundle = bundle_with_tabular_sections(&[TabularDef::new("Строки", "Строки")]);
        assert_eq!(ts_names(&bundle, "doc"), vec!["Строки".to_string()]);
        let (edited, report) = edit_configuration_text(&bundle, &sample_model()).unwrap();
        assert_eq!(report.removed_tabular_sections, 1);
        assert_eq!(report.added_tabular_sections, 0);
        assert!(ts_wrappers(&edited, "doc").is_empty());
        assert_eq!(ts_collection_count(&edited, "doc").as_deref(), Some("0"));
    }

    #[test]
    fn tabular_section_rename_keeps_the_descriptor_guid() {
        let bundle =
            bundle_with_tabular_sections(&[TabularDef::new("Старое", "Общий синоним")]);
        let before = ts_desc_of(&ts_wrappers(&bundle, "doc")[0]);
        let before_guid = before.get(1).and_then(|ids| ids.get(2)).unwrap().clone();

        let model = ts_model(vec![TabularDef::new("Новое", "Общий синоним")]);
        let (edited, report) = edit_configuration_text(&bundle, &model).unwrap();
        assert_eq!(report.changed_tabular_sections, 1);
        assert_eq!(report.added_tabular_sections, 0);
        assert_eq!(report.removed_tabular_sections, 0);
        assert_eq!(ts_names(&edited, "doc"), vec!["Новое".to_string()]);
        assert_eq!(ts_synonyms(&edited, "doc"), vec!["Общий синоним".to_string()]);
        let after = ts_desc_of(&ts_wrappers(&edited, "doc")[0]);
        assert_eq!(after.get(1).and_then(|ids| ids.get(2)).unwrap(), &before_guid);
    }

    #[test]
    fn tabular_attribute_is_added() {
        let bundle = bundle_with_tabular_sections(&[TabularDef::new("Строки", "Строки")]);
        let mut section = TabularDef::new("Строки", "Строки");
        section
            .attributes
            .push(AttrDef::new("Сумма", "Сумма", ModelTypeDef::Number {
                precision: 10,
                scale: 2,
            }));
        let model = ts_model(vec![section]);
        let (edited, report) = edit_configuration_text(&bundle, &model).unwrap();
        assert_eq!(report.added_tabular_attributes, 1);
        assert_eq!(report.changed_tabular_attributes, 0);
        assert_eq!(report.changed_tabular_sections, 1);
        assert_eq!(
            ts_attr_names(&edited, "doc"),
            vec![vec!["Сумма".to_string()]]
        );
        assert_eq!(ts_attr_collection_count(&edited, "doc").as_deref(), Some("1"));
        let descs = ts_attr_descs(&edited, "doc");
        assert_eq!(attr_spec(&descs[0][0]), &V8Value::List(vec![
            V8Value::String("N".into()),
            V8Value::Atom("10".into()),
            V8Value::Atom("2".into()),
            V8Value::Atom("0".into()),
        ]));
    }

    #[test]
    fn tabular_attribute_is_removed() {
        let mut section = TabularDef::new("Строки", "Строки");
        section
            .attributes
            .push(AttrDef::new("Первый", "Первый", ModelTypeDef::String));
        section
            .attributes
            .push(AttrDef::new("Второй", "Второй", ModelTypeDef::Bool));
        let bundle = bundle_with_tabular_sections(&[section]);
        assert_eq!(ts_attr_collection_count(&bundle, "doc").as_deref(), Some("2"));

        let mut kept = TabularDef::new("Строки", "Строки");
        kept.attributes
            .push(AttrDef::new("Второй", "Второй", ModelTypeDef::Bool));
        let (edited, report) =
            edit_configuration_text(&bundle, &ts_model(vec![kept])).unwrap();
        assert_eq!(report.removed_tabular_attributes, 1);
        assert_eq!(report.added_tabular_attributes, 0);
        assert_eq!(
            ts_attr_names(&edited, "doc"),
            vec![vec!["Второй".to_string()]]
        );
        assert_eq!(ts_attr_collection_count(&edited, "doc").as_deref(), Some("1"));
    }

    #[test]
    fn tabular_attribute_rename_keeps_the_guid() {
        let mut section = TabularDef::new("Строки", "Строки");
        section.attributes.push(AttrDef::new(
            "Старое",
            "Общий синоним",
            ModelTypeDef::String,
        ));
        let bundle = bundle_with_tabular_sections(&[section]);
        let before = ts_attr_descs(&bundle, "doc").pop().unwrap().pop().unwrap();
        let before_guid = before
            .get(1)
            .and_then(|named| named.get(1))
            .and_then(|ids| ids.get(2))
            .unwrap()
            .clone();

        let mut renamed = TabularDef::new("Строки", "Строки");
        renamed.attributes.push(AttrDef::new(
            "Новое",
            "Общий синоним",
            ModelTypeDef::String,
        ));
        let (edited, report) =
            edit_configuration_text(&bundle, &ts_model(vec![renamed])).unwrap();
        assert_eq!(report.changed_tabular_attributes, 1);
        assert_eq!(report.added_tabular_attributes, 0);
        assert_eq!(report.removed_tabular_attributes, 0);
        assert_eq!(
            ts_attr_names(&edited, "doc"),
            vec![vec!["Новое".to_string()]]
        );
        let after = ts_attr_descs(&edited, "doc").pop().unwrap().pop().unwrap();
        assert_eq!(
            after
                .get(1)
                .and_then(|named| named.get(1))
                .and_then(|ids| ids.get(2))
                .unwrap(),
            &before_guid
        );
    }

    #[test]
    fn tabular_attribute_type_changes() {
        let mut section = TabularDef::new("Строки", "Строки");
        section
            .attributes
            .push(AttrDef::new("Цена", "Цена", ModelTypeDef::String));
        let bundle = bundle_with_tabular_sections(&[section]);

        let mut retyped = TabularDef::new("Строки", "Строки");
        retyped.attributes.push(AttrDef::new(
            "Цена",
            "Цена",
            ModelTypeDef::Number {
                precision: 12,
                scale: 4,
            },
        ));
        let (edited, report) =
            edit_configuration_text(&bundle, &ts_model(vec![retyped])).unwrap();
        assert_eq!(report.changed_tabular_attributes, 1);
        let desc = ts_attr_descs(&edited, "doc").pop().unwrap().pop().unwrap();
        assert_eq!(attr_spec(&desc), &V8Value::List(vec![
            V8Value::String("N".into()),
            V8Value::Atom("12".into()),
            V8Value::Atom("4".into()),
            V8Value::Atom("0".into()),
        ]));
    }

    #[test]
    fn unchanged_tabular_sections_keep_the_bundle_identical() {
        let mut section = TabularDef::new("Строки", "Строки");
        section
            .attributes
            .push(AttrDef::new("Сумма", "Сумма", ModelTypeDef::Number {
                precision: 10,
                scale: 2,
            }));
        section.attributes.push(AttrDef::new(
            "Товар",
            "Товар",
            ModelTypeDef::Ref {
                to: "Товары".to_string(),
            },
        ));
        let bundle = bundle_with_tabular_sections(&[section.clone()]);
        let (edited, report) =
            edit_configuration_text(&bundle, &ts_model(vec![section])).unwrap();
        assert_eq!(edited, bundle);
        assert_eq!(report.changed_tabular_sections, 0);
        assert_eq!(report.added_tabular_attributes, 0);
        assert_eq!(report.removed_tabular_attributes, 0);
        assert_eq!(report.changed_fields, 0);
    }

    #[test]
    fn object_with_multiple_tabular_sections() {
        let mut lines = TabularDef::new("Строки", "Строки");
        lines
            .attributes
            .push(AttrDef::new("Товар", "Товар", ModelTypeDef::String));
        let totals = TabularDef::new("Итоги", "Итоги");
        let bundle = bundle_with_tabular_sections(&[lines.clone(), totals.clone()]);
        assert_eq!(
            ts_names(&bundle, "doc"),
            vec!["Строки".to_string(), "Итоги".to_string()]
        );
        assert_eq!(ts_collection_count(&bundle, "doc").as_deref(), Some("2"));

        // Keep the first section unchanged and drop the second one.
        let (edited, report) =
            edit_configuration_text(&bundle, &ts_model(vec![lines])).unwrap();
        assert_eq!(report.removed_tabular_sections, 1);
        assert_eq!(ts_names(&edited, "doc"), vec!["Строки".to_string()]);
        assert_eq!(ts_attr_names(&edited, "doc"), vec![vec!["Товар".to_string()]]);
    }

    #[test]
    fn tabular_attribute_ref_to_a_missing_object_is_reported() {
        let mut section = TabularDef::new("Строки", "Строки");
        section.attributes.push(AttrDef::new(
            "Ссылка",
            "Ссылка",
            ModelTypeDef::Ref {
                to: "НетВБандле".to_string(),
            },
        ));
        let (edited, report) = edit_configuration_text(
            &sample_bundle(),
            &ts_model(vec![section]),
        )
        .unwrap();
        assert!(report.skipped.iter().any(|s| {
            s.starts_with("tabular section Строки attribute Ссылка")
                && s.contains("cannot be written")
        }), "skipped: {:?}", report.skipped);
        // The section itself is still added, only the attribute is skipped.
        assert_eq!(report.added_tabular_sections, 1);
        assert!(ts_attr_descs(&edited, "doc").pop().unwrap().is_empty());
    }

    // -------------------------------------------------------------------
    // Real infobase (skipped when InfoBaseClone is absent)
    // -------------------------------------------------------------------

    fn real_infobase() -> Option<std::path::PathBuf> {
        let path =
            std::path::PathBuf::from(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        path.exists().then_some(path)
    }

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "config-edit-{}-{}-{}",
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

    fn temp_copy(tag: &str) -> Option<(TempDir, std::path::PathBuf)> {
        let real = real_infobase()?;
        let dir = TempDir::new(tag);
        let source = dir.0.join("source.1CD");
        std::fs::copy(real, &source).unwrap();
        Some((dir, source))
    }

    fn model_from(source: &Path) -> ConfigModel {
        let config = load_configuration(&Cd1File::open(source).unwrap()).unwrap();
        ConfigModel::from_configuration(&config)
    }

    fn fnv_hash(bytes: &[u8]) -> u64 {
        let mut hash = 0xcbf29ce484222325u64;
        for byte in bytes {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash
    }

    #[test]
    fn real_unchanged_model_keeps_the_bundle_identical() {
        let Some((_dir, source)) = temp_copy("same") else {
            return;
        };
        let bundle = crate::core::persist::configuration_text_from_cd1(&source).unwrap();
        let model = model_from(&source);
        let (edited, report) = edit_configuration_text(&bundle, &model).unwrap();
        assert_eq!(edited, bundle);
        assert!(report.changed_files.is_empty());
        assert_eq!(report.changed_fields, 0);
    }

    #[test]
    fn real_configuration_synonym_reloads() {
        let Some((dir, source)) = temp_copy("cfg-syn") else {
            return;
        };
        let mut model = model_from(&source);
        model.synonym = "Новый синоним конфигурации".to_string();
        let target = dir.0.join("target.1CD");
        let report = save_model_to_copy(&source, &target, &model).unwrap();
        assert!(!report.changed_files.is_empty());

        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        assert_eq!(config.synonym, "Новый синоним конфигурации");
    }

    #[test]
    fn real_catalog_synonym_reloads() {
        let Some((dir, source)) = temp_copy("cat-syn") else {
            return;
        };
        let mut model = model_from(&source);
        let catalog = model.catalogs.first_mut().expect("real catalog");
        let catalog_name = catalog.name.clone();
        catalog.synonym = "Товары и услуги".to_string();
        let target = dir.0.join("target.1CD");
        save_model_to_copy(&source, &target, &model).unwrap();

        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        assert_eq!(
            config.object(&catalog_name).unwrap().synonym,
            "Товары и услуги"
        );
    }

    #[test]
    fn real_referenced_document_rename_is_skipped() {
        let Some((dir, source)) = temp_copy("doc-rename") else {
            return;
        };
        let mut model = model_from(&source);
        let document_name = model.documents.first().expect("real document").name.clone();
        model.catalogs[0].attributes.push(AttrDef::new(
            "Заказ",
            "Заказ",
            ModelTypeDef::Ref {
                to: document_name.clone(),
            },
        ));
        model.documents[0].name = format!("{}Новый", document_name);
        let target = dir.0.join("target.1CD");
        let report = save_model_to_copy(&source, &target, &model).unwrap();
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.contains("referenced") && s.contains(&document_name)),
            "skipped: {:?}",
            report.skipped
        );

        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        assert!(config.object(&document_name).is_some());
        assert!(config.object(&format!("{}Новый", document_name)).is_none());
    }

    #[test]
    fn real_save_leaves_the_source_unchanged() {
        let Some((dir, source)) = temp_copy("source-hash") else {
            return;
        };
        let before = fnv_hash(&std::fs::read(&source).unwrap());
        let mut model = model_from(&source);
        model.synonym = "Изменённый синоним".to_string();
        let target = dir.0.join("target.1CD");
        save_model_to_copy(&source, &target, &model).unwrap();
        assert_eq!(fnv_hash(&std::fs::read(&source).unwrap()), before);
        assert!(target.exists());
    }

    #[test]
    fn real_save_refuses_the_source_as_target() {
        let Some((dir, source)) = temp_copy("refuse") else {
            return;
        };
        let model = model_from(&source);
        let before = fnv_hash(&std::fs::read(&source).unwrap());
        let error = save_model_to_copy(&source, &source, &model).unwrap_err();
        assert!(error.to_string().contains("refusing"), "{}", error);

        let alias = dir.0.join(".").join("source.1CD");
        assert!(save_model_to_copy(&source, &alias, &model).is_err());
        assert_eq!(fnv_hash(&std::fs::read(&source).unwrap()), before);
    }

    #[test]
    fn real_added_catalog_attribute_reloads() {
        let Some((dir, source)) = temp_copy("attr-add") else {
            return;
        };
        let mut model = model_from(&source);
        let catalog = model.catalogs.first_mut().expect("real catalog");
        let catalog_name = catalog.name.clone();
        catalog.attributes.push(AttrDef::new(
            "НовыйРеквизит",
            "Новый реквизит",
            ModelTypeDef::String,
        ));
        let target = dir.0.join("target.1CD");
        let report = save_model_to_copy(&source, &target, &model).unwrap();
        assert!(report.added_attributes >= 1, "{:?}", report);

        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        let attr = config
            .object(&catalog_name)
            .unwrap()
            .attribute("НовыйРеквизит")
            .expect("added attribute reloads");
        assert_eq!(attr.synonym, "Новый реквизит");
        assert!(matches!(attr.ty, crate::meta::TypeDef::String { .. }));
    }

    #[test]
    fn real_removed_catalog_attribute_is_gone() {
        let Some((dir, source)) = temp_copy("attr-remove") else {
            return;
        };
        let target1 = dir.0.join("first.1CD");
        let mut model = model_from(&source);
        let catalog = model.catalogs.first_mut().expect("real catalog");
        let catalog_name = catalog.name.clone();
        catalog.attributes.push(AttrDef::new(
            "ВременныйРеквизит",
            "Временный",
            ModelTypeDef::String,
        ));
        save_model_to_copy(&source, &target1, &model).unwrap();

        let mut reloaded = model_from(&target1);
        reloaded
            .remove_attribute(
                &crate::designer::model::ObjectRef::catalog(&catalog_name),
                "ВременныйРеквизит",
            )
            .unwrap();
        let target2 = dir.0.join("second.1CD");
        let report = save_model_to_copy(&target1, &target2, &reloaded).unwrap();
        assert!(report.removed_attributes >= 1, "{:?}", report);

        let config = load_configuration(&Cd1File::open(&target2).unwrap()).unwrap();
        assert!(config
            .object(&catalog_name)
            .unwrap()
            .attribute("ВременныйРеквизит")
            .is_none());
    }

    #[test]
    fn real_attribute_edit_keeps_the_source_and_refuses_it_as_target() {
        let Some((_dir, source)) = temp_copy("attr-source") else {
            return;
        };
        let before = fnv_hash(&std::fs::read(&source).unwrap());
        let mut model = model_from(&source);
        model.catalogs[0].attributes.push(AttrDef::new(
            "ЧисловойРеквизит",
            "Число",
            ModelTypeDef::Number {
                precision: 12,
                scale: 3,
            },
        ));
        assert!(save_model_to_copy(&source, &source, &model).is_err());
        assert_eq!(fnv_hash(&std::fs::read(&source).unwrap()), before);
    }

    #[test]
    fn real_catalog_attribute_type_reloads() {
        let Some((dir, source)) = temp_copy("attr-type") else {
            return;
        };
        let mut model = model_from(&source);
        let catalog = model.catalogs.first_mut().expect("real catalog");
        let catalog_name = catalog.name.clone();
        catalog.attributes.push(AttrDef::new(
            "ЧислоРеквизит",
            "Число",
            ModelTypeDef::Number {
                precision: 12,
                scale: 3,
            },
        ));
        let target = dir.0.join("target.1CD");
        save_model_to_copy(&source, &target, &model).unwrap();

        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        let attr = config
            .object(&catalog_name)
            .unwrap()
            .attribute("ЧислоРеквизит")
            .expect("added attribute reloads");
        assert_eq!(
            attr.ty,
            crate::meta::TypeDef::Number {
                length: 12,
                precision: 3
            }
        );
    }

    #[test]
    fn real_catalog_attribute_ref_reloads() {
        let Some((dir, source)) = temp_copy("attr-ref") else {
            return;
        };
        let mut model = model_from(&source);
        let catalog_name = model.catalogs.first().expect("real catalog").name.clone();
        let document_name = model.documents.first().expect("real document").name.clone();
        model.catalogs[0].attributes.push(AttrDef::new(
            "СсылкаНаДокумент",
            "Документ",
            ModelTypeDef::Ref {
                to: document_name.clone(),
            },
        ));
        let target = dir.0.join("target.1CD");
        save_model_to_copy(&source, &target, &model).unwrap();

        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        let attr = config
            .object(&catalog_name)
            .unwrap()
            .attribute("СсылкаНаДокумент")
            .expect("added attribute reloads");
        assert_eq!(
            attr.ty,
            crate::meta::TypeDef::Ref {
                object: document_name
            }
        );
    }

    #[test]
    fn real_added_tabular_attribute_reloads() {
        let Some((dir, source)) = temp_copy("ts-attr-add") else {
            return;
        };
        let mut model = model_from(&source);
        let (document_name, section_name) = {
            let document = model
                .documents
                .iter_mut()
                .find(|d| !d.tabular_sections.is_empty())
                .expect("real tabular section");
            let section = &mut document.tabular_sections[0];
            section.attributes.push(AttrDef::new(
                "НовыйРеквизитТЧ",
                "Новый реквизит ТЧ",
                ModelTypeDef::String,
            ));
            (document.name.clone(), section.name.clone())
        };
        let target = dir.0.join("target.1CD");
        let report = save_model_to_copy(&source, &target, &model).unwrap();
        assert!(report.added_tabular_attributes >= 1, "{:?}", report);

        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        let attr = config
            .object(&document_name)
            .unwrap()
            .tabular_section(&section_name)
            .expect("section reloads")
            .attribute("НовыйРеквизитТЧ")
            .expect("tabular attribute reloads");
        assert_eq!(attr.synonym, "Новый реквизит ТЧ");
        assert!(matches!(attr.ty, crate::meta::TypeDef::String { .. }));
    }

    #[test]
    fn real_removed_tabular_section_is_gone() {
        let Some((dir, source)) = temp_copy("ts-remove") else {
            return;
        };
        let mut model = model_from(&source);
        let document_index = model
            .documents
            .iter()
            .position(|d| !d.tabular_sections.is_empty())
            .expect("real tabular section");
        let document_name = model.documents[document_index].name.clone();
        let section_name = model.documents[document_index].tabular_sections[0]
            .name
            .clone();
        model.documents[document_index].tabular_sections.clear();

        let target = dir.0.join("target.1CD");
        let report = save_model_to_copy(&source, &target, &model).unwrap();
        assert!(report.removed_tabular_sections >= 1, "{:?}", report);

        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        assert!(config
            .object(&document_name)
            .unwrap()
            .tabular_section(&section_name)
            .is_none());
    }

    #[test]
    fn real_added_tabular_section_reloads() {
        let Some((dir, source)) = temp_copy("ts-add") else {
            return;
        };
        let mut model = model_from(&source);
        let catalog_name = model.catalogs.first().expect("real catalog").name.clone();
        model.catalogs[0]
            .tabular_sections
            .push(TabularDef::new("НоваяТЧ", "Новая ТЧ"));
        let target = dir.0.join("target.1CD");
        let report = save_model_to_copy(&source, &target, &model).unwrap();
        assert!(report.added_tabular_sections >= 1, "{:?}", report);

        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        let section = config
            .object(&catalog_name)
            .unwrap()
            .tabular_section("НоваяТЧ")
            .expect("added tabular section reloads");
        assert_eq!(section.synonym, "Новая ТЧ");
    }

    #[test]
    fn real_tabular_edit_keeps_the_source_and_refuses_it_as_target() {
        let Some((_dir, source)) = temp_copy("ts-source") else {
            return;
        };
        let before = fnv_hash(&std::fs::read(&source).unwrap());
        let mut model = model_from(&source);
        model.catalogs[0]
            .tabular_sections
            .push(TabularDef::new("ВременнаяТЧ", "Временная"));
        assert!(save_model_to_copy(&source, &source, &model).is_err());
        assert_eq!(fnv_hash(&std::fs::read(&source).unwrap()), before);
    }

    // -------------------------------------------------------------------
    // Rewriting the CONFIG of an existing infobase copy in place
    // -------------------------------------------------------------------

    fn load_parts(path: &Path) -> (crate::meta::Configuration, crate::core::Db) {
        crate::core::persist::load_from_cd1(&Cd1File::open(path).unwrap()).unwrap()
    }

    fn assert_same_data(before: &crate::core::Db, after: &crate::core::Db) {
        // The row types do not implement PartialEq; their Debug form is
        // deterministic (ordered maps and vectors).
        assert_eq!(format!("{:?}", before.catalogs), format!("{:?}", after.catalogs));
        assert_eq!(format!("{:?}", before.documents), format!("{:?}", after.documents));
        assert_eq!(format!("{:?}", before.registers), format!("{:?}", after.registers));
        assert_eq!(
            format!("{:?}", before.information_registers),
            format!("{:?}", after.information_registers)
        );
        assert_eq!(
            format!("{:?}", before.posting_rules),
            format!("{:?}", after.posting_rules)
        );
    }

    fn copy_target(dir: &TempDir, source: &Path) -> std::path::PathBuf {
        let target = dir.0.join("target.1CD");
        std::fs::copy(source, &target).unwrap();
        target
    }

    #[test]
    fn real_rewrite_in_place_updates_config_and_keeps_data() {
        let Some((dir, source)) = temp_copy("rewrite-in-place") else {
            return;
        };
        let target = copy_target(&dir, &source);
        let (_, before) = load_parts(&target);

        let mut model = model_from(&target);
        model.synonym = "Синхронный обмен".to_string();
        let report = rewrite_configuration_in_file(&target, &model, &source).unwrap();
        assert!(!report.changed_files.is_empty());
        assert!(report.changed_fields >= 1);

        let (config, after) = load_parts(&target);
        assert_eq!(config.synonym, "Синхронный обмен");
        assert_same_data(&before, &after);
    }

    #[test]
    fn real_rewrite_refuses_the_original_source() {
        let Some((dir, source)) = temp_copy("rewrite-refuse") else {
            return;
        };
        let model = model_from(&source);
        let before = fnv_hash(&std::fs::read(&source).unwrap());
        let error = rewrite_configuration_in_file(&source, &model, &source).unwrap_err();
        assert!(error.to_string().contains("refusing"), "{}", error);

        let alias = dir.0.join(".").join("source.1CD");
        assert!(rewrite_configuration_in_file(&alias, &model, &source).is_err());
        assert_eq!(fnv_hash(&std::fs::read(&source).unwrap()), before);
    }

    #[test]
    fn real_rewrite_of_an_unchanged_model_changes_nothing() {
        let Some((dir, source)) = temp_copy("rewrite-same") else {
            return;
        };
        let target = copy_target(&dir, &source);
        let (config_before, data_before) = load_parts(&target);
        let model = model_from(&target);
        let report = rewrite_configuration_in_file(&target, &model, &source).unwrap();
        assert!(report.changed_files.is_empty());
        assert_eq!(report.changed_fields, 0);

        let (config_after, data_after) = load_parts(&target);
        assert_eq!(config_before, config_after);
        assert_same_data(&data_before, &data_after);
    }

    #[test]
    fn real_rewrite_of_a_catalog_synonym_reloads() {
        let Some((dir, source)) = temp_copy("rewrite-cat-syn") else {
            return;
        };
        let target = copy_target(&dir, &source);
        let mut model = model_from(&target);
        let catalog = model.catalogs.first_mut().expect("real catalog");
        let catalog_name = catalog.name.clone();
        catalog.synonym = "Номенклатура и услуги".to_string();
        let report = rewrite_configuration_in_file(&target, &model, &source).unwrap();
        assert!(!report.changed_files.is_empty());

        let (config, _) = load_parts(&target);
        assert_eq!(
            config.object(&catalog_name).unwrap().synonym,
            "Номенклатура и услуги"
        );
    }

    #[test]
    fn real_rewrite_of_a_missing_target_is_an_error() {
        let Some((dir, source)) = temp_copy("rewrite-missing") else {
            return;
        };
        let model = model_from(&source);
        let missing = dir.0.join("missing.1CD");
        let error = rewrite_configuration_in_file(&missing, &model, &source).unwrap_err();
        assert!(matches!(error, ConfigEditError::Persist(_)), "{:?}", error);
        assert!(!missing.exists());
    }

    #[test]
    fn real_rewrite_is_atomic_on_an_edit_failure() {
        let Some((dir, source)) = temp_copy("rewrite-atomic") else {
            return;
        };
        let target = copy_target(&dir, &source);
        // Corrupt the CONFIG text (still a valid bundle, invalid V8 file).
        let bundle = crate::core::persist::configuration_text_from_cd1(&target).unwrap();
        let broken: Vec<(String, String)> = ConfigBundle::parse(&bundle)
            .unwrap()
            .into_files()
            .into_iter()
            .map(|(name, text)| {
                if name == "root" {
                    (name, "{1,2".to_string())
                } else {
                    (name, text)
                }
            })
            .collect();
        crate::core::persist::save_configuration_to_copy(
            &source,
            &target,
            &ConfigBundle::from_files(broken).serialize(),
        )
        .unwrap();

        let before = fnv_hash(&std::fs::read(&target).unwrap());
        let model = model_from(&source);
        let error = rewrite_configuration_in_file(&target, &model, &source).unwrap_err();
        assert!(matches!(error, ConfigEditError::V8 { .. }), "{:?}", error);
        assert_eq!(fnv_hash(&std::fs::read(&target).unwrap()), before);
    }

    // -------------------------------------------------------------------
    // Adding/removing objects, forms, modules and registers (real copy)
    // -------------------------------------------------------------------

    #[test]
    fn real_added_objects_forms_registers_and_modules_reload() {
        let Some((dir, source)) = temp_copy("full-edit") else {
            return;
        };
        let mut model = model_from(&source);
        let catalog_name = model.catalogs.first().expect("real catalog").name.clone();
        let document_name = model.documents.first().expect("real document").name.clone();

        // Extend an existing object: attribute, form, module.
        let catalog_object = crate::designer::ObjectRef::catalog(&catalog_name);
        model
            .add_attribute(
                &catalog_object,
                AttrDef::new("НовыйРеквизит", "Новый реквизит", ModelTypeDef::String),
            )
            .unwrap();
        let mut form = crate::designer::model::FormDef::new(
            "ФормаНовая",
            "Новая форма",
            crate::designer::model::FormKind::Item,
        );
        form.module = "Процедура ПриОткрытии()\nКонецПроцедуры".to_string();
        model.add_form(&catalog_object, form).unwrap();

        // Add a new catalog with an attribute, a form and a module.
        model.add_catalog("Валюты", "Валюты").unwrap();
        let currency = crate::designer::ObjectRef::catalog("Валюты");
        model
            .add_attribute(
                &currency,
                AttrDef::new("Курс", "Курс", ModelTypeDef::Number {
                    precision: 10,
                    scale: 2,
                }),
            )
            .unwrap();
        model
            .set_module(&currency, "Функция Тест()\nВозврат 1;\nКонецФункции")
            .unwrap();
        let mut new_form = crate::designer::model::FormDef::new(
            "ФормаЭлемента",
            "Форма элемента",
            crate::designer::model::FormKind::Item,
        );
        new_form.module = "Процедура ПриСозданииНаСервере()\nКонецПроцедуры".to_string();
        model.add_form(&currency, new_form).unwrap();

        // Add an accumulation register with a dimension and a resource.
        model
            .add_accumulation_register("ОстаткиВалют", "Остатки валют", AccKind::Balances)
            .unwrap();
        let register = RegisterRef::accumulation("ОстаткиВалют");
        model
            .add_register_dimension(
                &register,
                AttrDef::new("Валюта", "Валюта", ModelTypeDef::Ref {
                    to: "Валюты".to_string(),
                }),
            )
            .unwrap();
        model
            .add_register_resource(
                &register,
                AttrDef::new("Сумма", "Сумма", ModelTypeDef::Number {
                    precision: 12,
                    scale: 2,
                }),
            )
            .unwrap();

        // Add a periodic information register.
        model
            .add_information_register("КурсыВалют", "Курсы валют", true)
            .unwrap();
        let info = RegisterRef::information("КурсыВалют");
        model
            .add_register_dimension(
                &info,
                AttrDef::new("Валюта", "Валюта", ModelTypeDef::Ref {
                    to: "Валюты".to_string(),
                }),
            )
            .unwrap();
        model
            .add_register_resource(
                &info,
                AttrDef::new("Курс", "Курс", ModelTypeDef::Number {
                    precision: 10,
                    scale: 4,
                }),
            )
            .unwrap();

        let target = dir.0.join("edited.1CD");
        let report = save_model_to_copy(&source, &target, &model).unwrap();
        assert!(report.added_objects >= 3, "{:?}", report);

        let target_file = Cd1File::open(&target).unwrap();
        let config = load_configuration(&target_file).unwrap();
        let added = config
            .object("Валюты")
            .expect("added catalog reloads from CONFIG");
        assert_eq!(added.synonym, "Валюты");
        assert!(added.attribute("Курс").is_some(), "attrs: {:?}", added.attributes);
        assert!(
            added.forms.iter().any(|f| f.name == "ФормаЭлемента" && !f.module.is_empty()),
            "form/module missing: {:?}",
            added.forms
        );
        assert!(!added.module.is_empty(), "catalog module missing");
        let base_catalog = config.object(&catalog_name).unwrap();
        assert!(base_catalog.attribute("НовыйРеквизит").is_some());
        assert!(base_catalog
            .forms
            .iter()
            .any(|f| f.name == "ФормаНовая" && !f.module.is_empty()));
        let info = config
            .object("КурсыВалют")
            .expect("information register in CONFIG");
        assert!(info.periodic, "periodic information register reload");
        assert!(config.object("ОстаткиВалют").is_some());
        assert!(config.object(&document_name).is_some());

        // The loader can open the target end-to-end; existing data survives
        // and the new catalog is usable in an enterprise session.
        let (loaded_config, mut db) = crate::core::persist::load_from_cd1(&target_file).unwrap();
        assert!(loaded_config.object("Валюты").is_some());
        assert_eq!(db.catalog_items(&catalog_name).len(), 2);
        assert_eq!(db.documents(&document_name).len(), 2);
        db.create_catalog_item("Валюты", "USD", "Доллар").unwrap();
        let mut session = crate::api::Session::with_db(db);
        session.begin_catalog_item("Валюты", None).unwrap();
        session.item_set_field("Наименование", crate::core::Value::String("Доллар".into())).unwrap();
        session.write_item_and_close().unwrap();
        assert_eq!(session.db.catalog_items("Валюты").len(), 2);
    }

    #[test]
    fn real_removed_object_and_form_disappear_from_config() {
        let Some((dir, source)) = temp_copy("remove-object") else {
            return;
        };
        let mut model = model_from(&source);
        let document_name = model.documents.first().expect("real document").name.clone();
        let catalog_name = model.catalogs.first().expect("real catalog").name.clone();
        model.remove_document(&document_name).unwrap();
        // Remove one of the catalog forms.
        let form_name = model.catalogs[0].forms[0].name.clone();
        model
            .remove_form(&crate::designer::ObjectRef::catalog(&catalog_name), &form_name)
            .unwrap();
        let target = dir.0.join("removed.1CD");
        let report = save_model_to_copy(&source, &target, &model).unwrap();
        assert!(report.removed_objects >= 1, "{:?}", report);
        assert!(report.removed_forms >= 1, "{:?}", report);

        let config = load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        assert!(config.object(&document_name).is_none());
        let catalog = config.object(&catalog_name).unwrap();
        assert!(!catalog.forms.iter().any(|f| f.name == form_name));
        assert!(!report.removed_files.is_empty());
        // The target also opens end-to-end with the loader after removal.
        let (reloaded_config, reloaded_db) =
            crate::core::persist::load_from_cd1(&Cd1File::open(&target).unwrap()).unwrap();
        assert!(reloaded_config.object(&document_name).is_none());
        assert!(reloaded_config.object(&catalog_name).is_some());
        assert!(reloaded_db.catalog_items(&catalog_name).len() >= 1);
    }

    // -------------------------------------------------------------------
    // Synthetic CONFIG edits: forms, modules, removal, preserved objects
    // -------------------------------------------------------------------

    #[test]
    fn synthetic_added_catalog_with_form_and_module_writes_files() {
        use crate::designer::model::{FormDef, FormKind, ObjectRef};
        let mut model = sample_model();
        model.add_catalog("Валюты", "Валюты").unwrap();
        let object = ObjectRef::catalog("Валюты");
        model
            .add_attribute(
                &object,
                AttrDef::new(
                    "Курс",
                    "Курс",
                    ModelTypeDef::Number {
                        precision: 10,
                        scale: 2,
                    },
                ),
            )
            .unwrap();
        let mut form = FormDef::new("ФормаЭлемента", "Форма элемента", FormKind::Item);
        form.module = "Процедура ПриСозданииНаСервере()\nКонецПроцедуры".into();
        model.add_form(&object, form).unwrap();
        model
            .set_module(&object, "Функция Тест()\nВозврат 1;\nКонецФункции")
            .unwrap();

        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert_eq!(report.added_objects, 1, "skipped: {:?}", report.skipped);
        assert_eq!(report.added_forms, 1);
        assert!(report.changed_modules >= 2, "{:?}", report);
        let info = report
            .added_object_info
            .iter()
            .find(|o| o.name == "Валюты")
            .expect("added catalog info");
        assert_eq!(info.kind, "Catalog");
        let parsed = ConfigBundle::parse(&edited).unwrap();
        let object_text = parsed
            .get(&info.descriptor_guid)
            .expect("object metadata file");
        let ast = v8text::parse(object_text).unwrap();
        assert!(object_desc(&ast).is_some());
        assert_eq!(object_type_guid(&ast), Some(info.type_guid.as_str()));
        assert!(object_text.contains("\"Валюты\""));
        assert!(attr_descs(&edited, &info.descriptor_guid).len() == 1);
        // The object module resource is present.
        assert!(parsed
            .get(&format!("{}.0", info.descriptor_guid))
            .unwrap()
            .contains("Функция Тест"));
        // The form metadata file and its module resource are present and the
        // form GUID is referenced from the object file.
        let form_entry = parsed
            .files()
            .iter()
            .find(|(name, text)| {
                !name.contains('.')
                    && text.contains("ФормаЭлемента")
                    && form_metadata_desc(&v8text::parse(text).unwrap()).is_some()
            })
            .expect("form metadata file");
        let form_guid = form_metadata_desc(&v8text::parse(&form_entry.1).unwrap())
            .unwrap()
            .0;
        assert!(object_text.contains(&form_guid));
        assert!(parsed
            .get(&format!("{}.0", form_guid))
            .unwrap()
            .contains("Процедура ПриСозданииНаСервере"));
    }

    #[test]
    fn synthetic_full_removes_extra_objects_and_merged_keeps_them() {
        use crate::designer::model::{FormDef, FormKind, ObjectRef};
        let mut with_catalog = sample_model();
        with_catalog.add_catalog("Валюты", "Валюты").unwrap();
        let object = ObjectRef::catalog("Валюты");
        let mut form = FormDef::new("ФормаЭлемента", "Форма элемента", FormKind::Item);
        form.module = "Процедура ПриОткрытии()\nКонецПроцедуры".into();
        with_catalog.add_form(&object, form).unwrap();
        with_catalog
            .set_module(&object, "Функция Тест()\nВозврат 1;\nКонецФункции")
            .unwrap();
        let (with_extra, _) =
            edit_configuration_text(&sample_bundle(), &with_catalog).unwrap();

        // Full mode: the model (sample_model) does not mention Валюты, so its
        // object file, form file and module resources disappear.
        let (removed, report) = edit_configuration_text(&with_extra, &sample_model()).unwrap();
        assert_eq!(report.removed_objects, 1, "{:?}", report);
        assert!(report.removed_files.len() >= 3, "{:?}", report);
        let parsed = ConfigBundle::parse(&removed).unwrap();
        assert!(!parsed.files().iter().any(|(_, t)| t.contains("Валюты")));
        assert!(!parsed.files().iter().any(|(_, t)| t.contains("Функция Тест")));
        assert!(!parsed
            .files()
            .iter()
            .any(|(_, t)| t.contains("Процедура ПриОткрытии")));

        // Merged mode: base-only objects/forms/modules stay untouched.
        let (kept, merged_report) =
            edit_configuration_text_merged(&with_extra, &sample_model()).unwrap();
        assert_eq!(kept, with_extra);
        assert_eq!(merged_report.removed_objects, 0);
        assert!(merged_report
            .skipped
            .iter()
            .any(|s| s.starts_with("object Валюты") && s.contains("not in model")));
    }

    #[test]
    fn synthetic_removed_form_is_gone_from_object_and_bundle() {
        use crate::designer::model::{FormDef, FormKind, ObjectRef};
        let mut with_form = sample_model();
        let object = ObjectRef::catalog("Товары");
        with_form
            .add_form(&object, FormDef::new("ФормаЭлемента", "Форма элемента", FormKind::Item))
            .unwrap();
        let (bundle_with_form, _) =
            edit_configuration_text(&sample_bundle(), &with_form).unwrap();
        assert!(bundle_with_form.contains("ФормаЭлемента"));

        // The model without the form: full mode removes it.
        let (edited, report) = edit_configuration_text(&bundle_with_form, &sample_model()).unwrap();
        assert_eq!(report.removed_forms, 1, "{:?}", report);
        assert!(!report.removed_files.is_empty());
        assert!(!edited.contains("ФормаЭлемента"));
        let cat = bundle_file(&edited, "cat");
        let ast = v8text::parse(&cat).unwrap();
        assert!(object_desc(&ast).is_some());
    }

    #[test]
    fn synthetic_preserved_enumeration_synonym_edits_and_removes() {
        use crate::designer::model::PreservedObject;
        let enum_file = "{1,{20,00000000-0000-0000-0000-000000000001,\
            {0,{3,{1,0,e0000001},\"Перечисление\",{1,\"ru\",\"Старое\"},\"\",0,0,00000000-0000-0000-0000-000000000000,0}},\
            2,1,{0,0},1,1,1,0,9,1,25,1},0}";
        let bundle = ConfigBundle::from_files(vec![
            ("cfg".to_string(), bundle_file(&sample_bundle(), "cfg")),
            ("cat".to_string(), bundle_file(&sample_bundle(), "cat")),
            ("enum".to_string(), enum_file.to_string()),
        ])
        .serialize();
        let meta = crate::meta::MetadataObject {
            name: "Перечисление".to_string(),
            synonym: "Новое".to_string(),
            kind: crate::meta::ObjectKind::Enumeration,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let mut model = sample_model();
        model
            .preserved_objects
            .push(PreservedObject::from_metadata(&meta).unwrap());
        let (edited, report) = edit_configuration_text(&bundle, &model).unwrap();
        assert_eq!(report.changed_fields, 1, "{:?}", report);
        assert_eq!(report.removed_objects, 0);
        assert!(edited.contains("\"Новое\""));
        assert!(!edited.contains("\"Старое\""));
        assert!(edited.contains("\"Перечисление\""));

        // Full mode without the preserved object removes its file.
        let (removed, report) = edit_configuration_text(&edited, &sample_model()).unwrap();
        assert_eq!(report.removed_objects, 1);
        assert!(!removed.contains("\"Перечисление\""));
    }

    // -------------------------------------------------------------------
    // Form layout write-back (attributes/commands/elements)
    // -------------------------------------------------------------------

    fn form_layout_from_bundle(bundle: &str, form_name: &str) -> (String, form_layout::FormLayout) {
        let parsed = ConfigBundle::parse(bundle).unwrap();
        let form_guid = parsed
            .files()
            .iter()
            .find_map(|(name, text)| {
                if name.contains('.') {
                    return None;
                }
                let ast = v8text::parse(text).ok()?;
                let (guid, found, _) = form_metadata_desc(&ast)?;
                (found == form_name).then_some(guid)
            })
            .unwrap_or_else(|| panic!("form metadata {:?} not found", form_name));
        let resource = format!("{}.0", form_guid);
        let layout_text = parsed
            .get(&resource)
            .unwrap_or_else(|| panic!("form layout resource {} not found", resource));
        let layout = form_layout::parse_form_layout_text(layout_text).unwrap();
        (resource, layout)
    }

    #[test]
    fn synthetic_form_layout_round_trip_writes_attributes_commands_elements() {
        use crate::designer::model::{
            FormAttrDef, FormCommandDef, FormDef, FormElementDef, FormKind, ObjectRef,
        };
        let mut model = sample_model();
        let object = ObjectRef::catalog("Товары");
        let mut form = FormDef::new("ФормаЭлемента", "Форма элемента", FormKind::Item);
        form.attributes.push(FormAttrDef {
            name: "Заголовок".into(),
            title: "Заголовок товара".into(),
            ty_hint: Some("Строка".into()),
            main: true,
        });
        form.attributes.push(FormAttrDef {
            name: "Цена".into(),
            title: "Цена".into(),
            ty_hint: Some("Число(15,2)".into()),
            main: false,
        });
        form.commands.push(FormCommandDef {
            name: "Записать".into(),
            title: "Записать товар".into(),
            action: Some("ЗаписатьОбработка".into()),
        });
        form.commands.push(FormCommandDef::new("Закрыть", "Закрыть"));
        form.elements.push(FormElementDef {
            name: "ПолеЗаголовок".into(),
            kind: "field".into(),
            data_path: Some("Заголовок".into()),
            title: Some("Заголовок".into()),
        });
        let mut group = FormElementDef::new("ГруппаШапка", "group");
        group.title = Some("Шапка".into());
        form.elements.push(group);
        let mut button = FormElementDef::new("КнопкаЗаписать", "button");
        button.title = Some("Записать".into());
        form.elements.push(button);
        let mut table = FormElementDef::new("ТаблицаТовары", "table");
        table.data_path = Some("Товары".into());
        table.title = Some("Товары".into());
        form.elements.push(table);
        model.add_form(&object, form).unwrap();

        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert_eq!(report.added_forms, 1, "skipped: {:?}", report.skipped);
        assert_eq!(report.changed_form_layouts, 1, "skipped: {:?}", report.skipped);
        assert!(report.skipped.is_empty(), "skipped: {:?}", report.skipped);

        let (_resource, layout) = form_layout_from_bundle(&edited, "ФормаЭлемента");
        assert_eq!(layout.attributes.len(), 2);
        let title_attr = layout
            .attributes
            .iter()
            .find(|a| a.name == "Заголовок")
            .expect("title attribute");
        assert_eq!(title_attr.title.as_deref(), Some("Заголовок товара"));
        assert_eq!(title_attr.ty_hint.as_deref(), Some("Строка"));
        assert!(title_attr.main);
        let price_attr = layout.attributes.iter().find(|a| a.name == "Цена").unwrap();
        assert_eq!(price_attr.ty_hint.as_deref(), Some("Число(15,2)"));
        assert!(!price_attr.main);

        assert_eq!(layout.commands.len(), 2);
        let write_cmd = layout
            .commands
            .iter()
            .find(|c| c.name == "Записать")
            .expect("command");
        assert_eq!(write_cmd.title, "Записать товар");
        assert_eq!(write_cmd.action.as_deref(), Some("ЗаписатьОбработка"));
        let close_cmd = layout
            .commands
            .iter()
            .find(|c| c.name == "Закрыть")
            .unwrap();
        assert_eq!(close_cmd.action, None);

        let field = layout
            .elements
            .iter()
            .find(|e| e.name == "ПолеЗаголовок")
            .expect("field element");
        assert_eq!(field.kind, form_layout::FormLayoutElementKind::Field);
        assert_eq!(field.title.as_deref(), Some("Заголовок"));
        assert_eq!(field.data_path.as_deref(), Some("Заголовок"));
        let group = layout
            .elements
            .iter()
            .find(|e| e.name == "ГруппаШапка")
            .expect("group element");
        assert_eq!(group.kind, form_layout::FormLayoutElementKind::Group);
        assert_eq!(group.title.as_deref(), Some("Шапка"));
        let button = layout
            .elements
            .iter()
            .find(|e| e.name == "КнопкаЗаписать")
            .expect("button element");
        assert_eq!(button.kind, form_layout::FormLayoutElementKind::Button);
        assert_eq!(button.title.as_deref(), Some("Записать"));
        let table = layout
            .elements
            .iter()
            .find(|e| e.name == "ТаблицаТовары")
            .expect("table element");
        assert_eq!(table.kind, form_layout::FormLayoutElementKind::Table);
        assert_eq!(table.title.as_deref(), Some("Товары"));
        assert_eq!(table.data_path.as_deref(), Some("Товары"));

        // Unchanged re-edit is byte-identical.
        let (same, same_report) = edit_configuration_text(&edited, &model).unwrap();
        assert_eq!(same, edited);
        assert_eq!(same_report.changed_form_layouts, 0);

        // Editing an existing layout updates it through the same AST writer.
        let mut changed = model.clone();
        changed
            .set_form_attribute_title(&object, "ФормаЭлемента", "Заголовок", "Новый заголовок")
            .unwrap();
        changed
            .set_form_command_action(&object, "ФормаЭлемента", "Закрыть", Some("ЗакрытьОбработка".into()))
            .unwrap();
        changed
            .set_form_element_title(&object, "ФормаЭлемента", "ПолеЗаголовок", Some("Поле".into()))
            .unwrap();
        changed
            .set_form_element_data_path(
                &object,
                "ФормаЭлемента",
                "ПолеЗаголовок",
                Some("Цена".into()),
            )
            .unwrap();
        changed
            .add_form_element(
                &object,
                "ФормаЭлемента",
                FormElementDef {
                    name: "ПолеЦена".into(),
                    kind: "field".into(),
                    data_path: Some("Цена".into()),
                    title: Some("Цена".into()),
                },
            )
            .unwrap();
        let (edited2, report2) = edit_configuration_text(&edited, &changed).unwrap();
        assert_eq!(report2.changed_form_layouts, 1, "skipped: {:?}", report2.skipped);
        assert!(report2.skipped.is_empty(), "skipped: {:?}", report2.skipped);
        let (_resource2, layout2) = form_layout_from_bundle(&edited2, "ФормаЭлемента");
        assert_eq!(
            layout2
                .attributes
                .iter()
                .find(|a| a.name == "Заголовок")
                .unwrap()
                .title
                .as_deref(),
            Some("Новый заголовок")
        );
        assert_eq!(
            layout2
                .commands
                .iter()
                .find(|c| c.name == "Закрыть")
                .unwrap()
                .action
                .as_deref(),
            Some("ЗакрытьОбработка")
        );
        let field2 = layout2
            .elements
            .iter()
            .find(|e| e.name == "ПолеЗаголовок")
            .unwrap();
        assert_eq!(field2.title.as_deref(), Some("Поле"));
        assert_eq!(field2.data_path.as_deref(), Some("Цена"));
        let added = layout2
            .elements
            .iter()
            .find(|e| e.name == "ПолеЦена")
            .expect("added element");
        assert_eq!(added.data_path.as_deref(), Some("Цена"));
        let (same2, same_report2) = edit_configuration_text(&edited2, &changed).unwrap();
        assert_eq!(same2, edited2);
        assert_eq!(same_report2.changed_form_layouts, 0);
    }

    #[test]
    fn synthetic_form_layout_reports_unsupported_element_kind() {
        use crate::designer::model::{FormDef, FormElementDef, FormKind, ObjectRef};
        let mut model = sample_model();
        let object = ObjectRef::catalog("Товары");
        let mut form = FormDef::new("ФормаЭлемента", "Форма элемента", FormKind::Item);
        form.elements
            .push(FormElementDef::new("Необычный", "custom_widget"));
        model.add_form(&object, form).unwrap();
        let (edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert_eq!(report.added_forms, 1);
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.contains("Необычный") && s.contains("unsupported")),
            "skipped: {:?}",
            report.skipped
        );
        let (_, layout) = form_layout_from_bundle(&edited, "ФормаЭлемента");
        assert!(!layout.elements.iter().any(|e| e.name == "Необычный"));
    }
}
