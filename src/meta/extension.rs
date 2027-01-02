//! Configuration extensions (1C "Расширения конфигурации").
//!
//! An extension adds metadata objects to a configuration and/or modifies
//! objects of it (synonym, module, attributes, tabular sections, forms)
//! without touching the base configuration. [`ExtensionManager::apply`] merges
//! the active extensions over a [`Configuration`] in registration order:
//!
//! * added objects must not clash with existing ones;
//! * changes address existing objects (case-insensitively), later extensions
//!   see the result of earlier ones;
//! * added attributes/sections/forms must not duplicate existing names;
//! * removals only remove what the extension names.
//!
//! Applying to the infobase and the extension file format are later slices.

use super::{Attribute, Configuration, FormMeta, MetadataObject, TabularSection};
use crate::forms::managed::FormExtension;
use std::fmt;

/// Purpose of an extension as declared in 1C.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtensionPurpose {
    /// Adapt the configuration to customer needs.
    Customization,
    /// Add functionality without changing the base.
    Addon,
    /// Fix the configuration.
    Patch,
}

/// Changes one extension makes to a base object.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObjectChange {
    pub object: String,
    pub synonym: Option<String>,
    pub module: Option<String>,
    pub added_attributes: Vec<Attribute>,
    pub removed_attributes: Vec<String>,
    pub added_tabular_sections: Vec<TabularSection>,
    pub removed_tabular_sections: Vec<String>,
    pub added_forms: Vec<FormMeta>,
    pub removed_forms: Vec<String>,
}

impl ObjectChange {
    pub fn new(object: impl Into<String>) -> Self {
        Self {
            object: object.into(),
            ..Default::default()
        }
    }

    pub fn with_synonym(mut self, synonym: impl Into<String>) -> Self {
        self.synonym = Some(synonym.into());
        self
    }

    pub fn with_module(mut self, module: impl Into<String>) -> Self {
        self.module = Some(module.into());
        self
    }

    pub fn add_attribute(mut self, attribute: Attribute) -> Self {
        self.added_attributes.push(attribute);
        self
    }

    pub fn remove_attribute(mut self, name: impl Into<String>) -> Self {
        self.removed_attributes.push(name.into());
        self
    }

    pub fn add_tabular_section(mut self, section: TabularSection) -> Self {
        self.added_tabular_sections.push(section);
        self
    }

    pub fn add_form(mut self, form: FormMeta) -> Self {
        self.added_forms.push(form);
        self
    }
}

/// One configuration extension.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigurationExtension {
    pub name: String,
    pub purpose: ExtensionPurpose,
    /// Name prefix for objects added by the extension (1C convention).
    pub prefix: String,
    pub active: bool,
    /// New metadata objects.
    pub objects: Vec<MetadataObject>,
    /// Changes to objects of the base configuration (or earlier extensions).
    pub object_changes: Vec<ObjectChange>,
    /// Subsystems added by the extension.
    pub subsystems: Vec<String>,
    /// Managed form extensions (changes to form elements/events) shipped with
    /// this configuration extension; transferred to `Db.form_extensions` when
    /// the extension is applied to a live database.
    pub form_extensions: Vec<FormExtension>,
}

impl ConfigurationExtension {
    pub fn new(name: impl Into<String>, purpose: ExtensionPurpose) -> Self {
        Self {
            name: name.into(),
            purpose,
            prefix: String::new(),
            active: true,
            objects: Vec::new(),
            object_changes: Vec::new(),
            subsystems: Vec::new(),
            form_extensions: Vec::new(),
        }
    }

    pub fn with_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = prefix.into();
        self
    }

    pub fn add_object(&mut self, object: MetadataObject) -> &mut Self {
        self.objects.push(object);
        self
    }

    pub fn change_object(&mut self, change: ObjectChange) -> &mut Self {
        self.object_changes.push(change);
        self
    }

    pub fn add_subsystem(&mut self, name: impl Into<String>) -> &mut Self {
        self.subsystems.push(name.into());
        self
    }

    pub fn add_form_extension(&mut self, extension: FormExtension) -> &mut Self {
        self.form_extensions.push(extension);
        self
    }
}

/// Why an extension could not be registered or applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionError {
    EmptyName,
    DuplicateExtension(String),
    /// An added object already exists in the configuration.
    DuplicateObject { extension: String, object: String },
    /// A change refers to an object that does not exist.
    UnknownObject { extension: String, object: String },
    /// An added attribute/section/form already exists.
    DuplicateItem {
        extension: String,
        object: String,
        kind: &'static str,
        name: String,
    },
    /// Malformed extension file payload.
    InvalidFormat(String),
}

