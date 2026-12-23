//! Configuration metadata model.
//!
//! This is the logical schema of an infobase configuration: metadata objects
//! (catalogs, documents, registers, reports...), their attributes, tabular
//! sections, forms and modules. `core`, `forms` and `lang` operate on this model;
//! eventually it will be produced by parsing the configuration stored in
//! `CONFIG` of a `1Cv8.1CD` (or a `.cf` file). Until then `demo_configuration()`
//! provides the modeled schema of the demo infobase.

pub mod config_edit;
pub mod config_headers;
pub mod demo;
pub mod form_layout;
pub mod loader;
pub mod mxl;
pub mod v8text;
pub mod forms;
pub mod rights;
pub mod extension;
pub mod external;

use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectKind {
    Catalog,
    Document,
    DocumentJournal,
    BusinessProcess,
    Task,
    Enumeration,
    AccumulationRegister,
    InformationRegister,
    Report,
    DataProcessor,
    Constant,
    ChartOfAccounts,
    ChartOfCharacteristicTypes,
    ChartOfCalculationTypes,
    AccountingRegister,
    CalculationRegister,
    ExchangePlan,
    FilterCriterion,
    Sequence,
    ExternalDataSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeDef {
    String { length: u32 },
    Number { length: u32, precision: u32 },
    Date,
    Boolean,
    Ref { object: String },
    Any,
}

impl TypeDef {
    pub fn default_value(&self) -> crate::core::Value {
        use crate::core::Value;
        match self {
            TypeDef::String { .. } => Value::String(String::new()),
            TypeDef::Number { .. } => Value::Number(0.0),
            TypeDef::Date => Value::Date(String::new()),
            TypeDef::Boolean => Value::Bool(false),
            TypeDef::Ref { .. } => Value::Undefined,
            TypeDef::Any => Value::Undefined,
        }
    }
}

/// Role of a register attribute. `Attribute` means "not specified" and
/// registers with only such attributes are classified by type (non-numeric
/// = dimension, numeric = resource) as a modeled fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeRole {
    Attribute,
    Dimension,
    Resource,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    pub name: String,
    pub synonym: String,
    pub ty: TypeDef,
    pub required: bool,
    pub role: AttributeRole,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TabularSection {
    pub name: String,
    pub synonym: String,
    pub attributes: Vec<Attribute>,
}

impl TabularSection {
    pub fn attribute(&self, name: &str) -> Option<&Attribute> {
        self.attributes.iter().find(|a| a.name == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormKind {
    List,
    Item,
    Choice,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FormMeta {
    pub name: String,
    pub kind: FormKind,
    /// Form module source (BSL) when present, empty otherwise.
    pub module: String,
    /// Parsed layout (elements, event bindings, module) when available.
    pub layout: Option<crate::meta::form_layout::FormLayout>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MetadataObject {
    pub name: String,
    pub synonym: String,
    pub kind: ObjectKind,
    pub attributes: Vec<Attribute>,
    pub tabular_sections: Vec<TabularSection>,
    pub forms: Vec<FormMeta>,
    /// Source text of the object module (1C built-in language). Empty if none.
    pub module: String,
    /// Documents only: posting is allowed.
    pub posting: bool,
    /// Document numbering: length of the numeric part.
    pub number_length: u32,
    pub number_auto: bool,
    /// Information registers only: the register is periodic and exposes the
    /// standard `Период` field.
    pub periodic: bool,
}

impl MetadataObject {
    pub fn attribute(&self, name: &str) -> Option<&Attribute> {
        self.attributes.iter().find(|a| a.name == name)
    }
    pub fn tabular_section(&self, name: &str) -> Option<&TabularSection> {
        self.tabular_sections.iter().find(|t| t.name == name)
    }
    pub fn form(&self, kind: FormKind) -> Option<&FormMeta> {
        self.forms.iter().find(|f| f.kind == kind)
    }
}

/// Reference to another metadata object found inside a subsystem or a
/// command interface (`{"#",type_guid,{1,guid}}`). `kind_code` is the raw
/// metadata class code decoded from the referenced object's file (0 when the
/// target is not a metadata file, e.g. a platform/interface identifier).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataRef {
    pub guid: String,
    pub kind_code: i64,
    pub name: String,
    pub synonym: String,
}

/// A command embedded in an object's metadata (e.g. the catalog command
/// «КомандаОткрытияФормыСчетов» decoded from the object's CONFIG file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaCommand {
    pub name: String,
    pub synonym: String,
}

/// A template (макет) referenced by an object, resolved from its own metadata
/// file (e.g. «ПФ_MXL_ПлатежноеТребование»).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaTemplate {
    pub name: String,
    pub synonym: String,
}

/// A configuration template (макет) with its decoded MXL payload when the
/// corresponding `CONFIG` resource (`<template_guid>.0`) was loaded and
/// parsed. `template` is `None` when the metadata exists but the resource is
/// missing, is not `MOXCEL`, or could not be decoded.
#[derive(Debug, Clone, PartialEq)]
pub struct PrintTemplateDef {
    pub guid: String,
    pub name: String,
    pub synonym: String,
    pub template: Option<mxl::MxlTemplate>,
}

/// A data composition schema (СКД) template decoded from a CONFIG class 2
/// record with header shape `[2, 6, desc]` and its `<guid>.0` resource.
///
/// The resource stores the `<SchemaFile><dataCompositionSchema>…` document and
/// one `<Settings>` document per settings variant (in variant order). Both are
/// preserved as raw XML so the DCS parser in [`crate::query::dcs`] can decode
/// them on demand without coupling the metadata loader to the query engine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DcsTemplateDef {
    pub guid: String,
    pub name: String,
    pub synonym: String,
    /// Raw `<SchemaFile><dataCompositionSchema>…</dataCompositionSchema></SchemaFile>`
    /// XML document; `None` when the resource is missing or unreadable.
    pub schema_xml: Option<String>,
    /// Raw `<Settings>…</Settings>` XML documents, in settings variant order.
    pub settings_xml: Vec<String>,
}

/// A field listed on the object editor's «Поле ввода» page (input-by-string
/// fields such as standard «Наименование»/«Код» or an attribute).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputFieldDef {
    pub name: String,
    pub synonym: String,
}

/// Rights granted to one role on an object (decoded from the role's CONFIG
/// `<role_guid>.0` file; `granted_rights` are right GUIDs with value 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleRights {
    pub role_guid: String,
    pub role_name: String,
    pub granted_rights: Vec<String>,
}

