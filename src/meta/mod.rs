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
pub use loader::CompiledModule;
pub mod mxl;
pub mod v8text;
pub mod forms;
pub mod rights;
pub mod extension;
pub mod external;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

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
    /// Date with date-only composition (`DateFractions = Date`): assigning a
    /// date/time value truncates the time part to `00:00:00`, matching the
    /// platform's typed attribute assignment.
    DateOnly,
    Boolean,
    Ref { object: String },
    Uuid,
    Any,
}

impl TypeDef {
    /// Coerces a raw persisted value (for example a constant loaded from the
    /// `DT`/`1CD` scalar table where it is stored as text `"1"`/`"0"`) to the
    /// declared metadata type.
    pub fn coerce_value(&self, value: crate::core::Value) -> crate::core::Value {
        use crate::core::Value;
        match self {
            TypeDef::Boolean => match value {
                Value::Bool(_) => value,
                Value::Number(n) => Value::Bool(n != 0.0),
                Value::String(s) => {
                    let t = s.trim();
                    match t.to_ascii_lowercase().as_str() {
                        "1" | "true" | "t" | "да" | "истина" => Value::Bool(true),
                        "0" | "false" | "f" | "нет" | "ложь" | "" => Value::Bool(false),
                        _ => Value::Bool(!t.is_empty()),
                    }
                }
                other => other,
            },
            TypeDef::Number { .. } => match value {
                Value::Number(_) => value,
                Value::String(s) => {
                    let t = s.trim().replace(',', ".");
                    match t.parse::<f64>() {
                        Ok(n) => Value::Number(n),
                        Err(_) if t.is_empty() => Value::Number(0.0),
                        Err(_) => Value::String(s),
                    }
                }
                Value::Bool(b) => Value::Number(if b { 1.0 } else { 0.0 }),
                other => other,
            },
            TypeDef::String { .. } => match value {
                Value::String(_) => value,
                Value::Number(_) | Value::Bool(_) | Value::Date(_) => {
                    Value::String(value.to_1c_string())
                }
                other => other,
            },
            TypeDef::Date | TypeDef::DateOnly => {
                let coerced = match value {
                    Value::Date(_) => value,
                    Value::String(s) => Value::Date(s),
                    Value::Number(ticks) => Value::Date(
                        crate::storage::dt::ticks_to_date(ticks as i64),
                    ),
                    other => other,
                };
                if matches!(self, TypeDef::DateOnly) {
                    crate::core::value::truncate_date_to_day(coerced)
                } else {
                    coerced
                }
            }
            TypeDef::Uuid => match value {
                Value::String(text) => {
                    let uuid = if text.trim().is_empty() {
                        "00000000-0000-0000-0000-000000000000".to_string()
                    } else {
                        text
                    };
                    let mut s = std::collections::BTreeMap::new();
                    s.insert(
                        "\u{1}1c_kind".to_string(),
                        Value::String("УникальныйИдентификатор".into()),
                    );
                    s.insert("Строка".to_string(), Value::String(uuid));
                    Value::Structure(s)
                }
                other => other,
            },
            TypeDef::Ref { .. } | TypeDef::Any => value,
        }
    }
    pub fn default_value(&self) -> crate::core::Value {
        use crate::core::Value;
        match self {
            TypeDef::String { .. } => Value::String(String::new()),
            TypeDef::Number { .. } => Value::Number(0.0),
            TypeDef::Date | TypeDef::DateOnly => Value::Date(String::new()),
            TypeDef::Boolean => Value::Bool(false),
            TypeDef::Uuid => {
                let mut s = std::collections::BTreeMap::new();
                s.insert(
                    "\u{1}1c_kind".to_string(),
                    Value::String("УникальныйИдентификатор".into()),
                );
                s.insert(
                    "Строка".to_string(),
                    Value::String("00000000-0000-0000-0000-000000000000".into()),
                );
                Value::Structure(s)
            }
            TypeDef::Ref { .. } => Value::Undefined,
            TypeDef::Any => Value::Undefined,
        }
    }
}