impl fmt::Display for ExtensionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExtensionError::EmptyName => f.write_str("extension name must not be empty"),
            ExtensionError::DuplicateExtension(name) => {
                write!(f, "duplicate extension '{}'", name)
            }
            ExtensionError::DuplicateObject { extension, object } => write!(
                f,
                "extension '{}': object '{}' already exists",
                extension, object
            ),
            ExtensionError::UnknownObject { extension, object } => {
                write!(f, "extension '{}': object '{}' not found", extension, object)
            }
            ExtensionError::DuplicateItem {
                extension,
                object,
                kind,
                name,
            } => write!(
                f,
                "extension '{}': {} '{}' already exists in '{}'",
                extension, kind, name, object
            ),
            ExtensionError::InvalidFormat(message) => {
                write!(f, "invalid extension format: {}", message)
            }
        }
    }
}

impl std::error::Error for ExtensionError {}

fn names_eq(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Registered extensions of an infobase.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExtensionManager {
    extensions: Vec<ConfigurationExtension>,
}

impl ExtensionManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an extension; names are unique case-insensitively.
    pub fn add_extension(
        &mut self,
        extension: ConfigurationExtension,
    ) -> Result<(), ExtensionError> {
        if extension.name.trim().is_empty() {
            return Err(ExtensionError::EmptyName);
        }
        if self
            .extensions
            .iter()
            .any(|e| names_eq(&e.name, &extension.name))
        {
            return Err(ExtensionError::DuplicateExtension(extension.name));
        }
        self.extensions.push(extension);
        Ok(())
    }

    pub fn remove_extension(&mut self, name: &str) -> Option<ConfigurationExtension> {
        let index = self
            .extensions
            .iter()
            .position(|e| names_eq(&e.name, name))?;
        Some(self.extensions.remove(index))
    }

    pub fn extension(&self, name: &str) -> Option<&ConfigurationExtension> {
        self.extensions.iter().find(|e| names_eq(&e.name, name))
    }

    pub fn extension_mut(&mut self, name: &str) -> Option<&mut ConfigurationExtension> {
        self.extensions.iter_mut().find(|e| names_eq(&e.name, name))
    }

    pub fn extensions(&self) -> &[ConfigurationExtension] {
        &self.extensions
    }

    pub fn is_empty(&self) -> bool {
        self.extensions.is_empty()
    }

    /// Applies every active extension to `base` in registration order.
    pub fn apply(&self, base: &Configuration) -> Result<Configuration, ExtensionError> {
        let mut result = base.clone();
        for extension in self.extensions.iter().filter(|e| e.active) {
            for object in &extension.objects {
                if result.object(&object.name).is_some() {
                    return Err(ExtensionError::DuplicateObject {
                        extension: extension.name.clone(),
                        object: object.name.clone(),
                    });
                }
                result.objects.push(object.clone());
            }
            for change in &extension.object_changes {
                apply_change(&mut result, extension, change)?;
            }
            for subsystem in &extension.subsystems {
                if !result
                    .subsystems
                    .iter()
                    .any(|s| names_eq(s, subsystem))
                {
                    result.subsystems.push(subsystem.clone());
                }
            }
        }
        Ok(result)
    }

    /// Applies the extensions to a live [`crate::core::Db`]: updates
    /// `db.config`, initialises stores for added catalogs/documents/registers/
    /// constants/enumerations and updates attached document modules. Existing
    /// data is preserved.
    pub fn apply_to_db(&self, db: &mut crate::core::Db) -> Result<(), ExtensionError> {
        let old = db.config.clone();
        let applied = self.apply(&old)?;
        for object in &applied.objects {
            match object.kind {
                crate::meta::ObjectKind::Catalog => {
                    db.catalogs.entry(object.name.clone()).or_default();
                }
                crate::meta::ObjectKind::Document => {
                    db.documents.entry(object.name.clone()).or_default();
                    let previous = old
                        .object(&object.name)
                        .map(|o| o.module.as_str())
                        .unwrap_or("");
                    if previous != object.module {
                        if object.module.trim().is_empty() {
                            db.clear_document_module(&object.name);
                        } else {
                            db.set_document_module(&object.name, &object.module);
                        }
                    }
                }
                crate::meta::ObjectKind::AccumulationRegister => {
                    db.registers.entry(object.name.clone()).or_default();
                }
                crate::meta::ObjectKind::InformationRegister => {
                    db.information_registers
                        .entry(object.name.clone())
                        .or_default();
                }
                crate::meta::ObjectKind::Enumeration => {
                    db.enumerations.entry(object.name.clone()).or_default();
                }
                crate::meta::ObjectKind::Constant => {
                    db.constants
                        .entry(object.name.clone())
                        .or_insert(crate::core::Value::Undefined);
                }
                _ => {}
            }
        }
        for extension in self.extensions.iter().filter(|e| e.active) {
            for form_extension in &extension.form_extensions {
                db.add_form_extension(form_extension.clone());
            }
        }
        db.config = applied;
        Ok(())
    }
}