/// A role RLS access-restriction template (`#Имя(...)`) decoded from a role
/// rights CONFIG resource, keeping the declaring role association.
///
/// Distinct roles may declare same-named templates; the declarations are kept
/// here as stored, while [`crate::meta::rights::rls_templates_from_configuration`]
/// applies the W26-4 ambiguity rule (same-named templates with different
/// parameters or bodies are dropped from evaluation, fail-closed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigurationRlsTemplate {
    /// Role metadata GUID (lower-case).
    pub role_guid: String,
    /// Role name as used by the rights model.
    pub role_name: String,
    /// Full signature as stored, including the parameter list.
    pub signature: String,
    /// Template name without the parameter list (`ДляОбъекта`).
    pub name: String,
    /// Declared parameter names (`ПолеОбъекта`).
    pub params: Vec<String>,
    /// Template source text (preprocessor/query script).
    pub body: String,
}

/// Reserved `object_extras` entry holding configuration-level role RLS
/// templates (`ObjectExtras::rls_templates`). Object names in configurations
/// are metadata identifiers, so this key cannot collide with an object.
pub const RLS_TEMPLATES_EXTRAS_KEY: &str = "$rls_templates";

/// Reserved `object_extras` entry holding configuration-level common forms
/// (`ObjectExtras::common_forms`), decoded from CONFIG metadata class 4.
pub const COMMON_FORMS_EXTRAS_KEY: &str = "$common_forms";