/// Decoded value type of a managed form attribute/parameter.
///
/// Layout type patterns use `#<guid>` for platform and metadata reference
/// types. `TypeDef` (the schema type stored in persisted metadata) cannot
/// express form-only platform types or type unions, so form layouts decode
/// into this richer enum first. `to_type_def` gives the lossy schema view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormType {
    Any,
    String { length: u32 },
    Number { length: u32, precision: u32 },
    Date,
    Boolean,
    Uuid,
    ValueTable,
    ValueList,
    ValueTree,
    SpreadsheetDocument,
    DynamicList,
    Structure,
    FixedStructure,
    Array,
    FixedArray,
    Map,
    FixedMap,
    Color,
    Font,
    TypeDescription,
    FormattedString,
    FormattedDocument,
    TextDocument,
    StandardPeriod,
    /// Data-composition settings composer (`КомпоновщикНастроекКомпоновкиДанных`).
    SettingsComposer,
    /// Generic catalog reference (`СправочникСсылка` without an object).
    CatalogRef,
    /// Generic document reference (`ДокументСсылка` without an object).
    DocumentRef,
    /// Reference to an arbitrary metadata object (`СсылкаНаОбъект`).
    ObjectRef,
    /// Metadata reference resolved to a known configuration object name.
    Ref { object: String },
    /// `#<guid>` metadata reference whose type GUID was not resolved.
    UnknownRef { guid: String },
    /// Unrecognized textual pattern code, preserved for diagnostics.
    UnknownText(String),
    /// Union of several pattern types (`{"Pattern", t1, t2, ...}`).
    Composite(Vec<FormType>),
}

impl Default for FormType {
    fn default() -> Self {
        Self::Any
    }
}

/// Standard platform type GUIDs observed as `#<guid>` form layout hints.
///
/// The first five ids (`TableValue`/`ValueList`/`ValueTree`/
/// `SpreadsheetDocument`/`UUID`) were already used by W26-17. The remaining
/// entries are derived from real UAT/ZUP/UPP layouts and form modules and are
/// marked *inferred*: their GUIDs recur with semantically matching attribute
/// names and module operations across independent configurations:
/// * `9cd510c7...` - attribute names `Цвет*`, modules use `ЦветаСтиля` and
///   `Новый Цвет` (Color);
/// * `9cd510c8...` - `Шрифт*`, `Новый Шрифт`, `ШрифтыСтиля` (Font);
/// * `140b5ff4...` - `Представление*`, `Новый ФорматированнаяСтрока`;
/// * `f5c65050...` - `Тип*`/`ОписаниеТипа`, `Новый ОписаниеТипов`;
/// * `151f8778...` - `ФорматированныйДокумент`, `ПолучитьТекст`/`УстановитьHTML`;
/// * `ebf766b1...` - `Текст*`, `ТекстЗапроса.ПолучитьТекст()` (TextDocument);
/// * `2fdc88ec...` - `Период*`, `.ДатаНачала`/`.ДатаОкончания`/`.Вариант`
///   (StandardPeriod);
/// * `cab0d12b...` - `КомпоновщикНастроек*`, `.Инициализировать(Новый
///   ИсточникДоступныхНастроекКомпоновкиДанных(...))` (SettingsComposer);
/// * `e61ef7b8...` - attributes holding arbitrary catalog references;
/// * `38bfd075...` - attributes holding arbitrary document references;
/// * `280f5f0e...` - attributes holding references to arbitrary objects
///   (`СсылкаНаОбъект`).
///
/// Metadata object type GUIDs (for example a particular catalog's reference
/// type) are configuration-specific and intentionally not listed here; they
/// must be resolved from the configuration's metadata type-GUID map.
pub fn standard_form_type_guid(guid: &str) -> Option<FormType> {
    let guid = guid.trim().trim_start_matches('#').to_ascii_lowercase();
    match guid.as_str() {
        // Observed platform type ids.
        "acf6192e-81ca-46ef-93a6-5a6968b78663" => Some(FormType::ValueTable),
        "4772b3b4-f4a3-49c0-a1a5-8cb5961511a3" => Some(FormType::ValueList),
        "e603c0f2-92fb-4d47-8f38-a44a381cf235" => Some(FormType::ValueTree),
        "e603103e-a318-4edc-a014-b1c6cf94d49f" => Some(FormType::SpreadsheetDocument),
        "fc01b5df-97fe-449b-83d4-218a090e681e" => Some(FormType::Uuid),
        "65abad24-838b-4987-8b35-ed9e2bd4d9c8" => Some(FormType::DynamicList),
        // Inferred standard platform types (see the list above).
        "9cd510c7-abfc-11d4-9434-004095e12fc7" => Some(FormType::Color),
        "9cd510c8-abfc-11d4-9434-004095e12fc7" => Some(FormType::Font),
        "140b5ff4-37b1-4df5-b5ec-a0bfd2b94f8f" => Some(FormType::FormattedString),
        "f5c65050-3bbb-11d5-b988-0050bae0a95d" => Some(FormType::TypeDescription),
        "151f8778-e2d0-496a-9f02-d9ffd93b57ec" => Some(FormType::FormattedDocument),
        "ebf766b1-f32c-11d3-9851-008048da1252" => Some(FormType::TextDocument),
        "2fdc88ec-7c9b-43cd-8ba5-873f043bdd88" => Some(FormType::StandardPeriod),
        "cab0d12b-3c88-4993-8edc-8c3827cadc7d" => Some(FormType::SettingsComposer),
        "e61ef7b8-f3e1-4f4b-8ac7-676e90524997" => Some(FormType::CatalogRef),
        "38bfd075-3e63-4aaa-a93e-94521380d579" => Some(FormType::DocumentRef),
        "280f5f0e-9c8a-49cc-bf6d-4d296cc17a63" => Some(FormType::ObjectRef),
        _ => None,
    }
}