fn apply_change(
    config: &mut Configuration,
    extension: &ConfigurationExtension,
    change: &ObjectChange,
) -> Result<(), ExtensionError> {
    let Some(target) = config
        .objects
        .iter_mut()
        .find(|o| names_eq(&o.name, &change.object))
    else {
        return Err(ExtensionError::UnknownObject {
            extension: extension.name.clone(),
            object: change.object.clone(),
        });
    };

    if let Some(synonym) = &change.synonym {
        target.synonym = synonym.clone();
    }
    if let Some(module) = &change.module {
        target.module = module.clone();
    }

    for attribute in &change.added_attributes {
        if target.attribute(&attribute.name).is_some() {
            return Err(ExtensionError::DuplicateItem {
                extension: extension.name.clone(),
                object: target.name.clone(),
                kind: "attribute",
                name: attribute.name.clone(),
            });
        }
        target.attributes.push(attribute.clone());
    }
    target
        .attributes
        .retain(|a| !change.removed_attributes.iter().any(|n| names_eq(n, &a.name)));

    for section in &change.added_tabular_sections {
        if target.tabular_section(&section.name).is_some() {
            return Err(ExtensionError::DuplicateItem {
                extension: extension.name.clone(),
                object: target.name.clone(),
                kind: "tabular section",
                name: section.name.clone(),
            });
        }
        target.tabular_sections.push(section.clone());
    }
    target.tabular_sections.retain(|s| {
        !change
            .removed_tabular_sections
            .iter()
            .any(|n| names_eq(n, &s.name))
    });

    for form in &change.added_forms {
        if target.forms.iter().any(|f| names_eq(&f.name, &form.name)) {
            return Err(ExtensionError::DuplicateItem {
                extension: extension.name.clone(),
                object: target.name.clone(),
                kind: "form",
                name: form.name.clone(),
            });
        }
        target.forms.push(form.clone());
    }
    target
        .forms
        .retain(|f| !change.removed_forms.iter().any(|n| names_eq(n, &f.name)));

    Ok(())
}

// ---------------------------------------------------------------------------
// Extension file format (V8 text serialization)
// ---------------------------------------------------------------------------

use super::v8text::{self, V8Value};

fn v8_str(value: &str) -> V8Value {
    V8Value::String(value.to_string())
}

fn v8_atom(value: impl ToString) -> V8Value {
    V8Value::Atom(value.to_string())
}

fn kind_name(kind: &crate::meta::ObjectKind) -> &'static str {
    use crate::meta::ObjectKind;
    match kind {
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
    }
}

fn parse_kind(text: &str) -> Result<crate::meta::ObjectKind, ExtensionError> {
    use crate::meta::ObjectKind;
    Ok(match text {
        "Catalog" => ObjectKind::Catalog,
        "Document" => ObjectKind::Document,
        "DocumentJournal" => ObjectKind::DocumentJournal,
        "BusinessProcess" => ObjectKind::BusinessProcess,
        "Task" => ObjectKind::Task,
        "Enumeration" => ObjectKind::Enumeration,
        "AccumulationRegister" => ObjectKind::AccumulationRegister,
        "InformationRegister" => ObjectKind::InformationRegister,
        "Report" => ObjectKind::Report,
        "DataProcessor" => ObjectKind::DataProcessor,
        "Constant" => ObjectKind::Constant,
        "ChartOfAccounts" => ObjectKind::ChartOfAccounts,
        "ChartOfCharacteristicTypes" => ObjectKind::ChartOfCharacteristicTypes,
        "ChartOfCalculationTypes" => ObjectKind::ChartOfCalculationTypes,
        "AccountingRegister" => ObjectKind::AccountingRegister,
        "CalculationRegister" => ObjectKind::CalculationRegister,
        "ExchangePlan" => ObjectKind::ExchangePlan,
        "FilterCriterion" => ObjectKind::FilterCriterion,
        "Sequence" => ObjectKind::Sequence,
        "ExternalDataSource" => ObjectKind::ExternalDataSource,
        other => {
            return Err(ExtensionError::InvalidFormat(format!(
                "unknown object kind {}",
                other
            )))
        }
    })
}

fn role_name(role: crate::meta::AttributeRole) -> &'static str {
    use crate::meta::AttributeRole;
    match role {
        AttributeRole::Attribute => "Attribute",
        AttributeRole::Dimension => "Dimension",
        AttributeRole::Resource => "Resource",
    }
}

fn parse_role(text: &str) -> Result<crate::meta::AttributeRole, ExtensionError> {
    use crate::meta::AttributeRole;
    Ok(match text {
        "Attribute" => AttributeRole::Attribute,
        "Dimension" => AttributeRole::Dimension,
        "Resource" => AttributeRole::Resource,
        other => {
            return Err(ExtensionError::InvalidFormat(format!(
                "unknown attribute role {}",
                other
            )))
        }
    })
}

fn type_to_v8(ty: &crate::meta::TypeDef) -> V8Value {
    use crate::meta::TypeDef;
    let mut out = Vec::new();
    match ty {
        TypeDef::String { length } => {
            out.push(v8_atom("String"));
            out.push(v8_atom(length));
        }
        TypeDef::Number { length, precision } => {
            out.push(v8_atom("Number"));
            out.push(v8_atom(length));
            out.push(v8_atom(precision));
        }
        TypeDef::Date | TypeDef::DateOnly => out.push(v8_atom("Date")),
        TypeDef::Boolean => out.push(v8_atom("Boolean")),
        TypeDef::Ref { object } => {
            out.push(v8_atom("Ref"));
            out.push(v8_str(object));
        }
        TypeDef::Uuid => out.push(v8_atom("Uuid")),
        TypeDef::Any => out.push(v8_atom("Any")),
    }
    V8Value::List(out)
}