/// Object-specific metadata decoded from CONFIG beyond the core
/// [`MetadataObject`] snapshot: commands, templates, functional options,
/// catalog owners/hierarchy/input fields, based-on links, document movements,
/// registrars, document journals and exchange plans.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObjectExtras {
    pub commands: Vec<MetaCommand>,
    pub templates: Vec<MetaTemplate>,
    /// Data composition schema (СКД) templates owned by this object, with
    /// their raw schema/settings XML decoded from the CONFIG resource.
    pub dcs_templates: Vec<DcsTemplateDef>,
    pub functional_options: Vec<MetadataRef>,
    /// Catalog «Владельцы»: owner catalogs decoded from the object file.
    pub owners: Vec<MetadataRef>,
    /// «Ввод на основании»: objects that can be created on the basis of this
    /// one (catalog header field 32, document header field 22).
    pub based_on: Vec<MetadataRef>,
    /// «Поле ввода»: input-by-string fields (catalog field 42, document 29).
    pub input_fields: Vec<InputFieldDef>,
    /// Catalog «Иерархия»: `Some(true/false)` for real catalogs decoded from
    /// the object file; `None` when unknown (demo/modeled objects).
    pub hierarchical: Option<bool>,
    /// Document «Движения»: registers the document can write to (field 24).
    pub registers: Vec<MetadataRef>,
    /// Accumulation register «Регистраторы»: documents whose movement list
    /// includes this register (reverse index of `registers`).
    pub registrars: Vec<MetadataRef>,
    /// Document «Журналы»: document journals whose content includes it.
    pub journals: Vec<MetadataRef>,
    /// «Обмен данными»: exchange plans whose content includes the object.
    pub exchange_plans: Vec<MetadataRef>,
    /// Document «Последовательности»: sequences whose content includes it.
    pub sequences: Vec<MetadataRef>,
    /// «Права»: roles with granted rights on the object.
    pub rights: Vec<RoleRights>,
    /// Row-level restrictions (RLS) decoded from role rights files:
    /// role name -> raw restriction expressions for this object. Template
    /// scripts and session parameters are preserved as stored; evaluation of
    /// unsupported expressions stays fail-closed.
    pub row_restrictions: BTreeMap<String, Vec<String>>,
    /// BSL source of the object manager module (Модуль менеджера / для
    /// констант — модуль менеджера значения), decoded from the CONFIG
    /// resource (`<guid>.2`/`<guid>.3` depending on the object kind, `.0`
    /// for enumerations/constants). Empty when absent.
    pub manager_module: String,
    /// BSL source of the record set module (Модуль набора записей) for
    /// registers, decoded from the `<guid>.1` CONFIG resource. Empty when
    /// absent or not applicable.
    pub record_set_module: String,
    /// Role RLS access-restriction templates decoded from role rights
    /// resources. Only populated on the configuration-level entry
    /// [`RLS_TEMPLATES_EXTRAS_KEY`] and exposed via
    /// [`Configuration::rls_templates`]; per-object extras leave it empty.
    pub rls_templates: Vec<ConfigurationRlsTemplate>,
    /// Common forms (общие формы, CONFIG metadata class 4) with their decoded
    /// module/layout. Only populated on the configuration-level entry
    /// [`COMMON_FORMS_EXTRAS_KEY`] and exposed via
    /// [`Configuration::common_forms`]; per-object extras leave it empty.
    pub common_forms: Vec<CommonFormDef>,
}

/// Subsystem (раздел/подсистема) decoded from CONFIG metadata class 21.
#[derive(Debug, Clone, PartialEq)]
pub struct Subsystem {
    pub guid: String,
    pub name: String,
    pub synonym: String,
    /// Parent subsystem name (`None` for a top-level subsystem).
    pub parent: Option<String>,
    /// Direct child subsystem names in metadata order.
    pub children: Vec<String>,
    /// GUIDs of the direct child subsystems in the same order as `children`.
    /// Names may repeat across the configuration, so traversing the subsystem
    /// tree must follow these GUIDs.
    pub child_guids: Vec<String>,
    /// Subsystem content resolved to metadata names (form layouts and object
    /// references stay in metadata order; unresolvable platform references are
    /// dropped).
    pub content: Vec<MetadataRef>,
    /// Included in the configuration's section panel (decoded from the root
    /// configuration `.a` interface resource when available).
    pub in_panel: bool,
    /// Position in the section panel order (`usize::MAX` when hidden).
    pub panel_order: usize,
}

