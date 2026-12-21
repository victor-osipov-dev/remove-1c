//! Edits of the CONFIG metadata text from an editable [`ConfigModel`].
//!
//! # What is edited
//!
//! The `#CONFIG-BUNDLE 1` text (see [`crate::core::persist`]) wraps every
//! `CONFIG` metadata file as one `#FILE`/`#DATA` pair. Each file is parsed with
//! [`crate::meta::v8text`], the descriptor the loader reads is located in the
//! AST, fields are changed in place and the file is written back in canonical
//! V8 form. Only these fields are edited in this slice:
//!
//! * configuration synonym;
//! * catalog and document name and synonym;
//! * attributes of matched catalogs and documents (added, removed, renamed,
//!   retyped, made required);
//! * tabular sections of matched catalogs and documents and their attributes
//!   (same operations, plus added/removed sections).
//!
//! Objects are never added or removed: objects that exist only in the model
//! or only in the bundle are reported in [`EditReport::skipped`], as are
//! register objects (not supported yet), forms and modules.
//!
//! # Matching (mirrors [`crate::meta::loader`])
//!
//! * The configuration descriptor is the first named descriptor whose name is
//!   `Конфигурация` (the loader scans every file for exactly that name).
//! * An object descriptor is `{0,{3,{1,0,<guid>},"Name",{...}}}`, found in the
//!   object file header exactly like `object_metadata_info` does.
//! * The descriptor name is list index 2 and the synonym is index 3. A synonym
//!   is `{<count>,"<lang>","<text>"}`; an empty synonym is `{0}` and the loader
//!   then falls back to the name, which is what comparisons use.
//! * Object names are matched exactly first. A model object whose name no
//!   longer occurs in the bundle is matched by synonym, only when exactly one
//!   unclaimed model object has that synonym; an ambiguous match is reported
//!   instead of renaming a guessed object.
//!
//! # Modeled decisions and limitations
//!
//! * The configuration *name* is not written. `meta::loader` identifies the
//!   configuration by the fixed descriptor name `Конфигурация`, so renaming it
//!   would make the configuration (and its synonym) disappear from the loaded
//!   model. The requested name is reported in `skipped`; the synonym is still
//!   applied.
//! * Object renames are applied only when no attribute in the model has a
//!   `Ref` type pointing at the old name. Otherwise the rename is skipped and
//!   reported. A rename also does not rewrite the PARAMS `.si` name mapping or
//!   `DBNames`, which still use the old name; `meta::loader::derive_physical_mapping`
//!   matches objects by name, so physical-table resolution for a renamed object
//!   needs a later PARAMS-update slice. CONFIG-internal references are GUIDs and
//!   stay valid.
//! * Only the first language slot is updated; a new synonym uses `"ru"`.
//! * Edited files are rewritten canonically (no whitespace between tokens).
//! * Attribute edits touch the CONFIG metadata text only: `DBSCHEMA`,
//!   `DBNames`/`PARAMS` and the physical tables are not changed, so a new
//!   attribute has no data column until a later schema slice. The same holds
//!   for tabular sections and their attributes.
//!
//! # Tabular sections
//!
//! A tabular section is a `{11,<4 guids>,{0,<name desc>},0,{0},{0}}` record found
//! by [`crate::meta::loader`]'s `find_ts_desc` anywhere inside an item of a
//! collection. On the real infobase the sections collection is
//! `{21c53e09-8950-4b5e-a6a0-1054f1bbc274,<count>,<item>...}` and each item is
//! `{{2,<section>,9},1,{888744e1-b616-11d4-9436-004095e12fc7,<count>,<attr>...}}`;
//! a tabular attribute is an ordinary `{2,<name desc>,{"Pattern",<type>}}`
//! descriptor nested in that attribute collection, exactly what the loader
//! collects. This editor matches sections by name first and then by a unique
//! synonym, edits the section name/synonym in place, edits its attributes like
//! the plain ones, removes CONFIG-only sections and appends model-only ones.
//! Modeled for a new section:
//!
//! * the four section GUIDs and the name descriptor GUID are fresh
//!   deterministic GUIDs; the `{2,<section>,9}` marker and the `1` item slot are
//!   copied from the observed real layout (the `9` is constant there);
//! * a new attribute uses the short `{<descriptor>,0}` item shape; the real
//!   infobase wraps attributes in a longer `{8,{27,...}}` record that the loader
//!   also reads, so a reload works but the platform-specific wrapper is not
//!   reproduced;
//! * when the file has no section collection one is appended and the
//!   collection count at top index 2 is incremented; the collection GUID is
//!   used for both catalogs and documents (observed on a document).
//!
//! # Attributes
//!
//! The plain attribute collection of a catalog/document file is the top-level
//! collection `{3daea016-69b7-4ed4-9453-127911372fe6,<count>,<item>...}`
//! (observed for both catalogs and documents). Each item is
//! `{{2,<name desc>,{"Pattern",<type>}},...}`; the loader walks `coll[2..]` and
//! collects the nested `{2,...}` records, which is exactly where this editor
//! reads, adds and removes them. The collection count is kept in sync.
//! Tabular-section attributes live in a different collection and are edited by
//! the same code (see above).
//!
//! Attribute matching works like object matching: exact names first, then an
//! unambiguous synonym match (so a rename keeps the descriptor GUID).
//! `required` is a modeled field: the loader does not decode it yet, so it is
//! written as a scalar at descriptor index 3 (`0`/`1`, absent means `0`). When
//! that slot already holds a list (an undecoded 1C property), the required
//! change is reported instead of overwriting it. A new attribute gets a fresh
//! deterministic GUID and an empty `""`-style descriptor tail copied from the
//! shape the loader accepts.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;