fn type_from_v8(value: &V8Value) -> Result<crate::meta::TypeDef, ExtensionError> {
    use crate::meta::TypeDef;
    let list = as_list(value)?;
    let tag = list
        .first()
        .map(as_text)
        .transpose()?
        .ok_or_else(|| ExtensionError::InvalidFormat("empty type".into()))?;
    Ok(match tag.as_str() {
        "String" => TypeDef::String {
            length: as_usize(list.get(1))? as u32,
        },
        "Number" => TypeDef::Number {
            length: as_usize(list.get(1))? as u32,
            precision: as_usize(list.get(2))? as u32,
        },
        "Date" => TypeDef::Date,
        "Boolean" => TypeDef::Boolean,
        "Ref" => TypeDef::Ref {
            object: as_text(
                list.get(1)
                    .ok_or_else(|| ExtensionError::InvalidFormat("missing ref type".into()))?,
            )?,
        },
        "Any" => TypeDef::Any,
        other => {
            return Err(ExtensionError::InvalidFormat(format!(
                "unknown type {}",
                other
            )))
        }
    })
}

fn attr_to_v8(attr: &Attribute) -> V8Value {
    V8Value::List(vec![
        v8_str(&attr.name),
        v8_str(&attr.synonym),
        type_to_v8(&attr.ty),
        v8_atom(if attr.required { "1" } else { "0" }),
        v8_atom(role_name(attr.role)),
    ])
}

fn attr_from_v8(value: &V8Value) -> Result<Attribute, ExtensionError> {
    let list = as_list(value)?;
    if list.len() < 5 {
        return Err(ExtensionError::InvalidFormat("short attribute".into()));
    }
    Ok(Attribute {
        name: as_text(&list[0])?,
        synonym: as_text(&list[1])?,
        ty: type_from_v8(&list[2])?,
        required: as_text(&list[3])? == "1",
        role: parse_role(&as_text(&list[4])?)?,
    })
}

fn section_to_v8(section: &TabularSection) -> V8Value {
    V8Value::List(vec![
        v8_str(&section.name),
        v8_str(&section.synonym),
        V8Value::List(section.attributes.iter().map(attr_to_v8).collect()),
    ])
}

fn section_from_v8(value: &V8Value) -> Result<TabularSection, ExtensionError> {
    let list = as_list(value)?;
    if list.len() < 3 {
        return Err(ExtensionError::InvalidFormat("short tabular section".into()));
    }
    let attrs = as_list(&list[2])?
        .iter()
        .map(attr_from_v8)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TabularSection {
        name: as_text(&list[0])?,
        synonym: as_text(&list[1])?,
        attributes: attrs,
    })
}

fn form_to_v8(form: &FormMeta) -> V8Value {
    let kind = match form.kind {
        crate::meta::FormKind::List => "List",
        crate::meta::FormKind::Item => "Item",
        crate::meta::FormKind::Choice => "Choice",
    };
    let layout = form
        .layout
        .as_ref()
        .map(layout_to_v8)
        .unwrap_or_else(|| v8_atom(""));
    V8Value::List(vec![
        v8_str(&form.name),
        v8_atom(kind),
        v8_str(&form.module),
        layout,
    ])
}

fn layout_to_v8(layout: &crate::meta::form_layout::FormLayout) -> V8Value {
    let elements = layout
        .elements
        .iter()
        .map(|e| {
            let geometry = match e.geometry {
                Some((x, y, w, h)) => V8Value::List(vec![
                    v8_atom(x),
                    v8_atom(y),
                    v8_atom(w),
                    v8_atom(h),
                ]),
                None => v8_atom(""),
            };
            let parent = match e.parent {
                Some(p) => v8_atom(p),
                None => v8_atom(""),
            };
            V8Value::List(vec![
                v8_atom(e.tag),
                v8_str(&e.name),
                geometry,
                parent,
            ])
        })
        .collect();
    let events = layout
        .events
        .iter()
        .map(|ev| V8Value::List(vec![v8_str(&ev.event), v8_str(&ev.handler_guid)]))
        .collect();
    V8Value::List(vec![
        V8Value::List(elements),
        V8Value::List(events),
        v8_str(&layout.module),
    ])
}