fn parse_number_hint(rest: &str) -> (u32, u32) {
    let inner = rest.trim().trim_end_matches(')');
    let mut parts = inner.split(',');
    let length = parts
        .next()
        .and_then(|p| p.trim().parse::<u32>().ok())
        .unwrap_or(0);
    let precision = parts
        .next()
        .and_then(|p| p.trim().parse::<u32>().ok())
        .unwrap_or(0);
    (length, precision)
}

fn parse_hint_part<F: FnMut(&str) -> Option<String>>(part: &str, resolve: &mut F) -> FormType {
    let part = part.trim();
    if part.is_empty() {
        return FormType::Any;
    }
    if let Some(guid) = part.strip_prefix('#') {
        let guid = guid.trim().to_ascii_lowercase();
        if let Some(ty) = standard_form_type_guid(&guid) {
            return ty;
        }
        if let Some(object) = resolve(&guid) {
            if !object.trim().is_empty() {
                return FormType::Ref { object };
            }
        }
        return FormType::UnknownRef { guid };
    }
    let lower = part.to_lowercase();
    if let Some(rest) = lower.strip_prefix("string(") {
        let length = rest
            .trim_end_matches(')')
            .trim()
            .parse::<u32>()
            .unwrap_or(0);
        return FormType::String { length };
    }
    if let Some(rest) = lower.strip_prefix("number(") {
        let (length, precision) = parse_number_hint(rest);
        return FormType::Number { length, precision };
    }
    match lower.as_str() {
        "any" | "произвольный" => FormType::Any,
        "string" | "строка" => FormType::String { length: 0 },
        "number" | "число" => FormType::Number {
            length: 0,
            precision: 0,
        },
        "date" | "дата" => FormType::Date,
        "boolean" | "bool" | "булево" => FormType::Boolean,
        "uuid" | "уникальныйидентификатор" => FormType::Uuid,
        "valuetable" | "таблицазначений" => FormType::ValueTable,
        "valuelist" | "списокзначений" => FormType::ValueList,
        "valuetree" | "деревозначений" => FormType::ValueTree,
        "spreadsheetdocument" | "табличныйдокумент" => FormType::SpreadsheetDocument,
        "dynamiclist" | "динамическийсписок" => FormType::DynamicList,
        "structure" | "структура" => FormType::Structure,
        "fixedstructure" | "фиксированнаяструктура" => FormType::FixedStructure,
        "array" | "массив" => FormType::Array,
        "fixedarray" | "фиксированныймассив" => FormType::FixedArray,
        "map" | "соответствие" => FormType::Map,
        "fixedmap" | "фиксированноесоответствие" => FormType::FixedMap,
        "color" | "цвет" => FormType::Color,
        "font" | "шрифт" => FormType::Font,
        "typedescription" | "описаниетипов" => FormType::TypeDescription,
        "formattedstring" | "форматированнаястрока" => FormType::FormattedString,
        "formatteddocument" | "форматированныйдокумент" => FormType::FormattedDocument,
        "textdocument" | "текстовыйдокумент" => FormType::TextDocument,
        "standardperiod" | "стандартныйпериод" => FormType::StandardPeriod,
        "settingscomposer" | "компоновщикнастроек" | "компоновщикнастроеккомпоновкиданных" => {
            FormType::SettingsComposer
        }
        "catalogref" | "справочникссылка" => FormType::CatalogRef,
        "documentref" | "документссылка" => FormType::DocumentRef,
        "objectref" | "object" | "ссылканаобъект" | "ссылка" => FormType::ObjectRef,
        _ => FormType::UnknownText(part.to_string()),
    }
}

impl FormType {
    /// Decodes a layout type hint (`ty_hint`) into a semantic form type.
    pub fn from_hint(hint: &str) -> Self {
        Self::from_hint_with_resolver(hint, |_| None)
    }