/// Common module (общий модуль, CONFIG metadata class 12): metadata
/// (name/synonym), its BSL source from the `<guid>.0` CONFIG resource and the
/// context flags decoded from the metadata header.
///
/// The header stores eight trailing fields after the named descriptor. The
/// interpreted mapping (documented as modeled where the format is not
/// officially specified) is:
/// * `[1]` — server, `[7]` — server call (`ВызовСервера`),
/// * `[2]` — external connection,
/// * `[3]` — privileged,
/// * `[4]` — global,
/// * `[5]` — client (managed application),
/// * `[0]` — client ordinary application/full client support (kept out of
///   the basic flags because its exact meaning is not confirmed),
/// * `[6]` — return values reuse mode: `0` none, `1` during the call,
///   `2` during the session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommonModule {
    pub name: String,
    pub synonym: String,
    /// BSL source of the module (empty when the CONFIG resource was not
    /// found or could not be decoded).
    pub module: String,
    /// Module is available in server context (`Сервер`).
    pub server: bool,
    /// Module can be called from the client via server call (`ВызовСервера`).
    pub server_call: bool,
    /// Module is available in external connection context (`ВнешнееСоединение`).
    pub external_connection: bool,
    /// Module executes with privileged mode (`Привилегированный`).
    pub privileged: bool,
    /// Module is available in the global context (`Глобальный`).
    pub global: bool,
    /// Module contains client routines (`Клиент`).
    pub client: bool,
    /// Return values reuse mode: `0` — off, `1` — during the call,
    /// `2` — during the session.
    pub return_values_reuse: u8,
}

/// Common form (общая форма, CONFIG metadata class 4) decoded from the
/// configuration metadata: descriptor (`guid`/`name`/`synonym`), the BSL
/// module/source decoded from the `<guid>.0` resource or embedded layout, and
/// the parsed managed-form layout when the resource is a V8 form stream.
///
/// `kind` is modeled: CONFIG class 4 headers do not carry an explicit
/// list/item/choice kind, so it is inferred from the form name with the same
/// rule as object forms (`ФормаСписка` -> List, `Выбора` -> Choice, else Item).
#[derive(Debug, Clone, PartialEq)]
pub struct CommonFormDef {
    /// Form descriptor GUID (lower-case).
    pub guid: String,
    pub name: String,
    pub synonym: String,
    pub kind: FormKind,
    /// Form module source (BSL) when present, empty otherwise.
    pub module: String,
    /// Parsed layout (elements, attributes, commands, module) when the
    /// `<guid>.0` resource is a decodable V8 form layout.
    pub layout: Option<crate::meta::form_layout::FormLayout>,
}

/// One tabular section mapped to its raw sub-table (`Document56_VT57`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabularTableMapping {
    /// Tabular section name from metadata (e.g. `Товары`).
    pub section: String,
    /// Raw table name in `RawTableStore` (`Document56_VT57`).
    pub table: String,
    /// Row-number field (`LineNo57`).
    pub line_no_field: Option<String>,
    /// Field referencing the owner (`ID` when the sub-table stores it).
    pub parent_field: Option<String>,
    /// Tabular section attribute name -> raw field (`Fld59`).
    pub fields: BTreeMap<String, String>,
}

/// Metadata object -> raw data table/field mapping (from `.dt` params:
/// `*.si` name mappings, `DBNames`, `DBSchema` and CONFIG attribute GUIDs).
/// Filled by the `.dt` loaders (`load_dt_plans`, `load_configuration_from_dt`);
/// empty for modeled/demo and `.cf` configurations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectTableMapping {
    /// Metadata object name (e.g. `Хозрасчетный`).
    pub object: String,
    pub kind: ObjectKind,
    /// Raw table in `RawTableStore` (e.g. `Reference53`, `AccRg30289`).
    pub table: String,
    /// Standard fields present in the schema.
    pub id_field: Option<String>,
    pub code_field: Option<String>,
    pub description_field: Option<String>,
    pub marked_field: Option<String>,
    pub number_field: Option<String>,
    pub date_field: Option<String>,
    pub posted_field: Option<String>,
    pub period_field: Option<String>,
    pub recorder_field: Option<String>,
    pub active_field: Option<String>,
    /// Attribute/dimension/resource name -> raw field (`Fld123` or standard).
    pub fields: BTreeMap<String, String>,
    /// Tabular sections mapped to raw sub-tables.
    pub tabular: Vec<TabularTableMapping>,
    /// Change-log table (`ReferenceChngR...`, `InfoRgChngR...`) when present.
    pub change_table: Option<String>,
}