fn layout_from_v8(
    value: &V8Value,
) -> Result<Option<crate::meta::form_layout::FormLayout>, ExtensionError> {
    if matches!(value, V8Value::Atom(text) if text.is_empty()) {
        return Ok(None);
    }
    let list = as_list(value)?;
    if list.len() < 3 {
        return Err(ExtensionError::InvalidFormat("short form layout".into()));
    }
    let mut elements = Vec::new();
    for item in as_list(&list[0])? {
        let fields = as_list(item)?;
        if fields.len() < 4 {
            return Err(ExtensionError::InvalidFormat("short layout element".into()));
        }
        let tag = as_text(&fields[0])?
            .parse::<i64>()
            .map_err(|_| ExtensionError::InvalidFormat("bad layout tag".into()))?;
        let name = as_text(&fields[1])?;
        let geometry = match &fields[2] {
            V8Value::Atom(s) if s.is_empty() => None,
            other => {
                let g = as_list(other)?;
                if g.len() < 4 {
                    return Err(ExtensionError::InvalidFormat("short geometry".into()));
                }
                let num = |v: &V8Value| -> Result<f64, ExtensionError> {
                    as_text(v)?
                        .parse::<f64>()
                        .map_err(|_| ExtensionError::InvalidFormat("bad geometry number".into()))
                };
                Some((num(&g[0])?, num(&g[1])?, num(&g[2])?, num(&g[3])?))
            }
        };
        let parent = match &fields[3] {
            V8Value::Atom(s) if s.is_empty() => None,
            other => Some(
                as_text(other)?
                    .parse::<usize>()
                    .map_err(|_| ExtensionError::InvalidFormat("bad layout parent".into()))?,
            ),
        };
        elements.push(crate::meta::form_layout::FormLayoutElement {
            tag,
            name,
            geometry,
            parent,
            ..Default::default()
        });
    }
    let mut events = Vec::new();
    for item in as_list(&list[1])? {
        let fields = as_list(item)?;
        if fields.len() < 2 {
            return Err(ExtensionError::InvalidFormat("short layout event".into()));
        }
        events.push(crate::meta::form_layout::FormEventBinding {
            event: as_text(&fields[0])?,
            handler_guid: as_text(&fields[1])?,
            ..Default::default()
        });
    }
    Ok(Some(crate::meta::form_layout::FormLayout {
        elements,
        events,
        module: as_text(&list[2])?,
        ..Default::default()
    }))
}

fn form_from_v8(value: &V8Value) -> Result<FormMeta, ExtensionError> {
    let list = as_list(value)?;
    if list.len() < 3 {
        return Err(ExtensionError::InvalidFormat("short form".into()));
    }
    let kind = match as_text(&list[1])?.as_str() {
        "List" => crate::meta::FormKind::List,
        "Item" => crate::meta::FormKind::Item,
        "Choice" => crate::meta::FormKind::Choice,
        other => {
            return Err(ExtensionError::InvalidFormat(format!(
                "unknown form kind {}",
                other
            )))
        }
    };
    let layout = match list.get(3) {
        Some(value) => layout_from_v8(value)?,
        None => None,
    };
    Ok(FormMeta {
        name: as_text(&list[0])?,
        kind,
        module: as_text(&list[2])?,
        layout,
    })
}

pub(crate) fn object_to_v8(object: &MetadataObject) -> V8Value {
    V8Value::List(vec![
        v8_atom(kind_name(&object.kind)),
        v8_str(&object.name),
        v8_str(&object.synonym),
        V8Value::List(object.attributes.iter().map(attr_to_v8).collect()),
        V8Value::List(object.tabular_sections.iter().map(section_to_v8).collect()),
        V8Value::List(object.forms.iter().map(form_to_v8).collect()),
        v8_str(&object.module),
        v8_atom(if object.posting { "1" } else { "0" }),
        v8_atom(object.number_length),
        v8_atom(if object.number_auto { "1" } else { "0" }),
        v8_atom(if object.periodic { "1" } else { "0" }),
    ])
}

pub(crate) fn object_from_v8(value: &V8Value) -> Result<MetadataObject, ExtensionError> {
    let list = as_list(value)?;
    if list.len() < 11 {
        return Err(ExtensionError::InvalidFormat("short object".into()));
    }
    let attributes = as_list(&list[3])?
        .iter()
        .map(attr_from_v8)
        .collect::<Result<Vec<_>, _>>()?;
    let tabular_sections = as_list(&list[4])?
        .iter()
        .map(section_from_v8)
        .collect::<Result<Vec<_>, _>>()?;
    let forms = as_list(&list[5])?
        .iter()
        .map(form_from_v8)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(MetadataObject {
        kind: parse_kind(&as_text(&list[0])?)?,
        name: as_text(&list[1])?,
        synonym: as_text(&list[2])?,
        attributes,
        tabular_sections,
        forms,
        module: as_text(&list[6])?,
        posting: as_text(&list[7])? == "1",
        number_length: as_usize(list.get(8))? as u32,
        number_auto: as_text(&list[9])? == "1",
        periodic: as_text(&list[10])? == "1",
    })
}