    /// Like [`Self::from_hint`], resolving non-standard `#<guid>` metadata
    /// references through `resolve(guid_lowercase)` -> object name.
    pub fn from_hint_with_resolver<F: FnMut(&str) -> Option<String>>(
        hint: &str,
        mut resolve: F,
    ) -> Self {
        let hint = hint.trim();
        if hint.is_empty() {
            return FormType::Any;
        }
        let parts: Vec<&str> = hint
            .split('|')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        match parts.len() {
            0 => FormType::Any,
            1 => parse_hint_part(parts[0], &mut resolve),
            _ => {
                let mut types = Vec::with_capacity(parts.len());
                for part in parts {
                    let ty = parse_hint_part(part, &mut resolve);
                    if !types.contains(&ty) {
                        types.push(ty);
                    }
                }
                FormType::Composite(types)
            }
        }
    }

    /// Lossy schema type view. Returns `None` for form-only, composite,
    /// union and unresolved metadata types; callers that need an explicit
    /// placeholder should map `None` to `TypeDef::Any`.
    pub fn to_type_def(&self) -> Option<TypeDef> {
        match self {
            FormType::Any => Some(TypeDef::Any),
            FormType::String { length } => Some(TypeDef::String { length: *length }),
            FormType::Number { length, precision } => Some(TypeDef::Number {
                length: *length,
                precision: *precision,
            }),
            FormType::Date => Some(TypeDef::Date),
            FormType::Boolean => Some(TypeDef::Boolean),
            FormType::Uuid => Some(TypeDef::Uuid),
            FormType::Ref { object } => Some(TypeDef::Ref {
                object: object.clone(),
            }),
            _ => None,
        }
    }