use crate::core::DbError;
use crate::designer::model::{AttrDef, ConfigModel, TabularDef, TypeDef as ModelTypeDef};
use crate::meta::v8text::{self, V8TextError, V8Value};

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
    /// when the bundle has no such file: this slice never adds files.
    pub fn set(&mut self, name: &str, text: String) -> bool {
        match self.files.iter_mut().find(|(n, _)| n == name) {
            Some((_, slot)) => {
                *slot = text;
                true
            }
            None => false,
        }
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

/// Outcome of [`edit_configuration_text`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditReport {
    /// Bundle file names whose text changed, in bundle order.
    pub changed_files: Vec<String>,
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

/// A bundle object descriptor resolved to a model object.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ObjectEdit {
    kind: &'static str,
    model_name: String,
    synonym: String,
    attributes: Vec<AttrDef>,
    tabular_sections: Vec<TabularDef>,
}

/// Resolve bundle object descriptors to model objects.
///
/// Exact names are matched first. A renamed model object (its old name is no
/// longer in the model) is then matched by synonym, but only when exactly one
/// unclaimed model object of either kind has that synonym. Anything else stays
/// unresolved and is reported, rather than renaming a guessed object.
fn plan_object_edits(
    model: &ConfigModel,
    objects: &[(usize, String)],
    parsed: &[(String, V8Value)],
) -> Vec<Option<ObjectEdit>> {
    let mut edits: Vec<Option<ObjectEdit>> = vec![None; objects.len()];
    let mut claimed_catalogs: HashSet<String> = HashSet::new();
    let mut claimed_documents: HashSet<String> = HashSet::new();

    for (i, (_, name)) in objects.iter().enumerate() {
        if let Some(catalog) = model.catalog(name) {
            edits[i] = Some(ObjectEdit {
                kind: "catalog",
                model_name: catalog.name.clone(),
                synonym: catalog.synonym.clone(),
                attributes: catalog.attributes.clone(),
                tabular_sections: catalog.tabular_sections.clone(),
            });
            claimed_catalogs.insert(catalog.name.clone());
        } else if let Some(document) = model.document(name) {
            edits[i] = Some(ObjectEdit {
                kind: "document",
                model_name: document.name.clone(),
                synonym: document.synonym.clone(),
                attributes: document.attributes.clone(),
                tabular_sections: document.tabular_sections.clone(),
            });
            claimed_documents.insert(document.name.clone());
        }
    }

    for (i, (file_index, _)) in objects.iter().enumerate() {
        if edits[i].is_some() {
            continue;
        }
        let Some(desc) = object_desc(&parsed[*file_index].1) else {
            continue;
        };
        let synonym = effective_synonym(desc);
        let mut candidates: Vec<ObjectEdit> = Vec::new();
        for catalog in &model.catalogs {
            if !claimed_catalogs.contains(&catalog.name) && catalog.synonym == synonym {
                candidates.push(ObjectEdit {
                    kind: "catalog",
                    model_name: catalog.name.clone(),
                    synonym: catalog.synonym.clone(),
                    attributes: catalog.attributes.clone(),
                    tabular_sections: catalog.tabular_sections.clone(),
                });
            }
        }
        for document in &model.documents {
            if !claimed_documents.contains(&document.name) && document.synonym == synonym {
                candidates.push(ObjectEdit {
                    kind: "document",
                    model_name: document.name.clone(),
                    synonym: document.synonym.clone(),
                    attributes: document.attributes.clone(),
                    tabular_sections: document.tabular_sections.clone(),
                });
            }
        }
        if candidates.len() == 1 {
            let edit = candidates.pop().expect("one candidate");
            if edit.kind == "catalog" {
                claimed_catalogs.insert(edit.model_name.clone());
            } else {
                claimed_documents.insert(edit.model_name.clone());
            }
            edits[i] = Some(edit);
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
fn attr_collection_mut(file: &mut V8Value) -> Option<&mut V8Value> {
    let V8Value::List(top) = file else {
        return None;
    };
    top.iter_mut().skip(3).find(|collection| {
        collection
            .as_list()
            .and_then(|list| list.first())
            .and_then(V8Value::as_atom)
            == Some(ATTR_COLLECTION_GUID)
    })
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
    report: &mut EditReport,
) -> usize {
    let Some(collection) = attr_collection_mut(file) else {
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
        guid_to_name,
        name_to_guid,
        used_guids,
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
/// `tabular section <name> attribute` for a tabular one).
fn edit_attribute_collection(
    collection: &mut V8Value,
    attributes: &[AttrDef],
    label: &str,
    guid_to_name: &HashMap<String, String>,
    name_to_guid: &HashMap<String, String>,
    used_guids: &mut HashSet<String>,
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
    for slot in (0..matched.len()).rev() {
        if matched[slot].is_none() && find_attr_desc(&items[slot + 2]).is_some() {
            items.remove(slot + 2);
            stats.removed += 1;
        }
    }

    // Add model-only attributes.
    for (index, attr) in attributes.iter().enumerate() {
        if claimed[index] {
            continue;
        }
        let Some(desc) = build_attr_desc(attr, name_to_guid, used_guids) else {
            report.skipped.push(format!(
                "{} {}: type {:?} cannot be written (unsupported or unknown reference target)",
                label, attr.name, attr.ty
            ));
            continue;
        };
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

fn build_attr_desc(
    attr: &AttrDef,
    name_to_guid: &HashMap<String, String>,
    used_guids: &mut HashSet<String>,
) -> Option<V8Value> {
    let spec = build_type_spec(&attr.ty, name_to_guid)?;
    let guid = fresh_guid(&format!("attribute:{}:{}", attr.name, attr.synonym), used_guids);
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
    name_to_guid: &HashMap<String, String>,
    used_guids: &mut HashSet<String>,
    report: &mut EditReport,
) -> V8Value {
    let named = V8Value::List(vec![
        V8Value::Atom("3".to_string()),
        V8Value::List(vec![
            V8Value::Atom("1".to_string()),
            V8Value::Atom("0".to_string()),
            V8Value::Atom(fresh_guid(
                &format!("tabular:{}:desc", section.name),
                used_guids,
            )),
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
        V8Value::Atom(fresh_guid(&format!("tabular:{}:a", section.name), used_guids)),
        V8Value::Atom(fresh_guid(&format!("tabular:{}:b", section.name), used_guids)),
        V8Value::Atom(fresh_guid(&format!("tabular:{}:c", section.name), used_guids)),
        V8Value::Atom(fresh_guid(&format!("tabular:{}:d", section.name), used_guids)),
        V8Value::List(vec![V8Value::Atom("0".to_string()), named]),
        V8Value::Atom("0".to_string()),
        V8Value::List(vec![V8Value::Atom("0".to_string())]),
        V8Value::List(vec![V8Value::Atom("0".to_string())]),
    ]);

    let mut attr_items = Vec::new();
    for attr in &section.attributes {
        let Some(desc) = build_attr_desc(attr, name_to_guid, used_guids) else {
            report.skipped.push(format!(
                "tabular section {} attribute {}: type {:?} cannot be written \
                 (unsupported or unknown reference target)",
                section.name, attr.name, attr.ty
            ));
            continue;
        };
        attr_items.push(V8Value::List(vec![desc, V8Value::Atom("0".to_string())]));
    }
    let mut attr_collection = vec![
        V8Value::Atom(TS_ATTR_COLLECTION_GUID.to_string()),
        V8Value::Atom(attr_items.len().to_string()),
    ];
    attr_collection.extend(attr_items);

    V8Value::List(vec![
        V8Value::List(vec![
            V8Value::Atom("2".to_string()),
            node,
            V8Value::Atom("9".to_string()),
        ]),
        V8Value::Atom("1".to_string()),
        V8Value::List(attr_collection),
    ])
}

/// Add, remove and update the tabular sections (and their attributes) of one
/// matched object.
fn edit_object_tabular_sections(
    file: &mut V8Value,
    edit: &ObjectEdit,
    guid_to_name: &HashMap<String, String>,
    name_to_guid: &HashMap<String, String>,
    used_guids: &mut HashSet<String>,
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
                    guid_to_name,
                    name_to_guid,
                    used_guids,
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
        for index in (0..slots.len()).rev() {
            if matched[index].is_none() {
                items.remove(slots[index].0);
                removed += 1;
            }
        }

        // Add model-only sections to the first section collection.
        let mut added = 0;
        if add_remaining {
            for (section_index, section) in edit.tabular_sections.iter().enumerate() {
                if claimed[section_index] {
                    continue;
                }
                items.push(build_ts_wrapper(section, name_to_guid, used_guids, report));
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

/// Edit the CONFIG metadata text `bundle` with the fields of `model`.
///
/// Files whose descriptor fields did not change keep their original text byte
/// for byte, so an unchanged model returns the input bundle unchanged.
pub fn edit_configuration_text(
    bundle: &str,
    model: &ConfigModel,
) -> Result<(String, EditReport), ConfigEditError> {
    let mut bundle = ConfigBundle::parse(bundle).map_err(ConfigEditError::Bundle)?;
    let names: Vec<String> = bundle.files().iter().map(|(n, _)| n.clone()).collect();

    let mut parsed: Vec<(String, V8Value)> = Vec::with_capacity(names.len());
    for file_name in names {
        let text = bundle.get(&file_name).unwrap_or_default().to_string();
        let ast = v8text::parse(&text).map_err(|error| ConfigEditError::V8 {
            file: file_name.clone(),
            error,
        })?;
        parsed.push((file_name, ast));
    }

    // Object descriptors by (file index, descriptor name), then their model
    // counterparts.
    let mut objects: Vec<(usize, String)> = Vec::new();
    for (i, (_, ast)) in parsed.iter().enumerate() {
        if let Some(name) = object_desc(ast).and_then(|d| d.get(2)).and_then(|v| v.as_str()) {
            objects.push((i, name.to_string()));
        }
    }
    let edits = plan_object_edits(model, &objects, &parsed);

    let (mut guid_to_name, mut name_to_guid) = object_guid_maps(&parsed);
    // A renamed object keeps its descriptor GUID; make the new model name
    // resolvable for attribute `Ref` types too.
    for (index, (file_index, _)) in objects.iter().enumerate() {
        if let Some(edit) = &edits[index] {
            if let Some(guid) = object_type_guid(&parsed[*file_index].1) {
                name_to_guid.insert(edit.model_name.clone(), guid.to_string());
                guid_to_name.insert(guid.to_ascii_lowercase(), edit.model_name.clone());
            }
        }
    }
    let mut used_guids = collect_used_guids(&parsed);

    let mut report = EditReport::default();
    let mut config_seen = false;

    for (file_index, (file_name, ast)) in parsed.iter_mut().enumerate() {
        let mut changed = 0usize;

        if !config_seen {
            if let Some(desc) = find_named_desc_mut(ast, &mut |value| {
                named_desc_name(value) == Some("Конфигурация")
            }) {
                config_seen = true;
                changed += edit_config_desc(desc, model, &mut report);
            }
        }

        if let Some(object_index) = objects.iter().position(|(i, _)| *i == file_index) {
            let old_name = objects[object_index].1.clone();
            if let Some(edit) = &edits[object_index] {
                if let Some(desc) = object_desc_mut(ast) {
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
                    ast,
                    edit,
                    &guid_to_name,
                    &name_to_guid,
                    &mut used_guids,
                    &mut report,
                );
                changed += edit_object_tabular_sections(
                    ast,
                    edit,
                    &guid_to_name,
                    &name_to_guid,
                    &mut used_guids,
                    &mut report,
                );
            } else {
                report.skipped.push(format!(
                    "object {}: not in model (removal unsupported)",
                    old_name
                ));
            }
        }

        if changed > 0 {
            bundle.set(file_name, v8text::write(ast));
            report.changed_files.push(file_name.clone());
            report.changed_fields += changed;
        }
    }

    if !config_seen {
        report
            .skipped
            .push("configuration: descriptor not found in bundle".to_string());
    }
    for catalog in &model.catalogs {
        if !edits.iter().flatten().any(|e| e.model_name == catalog.name) {
            report
                .skipped
                .push(format!("catalog {}: not in bundle", catalog.name));
        }
    }
    for document in &model.documents {
        if !edits.iter().flatten().any(|e| e.model_name == document.name) {
            report
                .skipped
                .push(format!("document {}: not in bundle", document.name));
        }
    }
    for register in &model.accumulation_registers {
        report.skipped.push(format!(
            "accumulation register {}: unsupported in this slice",
            register.name
        ));
    }
    for register in &model.information_registers {
        report.skipped.push(format!(
            "information register {}: unsupported in this slice",
            register.name
        ));
    }

    Ok((bundle.serialize(), report))
}

/// Export the CONFIG bundle of `source`, apply [`edit_configuration_text`] with
/// `model` and save the result as `target` (reusing [`crate::core::persist`]).
///
/// `target` must not resolve to `source`; the source file is only read.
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
    let (edited, report) = edit_configuration_text(&bundle, model)?;
    crate::core::persist::save_configuration_to_copy(source, target, &edited)
        .map_err(ConfigEditError::Persist)?;
    Ok(report)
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
    let (edited, report) = edit_configuration_text(&bundle, model)?;

    let target_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("target.1CD");
    let tmp = target.with_file_name(format!(
        ".{}.{}.rewrite.tmp",
        target_name,
        std::process::id()
    ));
    let result = crate::core::persist::save_configuration_to_copy(target, &tmp, &edited)
        .map_err(ConfigEditError::Persist)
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
    use crate::designer::model::{AccKind, AttrDef, ConfigModel, TypeDef as ModelTypeDef};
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
    fn unsupported_model_objects_are_reported() {
        let mut model = sample_model();
        model.add_catalog("НетВБандле", "Нет").unwrap();
        model
            .add_information_register("Курсы", "Курсы", true)
            .unwrap();
        model
            .add_accumulation_register("Остатки", "Остатки", AccKind::Balances)
            .unwrap();
        let (_edited, report) = edit_configuration_text(&sample_bundle(), &model).unwrap();
        assert!(report
            .skipped
            .iter()
            .any(|s| s.starts_with("catalog НетВБандле")));
        assert!(report
            .skipped
            .iter()
            .any(|s| s.starts_with("information register Курсы")));
        assert!(report
            .skipped
            .iter()
            .any(|s| s.starts_with("accumulation register Остатки")));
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
        assert_eq!(edited, bundle);
        assert_eq!(report.added_attributes, 0);
        assert!(report
            .skipped
            .iter()
            .any(|s| s.starts_with("object Товары") && s.contains("not in model")));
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
}