fn change_to_v8(change: &ObjectChange) -> V8Value {
    let opt = |value: &Option<String>| v8_str(value.as_deref().unwrap_or(""));
    V8Value::List(vec![
        v8_str(&change.object),
        opt(&change.synonym),
        opt(&change.module),
        V8Value::List(change.added_attributes.iter().map(attr_to_v8).collect()),
        V8Value::List(change.removed_attributes.iter().map(|s| v8_str(s)).collect()),
        V8Value::List(change.added_tabular_sections.iter().map(section_to_v8).collect()),
        V8Value::List(change.removed_tabular_sections.iter().map(|s| v8_str(s)).collect()),
        V8Value::List(change.added_forms.iter().map(form_to_v8).collect()),
        V8Value::List(change.removed_forms.iter().map(|s| v8_str(s)).collect()),
    ])
}

fn change_from_v8(value: &V8Value) -> Result<ObjectChange, ExtensionError> {
    let list = as_list(value)?;
    if list.len() < 9 {
        return Err(ExtensionError::InvalidFormat("short object change".into()));
    }
    let opt = |index: usize| -> Result<Option<String>, ExtensionError> {
        let text = as_text(list.get(index).ok_or_else(|| {
            ExtensionError::InvalidFormat("missing change field".into())
        })?)?;
        Ok(if text.is_empty() { None } else { Some(text) })
    };
    Ok(ObjectChange {
        object: as_text(&list[0])?,
        synonym: opt(1)?,
        module: opt(2)?,
        added_attributes: as_list(&list[3])?
            .iter()
            .map(attr_from_v8)
            .collect::<Result<Vec<_>, _>>()?,
        removed_attributes: as_list(&list[4])?
            .iter()
            .map(as_text)
            .collect::<Result<Vec<_>, _>>()?,
        added_tabular_sections: as_list(&list[5])?
            .iter()
            .map(section_from_v8)
            .collect::<Result<Vec<_>, _>>()?,
        removed_tabular_sections: as_list(&list[6])?
            .iter()
            .map(as_text)
            .collect::<Result<Vec<_>, _>>()?,
        added_forms: as_list(&list[7])?
            .iter()
            .map(form_from_v8)
            .collect::<Result<Vec<_>, _>>()?,
        removed_forms: as_list(&list[8])?
            .iter()
            .map(as_text)
            .collect::<Result<Vec<_>, _>>()?,
    })
}

fn as_list(value: &V8Value) -> Result<&[V8Value], ExtensionError> {
    match value {
        V8Value::List(items) => Ok(items),
        _ => Err(ExtensionError::InvalidFormat("expected a list".into())),
    }
}

fn as_text(value: &V8Value) -> Result<String, ExtensionError> {
    match value {
        V8Value::String(text) | V8Value::Atom(text) => Ok(text.clone()),
        _ => Err(ExtensionError::InvalidFormat("expected a string".into())),
    }
}

fn as_usize(value: Option<&V8Value>) -> Result<usize, ExtensionError> {
    let value = value.ok_or_else(|| ExtensionError::InvalidFormat("missing number".into()))?;
    as_text(value)?
        .parse::<usize>()
        .map_err(|_| ExtensionError::InvalidFormat("invalid number".into()))
}

impl ConfigurationExtension {
    /// Converts the extension to its serializable V8 value tree.
    pub fn to_v8(&self) -> V8Value {
        let purpose = match self.purpose {
            ExtensionPurpose::Customization => "Customization",
            ExtensionPurpose::Addon => "Addon",
            ExtensionPurpose::Patch => "Patch",
        };
        V8Value::List(vec![
            v8_atom("1"),
            v8_str(&self.name),
            v8_atom(purpose),
            v8_str(&self.prefix),
            v8_atom(if self.active { "1" } else { "0" }),
            V8Value::List(self.subsystems.iter().map(|s| v8_str(s)).collect()),
            V8Value::List(self.objects.iter().map(object_to_v8).collect()),
            V8Value::List(self.object_changes.iter().map(change_to_v8).collect()),
            V8Value::List(self.form_extensions.iter().map(|e| e.to_v8()).collect()),
        ])
    }