    /// BSL type name of platform object types (used for runtime markers).
    pub fn bsl_name(&self) -> &'static str {
        match self {
            FormType::Any => "Произвольный",
            FormType::String { .. } => "Строка",
            FormType::Number { .. } => "Число",
            FormType::Date => "Дата",
            FormType::Boolean => "Булево",
            FormType::Uuid => "УникальныйИдентификатор",
            FormType::ValueTable => "ТаблицаЗначений",
            FormType::ValueList => "СписокЗначений",
            FormType::ValueTree => "ДеревоЗначений",
            FormType::SpreadsheetDocument => "ТабличныйДокумент",
            FormType::DynamicList => "ДинамическийСписок",
            FormType::Structure => "Структура",
            FormType::FixedStructure => "ФиксированнаяСтруктура",
            FormType::Array => "Массив",
            FormType::FixedArray => "ФиксированныйМассив",
            FormType::Map => "Соответствие",
            FormType::FixedMap => "ФиксированноеСоответствие",
            FormType::Color => "Цвет",
            FormType::Font => "Шрифт",
            FormType::TypeDescription => "ОписаниеТипов",
            FormType::FormattedString => "ФорматированнаяСтрока",
            FormType::FormattedDocument => "ФорматированныйДокумент",
            FormType::TextDocument => "ТекстовыйДокумент",
            FormType::StandardPeriod => "СтандартныйПериод",
            FormType::SettingsComposer => "КомпоновщикНастроекКомпоновкиДанных",
            FormType::CatalogRef => "СправочникСсылка",
            FormType::DocumentRef => "ДокументСсылка",
            FormType::ObjectRef => "СсылкаНаОбъект",
            FormType::Ref { .. } => "Ссылка",
            FormType::UnknownRef { .. }
            | FormType::UnknownText(_)
            | FormType::Composite(_) => "Неопределено",
        }
    }

    /// Whether this is an unresolved union of several types.
    pub fn is_composite(&self) -> bool {
        matches!(self, FormType::Composite(_))
    }

    /// Whether the type is a `#<guid>` metadata reference that could not be
    /// resolved to a configuration object.
    pub fn unresolved_guid(&self) -> Option<&str> {
        match self {
            FormType::UnknownRef { guid } => Some(guid),
            FormType::Composite(types) => types.iter().find_map(Self::unresolved_guid),
            _ => None,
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
    pub guid: String,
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

/// Reserved `object_extras` entry holding configuration-level common templates
/// (общие макеты, CONFIG class 4 records with the template header shape).
pub const COMMON_TEMPLATES_EXTRAS_KEY: &str = "$common_templates";

/// Reserved `object_extras` entry holding the configuration's metadata
/// reference-type GUID map (`ObjectExtras::form_type_guids`): lower-case type
/// GUID -> metadata object name, used to resolve `#<guid>` form layout type
/// hints into typed references (catalog/document/enumeration/... types).
/// Object names in configurations are metadata identifiers, so this key cannot
/// collide with an object.
pub const FORM_TYPE_GUIDS_EXTRAS_KEY: &str = "$form_type_guids";

/// Reserved `object_extras` entry holding the configuration's parsed compiled
/// common modules (CONFIG class 12 modules whose `<guid>.0` resource is an
/// `image`/`info` container, W28-10): metadata module name ->
/// [`CompiledModule`]. Only populated on the configuration-level entry and
/// exposed via [`Configuration::compiled_module`] /
/// [`Configuration::compiled_common_modules`]. Object names in configurations
/// are metadata identifiers, so this key cannot collide with an object.
pub const COMPILED_COMMON_MODULES_EXTRAS_KEY: &str = "$compiled_common_modules";

/// Reserved `object_extras` entry holding the configuration's functional
/// option storage map (`ObjectExtras::functional_option_storages`): functional
/// option name -> metadata object that stores its value (constant, catalog
/// attribute, information register resource/dimension). Decoded from CONFIG
/// class 2 functional option records. Only populated on the configuration-level
/// entry and exposed via [`Configuration::functional_option_storage`].
pub const FUNCTIONAL_OPTION_STORAGE_EXTRAS_KEY: &str = "$functional_option_storage";

/// Shared empty map returned by [`Configuration::functional_option_storages`]
/// when the configuration carries no decoded functional option storages.
static EMPTY_FO_STORAGES: BTreeMap<String, FunctionalOptionStorage> = BTreeMap::new();

/// Where a functional option's value is stored, decoded from the CONFIG
/// class 2 functional option record (header slot 2 references the storage
/// metadata object or a nested descriptor of an object).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FunctionalOptionStorage {
    /// A constant storing the option value.
    Constant(String),
    /// A nested attribute (реквизит) of a catalog/document or resource /
    /// dimension of a register; `owner_kind` is the owning object kind and
    /// `owner` its metadata name.
    Attribute {
        owner_kind: ObjectKind,
        owner: String,
        attribute: String,
    },
    /// Storage reference that could not be resolved to a metadata object
    /// (lower-case descriptor GUID from the functional option record).
    Unresolved(String),
}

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
    /// Common templates (общие макеты) metadata, only populated on the
    /// configuration-level entry [`COMMON_TEMPLATES_EXTRAS_KEY`] and exposed
    /// via [`Configuration::common_template_defs`].
    pub common_templates: Vec<PrintTemplateDef>,
    /// Declared value type of a constant (constants have no attributes, their
    /// type lives directly in the metadata header pattern).
    pub constant_type: Option<TypeDef>,
    /// Metadata reference-type GUID (lower-case) -> metadata object name map
    /// decoded while loading a configuration from CONFIG metadata headers and
    /// `.si` mappings. Only populated on the configuration-level entry
    /// [`FORM_TYPE_GUIDS_EXTRAS_KEY`] and exposed via
    /// [`Configuration::form_type_guids`] / [`Configuration::resolve_form_type_guid`];
    /// per-object extras leave it empty.
    pub form_type_guids: HashMap<String, String>,
    /// Parsed compiled common modules (metadata module name -> parsed `image`
    /// stream) decoded while loading a configuration. Only populated on the
    /// configuration-level entry [`COMPILED_COMMON_MODULES_EXTRAS_KEY`] and
    /// exposed via [`Configuration::compiled_module`] /
    /// [`Configuration::compiled_common_modules`]; per-object extras leave it
    /// empty. Ordinary BSL common modules are not stored here (their source
    /// lives in [`CommonModule::module`]).
    pub compiled_common_modules: BTreeMap<String, Arc<CompiledModule>>,
    /// Errors from malformed compiled common module `image` streams seen while
    /// loading the configuration. Recorded instead of failing the load; only
    /// populated on the configuration-level entry
    /// [`COMPILED_COMMON_MODULES_EXTRAS_KEY`] and exposed via
    /// [`Configuration::compiled_module_errors`].
    pub compiled_common_module_errors: Vec<String>,
    /// Functional option name -> storage object name decoded from CONFIG
    /// class 2 functional option records. Only populated on the
    /// configuration-level entry [`FUNCTIONAL_OPTION_STORAGE_EXTRAS_KEY`] and
    /// exposed via [`Configuration::functional_option_storage`]; per-object
    /// extras leave it empty.
    pub functional_option_storages: BTreeMap<String, FunctionalOptionStorage>,
    /// Catalog predefined item name -> loaded item code, decoded from the
    /// catalog's `<guid>.1c` value-table resource (predefined items metadata).
    /// Per-object extras of catalogs; empty for other objects.
    pub predefined_catalog_items: BTreeMap<String, String>,
}