impl ObjectTableMapping {
    /// Mapping of a tabular section by name (case-insensitive).
    pub fn tabular_section(&self, name: &str) -> Option<&TabularTableMapping> {
        self.tabular
            .iter()
            .find(|t| t.section.eq_ignore_ascii_case(name))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Configuration {
    pub name: String,
    pub synonym: String,
    pub version: String,
    pub objects: Vec<MetadataObject>,
    /// Metadata object -> raw table/field mappings loaded from a `.dt` dump's
    /// params (`DBNames`, `*.si`, `DBSchema`). Empty for demo/modeled and
    /// `.cf` configurations.
    pub object_tables: Vec<ObjectTableMapping>,
    /// Names of the top-level subsystems shown in the section panel, in panel
    /// order. Empty for modeled/demo configurations without subsystem metadata.
    pub subsystems: Vec<String>,
    /// Full subsystem metadata decoded from the configuration.
    pub subsystem_defs: Vec<Subsystem>,
    /// Every CONFIG metadata descriptor indexed by GUID while loading
    /// (objects, common modules, roles, forms, commands, pictures, ...).
    /// Empty for modeled/demo configurations.
    pub metadata_refs: Vec<MetadataRef>,
    /// Object-specific metadata decoded from CONFIG (commands, templates,
    /// functional options) keyed by object name. Empty for modeled/demo
    /// configurations.
    pub object_extras: HashMap<String, ObjectExtras>,
    /// Common modules (class 12) with their BSL sources. Empty for
    /// modeled/demo configurations.
    pub common_modules: Vec<CommonModule>,
    /// Templates (макеты, CONFIG class 2 `Template`) with decoded MXL
    /// payloads where available. Empty for modeled/demo configurations.
    pub templates: Vec<PrintTemplateDef>,
}

/// Case-insensitive string equality without allocating lowercased copies.
pub(crate) fn eq_ignore_case(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let mut left = a.chars().flat_map(char::to_lowercase);
    let mut right = b.chars().flat_map(char::to_lowercase);
    loop {
        match (left.next(), right.next()) {
            (Some(x), Some(y)) if x == y => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

/// Case-insensitive trimmed equality without allocating.
fn eq_trimmed_ignore_case(a: &str, b: &str) -> bool {
    eq_ignore_case(a.trim(), b.trim())
}

impl Configuration {
    pub fn object(&self, name: &str) -> Option<&MetadataObject> {
        self.objects.iter().find(|o| o.name == name)
    }
    /// Object -> raw table/field mapping by metadata object name
    /// (case-insensitive, as in 1C). Object names are not unique across
    /// kinds (e.g. a chart of calculation types and a calculation register
    /// can share a name); use [`Self::object_table_of_kind`] when the kind is
    /// known (e.g. from a 1C query prefix).
    pub fn object_table(&self, name: &str) -> Option<&ObjectTableMapping> {
        self.object_tables
            .iter()
            .find(|m| eq_ignore_case(&m.object, name))
    }
    /// Object -> raw table/field mapping for an exact metadata object kind
    /// and name (case-insensitive name).
    pub fn object_table_of_kind(
        &self,
        name: &str,
        kind: &ObjectKind,
    ) -> Option<&ObjectTableMapping> {
        self.object_tables
            .iter()
            .find(|m| &m.kind == kind && eq_ignore_case(&m.object, name))
    }
    /// Finds a common module by name (case-insensitive, as in 1C).
    pub fn common_module(&self, name: &str) -> Option<&CommonModule> {
        self.common_modules
            .iter()
            .find(|m| eq_ignore_case(&m.name, name))
    }
    /// Common forms (общие формы, CONFIG metadata class 4) decoded from the
    /// configuration, in name order (empty for demo/modeled configurations).
    pub fn common_forms(&self) -> &[CommonFormDef] {
        self.object_extras
            .get(COMMON_FORMS_EXTRAS_KEY)
            .map(|extras| extras.common_forms.as_slice())
            .unwrap_or(&[])
    }
    /// Finds a common form by metadata name (case-insensitive, as in 1C).
    pub fn common_form(&self, name: &str) -> Option<&CommonFormDef> {
        let want = name.trim();
        if want.is_empty() {
            return None;
        }
        self.common_forms()
            .iter()
            .find(|f| eq_ignore_case(&f.name, want))
    }
    /// Replaces the configuration-level common form collection.
    pub fn set_common_forms(&mut self, forms: Vec<CommonFormDef>) {
        if forms.is_empty() {
            if let Some(extras) = self.object_extras.get_mut(COMMON_FORMS_EXTRAS_KEY) {
                extras.common_forms.clear();
                if extras == &ObjectExtras::default() {
                    self.object_extras.remove(COMMON_FORMS_EXTRAS_KEY);
                }
            }
            return;
        }
        let extras = self
            .object_extras
            .entry(COMMON_FORMS_EXTRAS_KEY.to_string())
            .or_default();
        extras.common_forms = forms;
    }
    /// Role RLS access-restriction templates decoded from role rights
    /// resources, preserving the declaring role (empty when none were
    /// decoded). The evaluation-ready list with same-name conflict handling
    /// is [`Self::effective_rls_templates`].
    pub fn rls_templates(&self) -> &[ConfigurationRlsTemplate] {
        self.object_extras
            .get(RLS_TEMPLATES_EXTRAS_KEY)
            .map(|extras| extras.rls_templates.as_slice())
            .unwrap_or(&[])
    }
    /// Replaces the configuration-level decoded role RLS templates.
    pub fn set_rls_templates(&mut self, templates: Vec<ConfigurationRlsTemplate>) {
        if templates.is_empty() {
            if let Some(extras) = self.object_extras.get_mut(RLS_TEMPLATES_EXTRAS_KEY) {
                extras.rls_templates.clear();
                if extras == &ObjectExtras::default() {
                    self.object_extras.remove(RLS_TEMPLATES_EXTRAS_KEY);
                }
            }
            return;
        }
        let extras = self
            .object_extras
            .entry(RLS_TEMPLATES_EXTRAS_KEY.to_string())
            .or_default();
        extras.rls_templates = templates;
    }
    /// Effective RLS templates for evaluation: converts the decoded role
    /// declarations to [`crate::meta::rights::RlsTemplate`] and drops
    /// same-named templates with different parameters/bodies (W26-4 conflict
    /// rule, fail-closed).
    pub fn effective_rls_templates(&self) -> Vec<crate::meta::rights::RlsTemplate> {
        crate::meta::rights::rls_templates_from_configuration(self)
    }
    /// Finds a template (макет) by metadata name (case-insensitive), then by
    /// synonym.
    pub fn template(&self, name: &str) -> Option<&PrintTemplateDef> {
        let want = name.trim();
        if want.is_empty() {
            return None;
        }
        self.templates
            .iter()
            .find(|t| eq_trimmed_ignore_case(&t.name, want))
            .or_else(|| {
                self.templates
                    .iter()
                    .find(|t| eq_trimmed_ignore_case(&t.synonym, want))
            })
    }
    /// Finds a template referenced by a specific object (its `ObjectExtras`
    /// template list decides between duplicate template names across objects),
    /// falling back to a configuration-wide lookup.
    pub fn template_for_object(
        &self,
        object: Option<&str>,
        name: &str,
    ) -> Option<&PrintTemplateDef> {
        let want = name.trim();
        if let Some(object) = object {
            if let Some(extras) = self.object_extras_for(object) {
                if let Some(meta) = extras.templates.iter().find(|t| {
                    eq_trimmed_ignore_case(&t.name, want)
                        || eq_trimmed_ignore_case(&t.synonym, want)
                }) {
                    if let Some(found) = self.template(&meta.name) {
                        return Some(found);
                    }
                }
            }
        }
        self.template(name)
    }
    /// Object extras by metadata object name (exact key, then case-insensitive
    /// fallback).
    pub fn object_extras_for(&self, name: &str) -> Option<&ObjectExtras> {
        self.object_extras.get(name).or_else(|| {
            self.object_extras
                .iter()
                .find(|(k, _)| eq_ignore_case(k, name))
                .map(|(_, v)| v)
        })
    }
    /// Data composition schema (СКД) templates owned by an object, in the
    /// order they are referenced by the object metadata file.
    pub fn data_composition_templates(&self, object: &str) -> &[DcsTemplateDef] {
        self.object_extras_for(object)
            .map(|e| e.dcs_templates.as_slice())
            .unwrap_or(&[])
    }
    /// First data composition schema template owned by an object.
    pub fn data_composition_template(&self, object: &str) -> Option<&DcsTemplateDef> {
        self.data_composition_templates(object).first()
    }
    /// Data composition schema template of an object by template name or
    /// synonym (case-insensitive).
    pub fn data_composition_template_named(
        &self,
        object: &str,
        name: &str,
    ) -> Option<&DcsTemplateDef> {
        let want = name.trim();
        if want.is_empty() {
            return None;
        }
        self.data_composition_templates(object).iter().find(|t| {
            eq_trimmed_ignore_case(&t.name, want) || eq_trimmed_ignore_case(&t.synonym, want)
        })
    }
    /// Every data composition schema template attached to some object.
    pub fn all_data_composition_templates(&self) -> impl Iterator<Item = &DcsTemplateDef> {
        self.object_extras
            .values()
            .flat_map(|e| e.dcs_templates.iter())
    }
    /// BSL source of the object's manager module (empty when absent).
    pub fn manager_module(&self, name: &str) -> &str {
        self.object_extras_for(name)
            .map(|e| e.manager_module.as_str())
            .unwrap_or("")
    }
    /// BSL source of the register's record set module (empty when absent).
    pub fn record_set_module(&self, name: &str) -> &str {
        self.object_extras_for(name)
            .map(|e| e.record_set_module.as_str())
            .unwrap_or("")
    }
    pub fn objects_of_kind<'a>(
        &'a self,
        kind: &'a ObjectKind,
    ) -> impl Iterator<Item = &'a MetadataObject> + 'a {
        self.objects.iter().filter(move |o| &o.kind == kind)
    }
    pub fn names_by_kind(&self, kind: ObjectKind) -> HashMap<String, usize> {
        self.objects
            .iter()
            .filter(|o| o.kind == kind)
            .enumerate()
            .map(|(i, o)| (o.name.clone(), i))
            .collect()
    }

    /// Releases duplicated module storage inside loaded forms: when a
    /// [`FormMeta::module`] (or [`CommonFormDef::module`]) is byte-identical
    /// to its parsed layout's `module`, the layout copy is cleared. Form
    /// consumers prefer `FormMeta::module` and fall back to `layout.module`,
    /// so behavior is unchanged while the second heap allocation is freed.
    ///
    /// Returns the number of bytes released from the freed module buffers.
    pub fn deduplicate_module_storage(&mut self) -> usize {
        let mut freed = 0usize;
        for object in &mut self.objects {
            for form in &mut object.forms {
                if !form.module.is_empty() {
                    if let Some(layout) = &mut form.layout {
                        if layout.module == form.module {
                            freed += layout.module.capacity();
                            layout.module = String::new();
                        }
                    }
                }
            }
        }
        if let Some(extras) = self.object_extras.get_mut(COMMON_FORMS_EXTRAS_KEY) {
            for form in &mut extras.common_forms {
                if !form.module.is_empty() {
                    if let Some(layout) = &mut form.layout {
                        if layout.module == form.module {
                            freed += layout.module.capacity();
                            layout.module = String::new();
                        }
                    }
                }
            }
        }
        freed
    }

    /// Shrinks capacity of loaded metadata collections to their lengths.
    /// Intended to be called once after a configuration has been built to
    /// release temporary over-allocation from parsing/building.
    pub fn shrink_storage(&mut self) {
        fn shrink_attr(attr: &mut Attribute) {
            attr.name.shrink_to_fit();
            attr.synonym.shrink_to_fit();
            if let TypeDef::Ref { object } = &mut attr.ty {
                object.shrink_to_fit();
            }
        }
        fn shrink_form_layout(layout: &mut crate::meta::form_layout::FormLayout) {
            if let Some(title) = &mut layout.title {
                title.shrink_to_fit();
            }
            layout.module.shrink_to_fit();
            layout.attributes.shrink_to_fit();
            layout.commands.shrink_to_fit();
            layout.parameters.shrink_to_fit();
            layout.elements.shrink_to_fit();
            layout.events.shrink_to_fit();
            layout.conditional_appearance.shrink_to_fit();
        }
        self.name.shrink_to_fit();
        self.synonym.shrink_to_fit();
        self.version.shrink_to_fit();
        self.objects.shrink_to_fit();
        for object in &mut self.objects {
            object.name.shrink_to_fit();
            object.synonym.shrink_to_fit();
            object.module.shrink_to_fit();
            object.attributes.shrink_to_fit();
            for attr in &mut object.attributes {
                shrink_attr(attr);
            }
            object.tabular_sections.shrink_to_fit();
            for tab in &mut object.tabular_sections {
                tab.name.shrink_to_fit();
                tab.synonym.shrink_to_fit();
                tab.attributes.shrink_to_fit();
                for attr in &mut tab.attributes {
                    shrink_attr(attr);
                }
            }
            object.forms.shrink_to_fit();
            for form in &mut object.forms {
                form.name.shrink_to_fit();
                form.module.shrink_to_fit();
                if let Some(layout) = &mut form.layout {
                    shrink_form_layout(layout);
                }
            }
        }
        self.object_tables.shrink_to_fit();
        self.subsystems.shrink_to_fit();
        self.subsystem_defs.shrink_to_fit();
        self.metadata_refs.shrink_to_fit();
        self.common_modules.shrink_to_fit();
        for module in &mut self.common_modules {
            module.name.shrink_to_fit();
            module.synonym.shrink_to_fit();
            module.module.shrink_to_fit();
        }
        self.templates.shrink_to_fit();
        self.object_extras.shrink_to_fit();
        for extras in self.object_extras.values_mut() {
            extras.commands.shrink_to_fit();
            extras.templates.shrink_to_fit();
            extras.dcs_templates.shrink_to_fit();
            extras.rls_templates.shrink_to_fit();
            extras.common_forms.shrink_to_fit();
            extras.manager_module.shrink_to_fit();
            extras.record_set_module.shrink_to_fit();
            for form in &mut extras.common_forms {
                form.module.shrink_to_fit();
                if let Some(layout) = &mut form.layout {
                    shrink_form_layout(layout);
                }
            }
        }
    }

    /// Deduplicates module storage and shrinks collections in one pass.
    pub fn compact_storage(&mut self) -> usize {
        let freed = self.deduplicate_module_storage();
        self.shrink_storage();
        freed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_object(name: &str) -> MetadataObject {
        MetadataObject {
            name: name.to_string(),
            synonym: name.to_string(),
            kind: ObjectKind::Catalog,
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
    fn deduplicates_identical_form_and_layout_module_storage() {
        use crate::meta::form_layout::FormLayout;
        let mut object = sample_object("Товары");
        object.forms.push(FormMeta {
            name: "ФормаЭлемента".to_string(),
            kind: FormKind::Item,
            module: "Процедура ПриСозданииНаСервере()\nКонецПроцедуры".to_string(),
            layout: Some(FormLayout {
                module: "Процедура ПриСозданииНаСервере()\nКонецПроцедуры".to_string(),
                ..FormLayout::default()
            }),
        });
        object.forms.push(FormMeta {
            name: "ФормаРазная".to_string(),
            kind: FormKind::Item,
            module: "Процедура А()\nКонецПроцедуры".to_string(),
            layout: Some(FormLayout {
                module: "Процедура Б()\nКонецПроцедуры".to_string(),
                ..FormLayout::default()
            }),
        });
        let mut config = Configuration {
            name: "Тест".to_string(),
            synonym: "Тест".to_string(),
            version: "1.0".to_string(),
            objects: vec![object],
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: HashMap::new(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let freed = config.deduplicate_module_storage();
        assert!(freed > 0);
        let forms = &config.objects[0].forms;
        assert_eq!(
            forms[0].module,
            "Процедура ПриСозданииНаСервере()\nКонецПроцедуры"
        );
        assert!(forms[0].layout.as_ref().unwrap().module.is_empty());
        // Different module texts are both preserved.
        assert!(!forms[1].module.is_empty());
        assert!(!forms[1].layout.as_ref().unwrap().module.is_empty());
        assert_eq!(config.deduplicate_module_storage(), 0);
        config.compact_storage();
    }

    #[test]
    fn case_insensitive_lookups_work_for_cyrillic() {
        assert!(eq_ignore_case("Товары", "ТОВАРЫ"));
        assert!(eq_ignore_case("Catalog", "catalog"));
        assert!(!eq_ignore_case("Товары", "Товар"));
        assert!(eq_trimmed_ignore_case("  Склад ", "склад"));
    }
}