    /// Parses an extension from a V8 value tree.
    pub fn from_v8(value: &V8Value) -> Result<Self, ExtensionError> {
        let list = as_list(value)?;
        if list.len() < 8 {
            return Err(ExtensionError::InvalidFormat("short extension".into()));
        }
        if as_text(&list[0])? != "1" {
            return Err(ExtensionError::InvalidFormat(
                "unsupported extension format version".into(),
            ));
        }
        let purpose = match as_text(&list[2])?.as_str() {
            "Customization" => ExtensionPurpose::Customization,
            "Addon" => ExtensionPurpose::Addon,
            "Patch" => ExtensionPurpose::Patch,
            other => {
                return Err(ExtensionError::InvalidFormat(format!(
                    "unknown extension purpose {}",
                    other
                )))
            }
        };
        let subsystems = as_list(&list[5])?
            .iter()
            .map(as_text)
            .collect::<Result<Vec<_>, _>>()?;
        let objects = as_list(&list[6])?
            .iter()
            .map(object_from_v8)
            .collect::<Result<Vec<_>, _>>()?;
        let object_changes = as_list(&list[7])?
            .iter()
            .map(change_from_v8)
            .collect::<Result<Vec<_>, _>>()?;
        let form_extensions = match list.get(8) {
            Some(value) => as_list(value)?
                .iter()
                .map(FormExtension::from_v8)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| ExtensionError::InvalidFormat(e.to_string()))?,
            None => Vec::new(),
        };
        Ok(ConfigurationExtension {
            name: as_text(&list[1])?,
            purpose,
            prefix: as_text(&list[3])?,
            active: as_text(&list[4])? == "1",
            subsystems,
            objects,
            object_changes,
            form_extensions,
        })
    }

    /// Serializes the extension to the text file format.
    pub fn to_file_text(&self) -> String {
        v8text::write(&self.to_v8())
    }

    /// Parses an extension from the text file format.
    pub fn from_file_text(text: &str) -> Result<Self, ExtensionError> {
        let value = v8text::parse(text)
            .map_err(|e| ExtensionError::InvalidFormat(e.to_string()))?;
        Self::from_v8(&value)
    }

    /// Saves the extension to `path`.
    pub fn save_to_file(&self, path: impl AsRef<std::path::Path>) -> Result<(), String> {
        std::fs::write(path, self.to_file_text()).map_err(|e| e.to_string())
    }

    /// Loads an extension from `path`.
    pub fn load_from_file(
        path: impl AsRef<std::path::Path>,
    ) -> Result<Self, ExtensionError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ExtensionError::InvalidFormat(e.to_string()))?;
        Self::from_file_text(&text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::demo::demo_configuration;
    use crate::meta::{AttributeRole, FormKind, TypeDef};

    fn attribute(name: &str) -> Attribute {
        Attribute {
            name: name.into(),
            synonym: name.into(),
            ty: TypeDef::String { length: 20 },
            required: false,
            role: AttributeRole::Attribute,
        }
    }

    fn new_catalog(name: &str) -> MetadataObject {
        MetadataObject {
            name: name.into(),
            synonym: name.into(),
            kind: super::super::ObjectKind::Catalog,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        }
    }

    #[test]
    fn adds_objects_subsystems_and_changes() {
        let base = demo_configuration();
        let mut extension =
            ConfigurationExtension::new("МоёРасширение", ExtensionPurpose::Customization)
                .with_prefix("МР_");
        extension.add_object(new_catalog("МР_Валюты"));
        extension.add_subsystem("Сервис");
        extension.change_object(
            ObjectChange::new("номенклатура")
                .with_synonym("Товары и услуги")
                .with_module("Процедура ПриЗаписи(Отказ)\nКонецПроцедуры")
                .add_attribute(attribute("Артикул"))
                .remove_attribute("Цена")
                .add_form(FormMeta {
                    name: "ФормаВыбора".into(),
                    kind: FormKind::Choice, module: String::new(), layout: None,
                }),
        );

        let mut manager = ExtensionManager::new();
        manager.add_extension(extension).unwrap();

        let result = manager.apply(&base).expect("apply extension");
        assert!(result.object("МР_Валюты").is_some());
        assert!(result.subsystems.iter().any(|s| s == "Сервис"));
        let catalog = result.object("Номенклатура").unwrap();
        assert_eq!(catalog.synonym, "Товары и услуги");
        assert!(!catalog.module.is_empty());
        assert!(catalog.attribute("Артикул").is_some());
        assert!(catalog.attribute("Цена").is_none());
        assert!(catalog.forms.iter().any(|f| f.kind == FormKind::Choice));

        // The base configuration is untouched.
        assert!(base.object("МР_Валюты").is_none());
        assert_eq!(base.object("Номенклатура").unwrap().synonym, "Номенклатура");
    }

    #[test]
    fn applies_extension_to_live_db_preserving_data() {
        let base = demo_configuration();
        let doc_name = base
            .objects
            .iter()
            .find(|o| o.kind == super::super::ObjectKind::Document)
            .unwrap()
            .name
            .clone();
        let mut db = crate::core::Db::new(base.clone());
        let _ = db.create_catalog_item("Номенклатура", "001", "Существующий товар");
        db.set_document_module(&doc_name, "Процедура СтарыйМодуль()\nКонецПроцедуры");

        let mut extension = ConfigurationExtension::new("Живое", ExtensionPurpose::Addon)
            .with_prefix("Ж_");
        extension.add_object(new_catalog("Ж_Валюты"));
        extension.add_form_extension(
            crate::forms::managed::FormExtension::new("Ж_Форма", "Номенклатура")
                .with_title("Номенклатура (расш.)"),
        );
        extension.change_object(
            ObjectChange::new(&doc_name).with_module("Процедура НовыйМодуль()\nКонецПроцедуры"),
        );
        let mut manager = ExtensionManager::new();
        manager.add_extension(extension).unwrap();
        manager.apply_to_db(&mut db).expect("apply to db");

        assert!(db.config.object("Ж_Валюты").is_some());
        assert!(db.catalogs.contains_key("Ж_Валюты"));
        assert!(db.documents.contains_key(&doc_name));
        assert_eq!(
            db.document_module(&doc_name),
            Some("Процедура НовыйМодуль()\nКонецПроцедуры")
        );
        let item = db.catalog_item("Номенклатура", "001").expect("existing item kept");
        assert_eq!(item.description, "Существующий товар");
        assert_eq!(db.form_extensions.len(), 1);
        assert_eq!(db.form_extensions[0].form, "Номенклатура");
    }

    #[test]
    fn extension_file_round_trip_preserves_payload() {
        let mut extension =
            ConfigurationExtension::new("ФайлРасширение", ExtensionPurpose::Patch).with_prefix("ФР_");
        extension.active = false;
        let mut obj = new_catalog("ФР_Справочник");
        obj.attributes.push(attribute("Поле"));
        obj.module = "Процедура ПриЗаписи(Отказ)\nКонецПроцедуры".into();
        extension.add_object(obj);
        extension.add_subsystem("Сервис");
        extension.add_form_extension(
            crate::forms::managed::FormExtension::new("РасшФормы", "Номенклатура")
                .with_title("Номенклатура (расш.)"),
        );
        extension.change_object(
            ObjectChange::new("Номенклатура")
                .with_synonym("Номенклатура (изм.)")
                .with_module("Процедура Тест()\nКонецПроцедуры")
                .add_attribute(attribute("Артикул2"))
                .remove_attribute("Цена")
                .add_form(FormMeta {
                    name: "ФормаСписка".into(),
                    kind: FormKind::List,
                    module: "Процедура ПриОткрытии(Отказ)\nКонецПроцедуры".into(),
                    layout: None,
                }),
        );
        let text = extension.to_file_text();
        let parsed = ConfigurationExtension::from_file_text(&text).expect("parse extension");
        assert_eq!(parsed, extension);
        let path = std::env::temp_dir().join(format!(
            "remove1c_extension_{}.ext",
            std::process::id()
        ));
        extension.save_to_file(&path).unwrap();
        let from_file = ConfigurationExtension::load_from_file(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(from_file, extension);
    }

    #[test]
    fn inactive_extensions_are_skipped_and_order_is_kept() {
        let base = demo_configuration();
        let mut first = ConfigurationExtension::new("Первое", ExtensionPurpose::Patch);
        first.change_object(ObjectChange::new("Номенклатура").with_synonym("Из первого"));
        let mut second = ConfigurationExtension::new("Второе", ExtensionPurpose::Patch);
        second.change_object(ObjectChange::new("Номенклатура").with_synonym("Из второго"));

        let mut manager = ExtensionManager::new();
        manager.add_extension(first).unwrap();
        manager.add_extension(second).unwrap();
        assert_eq!(
            manager
                .apply(&base)
                .unwrap()
                .object("Номенклатура")
                .unwrap()
                .synonym,
            "Из второго"
        );

        manager.extension_mut("Второе").unwrap().active = false;
        assert_eq!(
            manager
                .apply(&base)
                .unwrap()
                .object("Номенклатура")
                .unwrap()
                .synonym,
            "Из первого"
        );
    }

    #[test]
    fn errors_on_duplicates_and_unknown_objects() {
        let base = demo_configuration();
        let mut manager = ExtensionManager::new();
        manager
            .add_extension(ConfigurationExtension::new(
                "Расширение",
                ExtensionPurpose::Addon,
            ))
            .unwrap();
        assert_eq!(
            manager.add_extension(ConfigurationExtension::new(
                "расширение",
                ExtensionPurpose::Addon
            )),
            Err(ExtensionError::DuplicateExtension("расширение".into()))
        );
        assert_eq!(
            manager.add_extension(ConfigurationExtension::new("", ExtensionPurpose::Addon)),
            Err(ExtensionError::EmptyName)
        );

        manager
            .extension_mut("Расширение")
            .unwrap()
            .change_object(ObjectChange::new("НетТакого"));
        assert_eq!(
            manager.apply(&base),
            Err(ExtensionError::UnknownObject {
                extension: "Расширение".into(),
                object: "НетТакого".into()
            })
        );

        manager
            .extension_mut("Расширение")
            .unwrap()
            .object_changes
            .clear();
        manager
            .extension_mut("Расширение")
            .unwrap()
            .change_object(ObjectChange::new("Номенклатура").add_attribute(attribute("Цена")));
        assert_eq!(
            manager.apply(&base),
            Err(ExtensionError::DuplicateItem {
                extension: "Расширение".into(),
                object: "Номенклатура".into(),
                kind: "attribute".into(),
                name: "Цена".into()
            })
        );

        manager
            .extension_mut("Расширение")
            .unwrap()
            .objects
            .push(new_catalog("Номенклатура"));
        manager
            .extension_mut("Расширение")
            .unwrap()
            .object_changes
            .clear();
        assert_eq!(
            manager.apply(&base),
            Err(ExtensionError::DuplicateObject {
                extension: "Расширение".into(),
                object: "Номенклатура".into()
            })
        );
    }
}