/// Subsystem (раздел/подсистема) decoded from CONFIG metadata class 21.
#[derive(Debug, Clone, PartialEq)]
pub struct Subsystem {
    pub guid: String,
    pub name: String,
    pub synonym: String,
    /// Subsystem comment (header field after synonym); for SLK license
    /// subsystems it carries the 4-character license series code.
    pub comment: String,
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
    /// Calculation registers only: the schema has standard action-period
    /// fields (`ActionPeriod`/`APDateFrom`/`APDateTill`). Registers without
    /// them accept only base period and drop action-period assignments when
    /// recording movements, like the 1C platform.
    pub action_period: bool,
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

/// Key under which [`Configuration::object_extras`] stores extras for one
/// exact metadata object kind when names are not unique across kinds.
pub(crate) fn kind_extras_key(name: &str, kind: &ObjectKind) -> String {
    format!("{}\u{1}{:?}", name, kind)
}

impl Configuration {
    pub fn object(&self, name: &str) -> Option<&MetadataObject> {
        self.objects.iter().find(|o| o.name == name)
    }
    /// Metadata object of an exact kind and name (case-insensitive). Object
    /// names are not unique across kinds (e.g. `ПланВидовРасчета.Начисления`
    /// and `РегистрРасчета.Начисления`).
    pub fn object_of_kind(&self, name: &str, kind: ObjectKind) -> Option<&MetadataObject> {
        self.objects
            .iter()
            .find(|o| o.kind == kind && eq_ignore_case(&o.name, name))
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
    /// Finds the parsed compiled common module attached to this configuration
    /// by metadata name (case-insensitive, trimmed, as in 1C). Compiled modules
    /// are CONFIG class 12 common modules whose `<guid>.0` resource is an
    /// `image`/`info` container; their BSL [`CommonModule::module`] stays empty
    /// (no source is fabricated). `None` for ordinary BSL common modules and
    /// when the image failed to parse (see [`Self::compiled_module_errors`]).
    pub fn compiled_module(&self, name: &str) -> Option<&CompiledModule> {
        let want = name.trim();
        if want.is_empty() {
            return None;
        }
        let modules = &self
            .object_extras
            .get(COMPILED_COMMON_MODULES_EXTRAS_KEY)?
            .compiled_common_modules;
        modules
            .get(want)
            .or_else(|| {
                modules
                    .iter()
                    .find(|(key, _)| eq_ignore_case(key, want))
                    .map(|(_, module)| module)
            })
            .map(|module| module.as_ref())
    }
    /// Whether a parsed compiled common module with this name is attached.
    pub fn has_compiled_module(&self, name: &str) -> bool {
        self.compiled_module(name).is_some()
    }
    /// All parsed compiled common modules attached to this configuration in
    /// metadata-name order as `(name, module)`.
    pub fn compiled_common_modules(&self) -> impl Iterator<Item = (&str, &CompiledModule)> {
        self.object_extras
            .get(COMPILED_COMMON_MODULES_EXTRAS_KEY)
            .into_iter()
            .flat_map(|extras| {
                extras
                    .compiled_common_modules
                    .iter()
                    .map(|(name, module)| (name.as_str(), module.as_ref()))
            })
    }
    /// Errors recorded while parsing compiled common module images during the
    /// configuration load (empty when every image parsed or none were present).
    pub fn compiled_module_errors(&self) -> &[String] {
        self.object_extras
            .get(COMPILED_COMMON_MODULES_EXTRAS_KEY)
            .map(|extras| extras.compiled_common_module_errors.as_slice())
            .unwrap_or(&[])
    }
    /// Replaces the configuration-level compiled common module map and parse
    /// errors. Empty inputs remove the reserved extras entry.
    pub fn set_compiled_common_modules(
        &mut self,
        modules: BTreeMap<String, Arc<CompiledModule>>,
        errors: Vec<String>,
    ) {
        let normalized: BTreeMap<String, Arc<CompiledModule>> = modules
            .into_iter()
            .filter(|(name, _)| !name.trim().is_empty())
            .collect();
        if normalized.is_empty() && errors.is_empty() {
            if let Some(extras) = self.object_extras.get_mut(COMPILED_COMMON_MODULES_EXTRAS_KEY) {
                extras.compiled_common_modules.clear();
                extras.compiled_common_module_errors.clear();
                if extras == &ObjectExtras::default() {
                    self.object_extras.remove(COMPILED_COMMON_MODULES_EXTRAS_KEY);
                }
            }
            return;
        }
        let extras = self
            .object_extras
            .entry(COMPILED_COMMON_MODULES_EXTRAS_KEY.to_string())
            .or_default();
        extras.compiled_common_modules = normalized;
        extras.compiled_common_module_errors = errors;
    }
    /// Common forms (общие формы, CONFIG metadata class 4) decoded from the
    /// configuration, in name order (empty for demo/modeled configurations).
    pub fn common_forms(&self) -> &[CommonFormDef] {
        self.object_extras
            .get(COMMON_FORMS_EXTRAS_KEY)
            .map(|extras| extras.common_forms.as_slice())
            .unwrap_or(&[])
    }
    /// Common templates (общие макеты) metadata decoded from the
    /// configuration, in name order (empty for demo/modeled configurations).
    pub fn common_template_defs(&self) -> &[PrintTemplateDef] {
        self.object_extras
            .get(COMMON_TEMPLATES_EXTRAS_KEY)
            .map(|extras| extras.common_templates.as_slice())
            .unwrap_or(&[])
    }
    /// Finds a common template metadata item by name (case-insensitive).
    pub fn common_template_def(&self, name: &str) -> Option<&PrintTemplateDef> {
        let want = name.trim();
        if want.is_empty() {
            return None;
        }
        self.common_template_defs()
            .iter()
            .find(|t| eq_ignore_case(&t.name, want))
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
    /// Metadata reference-type GUID (case-insensitive) -> metadata object name
    /// map decoded while loading the configuration (empty for demo/modeled
    /// configurations).
    pub fn form_type_guids(&self) -> Option<&HashMap<String, String>> {
        self.object_extras
            .get(FORM_TYPE_GUIDS_EXTRAS_KEY)
            .map(|extras| &extras.form_type_guids)
            .filter(|map| !map.is_empty())
    }
    /// Replaces the configuration's metadata reference-type GUID map.
    /// Keys are normalized to lower-case without a `#` prefix; blank keys and
    /// blank target names are dropped.
    pub fn set_form_type_guids(&mut self, guids: HashMap<String, String>) {
        let normalized: HashMap<String, String> = guids
            .into_iter()
            .filter_map(|(guid, name)| {
                let key = guid.trim().trim_start_matches('#').to_ascii_lowercase();
                (!key.is_empty() && !name.trim().is_empty()).then_some((key, name))
            })
            .collect();
        if normalized.is_empty() {
            if let Some(extras) = self.object_extras.get_mut(FORM_TYPE_GUIDS_EXTRAS_KEY) {
                extras.form_type_guids.clear();
                if extras == &ObjectExtras::default() {
                    self.object_extras.remove(FORM_TYPE_GUIDS_EXTRAS_KEY);
                }
            }
            return;
        }
        let extras = self
            .object_extras
            .entry(FORM_TYPE_GUIDS_EXTRAS_KEY.to_string())
            .or_default();
        extras.form_type_guids = normalized;
    }
    /// Resolves a `#<guid>` metadata reference type GUID to the metadata object
    /// name: first through the configuration's type-GUID map, then as a
    /// descriptor GUID in [`Self::metadata_refs`]. Accepts an optional `#`
    /// prefix and upper/lower-case input; returns the stored object name.
    pub fn resolve_form_type_guid(&self, guid: &str) -> Option<&str> {
        let guid = guid.trim().trim_start_matches('#');
        if guid.is_empty() {
            return None;
        }
        let lower = guid.to_ascii_lowercase();
        if let Some(name) = self
            .object_extras
            .get(FORM_TYPE_GUIDS_EXTRAS_KEY)
            .and_then(|extras| extras.form_type_guids.get(&lower))
        {
            if !name.trim().is_empty() {
                return Some(name.as_str());
            }
        }
        self.metadata_refs
            .iter()
            .find(|r| r.guid.eq_ignore_ascii_case(guid))
            .map(|r| r.name.as_str())
    }
    /// Functional option name (case-insensitive) -> name of the metadata object
    /// that stores its value (constant, catalog attribute, information register
    /// resource/dimension). Empty for demo/modeled configurations and for
    /// configurations whose functional option records were not decoded.
    pub fn functional_option_storages(&self) -> &BTreeMap<String, FunctionalOptionStorage> {
        self.object_extras
            .get(FUNCTIONAL_OPTION_STORAGE_EXTRAS_KEY)
            .map(|extras| &extras.functional_option_storages)
            .unwrap_or(&EMPTY_FO_STORAGES)
    }
    /// Resolves the storage of a functional option by its name
    /// (case-insensitive).
    pub fn functional_option_storage(&self, name: &str) -> Option<&FunctionalOptionStorage> {
        let want = name.trim();
        if want.is_empty() {
            return None;
        }
        self.functional_option_storages()
            .iter()
            .find(|(k, _)| eq_ignore_case(k, want))
            .map(|(_, v)| v)
    }
    /// Replaces the configuration-level functional option storage map.
    pub fn set_functional_option_storages(
        &mut self,
        storages: BTreeMap<String, FunctionalOptionStorage>,
    ) {
        if storages.is_empty() {
            if let Some(extras) = self
                .object_extras
                .get_mut(FUNCTIONAL_OPTION_STORAGE_EXTRAS_KEY)
            {
                extras.functional_option_storages.clear();
                if extras == &ObjectExtras::default() {
                    self.object_extras.remove(FUNCTIONAL_OPTION_STORAGE_EXTRAS_KEY);
                }
            }
            return;
        }
        let extras = self
            .object_extras
            .entry(FUNCTIONAL_OPTION_STORAGE_EXTRAS_KEY.to_string())
            .or_default();
        extras.functional_option_storages = storages;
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
                    if !meta.guid.is_empty() {
                        if let Some(found) = self
                            .templates
                            .iter()
                            .find(|t| eq_trimmed_ignore_case(&t.guid, &meta.guid))
                        {
                            return Some(found);
                        }
                    }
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
    /// Object-specific extras for an exact metadata kind. Metadata object
    /// names may repeat across kinds (e.g. `ПланВидовРасчета.Начисления` and
    /// `РегистрРасчета.Начисления`), so the loader stores kind-qualified
    /// extras alongside the plain-name entry.
    pub fn object_extras_for_kind(
        &self,
        name: &str,
        kind: &ObjectKind,
    ) -> Option<&ObjectExtras> {
        let key = kind_extras_key(name, kind);
        self.object_extras
            .get(&key)
            .or_else(|| self.object_extras_for(name))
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
            extras.form_type_guids.shrink_to_fit();
            extras.compiled_common_module_errors.shrink_to_fit();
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
    fn type_defaults_and_date_only_coercion_match_platform() {
        use crate::core::{Ref, Value};
        assert_eq!(
            TypeDef::Ref {
                object: "Сотрудники".into()
            }
            .default_value(),
            Value::Undefined
        );
        let _ = Ref::new("Сотрудники", "");
        assert_eq!(
            TypeDef::DateOnly.coerce_value(Value::Date("15.03.2026 12:34:56".into())),
            Value::Date("15.03.2026 00:00:00".into())
        );
        assert_eq!(
            TypeDef::Date.coerce_value(Value::Date("15.03.2026 12:34:56".into())),
            Value::Date("15.03.2026 12:34:56".into())
        );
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
    fn configuration_form_type_guids_map_and_metadata_ref_fallback() {
        let mut config = Configuration {
            name: "Тест".to_string(),
            synonym: "Тест".to_string(),
            version: "1.0".to_string(),
            objects: Vec::new(),
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: vec![MetadataRef {
                guid: "CCDDDDDD-DDDD-DDDD-DDDD-DDDDDDDDDDDD".to_string(),
                kind_code: 19,
                name: "ОтчетОписание".to_string(),
                synonym: "Отчет описание".to_string(),
            }],
            object_extras: HashMap::new(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let mut guids = HashMap::new();
        guids.insert(
            "#AABBCCCC-CCCC-CCCC-CCCC-CCCCCCCCCCCC".to_string(),
            "Организации".to_string(),
        );
        config.set_form_type_guids(guids);
        assert_eq!(
            config.form_type_guids().and_then(|m| m.get("aabbcccc-cccc-cccc-cccc-cccccccccccc")),
            Some(&"Организации".to_string())
        );
        assert_eq!(
            config.resolve_form_type_guid("AABBCCCC-CCCC-CCCC-CCCC-CCCCCCCCCCCC"),
            Some("Организации")
        );
        assert_eq!(
            config.resolve_form_type_guid("#aabbcccc-cccc-cccc-cccc-cccccccccccc"),
            Some("Организации")
        );
        assert_eq!(config.form_type_guids().map(HashMap::len), Some(1));
        // Descriptor GUIDs in metadata_refs remain a fallback.
        assert_eq!(
            config.resolve_form_type_guid("ccdddddd-dddd-dddd-dddd-dddddddddddd"),
            Some("ОтчетОписание")
        );
        assert!(config.resolve_form_type_guid("missing-guid").is_none());
        config.set_form_type_guids(HashMap::new());
        assert!(config.form_type_guids().is_none());
        assert!(!config.object_extras.contains_key(FORM_TYPE_GUIDS_EXTRAS_KEY));
    }

    #[test]
    fn case_insensitive_lookups_work_for_cyrillic() {
        assert!(eq_ignore_case("Товары", "ТОВАРЫ"));
        assert!(eq_ignore_case("Catalog", "catalog"));
        assert!(!eq_ignore_case("Товары", "Товар"));
        assert!(eq_trimmed_ignore_case("  Склад ", "склад"));
    }
}
