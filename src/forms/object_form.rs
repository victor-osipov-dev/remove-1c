//! Runtime of a managed form of an arbitrary metadata object (reports, data
//! processors and, in general, any object that has configured forms).
//!
//! Unlike [`super::runtime::ItemForm`] (catalog/document item editing) this
//! form is not bound to a single record: it owns the logical [`FormModel`]
//! (layout elements, commands, form attributes and the form module), a map of
//! form attribute values, a list of module procedures and the result of the
//! last executed command/procedure.
//!
//! The form module runs through [`crate::lang::run_module_with_db_mut`] /
//! [`crate::lang::run_module_with_db`]: a small generated preamble injects the
//! current form attributes (and module variables) into the top-level module
//! frame, the module source follows, and a generated epilogue calls the event
//! handler / command handler and serializes `ТаблицаЗначений` attributes back
//! through `ЗначениеВСтрокуВнутр`. `ТабличныйДокумент` attributes survive as
//! ordinary marker structures in the returned globals. This avoids touching
//! `src/lang` (whose `Interp::run_form_event` only accepts catalog/document
//! objects) while still running real form modules with form attributes,
//! `РеквизитФормыВЗначение`/`ЗначениеВРеквизитФормы` and `Отказ` semantics.
//!
//! Results (`ТабличныйДокумент`, `ТаблицаЗначений`, structure attributes) and
//! user messages (`Сообщить`, `СообщениеПользователю`) are collected after each
//! run; a `ReportTable` is built from table/spreadsheet results so the GUI can
//! show it inline or open the existing report preview/export window.

use super::managed::ConditionalAppearance;
use super::runtime::FormError;
use super::{ElementKind, FormAttribute, FormCommand, FormElement, FormModel};
use crate::core::{Db, DbError, Value};
use crate::lang::{FormEvent, RunResult};
use crate::meta::{Configuration, FormKind, FormMeta, FormType, MetadataObject, ObjectKind};
use crate::report::{ReportTable, StyledReportTable};
use std::collections::BTreeMap;

/// Prefix emitted by the generated epilogue for serialized value tables.
const VAR_MARKER: &str = "__REMOVE1C_FORM_VAR_71c3__:";
/// Exception text used to roll back a run when a handler sets `Отказ`.
const CANCEL_MARKER: &str = "__REMOVE1C_FORM_CANCEL_71c3__";
/// Marker key used by the interpreter for modelled objects
/// (`ТабличныйДокумент`, `ОбластьМакета`, ...). Mirrors `MARKER_KEY` in
/// `src/lang/interp.rs`.
const MARKER_KEY: &str = "\u{1}1c_kind";
/// Name key of modeled marker structures (mirrors `NAME_KEY` in
/// `src/lang/interp.rs`).
const NAME_KEY: &str = "\u{1}1c_name";
/// Standard 1C platform type ids that appear as `#<guid>` layout type hints:
/// `ТаблицаЗначений` (TableValue), `СписокЗначений` (ValueList),
/// `ДеревоЗначений` (ValueTree), `ТабличныйДокумент` (SpreadsheetDocument) and
/// `УникальныйИдентификатор` (UUID). The layout decoder reports platform
/// type descriptions as GUIDs, so these well-known ids are resolved here.
const TABLE_VALUE_TYPE_GUID: &str = "#acf6192e-81ca-46ef-93a6-5a6968b78663";
/// Sentinel table handle carried by [`ObjectForm::attributes`] for a
/// `ТаблицаЗначений` form attribute. Each form run gets a fresh interpreter,
/// so the real table is re-created from [`ObjectForm::internal`] by the
/// generated `ЗначениеИзСтрокиВнутр(...)` preamble; the sentinel only marks
/// the attribute type for host-side descriptors/display and is chosen outside
/// the range of interpreter table ids (`0..value_tables.len()`).
const TABLE_ATTRIBUTE_PLACEHOLDER_ID: usize = usize::MAX;
const VALUE_LIST_TYPE_GUID: &str = "#4772b3b4-f4a3-49c0-a1a5-8cb5961511a3";
const VALUE_TREE_TYPE_GUID: &str = "#e603c0f2-92fb-4d47-8f38-a44a381cf235";
const SPREADSHEET_TYPE_GUID: &str = "#e603103e-a318-4edc-a014-b1c6cf94d49f";
const UUID_TYPE_GUID: &str = "#fc01b5df-97fe-449b-83d4-218a090e681e";

/// Cheap rollback snapshot of a database for one form run: the configuration
/// is moved out before cloning so a real base's metadata (hundreds of MB in
/// debug builds) is not copied on every event/command run. The snapshot's
/// configuration slot holds an empty placeholder until restored.
fn snapshot_db_without_config(db: &mut Db) -> Db {
    let real_config =
        std::mem::replace(&mut db.config, crate::lang::interp::empty_configuration());
    let snapshot = db.clone();
    db.config = real_config;
    snapshot
}

/// Restores a snapshot taken by [`snapshot_db_without_config`], keeping the
/// live configuration currently in `db`.
fn restore_db_snapshot(db: &mut Db, mut snapshot: Db) {
    let real_config =
        std::mem::replace(&mut db.config, crate::lang::interp::empty_configuration());
    snapshot.config = real_config;
    *db = snapshot;
}

/// Kind of a form element group used by the generic screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormProcedureInfo {
    pub name: String,
    pub is_function: bool,
    pub params: usize,
}

/// Hint decoded from a layout attribute (`ty_hint` and columns).
#[derive(Debug, Clone, Default)]
struct AttrHint {
    /// Full semantic type decoded from the layout pattern (composites keep
    /// all alternatives; unresolved metadata GUIDs remain `UnknownRef`).
    ty: FormType,
    spreadsheet: bool,
    table: bool,
    dynamic_list: bool,
    value_list: bool,
    value_tree: bool,
    uuid: bool,
    columns: Vec<String>,
    /// Information register whose record-manager type is referenced by the
    /// layout hint (`РегистрСведенийМенеджерЗаписи.<name>`).
    record_manager_register: Option<String>,
}

/// Runtime of one open managed form (report / data processor / arbitrary
/// object form).
#[derive(Debug, Clone)]
pub struct ObjectForm {
    /// Metadata object name.
    pub object: String,
    pub object_kind: ObjectKind,
    /// Configured form name, `None` for the generated default form.
    pub form_name: Option<String>,
    /// True when the form was generated because the object has no forms.
    pub default_form: bool,
    /// Logical form model (layout elements, commands, attributes, module).
    pub model: FormModel,
    /// Current form attribute (and form-level variable) values by canonical
    /// 1C name. `ТаблицаЗначений` values are represented by a summary string;
    /// the real table lives in [`Self::attribute_tables`] and in the serialized
    /// state used to re-inject the value on the next run.
    pub attributes: BTreeMap<String, Value>,
    /// Decoded tables of attributes: `ТаблицаЗначений` values and
    /// `ТабличныйДокумент` attributes converted to a flat [`ReportTable`].
    pub attribute_tables: BTreeMap<String, ReportTable>,
    /// Form parameters (`Параметры.<name>`), initialized from the form layout
    /// parameters and/or supplied by the opener.
    pub parameters: BTreeMap<String, Value>,
    /// Display titles/synonyms of form attributes decoded from the layout
    /// (`Форма.ПолучитьРеквизиты()` / host descriptors); keyed by lowercase
    /// attribute name.
    pub attribute_titles: BTreeMap<String, String>,
    /// Display titles/synonyms of form parameters decoded from the layout;
    /// keyed by lowercase parameter name.
    pub parameter_titles: BTreeMap<String, String>,
    /// Properties/variables of the modeled owner object (`ЭтотОбъект` /
    /// `ОбработкаОбъект` / `ОтчетОбъект`), persisted between runs.
    pub object_properties: BTreeMap<String, Value>,
    /// Error of the last object-module parse attempt, if any.
    pub object_module_error: Option<String>,
    /// Procedures/functions of the form module and exported routines of the
    /// object module.
    pub procedures: Vec<FormProcedureInfo>,
    /// User messages (`Сообщить`, `СообщениеПользователю`) of the last run.
    pub messages: Vec<String>,
    /// Error of the last command/procedure run, if any.
    pub last_error: Option<String>,
    /// Error of the initial server events (`ПриСозданииНаСервере`/`ПриОткрытии`).
    pub open_error: Option<String>,
    /// The last handler set `Отказ = Истина`.
    pub cancelled: bool,
    /// A built-in «close» command was executed (the GUI closes the window).
    pub closed: bool,
    /// Table result of the last run: the most result-looking table attribute
    /// (`ТабличныйДокумент` or `ТаблицаЗначений`).
    pub result_table: Option<ReportTable>,
    /// Styled result of the last DCS run (СКД appearance: visible rows/columns,
    /// colors/background, bold/italic, alignment, formats, replacement text)
    /// used by the GUI preview and the styled HTML/CSV/SpreadsheetML exports.
    pub result_styled: Option<StyledReportTable>,
    /// Attribute that produced [`Self::result_table`].
    pub result_source: Option<String>,
    /// Selected settings variant index per DCS template name (GUI state).
    pub dcs_selected_variants: BTreeMap<String, usize>,
    /// DCS parameter input texts, keyed by `template::parameter` (GUI state).
    pub dcs_parameter_inputs: BTreeMap<String, String>,
    /// Serialized `ТаблицаЗначений` attributes (`ЗначениеВСтрокуВнутр` format),
    /// keyed by lowercase attribute name.
    internal: BTreeMap<String, String>,
    /// Parameter names of module procedures, keyed by lowercase name.
    params_by_name: BTreeMap<String, Vec<String>>,
    /// Source of the report/data-processor object module (`Модуль объекта`).
    object_module_source: String,
    /// Kind of the configured form (`List`/`Item`/`Choice`), `None` for a
    /// generated default form.
    form_kind: Option<crate::meta::FormKind>,
}

/// Resolves a metadata object by name, preferring the one that owns the
/// requested form. Object names are not unique across kinds (a UAT
/// `Справочник.ВидыБюджетов` and `Перечисление.ВидыБюджетов` coexist), and
/// `Configuration::object` returns the first match, which may be the wrong
/// object (e.g. an enumeration without forms).
fn resolve_metadata_object<'a>(
    config: &'a crate::meta::Configuration,
    object_name: &str,
    form_name: Option<&str>,
) -> Option<&'a MetadataObject> {
    let mut candidates = config
        .objects
        .iter()
        .filter(|o| names_eq(&o.name, object_name));
    let first = candidates.next()?;
    let mut best: Option<&MetadataObject> = None;
    let mut all = vec![first];
    all.extend(candidates);
    if let Some(form) = form_name {
        if let Some(found) = all
            .iter()
            .find(|o| o.forms.iter().any(|f| names_eq(&f.name, form)))
        {
            return Some(found);
        }
    }
    for obj in &all {
        if !obj.forms.is_empty() {
            return Some(obj);
        }
        if best.is_none() {
            best = Some(obj);
        }
    }
    best
}

/// Standard form parameters declared by the platform for a form kind. They
/// are always present in `Параметры` even when the layout does not list them,
/// and standard subsystems test them with `Параметры.Свойство("...")`.
fn standard_form_parameters(
    kind: crate::meta::FormKind,
    object_kind: &ObjectKind,
    object_name: &str,
) -> Vec<(&'static str, Value)> {
    use crate::meta::FormKind;
    match kind {
        FormKind::List | FormKind::Choice => vec![
            ("Отбор", Value::Structure(BTreeMap::new())),
            ("ТекущаяСтрока", Value::Undefined),
            ("ПараметрыПросмотра", Value::Undefined),
            ("РежимВыбора", Value::Bool(false)),
            ("ДополнительныеПараметры", Value::Structure(BTreeMap::new())),
        ],
        FormKind::Item => {
            // Object forms (catalogs, documents, ...) carry the standard
            // `Ключ`/`Основание`/`Копировать` parameters. Report and data
            // processor forms are not object forms and must not get them.
            let prefix = match object_kind {
                ObjectKind::Catalog => Some("Справочник"),
                ObjectKind::Document => Some("Документ"),
                ObjectKind::BusinessProcess => Some("БизнесПроцесс"),
                ObjectKind::Task => Some("Задача"),
                ObjectKind::ChartOfAccounts => Some("ПланСчетов"),
                ObjectKind::ChartOfCharacteristicTypes => Some("ПланВидовХарактеристик"),
                ObjectKind::ChartOfCalculationTypes => Some("ПланВидовРасчета"),
                ObjectKind::ExchangePlan => Some("ПланОбмена"),
                _ => None,
            };
            match prefix {
                Some(prefix) => {
                    let empty_ref = || {
                        Value::Ref(crate::core::Ref::new(
                            &format!("{}.{}", prefix, object_name),
                            "",
                        ))
                    };
                    vec![
                        ("Ключ", empty_ref()),
                        ("Основание", empty_ref()),
                        ("Копировать", Value::Bool(false)),
                        ("ЗначениеКопирования", empty_ref()),
                        ("ДополнительныеПараметры", Value::Structure(BTreeMap::new())),
                    ]
                }
                None => Vec::new(),
            }
        }
    }
}

/// Form parameters referenced directly from the module as
/// `Параметры.<name>` (method calls such as `Параметры.Свойство(...)` are
/// excluded). The platform guarantees that every directly referenced parameter
/// exists, even when the layout parameter table could not be decoded.
fn referenced_form_parameters(module: &str) -> Vec<String> {
    let lower = module.to_lowercase();
    let mut out: Vec<String> = Vec::new();
    for prefix in ["параметры.", "parameters."] {
        let mut from = 0usize;
        while let Some(pos) = lower[from..].find(prefix) {
            let start = from + pos;
            let mut at = start + prefix.len();
            if lower[..start]
                .chars()
                .next_back()
                .map(|c| c.is_alphanumeric() || c == '_')
                .unwrap_or(false)
            {
                from = at;
                continue;
            }
            let ident_start = at;
            while at < module.len() {
                let ch = module[at..].chars().next().unwrap();
                if ch.is_alphanumeric() || ch == '_' {
                    at += ch.len_utf8();
                } else {
                    break;
                }
            }
            if at > ident_start {
                let ident = &module[ident_start..at];
                let is_method = module[at..].trim_start().starts_with('(');
                if !is_method && !out.iter().any(|n| names_eq(n, ident)) {
                    out.push(ident.to_string());
                }
            }
            from = at.max(start + prefix.len());
        }
    }
    out
}

/// Form attributes bound to the modeled owner object marker.
fn is_object_binding_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    matches!(
        lower.as_str(),
        "объект"
            | "object"
            | "обработкаобъект"
            | "dataprocessorobject"
            | "отчетобъект"
            | "reportobject"
            | "объектформы"
            | "formobject"
    )
}

/// Applies element title/visibility changes from a form context back to the
/// logical element tree.
fn update_form_elements(
    elements: &mut [FormElement],
    context: &[crate::lang::FormElementContext],
) {
    for element in elements {
        if let Some(ctx) = context
            .iter()
            .find(|c| names_eq(&c.name, &element.name))
        {
            if !ctx.title.is_empty() {
                element.title = ctx.title.clone();
            }
            element.visible = ctx.visible;
            if !ctx.data_path.is_empty() {
                element.data_path = ctx.data_path.clone();
            }
        }
        update_form_elements(&mut element.children, context);
    }
}

/// Marker structure for the modeled report/data-processor owner object.
fn object_marker_value(object_name: &str) -> Value {
    let mut s = BTreeMap::new();
    s.insert(MARKER_KEY.to_string(), Value::String("ОбъектФормы".into()));
    s.insert("\u{1}1c_name".to_string(), Value::String(object_name.to_string()));
    s.insert("Имя".to_string(), Value::String(object_name.to_string()));
    Value::Structure(s)
}

fn names_eq(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
}

fn is_valid_ident(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_alphanumeric() || c == '_')
}

fn is_ephemeral_var(name_lower: &str) -> bool {
    matches!(
        name_lower,
        "отказ"
            | "cancel"
            | "стандартнаяобработка"
            | "standardprocessing"
            | "команда"
            | "command"
            | "текущийобъект"
            | "currentobject"
            | "параметрызаписи"
            | "writeparameters"
            | "этотобъект"
            | "thisobject"
            | "объект"
            | "object"
            | "данныерасшифровки"
    )
}

/// Marker structure for a form attribute of type `ДинамическийСписок`.
/// Parameters and filter elements are modeled by the interpreter keyed by
/// the attribute name.
fn marker_value(kind: &str, name: &str) -> Value {
    let mut s = BTreeMap::new();
    s.insert(MARKER_KEY.to_string(), Value::String(kind.to_string()));
    s.insert(NAME_KEY.to_string(), Value::String(name.to_string()));
    s.insert("Имя".to_string(), Value::String(name.to_string()));
    Value::Structure(s)
}

fn dynamic_list_value(name: &str) -> Value {
    marker_value("ДинамическийСписок", name)
}

/// Marker structure with an explicit type kind and default properties.
fn typed_marker_value(kind: &str, fields: &[(&str, Value)]) -> Value {
    let mut s = BTreeMap::new();
    s.insert(MARKER_KEY.to_string(), Value::String(kind.to_string()));
    for (key, value) in fields {
        s.insert((*key).to_string(), value.clone());
    }
    Value::Structure(s)
}

/// Value the interpreter expects for an initialized form attribute of a
/// decoded layout type. Platform objects are modeled as marker structures
/// with their canonical BSL type kind; references default to an empty
/// reference; primitives use their 1C defaults; unions, `Any` and unresolved
/// metadata GUIDs intentionally stay `Неопределено` (explicit, not guessed).
fn default_value_for_form_type(ty: &FormType, name: &str) -> Value {
    const TYPES_KEY: &str = "\u{1}1c_types";
    match ty {
        FormType::Any
        | FormType::UnknownRef { .. }
        | FormType::UnknownText(_)
        | FormType::Composite(_)
        | FormType::ValueTable
        | FormType::SpreadsheetDocument => Value::Undefined,
        FormType::String { .. } => Value::String(String::new()),
        FormType::Number { .. } => Value::Number(0.0),
        FormType::Date => Value::Date(String::new()),
        FormType::Boolean => Value::Bool(false),
        FormType::Uuid => marker_value("УникальныйИдентификатор", name),
        FormType::ValueList => marker_value("СписокЗначений", name),
        FormType::ValueTree => marker_value("ДеревоЗначений", name),
        FormType::DynamicList => dynamic_list_value(name),
        FormType::Structure => Value::Structure(BTreeMap::new()),
        FormType::FixedStructure => typed_marker_value("ФиксированнаяСтруктура", &[]),
        FormType::Array | FormType::FixedArray => Value::Array(Vec::new()),
        FormType::Map | FormType::FixedMap => Value::Map(Vec::new()),
        FormType::Color => typed_marker_value(
            "Цвет",
            &[
                ("Красный", Value::Number(0.0)),
                ("Зеленый", Value::Number(0.0)),
                ("Синий", Value::Number(0.0)),
            ],
        ),
        FormType::Font => typed_marker_value(
            "Шрифт",
            &[
                ("Имя", Value::String(String::new())),
                ("Размер", Value::Number(0.0)),
                ("Жирный", Value::Bool(false)),
                ("Наклонный", Value::Bool(false)),
                ("Подчеркнутый", Value::Bool(false)),
                ("Зачеркнутый", Value::Bool(false)),
            ],
        ),
        FormType::TypeDescription => typed_marker_value(
            "ОписаниеТипов",
            &[(TYPES_KEY, Value::Array(Vec::new()))],
        ),
        FormType::FormattedString => typed_marker_value(
            "ФорматированнаяСтрока",
            &[
                ("Части", Value::Array(Vec::new())),
                ("Текст", Value::String(String::new())),
            ],
        ),
        FormType::FormattedDocument => typed_marker_value("ФорматированныйДокумент", &[]),
        FormType::TextDocument => typed_marker_value(
            "ТекстовыйДокумент",
            &[("Текст", Value::String(String::new()))],
        ),
        FormType::StandardPeriod => typed_marker_value(
            "СтандартныйПериод",
            &[
                ("ДатаНачала", Value::Date(String::new())),
                ("ДатаОкончания", Value::Date(String::new())),
                ("Вариант", Value::Undefined),
            ],
        ),
        FormType::SettingsComposer => {
            typed_marker_value("КомпоновщикНастроекКомпоновкиДанных", &[])
        }
        FormType::CatalogRef | FormType::DocumentRef | FormType::ObjectRef => {
            Value::Ref(crate::core::Ref::new("", ""))
        }
        FormType::Ref { object } => Value::Ref(crate::core::Ref::new(object, "")),
    }
}

/// Builds a marker structure equivalent to `Новый ТабличныйДокумент`.
fn spreadsheet_value(areas: Vec<Value>) -> Value {
    let mut s = BTreeMap::new();
    s.insert(
        MARKER_KEY.to_string(),
        Value::String("ТабличныйДокумент".to_string()),
    );
    s.insert("Области".to_string(), Value::Array(areas));
    Value::Structure(s)
}

fn is_spreadsheet_structure(s: &BTreeMap<String, Value>) -> bool {
    s.get(MARKER_KEY)
        .and_then(|v| v.as_str())
        .map(|kind| names_eq(kind, "ТабличныйДокумент") || names_eq(kind, "SpreadsheetDocument"))
        .unwrap_or(false)
        && s.get("Области").map(|v| matches!(v, Value::Array(_))).unwrap_or(false)
}

/// Serializes an empty `ТаблицаЗначений` with the given columns in the
/// interpreter's internal string format (`ЗначениеИзСтрокиВнутр`).
fn internal_empty_table(columns: &[String]) -> String {
    let mut out = format!("v{}:0:", columns.len());
    for col in columns {
        out.push_str(&format!("{}:{}", col.chars().count(), col));
    }
    out
}

/// Builds the default elements/attributes of an object form from its
/// metadata (object attributes as fields, tabular sections as tables).
fn default_form_elements(obj: &MetadataObject) -> (Vec<FormElement>, Vec<FormAttribute>) {
    let mut elements = Vec::new();
    let mut attributes = Vec::new();
    for a in &obj.attributes {
        attributes.push(FormAttribute {
            name: a.name.clone(),
            ty: Some(a.ty.clone()),
            main: false,
        });
        let title = if a.synonym.trim().is_empty() {
            a.name.clone()
        } else {
            a.synonym.clone()
        };
        elements.push(FormElement::field(&a.name, &a.name, &title));
    }
    for ts in &obj.tabular_sections {
        attributes.push(FormAttribute {
            name: ts.name.clone(),
            ty: None,
            main: false,
        });
        let mut cols = Vec::new();
        for a in &ts.attributes {
            let title = if a.synonym.trim().is_empty() {
                a.name.clone()
            } else {
                a.synonym.clone()
            };
            cols.push(FormElement::field(
                &a.name,
                &format!("{}.{}", ts.name, a.name),
                &title,
            ));
        }
        elements.push(FormElement {
            name: ts.name.clone(),
            kind: ElementKind::Table,
            data_path: ts.name.clone(),
            title: if ts.synonym.trim().is_empty() {
                ts.name.clone()
            } else {
                ts.synonym.clone()
            },
            children: cols,
            visible: true,
        });
    }
    (elements, attributes)
}

fn empty_model(obj: &MetadataObject, kind: FormKind) -> FormModel {
    FormModel {
        object: obj.name.clone(),
        object_kind: obj.kind.clone(),
        kind,
        title: if obj.synonym.trim().is_empty() {
            obj.name.clone()
        } else {
            obj.synonym.clone()
        },
        attributes: Vec::new(),
        elements: Vec::new(),
        list_columns: Vec::new(),
        dynamic_list: false,
        commands: Vec::new(),
        events: BTreeMap::new(),
        command_handlers: BTreeMap::new(),
        module: String::new(),
        layout_geometry: BTreeMap::new(),
        appearance: ConditionalAppearance::default(),
        groups: Vec::new(),
        module_error: None,
    }
}

/// Adds form commands for zero-argument module procedures (used by the
/// generated default form so its command bar is populated).
fn add_commands_from_zero_arg_procedures(model: &mut FormModel, source: &str) {
    let Ok(module) = crate::lang::parse_module(source) else {
        return;
    };
    for f in &module.functions {
        if f.params.is_empty() && !f.is_function {
            if model
                .commands
                .iter()
                .any(|c| names_eq(&c.name, &f.name) || names_eq(&c.action, &f.name))
            {
                continue;
            }
            model.commands.push(FormCommand {
                name: f.name.clone(),
                title: f.name.clone(),
                action: f.name.to_lowercase(),
                enabled_when: None,
            });
        }
    }
}

/// Adds form commands for `Команда<Name>` procedures that are not represented
/// by a layout button/command (so the form screen can still invoke them).
fn add_module_command_handlers(model: &mut FormModel) {
    let mut additions: Vec<FormCommand> = Vec::new();
    for (suffix_lower, handler) in &model.command_handlers {
        let lower = handler.to_lowercase();
        let prefix_len = if lower.starts_with("команда") {
            "команда".len()
        } else if lower.starts_with("command") {
            "command".len()
        } else {
            continue;
        };
        let rest = &handler[prefix_len..];
        if rest.is_empty() {
            continue;
        }
        let exists = model.commands.iter().any(|c| {
            names_eq(&c.name, rest)
                || names_eq(&c.action, suffix_lower)
                || names_eq(&c.name, handler.as_str())
        }) || additions
            .iter()
            .any(|c| names_eq(&c.name, rest) || names_eq(&c.action, suffix_lower));
        if exists {
            continue;
        }
        additions.push(FormCommand {
            name: rest.to_string(),
            title: rest.to_string(),
            action: suffix_lower.clone(),
            enabled_when: None,
        });
    }
    model.commands.extend(additions);
}

/// Resolves a layout `#<guid>` metadata reference through the configuration's
/// metadata type-GUID map (exposed from the loader) with a fallback to
/// descriptor GUIDs in `Configuration::metadata_refs`.
fn resolve_form_type_guid(guid: &str, config: &Configuration) -> Option<String> {
    config.resolve_form_type_guid(guid).map(str::to_string)
}

fn hints_from_form(
    form: Option<&FormMeta>,
    config: &Configuration,
) -> BTreeMap<String, AttrHint> {
    let mut hints = BTreeMap::new();
    let Some(layout) = form.and_then(|f| f.layout.as_ref()) else {
        return hints;
    };
    for attr in &layout.attributes {
        let hint_text = attr.ty_hint.clone().unwrap_or_default().to_lowercase();
        let ty = attr.form_type_with_resolver(|guid| resolve_form_type_guid(guid, config));
        let columns: Vec<String> = attr.columns.iter().map(|c| c.name.clone()).collect();
        let spreadsheet = ty == FormType::SpreadsheetDocument
            || hint_text.contains("табличныйдокумент")
            || hint_text.contains("spreadsheet")
            || hint_text == SPREADSHEET_TYPE_GUID;
        let dynamic_list = ty == FormType::DynamicList
            || hint_text.contains("dynamiclist")
            || hint_text.contains("динамическийсписок");
        let value_list = ty == FormType::ValueList
            || hint_text.contains("списокзначений")
            || hint_text.contains("valuelist")
            || hint_text == VALUE_LIST_TYPE_GUID;
        let value_tree = ty == FormType::ValueTree
            || hint_text.contains("деревозначений")
            || hint_text.contains("valuetree")
            || hint_text == VALUE_TREE_TYPE_GUID;
        let uuid = ty == FormType::Uuid || hint_text == UUID_TYPE_GUID || hint_text == "uuid";
        let table = !spreadsheet
            && !dynamic_list
            && (ty == FormType::ValueTable
                || hint_text.contains("таблицазначений")
                || hint_text.contains("valuetable")
                || hint_text == TABLE_VALUE_TYPE_GUID
                || (!columns.is_empty()
                    && !hint_text.contains("dynamiclist")
                    && !hint_text.contains("динамическийсписок")));
        let record_manager_register = match &ty {
            FormType::Ref { object } => config
                .objects
                .iter()
                .find(|o| o.kind == ObjectKind::InformationRegister && names_eq(&o.name, object))
                .map(|o| o.name.clone()),
            _ => None,
        };
        hints.insert(
            attr.name.to_lowercase(),
            AttrHint {
                ty,
                spreadsheet,
                table,
                dynamic_list,
                value_list,
                value_tree,
                uuid,
                columns,
                record_manager_register,
            },
        );
    }
    hints
}

fn build_default_model(obj: &MetadataObject) -> FormModel {
    let (elements, attributes) = default_form_elements(obj);
    let mut model = empty_model(obj, FormKind::Item);
    model.elements = elements;
    model.attributes = attributes;
    if !obj.module.trim().is_empty() {
        add_commands_from_zero_arg_procedures(&mut model, &obj.module);
        if let Err(e) = model.attach_module(&obj.module) {
            model.module = obj.module.clone();
            model.module_error = Some(e);
        }
        add_module_command_handlers(&mut model);
    }
    model
}

fn build_configured_model(
    obj: &MetadataObject,
    form: &FormMeta,
    config: &Configuration,
) -> FormModel {
    let mut model = empty_model(obj, form.kind);
    model.apply_layout_with_resolver(form, |guid| resolve_form_type_guid(guid, config));
    // Expose object attributes that the layout did not declare.
    for a in &obj.attributes {
        if !model.attributes.iter().any(|x| names_eq(&x.name, &a.name)) {
            model.attributes.push(FormAttribute {
                name: a.name.clone(),
                ty: Some(a.ty.clone()),
                main: false,
            });
        }
    }
    // A configured form without a parsed layout still gets a working screen
    // built from the object attributes instead of an empty one.
    if model.elements.is_empty() && model.groups.is_empty() {
        let (elements, attributes) = default_form_elements(obj);
        model.elements = elements;
        for a in attributes {
            if !model.attributes.iter().any(|x| names_eq(&x.name, &a.name)) {
                model.attributes.push(a);
            }
        }
    }
    // If the form has no module of its own, expose/run the object module
    // (its procedures and matching events).
    let form_has_module = !form.module.trim().is_empty()
        || form
            .layout
            .as_ref()
            .map(|l| !l.module.trim().is_empty())
            .unwrap_or(false);
    if !form_has_module && !obj.module.trim().is_empty() {
        add_commands_from_zero_arg_procedures(&mut model, &obj.module);
        if let Err(e) = model.attach_module(&obj.module) {
            model.module = obj.module.clone();
            model.module_error = Some(e);
        }
    }
    add_module_command_handlers(&mut model);
    model
}

fn build_model_for(
    obj: &MetadataObject,
    form_name: Option<&str>,
    config: &Configuration,
) -> Result<
    (
        FormModel,
        Option<String>,
        bool,
        BTreeMap<String, AttrHint>,
        Vec<(String, Value)>,
        BTreeMap<String, String>,
        BTreeMap<String, String>,
    ),
    FormError,
> {
    let chosen_form = match form_name {
        Some(name) => {
            let found = obj
                .forms
                .iter()
                .find(|f| names_eq(&f.name, name))
                .ok_or_else(|| FormError::BadField(format!("форма не найдена: {}", name)))?;
            Some(found)
        }
        None => obj.forms.first(),
    };
    match chosen_form {
        Some(form) => {
            let model = build_configured_model(obj, form, config);
            let hints = hints_from_form(Some(form), config);
            let mut parameters = Vec::new();
            let mut attribute_titles = BTreeMap::new();
            let mut parameter_titles = BTreeMap::new();
            if let Some(layout) = form.layout.as_ref() {
                for attr in &layout.attributes {
                    let title = attr
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(attr.name.as_str());
                    attribute_titles.insert(attr.name.to_lowercase(), title.to_string());
                }
                for param in &layout.parameters {
                    let ty = param.form_type_with_resolver(|g| {
                        config.resolve_form_type_guid(g).map(str::to_string)
                    });
                    let default = default_value_for_form_type(&ty, &param.name);
                    parameters.push((param.name.clone(), default));
                    let title = param
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(param.name.as_str());
                    parameter_titles.insert(param.name.to_lowercase(), title.to_string());
                }
            }
            Ok((
                model,
                Some(form.name.clone()),
                false,
                hints,
                parameters,
                attribute_titles,
                parameter_titles,
            ))
        }
        None => Ok((
            build_default_model(obj),
            None,
            true,
            BTreeMap::new(),
            Vec::new(),
            BTreeMap::new(),
            BTreeMap::new(),
        )),
    }
}

impl ObjectForm {
    /// Opens a managed form of an arbitrary metadata object.
    ///
    /// `form_name = None` selects the first configured form, or generates a
    /// default form with the object attributes when the object has no forms.
    /// Server events `ПриСозданииНаСервере` and `ПриОткрытии` are executed
    /// immediately; their errors are kept in [`Self::open_error`] and messages
    /// so the screen can still be shown and inspected.
    pub fn open(
        db: &mut Db,
        object_name: &str,
        form_name: Option<&str>,
    ) -> Result<ObjectForm, FormError> {
        Self::open_with_parameters(db, object_name, form_name, BTreeMap::new())
    }

    /// Opens a managed form like [`Self::open`], supplying the initial form
    /// parameters (`Параметры.<name>`) visible to `ПриСозданииНаСервере`.
    pub fn open_with_parameters(
        db: &mut Db,
        object_name: &str,
        form_name: Option<&str>,
        parameters: BTreeMap<String, Value>,
    ) -> Result<ObjectForm, FormError> {
        let obj = resolve_metadata_object(&db.config, object_name, form_name)
            .cloned()
            .ok_or_else(|| FormError::Db(DbError::ObjectNotFound(object_name.to_string())))?;
        let (model, chosen, default_form, hints, declared_parameters, attribute_titles, parameter_titles) =
            build_model_for(&obj, form_name, &db.config)?;
        let form_kind = chosen.as_deref().and_then(|name| {
            obj.forms
                .iter()
                .find(|f| names_eq(&f.name, name))
                .map(|f| f.kind)
        });
        let mut form = ObjectForm {
            object: obj.name.clone(),
            object_kind: obj.kind.clone(),
            form_name: chosen,
            default_form,
            model,
            attributes: BTreeMap::new(),
            attribute_tables: BTreeMap::new(),
            parameters: BTreeMap::new(),
            attribute_titles,
            parameter_titles,
            object_properties: BTreeMap::new(),
            object_module_error: None,
            procedures: Vec::new(),
            messages: Vec::new(),
            last_error: None,
            open_error: None,
            cancelled: false,
            closed: false,
            result_table: None,
            result_styled: None,
            result_source: None,
            dcs_selected_variants: BTreeMap::new(),
            dcs_parameter_inputs: BTreeMap::new(),
            internal: BTreeMap::new(),
            params_by_name: BTreeMap::new(),
            object_module_source: obj.module.clone(),
            form_kind,
        };
        for (name, value) in declared_parameters {
            if !name.trim().is_empty() {
                form.parameters.insert(name, value);
            }
        }
        for (name, value) in parameters {
            form.set_parameter(&name, value);
        }
        if let Some(kind) = form.form_kind {
            for (name, value) in standard_form_parameters(kind, &form.object_kind, &form.object) {
                if !form.parameters.keys().any(|k| names_eq(k, name)) {
                    form.parameters.insert(name.to_string(), value);
                }
            }
        }
        for name in referenced_form_parameters(&form.model.module) {
            if !form.parameters.keys().any(|k| names_eq(k, &name)) {
                form.parameters.insert(name, Value::Undefined);
            }
        }
        form.init_state(&hints);
        let binding_obj = form
            .model
            .attributes
            .iter()
            .find(|a| a.main && is_object_binding_name(&a.name))
            .and_then(|a| match &a.ty {
                Some(crate::meta::TypeDef::Ref { object }) => db
                    .config
                    .objects
                    .iter()
                    .find(|o| names_eq(&o.name, object)),
                _ => None,
            })
            .unwrap_or(&obj);
        form.init_object_binding(&obj, binding_obj);
        form.run_initial_events(db);
        Ok(form)
    }

    /// Opens the generated default form of an object (object attributes as
    /// fields, tabular sections as tables, zero-argument module procedures as
    /// commands), even when the object has configured forms.
    pub fn open_default(db: &mut Db, object_name: &str) -> Result<ObjectForm, FormError> {
        let obj = resolve_metadata_object(&db.config, object_name, None)
            .cloned()
            .ok_or_else(|| FormError::Db(DbError::ObjectNotFound(object_name.to_string())))?;
        let model = build_default_model(&obj);
        let mut form = ObjectForm {
            object: obj.name.clone(),
            object_kind: obj.kind.clone(),
            form_name: None,
            default_form: true,
            model,
            attributes: BTreeMap::new(),
            attribute_tables: BTreeMap::new(),
            parameters: BTreeMap::new(),
            attribute_titles: BTreeMap::new(),
            parameter_titles: BTreeMap::new(),
            object_properties: BTreeMap::new(),
            object_module_error: None,
            procedures: Vec::new(),
            messages: Vec::new(),
            last_error: None,
            open_error: None,
            cancelled: false,
            closed: false,
            result_table: None,
            result_styled: None,
            result_source: None,
            dcs_selected_variants: BTreeMap::new(),
            dcs_parameter_inputs: BTreeMap::new(),
            internal: BTreeMap::new(),
            params_by_name: BTreeMap::new(),
            object_module_source: obj.module.clone(),
            form_kind: None,
        };
        form.init_state(&BTreeMap::new());
        form.init_object_binding(&obj, &obj);
        form.run_initial_events(db);
        Ok(form)
    }

    /// Binds the modeled owner object marker to standard object form
    /// attributes (`Объект`, `ОбработкаОбъект`, `ОтчетОбъект`, ...) and seeds
    /// object properties from the metadata attributes of the object.
    fn init_object_binding(&mut self, obj: &MetadataObject, binding_obj: &MetadataObject) {
        let marker = object_marker_value(&binding_obj.name);
        let binding_names: Vec<String> = self
            .model
            .attributes
            .iter()
            .map(|a| a.name.clone())
            .chain(self.attributes.keys().cloned().collect::<Vec<_>>())
            .filter(|name| is_object_binding_name(name))
            .collect();
        for name in binding_names {
            if is_valid_ident(&name) {
                self.attributes.insert(name, marker.clone());
            }
        }
        for attr in &binding_obj.attributes {
            let value = attr.ty.default_value();
            self.object_properties
                .entry(attr.name.clone())
                .or_insert(value);
        }
        // Standard owner-object properties of referenceable objects. Forms
        // commonly test `Объект.Ссылка.Пустая()` or read `ПометкаУдаления` /
        // `ЭтоГруппа` before any record is bound; without them the marker
        // property lookup fails with `поле не найдено`.
        if matches!(
            binding_obj.kind,
            ObjectKind::Catalog
                | ObjectKind::Document
                | ObjectKind::BusinessProcess
                | ObjectKind::Task
                | ObjectKind::ChartOfAccounts
                | ObjectKind::ChartOfCharacteristicTypes
                | ObjectKind::ChartOfCalculationTypes
                | ObjectKind::ExchangePlan
        ) {
            for (name, value) in [
                (
                    "Ссылка",
                    Value::Ref(crate::core::Ref::new(&binding_obj.name, "")),
                ),
                ("ПометкаУдаления", Value::Bool(false)),
                ("Предопределенный", Value::Bool(false)),
                ("ЭтоГруппа", Value::Bool(false)),
                ("Владелец", Value::Undefined),
                ("Родитель", Value::Undefined),
                ("Номер", Value::String(String::new())),
                ("Дата", Value::Date(String::new())),
                ("Наименование", Value::String(String::new())),
                ("Автор", Value::Undefined),
            ] {
                self.object_properties
                    .entry(name.to_string())
                    .or_insert(value);
            }
        }
        if binding_obj.kind == ObjectKind::Task {
            let business_process = if obj.kind == ObjectKind::BusinessProcess {
                Value::Ref(crate::core::Ref::new(&obj.name, ""))
            } else {
                Value::Undefined
            };
            for (name, value) in [
                ("БизнесПроцесс", business_process),
                ("Выполнена", Value::Bool(false)),
                ("Завершена", Value::Bool(false)),
                ("ТочкаМаршрута", Value::Undefined),
            ] {
                self.object_properties
                    .entry(name.to_string())
                    .or_insert(value);
            }
        }
        if binding_obj.kind == ObjectKind::BusinessProcess {
            for (name, value) in [
                ("Стартован", Value::Bool(false)),
                ("Завершен", Value::Bool(false)),
                ("ВедущаяЗадача", Value::Undefined),
                ("ВедущийУзел", Value::Undefined),
            ] {
                self.object_properties
                    .entry(name.to_string())
                    .or_insert(value);
            }
        }
        // Modeled default for object tabular sections: an empty collection so
        // `Для Каждого ... Из Объект.<ТабличнаяЧасть>` behaves like an empty
        // table instead of failing on Неопределено. The interpreter registry
        // owns real `ТаблицаЗначений` handles per run, so the host-side object
        // marker carries an empty Массив (iteration and Количество work).
        for section in &binding_obj.tabular_sections {
            self.object_properties
                .entry(section.name.clone())
                .or_insert_with(|| Value::Array(Vec::new()));
        }
        for (name, value) in &self.object_properties {
            let key = name.to_lowercase();
            let known_attribute = self
                .model
                .attributes
                .iter()
                .any(|a| names_eq(&a.name, name))
                || self.attributes.keys().any(|k| names_eq(k, name));
            if known_attribute && !is_object_binding_name(&key) {
                self.attributes
                    .entry(name.clone())
                    .or_insert_with(|| value.clone());
            }
        }
    }

    fn init_state(&mut self, hints: &BTreeMap<String, AttrHint>) {
        let parsed = if self.model.module.trim().is_empty() {
            None
        } else {
            match crate::lang::parse_module(&self.model.module) {
                Ok(module) => Some(module),
                Err(e) => {
                    if self.model.module_error.is_none() {
                        self.model.module_error = Some(e);
                    }
                    None
                }
            }
        };
        if let Some(module) = &parsed {
            for f in &module.functions {
                self.procedures.push(FormProcedureInfo {
                    name: f.name.clone(),
                    is_function: f.is_function,
                    params: f.params.len(),
                });
                self.params_by_name
                    .insert(f.name.to_lowercase(), f.params.clone());
            }
        }
        // Export routines of the object module are callable from the form
        // module and via `ЭтотОбъект` / `ОбработкаОбъект` / `ОтчетОбъект`.
        if !self.object_module_source.trim().is_empty() {
            match crate::lang::parse_module(&self.object_module_source) {
                Ok(module) => {
                    self.object_module_error = None;
                    for f in &module.functions {
                        if !f.exported {
                            continue;
                        }
                        if !self
                            .procedures
                            .iter()
                            .any(|p| names_eq(&p.name, &f.name))
                        {
                            self.procedures.push(FormProcedureInfo {
                                name: f.name.clone(),
                                is_function: f.is_function,
                                params: f.params.len(),
                            });
                            self.params_by_name
                                .entry(f.name.to_lowercase())
                                .or_insert_with(|| f.params.clone());
                        }
                    }
                }
                Err(e) => {
                    self.object_module_error = Some(e);
                }
            }
        }
        let declared: Vec<(String, Option<Value>)> = self
            .model
            .attributes
            .iter()
            .map(|a| (a.name.clone(), a.ty.as_ref().map(|t| t.default_value())))
            .collect();
        for (name, default) in declared {
            if !is_valid_ident(&name) {
                continue;
            }
            let lower = name.to_lowercase();
            let hint = hints.get(&lower).cloned();
            if let Some(hint) = hint {
                if hint.spreadsheet {
                    self.attributes
                        .insert(name, spreadsheet_value(Vec::new()));
                } else if hint.dynamic_list {
                    self.attributes.insert(name.clone(), dynamic_list_value(&name));
                } else if hint.value_list {
                    self.attributes.insert(name.clone(), marker_value("СписокЗначений", &name));
                } else if hint.value_tree {
                    self.attributes.insert(name.clone(), marker_value("ДеревоЗначений", &name));
                } else if hint.uuid {
                    self.attributes
                        .insert(name.clone(), marker_value("УникальныйИдентификатор", &name));
                } else if hint.table {
                    let internal = internal_empty_table(&hint.columns);
                    self.internal.insert(lower, internal.clone());
                    if let Some(decoded) = parse_internal_table(&internal) {
                        self.attribute_tables
                            .insert(name.clone(), decoded);
                    }
                    // Real `ТаблицаЗначений` runtime value (with the declared
                    // columns from the layout) instead of a descriptive string.
                    self.attributes.insert(
                        name,
                        Value::ValueTable(TABLE_ATTRIBUTE_PLACEHOLDER_ID),
                    );
                } else if let Some(register) = &hint.record_manager_register {
                    let mut s = BTreeMap::new();
                    s.insert(
                        MARKER_KEY.to_string(),
                        Value::String("МенеджерЗаписи".to_string()),
                    );
                    s.insert(NAME_KEY.to_string(), Value::String(register.clone()));
                    s.insert(
                        format!("{}_kind", NAME_KEY),
                        Value::String("information".to_string()),
                    );
                    self.attributes.insert(name, Value::Structure(s));
                } else {
                    self.attributes
                        .insert(name.clone(), default_value_for_form_type(&hint.ty, &name));
                }
            } else {
                self.attributes
                    .insert(name, default.unwrap_or(Value::Undefined));
            }
        }
        if let Some(module) = &parsed {
            for v in &module.vars {
                if is_valid_ident(v)
                    && !self.attributes.keys().any(|k| names_eq(k, v))
                {
                    self.attributes.insert(v.clone(), Value::Undefined);
                }
            }
        }
        // Standard managed-form properties (declared by the platform, not in
        // the layout attribute table): modeled defaults `Модифицированность =
        // Ложь`, `ТолькоПросмотр = Ложь`, `ОписаниеОповещенияОЗакрытии =
        // Неопределено`. `РежимОткрытияОкнаФормы` is a global enumeration
        // handled by the interpreter, not a form attribute.
        for (name, default) in [
            ("Модифицированность", Value::Bool(false)),
            ("ТолькоПросмотр", Value::Bool(false)),
            ("ОписаниеОповещенияОЗакрытии", Value::Undefined),
        ] {
            if let Some((_, existing)) = self
                .attributes
                .iter_mut()
                .find(|(k, _)| names_eq(k, name))
            {
                if matches!(existing, Value::Undefined) && matches!(default, Value::Bool(_)) {
                    *existing = default;
                }
                continue;
            }
            self.attributes.insert(name.to_string(), default);
        }
    }

    /// Runs the standard server events of a newly opened form.
    fn run_initial_events(&mut self, db: &mut Db) {
        self.messages.clear();
        self.last_error = None;
        self.open_error = None;
        self.cancelled = false;
        for event in [FormEvent::CreateAtServer, FormEvent::OnOpen] {
            let Some(handler) = self.event_handler_present(event) else {
                continue;
            };
            let tail = self.event_tail(&handler, event);
            if let Err(e) = self.run_source(db, &tail) {
                self.open_error = Some(match e {
                    FormError::Cancelled(_) => {
                        format!("{}: открытие отменено (Отказ)", event.handler_name())
                    }
                    other => other.to_string(),
                });
                break;
            }
        }
    }

    fn event_handler_present(&self, event: FormEvent) -> Option<String> {
        if let Some(handler) = self.model.event_handler(event) {
            if let Some(info) = self.find_procedure(handler) {
                return Some(info.name.clone());
            }
        }
        for alias in event.aliases() {
            if let Some(info) = self.find_procedure(alias) {
                return Some(info.name.clone());
            }
        }
        None
    }

    /// Case-insensitive lookup of a module procedure.
    pub fn find_procedure(&self, name: &str) -> Option<&FormProcedureInfo> {
        self.procedures
            .iter()
            .find(|p| names_eq(&p.name, name))
    }

    /// Names of module procedures (convenience for the screen and tests).
    pub fn procedure_names(&self) -> Vec<String> {
        self.procedures.iter().map(|p| p.name.clone()).collect()
    }

    /// First zero-argument procedure of the attached module, if any.
    pub fn first_no_arg_procedure(&self) -> Option<&FormProcedureInfo> {
        self.procedures
            .iter()
            .find(|p| !p.is_function && p.params == 0)
    }

    /// Form attributes (plus module variables/runtime globals) that currently
    /// have a value, in declaration order.
    pub fn attribute_names(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut push = |name: &str| {
            if !out.iter().any(|n| names_eq(n, name)) {
                out.push(name.to_string());
            }
        };
        for a in &self.model.attributes {
            push(&a.name);
        }
        for k in self.attributes.keys() {
            push(k);
        }
        out
    }

    fn canonical_name(&self, lower: &str) -> String {
        if let Some(attr) = self
            .model
            .attributes
            .iter()
            .find(|a| a.name.to_lowercase() == lower)
        {
            return attr.name.clone();
        }
        if let Some(existing) = self
            .attributes
            .keys()
            .find(|k| k.to_lowercase() == lower)
        {
            return existing.clone();
        }
        if let Some(existing) = self
            .attribute_tables
            .keys()
            .find(|k| k.to_lowercase() == lower)
        {
            return existing.clone();
        }
        lower.to_string()
    }

    /// Sets one form parameter, preserving the spelling of declared
    /// parameters (case-insensitive match).
    pub fn set_parameter(&mut self, name: &str, value: Value) {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return;
        }
        let canonical = self
            .parameters
            .keys()
            .find(|k| names_eq(k, trimmed))
            .cloned()
            .unwrap_or_else(|| trimmed.to_string());
        self.parameters.insert(canonical, value);
    }

    /// Value of one form parameter (case-insensitive).
    pub fn parameter(&self, name: &str) -> Option<&Value> {
        self.parameters
            .iter()
            .find(|(k, _)| names_eq(k, name))
            .map(|(_, v)| v)
    }

    /// Value of a modeled owner-object property.
    pub fn object_property(&self, name: &str) -> Option<&Value> {
        self.object_properties
            .iter()
            .find(|(k, _)| names_eq(k, name))
            .map(|(_, v)| v)
    }

    /// Value of a form attribute / form variable (case-insensitive).
    pub fn get(&self, name: &str) -> Option<&Value> {
        if let Some((_, value)) = self
            .attributes
            .iter()
            .find(|(k, _)| names_eq(k, name))
        {
            return Some(value);
        }
        None
    }

    /// 1C-style accessor for a form attribute: returns the value or
    /// `Неопределено` when the attribute is absent.
    pub fn rekvizit(&self, name: &str) -> Value {
        self.get(name).cloned().unwrap_or(Value::Undefined)
    }

    /// Sets a form attribute value from the host code (the value is injected
    /// into the module on the next run). Unknown names are added as runtime
    /// attributes.
    pub fn set(&mut self, name: &str, value: Value) {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return;
        }
        let lower = trimmed.to_lowercase();
        let canonical = self
            .attributes
            .keys()
            .find(|k| k.to_lowercase() == lower)
            .cloned()
            .or_else(|| {
                self.model
                    .attributes
                    .iter()
                    .find(|a| a.name.to_lowercase() == lower)
                    .map(|a| a.name.clone())
            })
            .unwrap_or_else(|| trimmed.to_string());
        self.internal.remove(&canonical.to_lowercase());
        self.attribute_tables.remove(&canonical);
        self.attributes.insert(canonical, value);
    }

    /// Table value of an attribute (`ТаблицаЗначений` or `ТабличныйДокумент`).
    pub fn table(&self, name: &str) -> Option<&ReportTable> {
        self.attribute_tables
            .iter()
            .find(|(k, _)| names_eq(k, name))
            .map(|(_, t)| t)
    }

    /// Names of the data composition schema (СКД) templates attached to the
    /// form's object in the configuration metadata.
    pub fn data_composition_templates(&self, db: &Db) -> Vec<String> {
        db.config
            .data_composition_templates(&self.object)
            .iter()
            .map(|template| template.name.clone())
            .collect()
    }

    /// Executes the first data composition schema (СКД) template of the form's
    /// object against `db` and publishes its result as
    /// [`Self::result_table`] (with [`Self::result_source`] naming the
    /// template). The first settings variant is used; use
    /// [`Self::run_data_composition_variant`] to select another template or
    /// variant. Errors are stored in [`Self::last_error`] and returned.
    pub fn run_data_composition(&mut self, db: &mut Db) -> Result<(), FormError> {
        self.run_data_composition_variant(db, None, None)
    }

    /// Executes a data composition schema (СКД) report of the form's object,
    /// selecting the template by name (or the first one) and the settings
    /// variant by index (or the first one).
    pub fn run_data_composition_variant(
        &mut self,
        db: &mut Db,
        template_name: Option<&str>,
        variant: Option<usize>,
    ) -> Result<(), FormError> {
        self.run_data_composition_with(db, template_name, variant, &BTreeMap::new())
    }

    /// Parsed data composition report of the form's object for a template
    /// name (or the first template), including its schema and settings XML.
    pub fn data_composition_report(
        &self,
        db: &Db,
        template_name: Option<&str>,
    ) -> Result<crate::query::dcs::DcsReport, FormError> {
        let template = match template_name {
            Some(name) => db
                .config
                .data_composition_template_named(&self.object, name),
            None => db.config.data_composition_template(&self.object),
        };
        let Some(template) = template else {
            return Err(FormError::Module(format!(
                "у объекта «{}» нет схемы компоновки данных",
                self.object
            )));
        };
        crate::query::dcs::DcsReport::from_template(template).map_err(|error| {
            let message = error.to_string();
            FormError::Module(message)
        })
    }

    /// Settings variant names of a DCS template (or of the first template).
    pub fn data_composition_variants(
        &self,
        db: &Db,
        template_name: Option<&str>,
    ) -> Vec<String> {
        match self.data_composition_report(db, template_name) {
            Ok(report) => {
                if report.variant_names().is_empty() {
                    (1..=report.variant_count())
                        .map(|index| format!("Вариант {}", index))
                        .collect()
                } else {
                    report.variant_names().to_vec()
                }
            }
            Err(_) => Vec::new(),
        }
    }

    /// Parameter definitions of a DCS template (or of the first template).
    pub fn data_composition_parameters(
        &self,
        db: &Db,
        template_name: Option<&str>,
    ) -> Vec<crate::query::dcs::ParameterDef> {
        self.data_composition_report(db, template_name)
            .map(|report| report.schema.parameters.clone())
            .unwrap_or_default()
    }

    /// Executes a data composition schema (СКД) report with explicit
    /// parameters (merged over schema defaults and settings data parameters)
    /// and the selected settings variant.
    pub fn run_data_composition_with(
        &mut self,
        db: &mut Db,
        template_name: Option<&str>,
        variant: Option<usize>,
        params: &BTreeMap<String, Value>,
    ) -> Result<(), FormError> {
        let report = match self.data_composition_report(db, template_name) {
            Ok(report) => report,
            Err(FormError::Module(message)) => {
                self.last_error = Some(message.clone());
                self.messages.push(message.clone());
                return Err(FormError::Module(message));
            }
            Err(error) => return Err(error),
        };
        match report.execute_and_settings(db, params, variant) {
            Ok((result, settings)) => {
                let styled = StyledReportTable::from_composition(&result, &settings);
                let table = ReportTable::from_composition(&result);
                let cols = table.columns.len();
                let rows = table.rows.len();
                let mut message = format!(
                    "СКД «{}» сформирована: строк {}, колонок {}",
                    report.name, rows, cols
                );
                if !params.is_empty() {
                    message.push_str(&format!(" (параметров: {})", params.len()));
                }
                self.messages.push(message);
                self.result_table = Some(table);
                self.result_styled = Some(styled);
                self.result_source = Some(format!("СКД «{}»", report.name));
                self.last_error = None;
                Ok(())
            }
            Err(error) => {
                let message = error.to_string();
                self.last_error = Some(message.clone());
                self.messages.push(message.clone());
                Err(FormError::Module(message))
            }
        }
    }

    /// Styled DCS result of the last run: replacement/formatted texts and the
    /// resolved per-cell appearance grid (colors, background, bold/italic,
    /// alignment, hidden rows/columns/cells). `None` when the last result did
    /// not come from a DCS variant.
    pub fn styled_result(&self) -> Option<&StyledReportTable> {
        self.result_styled.as_ref()
    }

    /// Plain table of the visible rows and columns for previews: hidden rows
    /// and columns of a styled DCS result are removed and hidden cells are
    /// blanked (replacement/format texts applied); falls back to
    /// [`Self::result_table`] for non-DCS results.
    pub fn visible_result_table(&self) -> Option<ReportTable> {
        if let Some(styled) = &self.result_styled {
            return Some(styled.visible_table());
        }
        self.result_table.clone()
    }

    /// CSV export of the last result: visible rows/columns with replacement
    /// and formatted texts for DCS results, plain table otherwise.
    pub fn result_export_csv(&self) -> Option<String> {
        if let Some(styled) = &self.result_styled {
            Some(styled.to_csv())
        } else {
            self.result_table.as_ref().map(|table| table.to_csv())
        }
    }

    /// HTML export of the last result with a document title: DCS results use
    /// the styled variant (inline colors/background, bold/italic, alignment,
    /// hidden rows/columns and hidden cells honored).
    pub fn result_export_html(&self, title: &str) -> Option<String> {
        if let Some(styled) = &self.result_styled {
            Some(styled.to_html_with_title(title))
        } else {
            self.result_table
                .as_ref()
                .map(|table| table.to_html_with_title(title))
        }
    }

    /// SpreadsheetML 2003 XML export of the last result: DCS results use the
    /// styled variant (one style per distinct cell appearance, hidden
    /// rows/columns omitted).
    pub fn result_export_spreadsheet_xml(&self, sheet_name: &str) -> Option<String> {
        if let Some(styled) = &self.result_styled {
            Some(styled.to_spreadsheet_xml_with_sheet_name(sheet_name))
        } else {
            self.result_table
                .as_ref()
                .map(|table| table.to_spreadsheet_xml_with_sheet_name(sheet_name))
        }
    }

    /// Handler name of a command if the form module or exported object-module
    /// routine can execute it.
    pub fn command_handler_for(&self, name_or_action: &str) -> Option<String> {
        let mut candidates: Vec<String> = Vec::new();
        if let Some(handler) = self.model.command_handler(name_or_action) {
            candidates.push(handler.to_string());
        }
        if let Some(cmd) = self.model.command(name_or_action) {
            for candidate in [
                cmd.name.clone(),
                cmd.action.clone(),
                format!("Команда{}", cmd.name),
                format!("Command{}", cmd.name),
                format!("Команда{}", cmd.action),
                format!("Command{}", cmd.action),
            ] {
                if !candidate.trim().is_empty() {
                    candidates.push(candidate);
                }
            }
        }
        candidates.push(name_or_action.to_string());
        for candidate in candidates {
            if let Some(info) = self.find_procedure(&candidate) {
                return Some(info.name.clone());
            }
        }
        None
    }

    /// Whether a command has a module handler or a built-in implementation.
    pub fn is_command_executable(&self, action: &str) -> bool {
        self.command_handler_for(action).is_some()
            || matches!(action.trim().to_lowercase().as_str(), "close" | "закрыть")
    }

    /// Commands shown in the form command bar: declared commands that actually
    /// do something (module handler or built-in close), in layout order.
    pub fn executable_commands(&self) -> Vec<FormCommand> {
        self.model
            .commands
            .iter()
            .filter(|c| {
                self.is_command_executable(&c.action) || self.is_command_executable(&c.name)
            })
            .cloned()
            .collect()
    }

    /// Display title of the form window.
    pub fn window_title(&self) -> String {
        let base = if self.model.title.trim().is_empty() {
            self.object.clone()
        } else {
            self.model.title.clone()
        };
        match self.form_name.as_deref() {
            Some(name) => format!("{} — форма «{}»", base, name),
            None => format!("{} — форма по умолчанию", base),
        }
    }

    /// Metadata kind prefix used in full managed-form names (as exposed by
    /// `ИмяФормы`): `Справочник`, `Документ`, `Отчет`, `Обработка`, ...
    fn kind_prefix(kind: &ObjectKind) -> Option<&'static str> {
        Some(match kind {
            ObjectKind::Catalog => "Справочник",
            ObjectKind::Document => "Документ",
            ObjectKind::DocumentJournal => "ЖурналДокументов",
            ObjectKind::BusinessProcess => "БизнесПроцесс",
            ObjectKind::Task => "Задача",
            ObjectKind::Enumeration => "Перечисление",
            ObjectKind::AccumulationRegister => "РегистрНакопления",
            ObjectKind::InformationRegister => "РегистрСведений",
            ObjectKind::Report => "Отчет",
            ObjectKind::DataProcessor => "Обработка",
            ObjectKind::Constant => "Константа",
            ObjectKind::ChartOfAccounts => "ПланСчетов",
            ObjectKind::ChartOfCharacteristicTypes => "ПланВидовХарактеристик",
            ObjectKind::ChartOfCalculationTypes => "ПланВидовРасчета",
            ObjectKind::AccountingRegister => "РегистрБухгалтерии",
            ObjectKind::CalculationRegister => "РегистрРасчета",
            ObjectKind::ExchangePlan => "ПланОбмена",
            ObjectKind::FilterCriterion => "КритерийОтбора",
            ObjectKind::Sequence => "Последовательность",
            ObjectKind::ExternalDataSource => "ВнешнийИсточникДанных",
        })
    }

    /// Full managed-form name (`<kind>.<object>.Форма.<form>`), e.g.
    /// `Документ.Заказ.Форма.ФормаДокумента`, matching `ИмяФормы` in 1C.
    /// Falls back to the short form name (or empty for generated forms) when
    /// the owner object kind has no modeled prefix.
    pub fn full_form_name(&self) -> String {
        let Some(name) = self
            .form_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        else {
            return self.form_name.clone().unwrap_or_default();
        };
        if name.contains(".Форма.") {
            return name.to_string();
        }
        match Self::kind_prefix(&self.object_kind) {
            Some(prefix) => format!("{}.{}.Форма.{}", prefix, self.object, name),
            None => name.to_string(),
        }
    }

    /// Layout title/synonym of a form attribute (case-insensitive), falling
    /// back to the attribute name when the layout declares none.
    pub fn attribute_title(&self, name: &str) -> Option<&str> {
        self.attribute_titles
            .get(&name.trim().to_lowercase())
            .map(String::as_str)
    }

    /// Layout title/synonym of a form parameter (case-insensitive), falling
    /// back to the parameter name when the layout declares none.
    pub fn parameter_title(&self, name: &str) -> Option<&str> {
        self.parameter_titles
            .get(&name.trim().to_lowercase())
            .map(String::as_str)
    }

    /// Builds the managed-form context passed into the interpreter for one
    /// run: form name/title/object, parameters, attributes, elements, commands
    /// and the report/data-processor object module.
    fn form_context(&self) -> crate::lang::FormContext {
        // `ИмяФормы` in 1C is the full `<kind>.<object>.Форма.<form>` name;
        // the short configured form name stays in `self.form_name`.
        let mut ctx = crate::lang::FormContext::new(self.full_form_name());
        ctx.title = self.model.title.clone();
        ctx.object = Value::Undefined;
        ctx.object_name = self.object.clone();
        ctx.object_kind = Some(self.object_kind.clone());
        ctx.object_module = self.object_module_source.clone();
        ctx.parameters = self.parameters.clone();
        for attr in &self.model.attributes {
            ctx.attributes
                .entry(attr.name.clone())
                .or_insert_with(|| {
                    self.attributes
                        .iter()
                        .find(|(k, _)| names_eq(k, &attr.name))
                        .map(|(_, v)| v.clone())
                        .unwrap_or(Value::Undefined)
                });
        }
        for (name, value) in &self.attributes {
            if is_valid_ident(name) {
                ctx.attributes.insert(name.clone(), value.clone());
            }
        }
        fn push_element(
            element: &FormElement,
            path: &str,
            parent: &str,
            out: &mut Vec<crate::lang::FormElementContext>,
        ) {
            let full = if path.is_empty() {
                element.name.clone()
            } else {
                format!("{}.{}", path, element.name)
            };
            let (kind, variant) = match element.kind {
                ElementKind::Field => ("ПолеФормы", "ПолеВвода"),
                ElementKind::Table => ("ТаблицаФормы", ""),
                ElementKind::Button => ("КнопкаФормы", ""),
                ElementKind::Label => ("ДекорацияФормы", ""),
                ElementKind::Group => ("ГруппаФормы", "ОбычнаяГруппа"),
                ElementKind::Page => ("ГруппаФормы", "Страница"),
                ElementKind::CheckBox => ("ПолеФормы", "ПолеФлажка"),
            };
            out.push(crate::lang::FormElementContext {
                name: element.name.clone(),
                title: element.title.clone(),
                kind: kind.to_string(),
                variant: variant.to_string(),
                data_path: element.data_path.clone(),
                visible: element.visible,
                enabled: true,
                read_only: false,
                parent: parent.to_string(),
            });
            for child in &element.children {
                push_element(child, &full, &element.name, out);
            }
        }
        for element in &self.model.elements {
            push_element(element, "", "", &mut ctx.elements);
        }
        for group in &self.model.groups {
            let variant = match group.kind {
                crate::forms::managed::GroupKind::Usual => "ОбычнаяГруппа",
                crate::forms::managed::GroupKind::Columns => "Колонка",
                crate::forms::managed::GroupKind::Pages => "Страницы",
                crate::forms::managed::GroupKind::ButtonGroup => "ГруппаКнопок",
                crate::forms::managed::GroupKind::Table => "Таблица",
            };
            ctx.elements.push(crate::lang::FormElementContext {
                name: group.name.clone(),
                title: group.title.clone(),
                kind: "ГруппаФормы".to_string(),
                variant: variant.to_string(),
                data_path: String::new(),
                visible: group.visible,
                enabled: true,
                read_only: false,
                parent: String::new(),
            });
            for child in &group.children {
                push_element(child, &group.name, &group.name, &mut ctx.elements);
            }
            for page in &group.pages {
                ctx.elements.push(crate::lang::FormElementContext {
                    name: page.name.clone(),
                    title: page.title.clone(),
                    kind: "ГруппаФормы".to_string(),
                    variant: "Страница".to_string(),
                    data_path: String::new(),
                    visible: true,
                    enabled: true,
                    read_only: false,
                    parent: group.name.clone(),
                });
                for child in &page.children {
                    push_element(
                        child,
                        &format!("{}.{}", group.name, page.name),
                        &page.name,
                        &mut ctx.elements,
                    );
                }
            }
        }
        for cmd in &self.model.commands {
            ctx.commands.push(crate::lang::FormCommandContext {
                name: cmd.name.clone(),
                title: cmd.title.clone(),
                action: cmd.action.clone(),
                visible: true,
                enabled: true,
            });
        }
        ctx.object_properties = self.object_properties.clone();
        ctx
    }

    /// Generates the full BSL source for one run: attribute-injection
    /// preamble + module source + tail (handler call and serialization).
    fn compose_source(&self, tail: &str) -> String {
        let mut out = String::new();
        let mut seen: Vec<String> = Vec::new();
        let emit_var = |out: &mut String, seen: &mut Vec<String>, name: &str| {
            if !is_valid_ident(name) {
                return;
            }
            let lower = name.to_lowercase();
            if seen.iter().any(|s| *s == lower) {
                return;
            }
            seen.push(lower.clone());
            if let Some(internal) = self.internal.get(&lower) {
                out.push_str(&format!(
                    "{} = ЗначениеИзСтрокиВнутр({});\n",
                    name,
                    literal_string(internal)
                ));
            } else {
                let value = self
                    .attributes
                    .get(name)
                    .cloned()
                    .or_else(|| {
                        self.attributes
                            .iter()
                            .find(|(k, _)| names_eq(k, name))
                            .map(|(_, v)| v.clone())
                    })
                    .unwrap_or(Value::Undefined);
                let mut temp = 0usize;
                emit_assignment(out, name, &value, &mut temp);
            }
        };
        for attr in &self.model.attributes {
            if is_object_binding_name(&attr.name) {
                continue;
            }
            emit_var(&mut out, &mut seen, &attr.name);
        }
        for key in self.attributes.keys() {
            if is_object_binding_name(key) {
                continue;
            }
            emit_var(&mut out, &mut seen, key);
        }
        out.push('\n');
        out.push_str(&self.model.module);
        out.push('\n');
        out.push_str(tail);
        out
    }

    /// Epilogue that serializes `ТаблицаЗначений` variables through
    /// `ЗначениеВСтрокуВнутр` (they are opaque interpreter handles in globals).
    fn state_serialize(&self) -> String {
        let mut names: Vec<String> = Vec::new();
        let mut push = |name: &str| {
            if is_valid_ident(name) && !names.iter().any(|n: &String| names_eq(n, name)) {
                names.push(name.to_string());
            }
        };
        for attr in &self.model.attributes {
            push(&attr.name);
        }
        for key in self.attributes.keys() {
            push(key);
        }
        let mut out = String::new();
        for name in names {
            out.push_str(&format!(
                "Если ТипЗнч({0}) = Тип(\"ТаблицаЗначений\") Тогда\n    Сообщить({1} + ЗначениеВСтрокуВнутр({0}));\nКонецЕсли;\n",
                name,
                literal_string(&format!("{}{}=", VAR_MARKER, name.to_lowercase()))
            ));
        }
        out
    }

    fn event_tail(&self, handler: &str, event: FormEvent) -> String {
        let mut out = String::new();
        let params = self
            .params_by_name
            .get(&handler.to_lowercase())
            .cloned()
            .unwrap_or_default();
        let mut cancel_param: Option<String> = None;
        for p in &params {
            let lower = p.to_lowercase();
            let init = match lower.as_str() {
                "отказ" | "cancel" => {
                    cancel_param = Some(p.clone());
                    "Ложь"
                }
                "стандартнаяобработка" | "standardprocessing" => "Истина",
                _ => "Неопределено",
            };
            out.push_str(&format!("{} = {};\n", p, init));
        }
        if let Some(body) = extract_procedure_body(&self.model.module, handler) {
            // Inline the handler body at the top level: parameters become
            // ordinary variables, so `Отказ = Истина` is visible here and
            // assignments to form attributes land in the top-level frame.
            out.push_str(&body);
            out.push('\n');
        } else {
            // Fallback when the source could not be sliced: call the handler
            // as a procedure with standard arguments.
            let args = match event {
                FormEvent::CreateAtServer => "Отказ, СтандартнаяОбработка",
                FormEvent::ReadAtServer => "Неопределено",
                FormEvent::BeforeWriteAtServer | FormEvent::OnWriteAtServer => {
                    "Отказ, Неопределено"
                }
                FormEvent::AfterWriteAtServer => "Неопределено, Неопределено",
                FormEvent::OnOpen => "Отказ",
            };
            out.push_str(&format!("{}({});\n", handler, args));
        }
        if let Some(cancel) = cancel_param {
            if event.passes_cancel() || matches!(event, FormEvent::OnWriteAtServer) {
                out.push_str(&format!(
                    "Если {} Тогда\n    Сообщить(\"{}\");\nКонецЕсли;\n",
                    cancel, CANCEL_MARKER
                ));
            }
        }
        out.push_str(&self.state_serialize());
        out
    }

    fn command_tail(&self, handler: &str) -> String {
        let mut out = String::from("Команда = Неопределено;\n");
        out.push_str(&format!("{}(Команда);\n", handler));
        out.push_str(&self.state_serialize());
        out
    }

    fn procedure_tail(&self, handler: &str) -> String {
        let mut out = format!("{}();\n", handler);
        out.push_str(&self.state_serialize());
        out
    }

    fn run_source(&mut self, db: &mut Db, tail: &str) -> Result<(), FormError> {
        let source = self.compose_source(tail);
        let context = self.form_context();
        let db_before = snapshot_db_without_config(db);
        let form_before = self.clone();
        match crate::lang::run_module_with_db_mut_with_form(db, &source, &context) {
            Ok(outcome) => {
                let cancelled = outcome
                    .result
                    .output
                    .iter()
                    .any(|line| line.trim() == CANCEL_MARKER);
                if cancelled {
                    // `Отказ = Истина`: roll back both the database and the
                    // form state, keep user messages printed before the cancel.
                    restore_db_snapshot(db, db_before);
                    *self = form_before;
                    self.cancelled = true;
                    self.last_error = None;
                    self.messages.extend(
                        outcome
                            .result
                            .output
                            .iter()
                            .filter(|line| line.trim() != CANCEL_MARKER)
                            .cloned(),
                    );
                    self.messages
                        .push("Операция отменена (Отказ = Истина)".to_string());
                    return Err(FormError::Cancelled("Отказ".to_string()));
                }
                self.apply_run(&outcome);
                Ok(())
            }
            Err(e) => {
                let text = e.to_string();
                if text.contains(CANCEL_MARKER) {
                    restore_db_snapshot(db, db_before);
                    *self = form_before;
                    self.cancelled = true;
                    self.last_error = None;
                    self.messages
                        .push("Операция отменена (Отказ = Истина)".to_string());
                    return Err(FormError::Cancelled("Отказ".to_string()));
                }
                self.last_error = Some(text.clone());
                self.messages.push(format!("Ошибка: {}", text));
                Err(FormError::Module(text))
            }
        }
    }

    fn apply_run(&mut self, outcome: &crate::lang::FormRunOutcome) {
        let result: &RunResult = &outcome.result;
        let mut markers: BTreeMap<String, String> = BTreeMap::new();
        let mut output_messages: Vec<String> = Vec::new();
        for line in &result.output {
            if let Some(rest) = line.strip_prefix(VAR_MARKER) {
                if let Some((name, internal)) = rest.split_once('=') {
                    markers.insert(name.trim().to_lowercase(), internal.to_string());
                }
                continue;
            }
            output_messages.push(line.clone());
        }
        let mut sorted: Vec<(String, Value)> = result
            .globals
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        sorted.sort_by(|a, b| a.0.cmp(&b.0));
        for (key, value) in sorted {
            if is_ephemeral_var(&key) {
                continue;
            }
            let canonical = self.canonical_name(&key);
            let known = self
                .model
                .attributes
                .iter()
                .any(|a| names_eq(&a.name, &key))
                || self.attributes.contains_key(&canonical)
                || self.internal.contains_key(&key)
                || self.attribute_tables.contains_key(&canonical);
            if !known {
                // Top-level locals of an inlined event body or helper
                // variables are not form attributes: ignore them.
                continue;
            }
            if matches!(
                value,
                Value::ValueTable(_)
                    | Value::ValueTableColumns(_)
                    | Value::ValueTableRow(_)
                    | Value::TabularSection(_)
                    | Value::TabularRow(_)
            ) {
                // Serialized through `ЗначениеВСтрокуВнутр` in markers below.
                continue;
            }
            self.internal.remove(&canonical.to_lowercase());
            self.attributes.insert(canonical, value);
        }
        for (key_lower, internal) in &markers {
            let canonical = self.canonical_name(key_lower);
            self.internal.insert(key_lower.clone(), internal.clone());
            if parse_internal_table(internal).is_some() {
                self.attributes.insert(
                    canonical,
                    Value::ValueTable(TABLE_ATTRIBUTE_PLACEHOLDER_ID),
                );
            }
        }
        // Bind managed-form context changes back: title, parameters, owner
        // object properties and object marker attribute values.
        if !outcome.context.title.is_empty() || !self.model.title.is_empty() {
            self.model.title = outcome.context.title.clone();
        }
        if !outcome.context.parameters.is_empty() || !self.parameters.is_empty() {
            let mut updated = BTreeMap::new();
            for (name, value) in &outcome.context.parameters {
                let canonical = self
                    .parameters
                    .keys()
                    .find(|k| names_eq(k, name))
                    .cloned()
                    .unwrap_or_else(|| name.clone());
                updated.insert(canonical, value.clone());
            }
            self.parameters = updated;
        }
        self.object_properties = outcome.context.object_properties.clone();
        update_form_elements(&mut self.model.elements, &outcome.context.elements);
        for group in &mut self.model.groups {
            if let Some(ctx) = outcome
                .context
                .elements
                .iter()
                .find(|e| names_eq(&e.name, &group.name))
            {
                if !ctx.title.is_empty() {
                    group.title = ctx.title.clone();
                }
                group.visible = ctx.visible;
            }
            update_form_elements(&mut group.children, &outcome.context.elements);
            for page in &mut group.pages {
                if let Some(ctx) = outcome
                    .context
                    .elements
                    .iter()
                    .find(|e| names_eq(&e.name, &page.name))
                {
                    if !ctx.title.is_empty() {
                        page.title = ctx.title.clone();
                    }
                }
                update_form_elements(&mut page.children, &outcome.context.elements);
            }
        }
        for cmd_ctx in &outcome.context.commands {
            if let Some(cmd) = self
                .model
                .commands
                .iter_mut()
                .find(|c| names_eq(&c.name, &cmd_ctx.name) || names_eq(&c.action, &cmd_ctx.name))
            {
                if !cmd_ctx.title.is_empty() {
                    cmd.title = cmd_ctx.title.clone();
                }
                if !cmd_ctx.action.is_empty() {
                    cmd.action = cmd_ctx.action.clone();
                }
            }
        }
        // New form attributes created by the module (`Реквизиты.Добавить`).
        for (name, value) in &outcome.context.attributes {
            if is_valid_ident(name)
                && !self.attributes.keys().any(|k| names_eq(k, name))
                && !self.model.attributes.iter().any(|a| names_eq(&a.name, name))
            {
                self.attributes.insert(name.clone(), value.clone());
            }
        }
        let binding_names: Vec<String> = self
            .attributes
            .keys()
            .filter(|name| is_object_binding_name(name))
            .cloned()
            .collect();
        for name in binding_names {
            let mut marker = object_marker_value(&self.object);
            if let Value::Structure(s) = &mut marker {
                for (key, value) in &self.object_properties {
                    let exists = s.keys().any(|k| names_eq(k, key));
                    if !exists {
                        s.insert(key.clone(), value.clone());
                    }
                }
            }
            self.attributes.insert(name, marker);
        }
        // Rebuild attribute tables from serialized value tables and from
        // `ТабличныйДокумент` attributes.
        let mut tables: BTreeMap<String, ReportTable> = BTreeMap::new();
        let internal_snapshot: Vec<(String, String)> = self
            .internal
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (key_lower, internal) in internal_snapshot {
            if let Some(table) = parse_internal_table(&internal) {
                let canonical = self.canonical_name(&key_lower);
                tables.insert(canonical, table);
            }
        }
        for (key, value) in &self.attributes {
            if let Value::Structure(s) = value {
                if is_spreadsheet_structure(s) {
                    if let Some(table) = table_from_spreadsheet(s) {
                        tables.insert(key.clone(), table);
                    }
                }
            }
        }
        self.attribute_tables = tables;
        let known_messages = output_messages.clone();
        self.messages.extend(output_messages);
        for m in &result.messages {
            let text = match m {
                Value::Structure(s) => s
                    .iter()
                    .find(|(k, _)| names_eq(k, "Текст"))
                    .map(|(_, v)| v.to_1c_string())
                    .unwrap_or_default(),
                other => other.to_1c_string(),
            };
            if !text.is_empty() && !known_messages.iter().any(|k| k == &text) {
                self.messages.push(text);
            }
        }
        match choose_result(&self.attribute_tables) {
            Some(name) => {
                self.result_table = self.attribute_tables.get(&name).cloned();
                self.result_styled = None;
                self.result_source = Some(name);
            }
            None => {
                self.result_table = None;
                self.result_styled = None;
                self.result_source = None;
            }
        }
    }

    fn clear_run_state(&mut self) {
        self.messages.clear();
        self.last_error = None;
        self.cancelled = false;
        self.closed = false;
    }

    /// Executes a form command by command name or action id: the module
    /// command handler (`Команда<Имя>`) takes precedence; built-in «close»
    /// sets [`Self::closed`]; a procedure named exactly like the action is
    /// also accepted. The outcome (messages, errors, result table) is stored
    /// on the form.
    pub fn apply_command(&mut self, action: &str, db: &mut Db) -> Result<(), FormError> {
        self.clear_run_state();
        let handler = self.command_handler_for(action);
        if let Some(handler) = handler {
            if let Some(info) = self.find_procedure(&handler).cloned() {
                let tail = self.command_tail(&info.name);
                return self.run_source(db, &tail);
            }
        }
        let key = action.trim().to_lowercase();
        if matches!(key.as_str(), "close" | "закрыть") {
            self.closed = true;
            return Ok(());
        }
        let msg = if let Some(cmd) = self.model.command(action) {
            format!(
                "Команда «{}» не имеет обработчика в модуле формы",
                cmd.title
            )
        } else {
            format!("Команда не найдена: {}", action)
        };
        self.last_error = Some(msg.clone());
        self.messages.push(msg);
        Err(FormError::BadField(action.to_string()))
    }

    /// Runs a module procedure (or function) by name with default argument
    /// values. Messages, errors and the result table are stored on the form.
    pub fn run_procedure(&mut self, db: &mut Db, name: &str) -> Result<(), FormError> {
        self.clear_run_state();
        let Some(info) = self.find_procedure(name).cloned() else {
            let msg = format!("Процедура не найдена: {}", name);
            self.last_error = Some(msg.clone());
            self.messages.push(msg);
            return Err(FormError::BadField(name.to_string()));
        };
        let tail = self.procedure_tail(&info.name);
        self.run_source(db, &tail)
    }

    /// Runs a standard server event handler (`ПриСозданииНаСервере`,
    /// `ПриОткрытии`, ...) against the writable working copy of `db`. Returns
    /// `Ok(())` when the form has no handler for the event.
    pub fn run_event(&mut self, db: &mut Db, event: FormEvent) -> Result<(), FormError> {
        self.clear_run_state();
        let Some(handler) = self.event_handler_present(event) else {
            return Ok(());
        };
        let tail = self.event_tail(&handler, event);
        self.run_source(db, &tail)
    }

    /// User messages as a single newline-separated text.
    pub fn messages_text(&self) -> String {
        self.messages.join("\n")
    }
}

fn extract_procedure_body(module_source: &str, handler: &str) -> Option<String> {
    let lines: Vec<&str> = module_source.lines().collect();
    let mut start_index: Option<usize> = None;
    for (idx, raw) in lines.iter().enumerate() {
        let trimmed = raw.trim_start_matches('\u{feff}').trim_start();
        let lower = trimmed.to_lowercase();
        let rest = if let Some(r) = lower.strip_prefix("процедура") {
            if r.chars().next().map(|c| c.is_whitespace()).unwrap_or(false) {
                Some(&trimmed["процедура".len()..])
            } else {
                None
            }
        } else if let Some(r) = lower.strip_prefix("procedure") {
            if r.chars().next().map(|c| c.is_whitespace()).unwrap_or(false) {
                Some(&trimmed["procedure".len()..])
            } else {
                None
            }
        } else {
            None
        };
        let Some(rest) = rest else {
            continue;
        };
        let rest = rest.trim_start();
        let name: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if !name.is_empty() && names_eq(&name, handler) {
            start_index = Some(idx + 1);
            break;
        }
    }
    let start = start_index?;
    let mut body = String::new();
    let mut closed = false;
    for raw in lines.iter().skip(start) {
        let trimmed = raw.trim_start().to_lowercase();
        if trimmed.starts_with("конецпроцедуры") || trimmed.starts_with("endprocedure") {
            closed = true;
            break;
        }
        body.push_str(raw);
        body.push('\n');
    }
    if closed {
        Some(body)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// BSL literal / value injection
// ---------------------------------------------------------------------------

fn literal_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        if ch == '"' {
            out.push_str("\"\"");
        } else {
            out.push(ch);
        }
    }
    out.push('"');
    out
}

fn literal_number(n: f64) -> String {
    if !n.is_finite() {
        return "0".to_string();
    }
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{}", n)
    }
}

fn literal_date(text: &str) -> String {
    let t = text.trim();
    if t.is_empty() {
        return "'00010101000000'".to_string();
    }
    let (date_part, time_part) = match t.find(|c| c == ' ' || c == 'T') {
        Some(i) => (&t[..i], &t[i + 1..]),
        None => (t, ""),
    };
    let dp: Vec<&str> = date_part
        .split(|c| c == '.' || c == '-' || c == '/')
        .filter(|s| !s.is_empty())
        .collect();
    let (y, mo, d) = if dp.len() == 3 {
        if dp[0].len() == 4 {
            (dp[0], dp[1], dp[2])
        } else {
            (dp[2], dp[1], dp[0])
        }
    } else {
        return "'00010101000000'".to_string();
    };
    let parse = |s: &str| -> u32 { s.parse::<u32>().unwrap_or(0) };
    let y = parse(y);
    let mo = parse(mo);
    let d = parse(d);
    let tp: Vec<&str> = time_part.split(':').collect();
    let hh = tp.first().map(|s| parse(s.trim())).unwrap_or(0);
    let mi = tp.get(1).map(|s| parse(s.trim())).unwrap_or(0);
    let ss = tp
        .get(2)
        .map(|s| parse(s.trim().split('.').next().unwrap_or("")))
        .unwrap_or(0);
    format!(
        "'{:04}{:02}{:02}{:02}{:02}{:02}'",
        y, mo, d, hh, mi, ss
    )
}

fn simple_literal(value: &Value) -> Option<String> {
    match value {
        Value::Undefined => Some("Неопределено".to_string()),
        Value::Null => Some("Null".to_string()),
        Value::Bool(b) => Some(if *b { "Истина" } else { "Ложь" }.to_string()),
        Value::Number(n) => Some(literal_number(*n)),
        Value::String(s) => Some(literal_string(s)),
        Value::Date(s) => Some(literal_date(s)),
        _ => None,
    }
}

/// Emits BSL statements that assign `value` to the identifier `target`.
fn emit_assignment(out: &mut String, target: &str, value: &Value, temp: &mut usize) {
    if let Some(lit) = simple_literal(value) {
        out.push_str(&format!("{} = {};\n", target, lit));
        return;
    }
    match value {
        Value::Array(items) => {
            out.push_str(&format!("{} = Новый Массив;\n", target));
            for item in items {
                let t = next_temp(temp);
                emit_assignment(out, &t, item, temp);
                out.push_str(&format!("{}.Добавить({});\n", target, t));
            }
        }
        Value::Structure(s) => {
            let marker = s.get(MARKER_KEY).and_then(|v| v.as_str());
            if marker
                .map(|k| names_eq(k, "ТабличныйДокумент") || names_eq(k, "SpreadsheetDocument"))
                .unwrap_or(false)
            {
                out.push_str(&format!("{} = Новый ТабличныйДокумент;\n", target));
                if let Some(Value::Array(areas)) = s.get("Области") {
                    for area in areas {
                        let t = next_temp(temp);
                        emit_assignment(out, &t, area, temp);
                        out.push_str(&format!("{}.Вывести({});\n", target, t));
                    }
                }
            } else if marker
                .map(|k| names_eq(k, "СписокЗначений"))
                .unwrap_or(false)
            {
                out.push_str(&format!("{} = Новый СписокЗначений;\n", target));
            } else if marker
                .map(|k| names_eq(k, "ДеревоЗначений"))
                .unwrap_or(false)
            {
                out.push_str(&format!("{} = Новый ДеревоЗначений;\n", target));
            } else if marker
                .map(|k| names_eq(k, "УникальныйИдентификатор"))
                .unwrap_or(false)
            {
                out.push_str(&format!(
                    "{} = Новый УникальныйИдентификатор(\"00000000-0000-0000-0000-000000000000\");\n",
                    target
                ));
            } else if marker
                .map(|k| names_eq(k, "МенеджерЗаписи") || names_eq(k, "RecordManager"))
                .unwrap_or(false)
            {
                let register = s
                    .get(NAME_KEY)
                    .map(|v| v.to_1c_string())
                    .unwrap_or_default();
                let kind_text = s
                    .get(&format!("{}_kind", NAME_KEY))
                    .and_then(|v| v.as_str())
                    .unwrap_or("information");
                let collection = match kind_text {
                    "accumulation" => "РегистрыНакопления",
                    "accounting" => "РегистрыБухгалтерии",
                    "calculation" => "РегистрыРасчета",
                    _ => "РегистрыСведений",
                };
                if !register.is_empty() && is_valid_ident(&register) {
                    out.push_str(&format!(
                        "{} = {}.{}.СоздатьМенеджерЗаписи();\n",
                        target, collection, register
                    ));
                } else {
                    out.push_str(&format!("{} = Неопределено;\n", target));
                }
            } else {
                out.push_str(&format!("{} = Новый Структура;\n", target));
                // Regular fields first: setting the marker kind early would
                // turn the target into a modeled platform marker (for example
                // ФиксированнаяСтруктура), for which later index assignments
                // are rejected.
                let mut fields: Vec<(&String, &Value)> =
                    s.iter().filter(|(k, _)| !k.starts_with('\u{1}')).collect();
                let mut controls: Vec<(&String, &Value)> =
                    s.iter().filter(|(k, _)| k.starts_with('\u{1}')).collect();
                fields.sort_by(|a, b| a.0.cmp(b.0));
                controls.sort_by(|a, b| a.0.cmp(b.0));
                for (key, val) in fields.into_iter().chain(controls.into_iter()) {
                    let t = next_temp(temp);
                    emit_assignment(out, &t, val, temp);
                    out.push_str(&format!("{}[{}] = {};\n", target, literal_string(key), t));
                }
            }
        }
        Value::Map(entries) => {
            out.push_str(&format!("{} = Новый Соответствие;\n", target));
            for (key, val) in entries {
                let kt = next_temp(temp);
                emit_assignment(out, &kt, key, temp);
                let vt = next_temp(temp);
                emit_assignment(out, &vt, val, temp);
                out.push_str(&format!("{}.Вставить({}, {});\n", target, kt, vt));
            }
        }
        Value::Ref(r) => {
            // Reconstruct the typed reference through the internal value
            // serializer (`r<len>:<object><len>:<key>`), preserving both the
            // metadata object and an empty key for `.Пустая()` checks.
            let encoded = format!(
                "r{}:{}{}:{}",
                r.object.chars().count(),
                r.object,
                r.key.chars().count(),
                r.key
            );
            out.push_str(&format!(
                "{} = ЗначениеИзСтрокиВнутр({});\n",
                target,
                literal_string(&encoded)
            ));
        }
        _ => {
            out.push_str(&format!("{} = Неопределено;\n", target));
        }
    }
}

fn next_temp(temp: &mut usize) -> String {
    let name = format!("__r1c_form_tmp_{}", *temp);
    *temp += 1;
    name
}

// ---------------------------------------------------------------------------
// Internal-string decoder (`ЗначениеВСтрокуВнутр` format)
// ---------------------------------------------------------------------------

fn parse_count(chars: &[char], pos: &mut usize) -> Option<usize> {
    let start = *pos;
    let mut value: usize = 0;
    while *pos < chars.len() && chars[*pos].is_ascii_digit() {
        value = value
            .checked_mul(10)?
            .checked_add(chars[*pos].to_digit(10)? as usize)?;
        *pos += 1;
    }
    if *pos == start || *pos >= chars.len() || chars[*pos] != ':' {
        return None;
    }
    *pos += 1;
    Some(value)
}

fn parse_internal_string(chars: &[char], pos: &mut usize) -> Option<String> {
    let len = parse_count(chars, pos)?;
    if len > chars.len().saturating_sub(*pos) {
        return None;
    }
    let text: String = chars[*pos..*pos + len].iter().collect();
    *pos += len;
    Some(text)
}

/// Decoded value of the interpreter's internal string representation. Only
/// used for presentation (report table cells) and re-injection of raw strings.
#[derive(Debug, Clone, PartialEq)]
enum InternalValue {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    Str(String),
    Date(String),
    Ref(String, String),
    Array(Vec<InternalValue>),
    Struct(Vec<(String, InternalValue)>),
    Map(Vec<(InternalValue, InternalValue)>),
    Table {
        columns: Vec<String>,
        rows: Vec<Vec<InternalValue>>,
    },
}

impl InternalValue {
    fn display(&self) -> String {
        match self {
            InternalValue::Undefined | InternalValue::Null => String::new(),
            InternalValue::Bool(b) => if *b { "Да" } else { "Нет" }.to_string(),
            InternalValue::Number(n) => literal_number(*n),
            InternalValue::Str(s) | InternalValue::Date(s) => s.clone(),
            InternalValue::Ref(_, key) => key.clone(),
            InternalValue::Array(items) => items
                .iter()
                .map(|i| i.display())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", "),
            InternalValue::Struct(entries) => entries
                .iter()
                .map(|(k, v)| format!("{}={}", k, v.display()))
                .collect::<Vec<_>>()
                .join(", "),
            InternalValue::Map(entries) => entries
                .iter()
                .map(|(k, v)| format!("{}={}", k.display(), v.display()))
                .collect::<Vec<_>>()
                .join(", "),
            InternalValue::Table { rows, .. } => {
                format!("Таблица: {} строк", rows.len())
            }
        }
    }
}

fn read_internal_value(
    chars: &[char],
    pos: &mut usize,
    depth: usize,
) -> Option<InternalValue> {
    if depth > 128 || *pos >= chars.len() {
        return None;
    }
    let tag = chars[*pos];
    *pos += 1;
    match tag {
        'u' => Some(InternalValue::Undefined),
        'n' => Some(InternalValue::Null),
        'b' => {
            let bit = *chars.get(*pos)?;
            *pos += 1;
            match bit {
                '1' => Some(InternalValue::Bool(true)),
                '0' => Some(InternalValue::Bool(false)),
                _ => None,
            }
        }
        'd' => {
            let text = parse_internal_string(chars, pos)?;
            Some(InternalValue::Number(text.parse::<f64>().ok()?))
        }
        's' => Some(InternalValue::Str(parse_internal_string(chars, pos)?)),
        't' => Some(InternalValue::Date(parse_internal_string(chars, pos)?)),
        'r' => {
            let object = parse_internal_string(chars, pos)?;
            let key = parse_internal_string(chars, pos)?;
            Some(InternalValue::Ref(object, key))
        }
        'a' => {
            let count = parse_count(chars, pos)?;
            if count > chars.len().saturating_sub(*pos) {
                return None;
            }
            let mut items = Vec::with_capacity(count.min(1024));
            for _ in 0..count {
                items.push(read_internal_value(chars, pos, depth + 1)?);
            }
            Some(InternalValue::Array(items))
        }
        'o' => {
            let count = parse_count(chars, pos)?;
            if count > chars.len().saturating_sub(*pos) {
                return None;
            }
            let mut entries = Vec::with_capacity(count.min(1024));
            for _ in 0..count {
                let key = parse_internal_string(chars, pos)?;
                let val = read_internal_value(chars, pos, depth + 1)?;
                entries.push((key, val));
            }
            Some(InternalValue::Struct(entries))
        }
        'm' => {
            let count = parse_count(chars, pos)?;
            if count > chars.len().saturating_sub(*pos) {
                return None;
            }
            let mut entries = Vec::with_capacity(count.min(1024));
            for _ in 0..count {
                let key = read_internal_value(chars, pos, depth + 1)?;
                let val = read_internal_value(chars, pos, depth + 1)?;
                entries.push((key, val));
            }
            Some(InternalValue::Map(entries))
        }
        'v' => {
            let cols = parse_count(chars, pos)?;
            let rows_count = parse_count(chars, pos)?;
            if cols > chars.len().saturating_sub(*pos)
                || rows_count > chars.len().saturating_sub(*pos)
            {
                return None;
            }
            let mut columns = Vec::with_capacity(cols.min(1024));
            for _ in 0..cols {
                columns.push(parse_internal_string(chars, pos)?);
            }
            let total = cols.checked_mul(rows_count)?;
            if total > chars.len().saturating_sub(*pos) {
                return None;
            }
            let mut rows = Vec::with_capacity(rows_count.min(1024));
            for _ in 0..rows_count {
                let mut row = Vec::with_capacity(cols.min(1024));
                for _ in 0..cols {
                    row.push(read_internal_value(chars, pos, depth + 1)?);
                }
                rows.push(row);
            }
            Some(InternalValue::Table { columns, rows })
        }
        _ => None,
    }
}

/// Parses a top-level `ТаблицаЗначений` internal string into a [`ReportTable`].
fn parse_internal_table(internal: &str) -> Option<ReportTable> {
    if !internal.starts_with('v') {
        return None;
    }
    let chars: Vec<char> = internal.chars().collect();
    let mut pos = 0usize;
    let value = read_internal_value(&chars, &mut pos, 0)?;
    let InternalValue::Table { columns, rows } = value else {
        return None;
    };
    Some(ReportTable {
        columns,
        rows: rows
            .iter()
            .map(|row| row.iter().map(|cell| cell.display()).collect())
            .collect(),
    })
}

// ---------------------------------------------------------------------------
// Spreadsheet document → ReportTable
// ---------------------------------------------------------------------------

fn grid_from_value(value: Option<&Value>) -> Vec<Vec<String>> {
    let Some(Value::Array(rows)) = value else {
        return Vec::new();
    };
    rows.iter()
        .map(|row| match row {
            Value::Array(cells) => cells
                .iter()
                .map(|c| match c {
                    Value::Undefined | Value::Null => String::new(),
                    other => other.to_1c_string(),
                })
                .collect(),
            other => vec![other.to_1c_string()],
        })
        .collect()
}

fn params_from_value(value: Option<&Value>) -> crate::meta::mxl::MxlParams {
    let mut params = crate::meta::mxl::MxlParams::new();
    if let Some(Value::Structure(fields)) = value {
        for (k, v) in fields {
            let text = match v {
                Value::Undefined | Value::Null => continue,
                Value::String(s) => s.clone(),
                Value::Number(n) => literal_number(*n),
                Value::Bool(b) => if *b { "Да" } else { "Нет" }.to_string(),
                Value::Date(d) => d.clone(),
                other => other.to_1c_string(),
            };
            if !text.is_empty() {
                params.insert(k.clone(), text);
            }
        }
    }
    params
}

/// Converts a `ТабличныйДокумент` marker structure into a flat [`ReportTable`].
/// Areas with a rendered grid (`ОбластьМакета`/`Строки`) are substituted with
/// their parameters and split into rows/cells; text areas become single-column
/// rows.
pub fn table_from_spreadsheet(s: &BTreeMap<String, Value>) -> Option<ReportTable> {
    let Some(Value::Array(areas)) = s.get("Области") else {
        return None;
    };
    if areas.is_empty() {
        return None;
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    for area in areas {
        match area {
            Value::Structure(a) if a.contains_key("Строки") => {
                let grid = grid_from_value(a.get("Строки"));
                let params = params_from_value(a.get("Параметры"));
                let text = crate::meta::mxl::render_grid_text(&grid, &params);
                if text.is_empty() {
                    continue;
                }
                for line in text.split("\r\n") {
                    rows.push(line.split('\t').map(|c| c.to_string()).collect());
                }
            }
            Value::Structure(a) => {
                let text = a
                    .get("Текст")
                    .map(|v| v.to_1c_string())
                    .unwrap_or_default();
                for line in text.lines() {
                    rows.push(vec![line.to_string()]);
                }
            }
            other => {
                let text = other.to_1c_string();
                for line in text.lines() {
                    rows.push(vec![line.to_string()]);
                }
            }
        }
    }
    let width = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    for row in &mut rows {
        while row.len() < width {
            row.push(String::new());
        }
    }
    Some(ReportTable {
        columns: Vec::new(),
        rows,
    })
}

/// Picks the most result-looking table attribute: `Результат`, `ТабДок`,
/// `Таблица...` and similar names are preferred.
fn choose_result(tables: &BTreeMap<String, ReportTable>) -> Option<String> {
    let mut best: Option<(i32, String)> = None;
    for (name, table) in tables {
        let has_rows = !table.rows.is_empty();
        if !has_rows {
            continue;
        }
        let lower = name.to_lowercase();
        let mut score = 0i32;
        if lower.contains("результат") {
            score += 6;
        }
        if lower.contains("табдок") || lower.contains("табличныйдокумент") {
            score += 6;
        }
        if lower == "таблица" || lower.starts_with("таблица") || lower.contains("таблицазначений")
        {
            score += 4;
        }
        if lower.contains("таблиц") {
            score += 3;
        }
        if lower == "тз" {
            score += 3;
        }
        if lower.contains("отчет") || lower.contains("отчёт") {
            score += 2;
        }
        if lower.contains("вывод") || lower.contains("печать") {
            score += 1;
        }
        if lower == "данные" {
            score += 1;
        }
        score += 1;
        match &best {
            Some((best_score, _)) if *best_score >= score => {}
            _ => best = Some((score, name.clone())),
        }
    }
    best.map(|(_, name)| name)
}

/// Human-readable presentation of a runtime value for the form screen.
pub fn value_display(value: &Value) -> String {
    match value {
        Value::Undefined => "Неопределено".to_string(),
        Value::Null => "Null".to_string(),
        Value::Bool(b) => if *b { "Да" } else { "Нет" }.to_string(),
        Value::Number(n) => crate::fmt_num(*n),
        Value::String(s) => s.clone(),
        Value::Date(s) => {
            if s.is_empty() {
                "Пустая дата".to_string()
            } else {
                s.clone()
            }
        }
        Value::Ref(r) => {
            if r.key.is_empty() {
                "Пустая ссылка".to_string()
            } else {
                format!("{}.{}", r.object, r.key)
            }
        }
        Value::Array(items) => format!("Массив ({})", items.len()),
        Value::Structure(s) => {
            if is_spreadsheet_structure(s) {
                let areas = match s.get("Области") {
                    Some(Value::Array(a)) => a.len(),
                    _ => 0,
                };
                format!("Табличный документ (областей: {})", areas)
            } else if s
                .get(MARKER_KEY)
                .and_then(|v| v.as_str())
                .map(|k| names_eq(k, "ОбластьМакета"))
                .unwrap_or(false)
            {
                let name = s
                    .get("Имя")
                    .map(|v| v.to_1c_string())
                    .unwrap_or_default();
                format!("Область макета «{}»", name)
            } else {
                let mut parts: Vec<String> = Vec::new();
                for (k, v) in s {
                    if k.starts_with('\u{1}') {
                        continue;
                    }
                    parts.push(format!("{}={}", k, value_display(v)));
                    if parts.len() >= 6 {
                        break;
                    }
                }
                let more = if s.len() > 6 { ", …" } else { "" };
                format!("Структура ({}{})", parts.join(", "), more)
            }
        }
        Value::Map(entries) => format!("Соответствие ({})", entries.len()),
        Value::ValueTable(_) => "ТаблицаЗначений".to_string(),
        Value::ValueTableColumns(_) => "КолонкиТаблицыЗначений".to_string(),
        Value::ValueTableRow(_) => "СтрокаТаблицыЗначений".to_string(),
        other => other.to_1c_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::form_layout::{
        FormLayout, FormLayoutAttribute, FormLayoutElement, FormLayoutElementKind,
    };
    use crate::meta::{Attribute, AttributeRole, Configuration, FormMeta, MetadataRef, TypeDef};

    fn meta_attr(name: &str, ty: TypeDef) -> Attribute {
        Attribute {
            name: name.into(),
            synonym: name.into(),
            ty,
            required: false,
            role: AttributeRole::Attribute,
        }
    }

    fn layout_attr(name: &str, hint: &str, main: bool) -> FormLayoutAttribute {
        FormLayoutAttribute {
            id: 0,
            name: name.into(),
            title: Some(name.into()),
            ty_hint: Some(hint.into()),
            main,
            columns: Vec::new(),
        }
    }

    fn layout_field(name: &str, title: &str, data_path: &str) -> FormLayoutElement {
        FormLayoutElement {
            tag: 35,
            name: name.into(),
            kind: FormLayoutElementKind::Field,
            title: Some(title.into()),
            data_path: Some(data_path.into()),
            ..Default::default()
        }
    }

    fn layout_button(name: &str, title: &str) -> FormLayoutElement {
        FormLayoutElement {
            tag: 29,
            name: name.into(),
            kind: FormLayoutElementKind::Button,
            title: Some(title.into()),
            ..Default::default()
        }
    }

    fn report_config() -> Configuration {
        let module = r#"
        Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
            Заголовок = "Отчёт с " + Строка(НачалоПериода);
            Сообщить("Форма создана");
        КонецПроцедуры

        Процедура ПриОткрытии(Отказ)
            Сообщить("Форма открыта");
        КонецПроцедуры

        Процедура КомандаСформировать(Команда)
            Таблица = Новый ТаблицаЗначений;
            Таблица.Колонки.Добавить("Товар");
            Таблица.Колонки.Добавить("Сумма");
            Стр = Таблица.Добавить();
            Стр.Товар = "Яблоки";
            Стр.Сумма = 120;
            Стр2 = Таблица.Добавить();
            Стр2.Товар = "Груши";
            Стр2.Сумма = 80;
            ЗначениеВРеквизитФормы(Таблица, "Результат");
            Сообщить("Сформировано строк: " + Таблица.Количество());
        КонецПроцедуры

        Процедура КомандаПечать(Команда)
            ТабДок.Очистить();
            Область = Новый Структура;
            Область.Вставить("Текст", "Итог: 200");
            ТабДок.Вывести(Область);
        КонецПроцедуры

        Процедура КомандаСбой(Команда)
            ВызватьИсключение "сбой формы";
        КонецПроцедуры

        Процедура КомандаСтруктура(Команда)
            СтруктураРезультата = Новый Структура("Заголовок, Итого", "Тест", 42);
        КонецПроцедуры
        "#;
        let layout = FormLayout {
            title: Some("Отчёт продаж".into()),
            attributes: vec![
                layout_attr("НачалоПериода", "Date", false),
                layout_attr("Заголовок", "String", false),
                layout_attr("Результат", "ValueTable", false),
                layout_attr("ТабДок", "SpreadsheetDocument", false),
                layout_attr("СтруктураРезультата", "Structure", false),
            ],
            elements: vec![
                layout_field("НачалоПериода", "Начало периода", "НачалоПериода"),
                layout_field("Заголовок", "Заголовок", "Заголовок"),
                layout_button("КомандаСформировать", "Сформировать"),
                layout_button("КомандаПечать", "Печать"),
                layout_button("КомандаСбой", "Сбой"),
            ],
            module: String::new(),
            ..Default::default()
        };
        let report = MetadataObject {
            name: "ОтчетПродаж".into(),
            synonym: "Отчёт продаж".into(),
            kind: ObjectKind::Report,
            attributes: vec![
                meta_attr("НачалоПериода", TypeDef::Date),
                meta_attr("Организация", TypeDef::String { length: 100 }),
            ],
            tabular_sections: Vec::new(),
            forms: vec![FormMeta {
                name: "ФормаОтчета".into(),
                kind: FormKind::Item,
                module: module.to_string(),
                layout: Some(layout),
            }],
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            objects: vec![report],
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        }
    }

    fn db_with(config: Configuration) -> Db {
        Db::new(config)
    }

    #[test]
    fn report_form_runs_initial_events_and_command_table_result() {
        let mut db = db_with(report_config());
        let mut form = ObjectForm::open(&mut db, "ОтчетПродаж", Some("ФормаОтчета"))
            .expect("open report form");
        assert_eq!(form.form_name.as_deref(), Some("ФормаОтчета"));
        assert!(!form.default_form);
        assert_eq!(form.model.title, "Отчёт продаж");
        assert!(form.open_error.is_none(), "{:?}", form.open_error);
        assert_eq!(
            form.get("Заголовок"),
            Some(&Value::String("Отчёт с 01.01.0001 00:00:00".into()))
        );
        assert!(form.messages.iter().any(|m| m.contains("Форма создана")));
        assert!(form.messages.iter().any(|m| m.contains("Форма открыта")));
        assert!(form.attribute_names().iter().any(|n| n == "Организация"));
        assert!(form.rekvizit("Организация") == Value::String(String::new()));
        assert!(form.find_procedure("КомандаСформировать").is_some());

        // Executable commands: the three layout buttons plus the derived
        // «Структура» command for the `КомандаСтруктура` module procedure.
        let exec: Vec<String> = form
            .executable_commands()
            .into_iter()
            .map(|c| c.title)
            .collect();
        assert_eq!(exec, vec!["Сформировать", "Печать", "Сбой", "Структура"]);

        form.apply_command("сформировать", &mut db)
            .expect("run report command");
        assert!(form.last_error.is_none(), "{:?}", form.last_error);
        let table = form.result_table.clone().expect("table result");
        assert_eq!(form.result_source.as_deref(), Some("Результат"));
        assert_eq!(table.columns, vec!["Товар", "Сумма"]);
        assert_eq!(
            table.rows,
            vec![
                vec!["Яблоки".to_string(), "120".to_string()],
                vec!["Груши".to_string(), "80".to_string()],
            ]
        );
        assert!(form.messages.iter().any(|m| m.contains("Сформировано строк: 2")));
        assert!(form.table("Результат").is_some());
        assert!(matches!(form.get("Результат"), Some(Value::ValueTable(_))));
        // The value table survives into the next run through the internal
        // serialization preamble.
        form.apply_command("КомандаСформировать", &mut db)
            .expect("second run");
        assert_eq!(form.result_table.as_ref().map(|t| t.rows.len()), Some(2));
    }

    #[test]
    fn report_form_structure_attribute_roundtrips_between_runs() {
        let mut db = db_with(report_config());
        let mut form = ObjectForm::open(&mut db, "ОтчетПродаж", None).unwrap();
        for _ in 0..2 {
            form.apply_command("структура", &mut db).unwrap();
            match form.get("СтруктураРезультата") {
                Some(Value::Structure(fields)) => {
                    assert_eq!(fields.get("Заголовок"), Some(&Value::String("Тест".into())));
                    assert_eq!(fields.get("Итого"), Some(&Value::Number(42.0)));
                }
                other => panic!("structure attribute expected, got {:?}", other),
            }
            let shown = value_display(form.get("СтруктураРезультата").unwrap());
            assert!(shown.contains("Структура"), "{}", shown);
            assert!(shown.contains("Заголовок"), "{}", shown);
        }
    }

    #[test]
    fn report_form_collects_spreadsheet_result_and_replaces_areas() {
        let mut db = db_with(report_config());
        let mut form = ObjectForm::open(&mut db, "ОтчетПродаж", None).unwrap();
        assert!(matches!(form.get("ТабДок"), Some(Value::Structure(_))));
        form.apply_command("печать", &mut db).expect("print command");
        let table = form.result_table.clone().expect("spreadsheet result");
        assert_eq!(form.result_source.as_deref(), Some("ТабДок"));
        assert_eq!(table.rows, vec![vec!["Итог: 200".to_string()]]);
        // Running it again reconstructs the spreadsheet attribute, clears it
        // and appends the area once (not duplicated).
        form.apply_command("печать", &mut db).expect("second print");
        let table = form.result_table.clone().expect("spreadsheet result");
        assert_eq!(table.rows, vec![vec!["Итог: 200".to_string()]]);
    }

    #[test]
    fn report_form_command_error_is_collected() {
        let mut db = db_with(report_config());
        let mut form = ObjectForm::open(&mut db, "ОтчетПродаж", None).unwrap();
        let err = form.apply_command("сбой", &mut db).unwrap_err();
        assert!(matches!(err, FormError::Module(_)));
        let message = form.last_error.clone().expect("last error");
        assert!(message.contains("сбой формы"), "{}", message);
        assert!(form.messages.iter().any(|m| m.contains("сбой формы")));
    }

    #[test]
    fn report_form_default_attributes_and_set_get() {
        let mut db = db_with(report_config());
        let mut form = ObjectForm::open(&mut db, "ОтчетПродаж", None).unwrap();
        form.set("НачалоПериода", Value::Date("01.02.2026 00:00:00".into()));
        form.run_event(&mut db, FormEvent::CreateAtServer).unwrap();
        assert_eq!(
            form.get("Заголовок"),
            Some(&Value::String("Отчёт с 01.02.2026 00:00:00".into()))
        );
        assert_eq!(form.rekvizit("НетТакого"), Value::Undefined);
        // Attribute insertion order: layout/model attributes first.
        assert_eq!(form.attribute_names().first().map(String::as_str), Some("НачалоПериода"));
    }

    #[test]
    fn default_form_without_layout_uses_object_attributes_and_module() {
        let module = r#"
        Процедура ВыполнитьОтчет()
            Сообщить("Отчёт выполнен");
        КонецПроцедуры
        "#;
        let obj = MetadataObject {
            name: "МойОтчет".into(),
            synonym: "Мой отчёт".into(),
            kind: ObjectKind::Report,
            attributes: vec![meta_attr("Организация", TypeDef::String { length: 100 })],
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: module.to_string(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let cfg = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            objects: vec![obj],
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let mut db = db_with(cfg);
        let mut form = ObjectForm::open(&mut db, "МойОтчет", None).unwrap();
        assert!(form.default_form);
        assert!(form.form_name.is_none());
        assert!(form.model.attribute("Организация").is_some());
        assert!(form.model.find_element_named("Организация").is_some());
        assert_eq!(form.get("Организация"), Some(&Value::String(String::new())));
        assert!(form.window_title().contains("по умолчанию"));
        assert_eq!(form.procedure_names(), vec!["ВыполнитьОтчет"]);
        assert!(form.executable_commands().iter().any(|c| c.name == "ВыполнитьОтчет"));
        form.apply_command("ВыполнитьОтчет", &mut db).unwrap();
        assert!(form.messages.iter().any(|m| m.contains("Отчёт выполнен")));
        form.run_procedure(&mut db, "выполнитьотчет").unwrap();
        assert!(form.messages.join("\n").contains("Отчёт выполнен"));
    }

    #[test]
    fn configured_form_without_layout_falls_back_to_object_attributes() {
        let obj = MetadataObject {
            name: "Обработка1".into(),
            synonym: "Обработка 1".into(),
            kind: ObjectKind::DataProcessor,
            attributes: vec![meta_attr("Параметр", TypeDef::Number { length: 10, precision: 2 })],
            tabular_sections: Vec::new(),
            forms: vec![FormMeta {
                name: "Форма".into(),
                kind: FormKind::Item,
                module: String::new(),
                layout: None,
            }],
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let cfg = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            objects: vec![obj],
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let mut db = db_with(cfg);
        let form = ObjectForm::open(&mut db, "Обработка1", Some("Форма")).unwrap();
        assert_eq!(form.form_name.as_deref(), Some("Форма"));
        assert!(!form.default_form);
        assert!(form.model.find_element_named("Параметр").is_some());
        assert_eq!(form.get("Параметр"), Some(&Value::Number(0.0)));
    }

    #[test]
    fn duplicated_object_name_resolves_the_form_owner_and_seeds_standard_parameters() {
        let module = r#"
        Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
            Если Параметры.Отбор.Свойство("Владелец") Тогда
                Значение = Параметры.МойПараметр;
            КонецЕсли;
            Параметры.Свойство("АвтоТест");
        КонецПроцедуры
        "#;
        let catalog = MetadataObject {
            name: "Дубликат".into(),
            synonym: "Дубликат".into(),
            kind: ObjectKind::Catalog,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: vec![FormMeta {
                name: "ФормаСписка".into(),
                kind: FormKind::List,
                module: module.to_string(),
                layout: Some(FormLayout::default()),
            }],
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let enumeration = MetadataObject {
            name: "Дубликат".into(),
            synonym: "Дубликат".into(),
            kind: ObjectKind::Enumeration,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let cfg = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            objects: vec![enumeration, catalog],
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let mut db = db_with(cfg);
        let form = ObjectForm::open(&mut db, "Дубликат", Some("ФормаСписка")).expect("open");
        // The enumeration with the same name has no forms; the catalog owns
        // the requested form and must be picked instead of the first match.
        assert_eq!(form.object_kind, ObjectKind::Catalog);
        assert!(form.open_error.is_none(), "{:?}", form.open_error);
        // Standard list-form parameters are present even without a layout
        // parameter table.
        assert!(matches!(form.parameter("Отбор"), Some(Value::Structure(_))));
        // A parameter referenced directly from the module is injected.
        assert_eq!(form.parameter("МойПараметр"), Some(&Value::Undefined));
        // Method calls (`Параметры.Свойство(...)`) are not parameters.
        assert!(form.parameter("Свойство").is_none());
        assert!(form.parameter("АвтоТест").is_none());
        // Standard owner-object properties are seeded for referenceable
        // objects, so `Объект.Ссылка.Пустая()` works before a record is bound.
        assert_eq!(
            form.object_property("Ссылка"),
            Some(&Value::Ref(crate::core::Ref::new("Дубликат", "")))
        );
        assert_eq!(form.object_property("ПометкаУдаления"), Some(&Value::Bool(false)));
    }

    #[test]
    #[ignore = "loads the 263 MB UATProf .cf and probes report/data-processor forms"]
    fn probe_real_uat_report_forms() {
        use crate::meta::loader::load_configuration_from_cf;
        use std::time::Instant;
        let path = std::env::var("UATPRO_CF").unwrap_or_else(|_| {
            r"C:\Users\victor\Desktop\Projects\1с\configs\Конфигурация 1СУправление автотранспортом Проф, редакция 2.2, версия 2.2.31.1 от 27.12.2024\UATProf_2.2.31.1.cf".to_string()
        });
        let started = Instant::now();
        let config = load_configuration_from_cf(std::path::Path::new(&path)).expect("load UAT cf");
        println!(
            "loaded UAT cf in {:.1}s, objects={}",
            started.elapsed().as_secs_f64(),
            config.objects.len()
        );
        let mut reports = 0usize;
        let mut processors = 0usize;
        let mut total_forms = 0usize;
        let mut with_layout = 0usize;
        let mut with_elements = 0usize;
        let mut with_attrs = 0usize;
        let mut with_module = 0usize;
        let mut parsed = 0usize;
        let mut parse_errs = 0usize;
        let mut with_commands = 0usize;
        let mut objects_without_forms = 0usize;
        let mut candidates: Vec<(String, String, usize, usize, usize)> = Vec::new();
        let mut hint_kinds: BTreeMap<String, usize> = BTreeMap::new();
        let mut all_forms = 0usize;
        let mut report_with_attrs = 0usize;
        let mut report_with_module = 0usize;
        let mut sample_reports = 0usize;
        for obj in &config.objects {
            all_forms += obj.forms.len();
            if !matches!(obj.kind, ObjectKind::Report | ObjectKind::DataProcessor) {
                continue;
            }
            if obj.kind == ObjectKind::Report {
                reports += 1;
            } else {
                processors += 1;
            }
            if !obj.attributes.is_empty() {
                report_with_attrs += 1;
            }
            if !obj.module.is_empty() {
                report_with_module += 1;
            }
            if sample_reports < 6 {
                println!(
                    "sample {:?} {}: attrs={} forms={} module_chars={} tabs={}",
                    obj.kind,
                    obj.name,
                    obj.attributes.len(),
                    obj.forms.len(),
                    obj.module.chars().count(),
                    obj.tabular_sections.len()
                );
                sample_reports += 1;
            }
            if obj.forms.is_empty() {
                objects_without_forms += 1;
            }
            for form in &obj.forms {
                total_forms += 1;
                if form.layout.is_some() {
                    with_layout += 1;
                }
                let model = build_configured_model(obj, form, &config);
                if !model.elements.is_empty() || !model.groups.is_empty() {
                    with_elements += 1;
                }
                if !model.attributes.is_empty() {
                    with_attrs += 1;
                }
                if !model.module.trim().is_empty() {
                    with_module += 1;
                }
                if model.module_error.is_none() && !model.module.trim().is_empty() {
                    parsed += 1;
                }
                if model.module_error.is_some() {
                    parse_errs += 1;
                }
                if !model.commands.is_empty() {
                    with_commands += 1;
                }
                if let Some(layout) = &form.layout {
                    for attr in &layout.attributes {
                        let hint = attr
                            .ty_hint
                            .clone()
                            .unwrap_or_else(|| "(none)".into());
                        *hint_kinds.entry(hint).or_insert(0) += 1;
                    }
                    if !form.module.trim().is_empty()
                        && model.module_error.is_none()
                        && candidates.len() < 30
                    {
                        candidates.push((
                            obj.name.clone(),
                            form.name.clone(),
                            model.elements.len() + model.groups.len(),
                            model.attributes.len(),
                            model.commands.len(),
                        ));
                    }
                }
            }
        }
        println!(
            "objects: reports={} processors={} without_forms={}",
            reports, processors, objects_without_forms
        );
        println!(
            "all_forms={} report_with_attrs={} report_with_module={}",
            all_forms, report_with_attrs, report_with_module
        );
        println!(
            "forms: total={} layout={} elements={} attrs={} module={} parsed={} parse_errors={} commands={}",
            total_forms, with_layout, with_elements, with_attrs, with_module, parsed, parse_errs, with_commands
        );
        let mut hints: Vec<(String, usize)> = hint_kinds.into_iter().collect();
        hints.sort_by(|a, b| b.1.cmp(&a.1));
        println!("layout attribute ty_hints (top 20): {:?}", &hints[..hints.len().min(20)]);
        println!("candidate forms (object, form, elements, attrs, commands):");
        for c in &candidates {
            println!("  {:?}", c);
        }
        // Build the runtime form (and run its server events) for the first
        // few candidates on a copy of the configuration.
        let db_config = Configuration {
            name: config.name.clone(),
            synonym: config.synonym.clone(),
            version: config.version.clone(),
            objects: config.objects.clone(),
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let mut db = Db::new(db_config);
        let mut opened = 0usize;
        let mut opened_clean = 0usize;
        let mut opened_with_error = 0usize;
        for (obj_name, form_name, ..) in candidates.iter().take(8) {
            let started = Instant::now();
            match ObjectForm::open(&mut db, obj_name, Some(form_name)) {
                Ok(mut form) => {
                    opened += 1;
                    if form.open_error.is_some() {
                        opened_with_error += 1;
                    } else {
                        opened_clean += 1;
                    }
                    println!(
                        "open {}.{}: {:.2}s open_error={:?} attrs={} procs={} cmds={} msgs={}",
                        obj_name,
                        form_name,
                        started.elapsed().as_secs_f64(),
                        form.open_error.as_deref().map(|s| s.chars().take(140).collect::<String>()),
                        form.attribute_names().len(),
                        form.procedures.len(),
                        form.executable_commands().len(),
                        form.messages.len()
                    );
                    if let Some(cmd) = form.executable_commands().into_iter().next() {
                        let started = Instant::now();
                        let result = form.apply_command(&cmd.action, &mut db);
                        println!(
                            "  cmd {} -> {:?} ({:.2}s) last_error={:?} result_rows={:?}",
                            cmd.action,
                            result.as_ref().err().map(|e| e.to_string()),
                            started.elapsed().as_secs_f64(),
                            form.last_error.as_deref().map(|s| s.chars().take(140).collect::<String>()),
                            form.result_table.as_ref().map(|t| t.row_count())
                        );
                    }
                }
                Err(e) => {
                    println!("open {}.{} failed: {}", obj_name, form_name, e);
                }
            }
        }
        println!(
            "opened={} clean={} with_error={} total_time={:.1}s",
            opened,
            opened_clean,
            opened_with_error,
            started.elapsed().as_secs_f64()
        );
    }

    #[test]
    fn cancel_in_create_at_server_is_reported() {
        let module = r#"
        Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
            Сообщить("Проверка");
            Отказ = Истина;
        КонецПроцедуры
        "#;
        let obj = MetadataObject {
            name: "ОтчетОтмена".into(),
            synonym: "Отмена".into(),
            kind: ObjectKind::Report,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: vec![FormMeta {
                name: "Форма".into(),
                kind: FormKind::Item,
                module: module.to_string(),
                layout: None,
            }],
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let cfg = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            objects: vec![obj],
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let mut db = db_with(cfg);
        let form = ObjectForm::open(&mut db, "ОтчетОтмена", None).unwrap();
        assert!(form.cancelled);
        assert!(form.open_error.as_deref().unwrap_or("").contains("отменено"));
        assert!(form.messages.iter().any(|m| m.contains("Проверка")));
    }

    #[test]
    fn report_form_runs_data_composition_schema_and_publishes_result_table() {
        let schema_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<SchemaFile xmlns="" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema">
    <dataSet xsi:type="DataSetQuery">
      <name>НаборДанных1</name>
      <field xsi:type="DataSetFieldField"><dataPath>Наименование</dataPath><field>Наименование</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Цена</dataPath><field>Цена</field></field>
      <query>ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура</query>
    </dataSet>
    <settingsVariant><name>Основной</name></settingsVariant>
  </dataCompositionSchema>
</SchemaFile>"#;
        let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <selection>
    <item xsi:type="SelectedItemField"><field>Наименование</field></item>
    <item xsi:type="SelectedItemField"><field>Цена</field></item>
  </selection>
  <order>
    <item xsi:type="OrderItemField"><field>Наименование</field><orderType>Asc</orderType></item>
  </order>
</Settings>"#;
        let mut config = crate::meta::demo::demo_configuration();
        config.objects.push(MetadataObject {
            name: "ОтчетСКД".into(),
            synonym: "Отчёт с СКД".into(),
            kind: ObjectKind::Report,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        });
        config.objects.push(MetadataObject {
            name: "ОтчетБезСКД".into(),
            synonym: "Отчёт без СКД".into(),
            kind: ObjectKind::Report,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        });
        config.object_extras.insert(
            "ОтчетСКД".into(),
            crate::meta::ObjectExtras {
                dcs_templates: vec![crate::meta::DcsTemplateDef {
                    guid: "eeeeeeee-0000-0000-0000-000000000010".into(),
                    name: "ОсновнаяСхемаКомпоновкиДанных".into(),
                    synonym: "Основная схема компоновки данных".into(),
                    schema_xml: Some(schema_xml.into()),
                    settings_xml: vec![settings_xml.into()],
                }],
                ..Default::default()
            },
        );
        let mut db = db_with(config);
        let item = db
            .create_catalog_item("Номенклатура", "", "Яблоки")
            .unwrap();
        db.catalog_item_mut("Номенклатура", &item.key)
            .unwrap()
            .attrs
            .insert("Цена".into(), Value::Number(10.0));
        let _second = db
            .create_catalog_item("Номенклатура", "", "Апельсины")
            .unwrap();

        let mut form = ObjectForm::open(&mut db, "ОтчетСКД", None).expect("open report form");
        assert_eq!(
            form.data_composition_templates(&db),
            vec!["ОсновнаяСхемаКомпоновкиДанных".to_string()]
        );
        assert!(form.result_table.is_none());
        form.run_data_composition(&mut db).expect("run DCS report");
        assert!(form.last_error.is_none(), "{:?}", form.last_error);
        assert_eq!(
            form.result_source.as_deref(),
            Some("СКД «ОсновнаяСхемаКомпоновкиДанных»")
        );
        let table = form.result_table.as_ref().expect("DCS result table");
        assert_eq!(table.columns, vec!["Наименование", "Цена"]);
        assert_eq!(
            table.rows,
            vec![
                vec!["Апельсины".to_string(), "0".to_string()],
                vec!["Яблоки".to_string(), "10".to_string()],
            ]
        );
        assert!(form
            .messages
            .iter()
            .any(|m| m.contains("СКД «ОсновнаяСхемаКомпоновкиДанных» сформирована")));

        // A report without a DCS template reports a clear error.
        let mut missing = ObjectForm::open(&mut db, "ОтчетБезСКД", None).unwrap();
        let err = missing
            .run_data_composition(&mut db)
            .expect_err("no DCS template");
        assert!(err.to_string().contains("нет схемы компоновки данных"));
        assert!(missing
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("нет схемы компоновки данных"));
    }

    #[test]
    fn report_form_selects_dcs_variant_and_parameters_and_reports_unsupported_schema() {
        let schema_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<SchemaFile xmlns="" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema">
    <dataSet xsi:type="DataSetQuery">
      <name>НаборДанных1</name>
      <field xsi:type="DataSetFieldField"><dataPath>Наименование</dataPath><field>Наименование</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Цена</dataPath><field>Цена</field></field>
      <query>ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура ГДЕ Цена &gt;= &amp;МинЦена</query>
    </dataSet>
    <parameter>
      <name>МинЦена</name>
      <title xmlns:d4p1="http://v8.1c.ru/8.1/data/core" xsi:type="d4p1:LocalStringType">
        <d4p1:item><d4p1:lang>ru</d4p1:lang><d4p1:content>Минимальная цена</d4p1:content></d4p1:item>
      </title>
      <value xsi:type="xs:decimal">50</value>
    </parameter>
    <settingsVariant><name xmlns="http://v8.1c.ru/8.1/data-composition-system/settings">Основной</name></settingsVariant>
    <settingsVariant><name xmlns="http://v8.1c.ru/8.1/data-composition-system/settings">Дорогие</name></settingsVariant>
  </dataCompositionSchema>
</SchemaFile>"#;
        let settings_all = r#"<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <selection>
    <item xsi:type="SelectedItemField"><field>Наименование</field></item>
    <item xsi:type="SelectedItemField"><field>Цена</field></item>
  </selection>
  <order><item xsi:type="OrderItemField"><field>Наименование</field><orderType>Asc</orderType></item></order>
</Settings>"#;
        let settings_expensive = r#"<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xmlns:dcscor="http://v8.1c.ru/8.1/data-composition-system/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <selection>
    <item xsi:type="SelectedItemField"><field>Наименование</field></item>
    <item xsi:type="SelectedItemField"><field>Цена</field></item>
  </selection>
  <filter>
    <item xsi:type="FilterItemComparison">
      <left xsi:type="dcscor:Field">Цена</left>
      <comparisonType>GreaterOrEqual</comparisonType>
      <right xsi:type="xs:decimal">150</right>
    </item>
  </filter>
  <order><item xsi:type="OrderItemField"><field>Наименование</field><orderType>Asc</orderType></item></order>
</Settings>"#;
        let object_schema = r#"<?xml version="1.0" encoding="UTF-8"?>
<SchemaFile xmlns="" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema">
    <dataSet xsi:type="DataSetObject">
      <name>Объекты</name>
      <field xsi:type="DataSetFieldField"><dataPath>Наименование</dataPath><field>Наименование</field></field>
      <objectName>Справочник.Номенклатура</objectName>
    </dataSet>
  </dataCompositionSchema>
</SchemaFile>"#;
        let mut config = crate::meta::demo::demo_configuration();
        for name in ["ОтчетВарианты", "ОтчетОбъектный"] {
            config.objects.push(MetadataObject {
                name: name.into(),
                synonym: name.into(),
                kind: ObjectKind::Report,
                attributes: Vec::new(),
                tabular_sections: Vec::new(),
                forms: Vec::new(),
                module: String::new(),
                posting: false,
                number_length: 0,
                number_auto: false,
                periodic: false,
            });
        }
        config.object_extras.insert(
            "ОтчетВарианты".into(),
            crate::meta::ObjectExtras {
                dcs_templates: vec![crate::meta::DcsTemplateDef {
                    guid: "eeeeeeee-0000-0000-0000-000000000011".into(),
                    name: "СхемаСВариантами".into(),
                    synonym: "Схема с вариантами".into(),
                    schema_xml: Some(schema_xml.into()),
                    settings_xml: vec![settings_all.into(), settings_expensive.into()],
                }],
                ..Default::default()
            },
        );
        config.object_extras.insert(
            "ОтчетОбъектный".into(),
            crate::meta::ObjectExtras {
                dcs_templates: vec![crate::meta::DcsTemplateDef {
                    guid: "eeeeeeee-0000-0000-0000-000000000012".into(),
                    name: "ОбъектнаяСхема".into(),
                    synonym: "Объектная схема".into(),
                    schema_xml: Some(object_schema.into()),
                    settings_xml: Vec::new(),
                }],
                ..Default::default()
            },
        );
        let mut db = db_with(config);
        for (name, price) in [("Дешёвый", 30.0), ("Средний", 100.0), ("Дорогой", 200.0)] {
            let item = db
                .create_catalog_item("Номенклатура", "", name)
                .unwrap();
            db.catalog_item_mut("Номенклатура", &item.key)
                .unwrap()
                .attrs
                .insert("Цена".into(), Value::Number(price));
        }
        let mut form =
            ObjectForm::open(&mut db, "ОтчетВарианты", None).expect("open report form");
        assert_eq!(
            form.data_composition_variants(&db, None),
            vec!["Основной".to_string(), "Дорогие".to_string()]
        );
        let parameters = form.data_composition_parameters(&db, None);
        assert_eq!(parameters.len(), 1);
        assert_eq!(parameters[0].name, "МинЦена");
        assert_eq!(parameters[0].title.as_deref(), Some("Минимальная цена"));
        assert_eq!(
            crate::query::dcs::dcs_parameter_default_text(&parameters[0]),
            "50"
        );

        // First variant: default parameter 50 filters out the cheap item.
        form.run_data_composition(&mut db).expect("variant 0 default");
        let table = form.result_table.as_ref().expect("result table");
        assert_eq!(
            table.rows,
            vec![
                vec!["Дорогой".to_string(), "200".to_string()],
                vec!["Средний".to_string(), "100".to_string()],
            ]
        );
        // First variant with an explicit parameter override.
        let params = BTreeMap::from([(
            "МинЦена".to_string(),
            crate::query::dcs::coerce_dcs_parameter_value(&parameters[0], "150"),
        )]);
        form.run_data_composition_with(&mut db, None, Some(0), &params)
            .expect("variant 0 override");
        let table = form.result_table.as_ref().expect("result table");
        assert_eq!(
            table.rows,
            vec![vec!["Дорогой".to_string(), "200".to_string()]]
        );
        assert!(form
            .messages
            .iter()
            .any(|message| message.contains("(параметров: 1)")));
        // Second variant adds a settings filter Цена >= 150.
        form.run_data_composition_variant(&mut db, None, Some(1))
            .expect("variant 1");
        let table = form.result_table.as_ref().expect("result table");
        assert_eq!(
            table.rows,
            vec![vec!["Дорогой".to_string(), "200".to_string()]]
        );
        assert!(form.last_error.is_none());

        // Unsupported DataSetObject schema produces a clear message.
        let mut object_form =
            ObjectForm::open(&mut db, "ОтчетОбъектный", None).expect("open object report form");
        let err = object_form
            .run_data_composition(&mut db)
            .expect_err("DataSetObject is unsupported");
        let text = err.to_string();
        assert!(text.contains("DataSetObject"), "{}", text);
        assert!(text.contains("object data sources are not supported"), "{}", text);
        assert!(object_form
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("DataSetObject"));
        assert!(object_form
            .messages
            .iter()
            .any(|message| message.contains("DataSetObject")));
    }

    #[test]
    fn managed_form_context_attributes_parameters_object_module_and_template() {
        use crate::meta::mxl::{MxlArea, MxlCell, MxlCellKind, MxlRow, MxlTemplate};
        use crate::meta::PrintTemplateDef;

        let form_module = r#"
        &НаСервере
        Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
            Сообщить("форма=" + ИмяФормы + ";период=" + Параметры.Период);
            ВладелецФормы = "Владелец:" + ИмяФормы;
            Реквизиты.КлючУникальности.Значение = "Ключ:" + ЭтаФорма.Заголовок;
            ЭтаФорма.XMLНастройки = "<настройки/>";
            Отбор = "отбор-1";
            Сообщить("заголовок=" + ЭтаФорма.Заголовок);
        КонецПроцедуры

        &НаСервере
        Процедура КомандаСформировать(Команда)
            Сообщить(ЭкспортныйВызов("прямой"));
            Сообщить(ОбработкаОбъект.ЭкспортныйВызов("метод"));
            Сообщить(Строка(ОбработкаОбъект.Состояние) + "|" + Строка(ОтчетОбъект.Состояние));
            ТабДок.Очистить();
            Макет = ПолучитьМакет("ОсновнойМакет");
            Область = Макет.ПолучитьОбласть("Строка");
            Область.Параметры.Номер = 7;
            ТабДок.Вывести(Область);
        КонецПроцедуры
        "#;
        let object_module = r#"
        Перем Состояние;
        Функция ЭкспортныйВызов(Текст) Экспорт
            ЭтотОбъект.Состояние = "готово:" + Текст;
            Сообщить("объект=" + Текст + ":" + СлужебныйТекст());
            Возврат "возврат:" + Текст;
        КонецФункции
        Функция СлужебныйТекст() Экспорт
            Возврат "служебный";
        КонецФункции
        "#;
        let layout = FormLayout {
            title: Some("Отчёт с контекстом".into()),
            attributes: vec![
                layout_attr("ВладелецФормы", "String", false),
                layout_attr("Отбор", "String", false),
                layout_attr("КлючУникальности", "String", false),
                layout_attr("XMLНастройки", "String", false),
                layout_attr("ТабДок", "SpreadsheetDocument", false),
            ],
            elements: vec![
                layout_field("ВладелецФормы", "Владелец", "ВладелецФормы"),
                layout_button("КомандаСформировать", "Сформировать"),
            ],
            parameters: vec![crate::meta::form_layout::FormLayoutParameter {
                name: "Период".into(),
                title: Some("Период".into()),
                ty_hint: Some("String".into()),
            }],
            module: String::new(),
            ..Default::default()
        };
        let obj = MetadataObject {
            name: "ОтчетФормы".into(),
            synonym: "Отчёт форм".into(),
            kind: ObjectKind::Report,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: vec![FormMeta {
                name: "ФормаОтчета".into(),
                kind: FormKind::Item,
                module: form_module.to_string(),
                layout: Some(layout),
            }],
            module: object_module.to_string(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let config = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            objects: vec![obj],
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: vec![PrintTemplateDef {
                guid: "tttttttt-0000-0000-0000-000000000001".into(),
                name: "ОсновнойМакет".into(),
                synonym: "Основной макет".into(),
                template: Some(MxlTemplate {
                    rows: vec![MxlRow {
                        index: 0,
                        cells: vec![MxlCell {
                            col: 0,
                            text: "Номер=[Номер]".into(),
                            kind: MxlCellKind::Text,
                            format: 0,
                            parameter: None,
                            number: None,
                        }],
                    }],
                    areas: vec![MxlArea {
                        name: "Строка".into(),
                        row_start: 0,
                        row_end: 0,
                        col_start: None,
                        col_end: None,
                    }],
                    ..Default::default()
                }),
            }],
        };
        let mut params = BTreeMap::new();
        params.insert("Период".to_string(), Value::String("2026".into()));
        let mut db = db_with(config);
        let mut form = ObjectForm::open_with_parameters(
            &mut db,
            "ОтчетФормы",
            Some("ФормаОтчета"),
            params,
        )
        .expect("open managed form");
        assert!(form.open_error.is_none(), "{:?}", form.open_error);
        assert_eq!(
            form.get("ВладелецФормы"),
            Some(&Value::String(
                "Владелец:Отчет.ОтчетФормы.Форма.ФормаОтчета".into()
            ))
        );
        assert_eq!(
            form.full_form_name(),
            "Отчет.ОтчетФормы.Форма.ФормаОтчета"
        );
        assert_eq!(form.attribute_title("ВладелецФормы"), Some("ВладелецФормы"));
        assert_eq!(form.parameter_title("Период"), Some("Период"));
        assert_eq!(
            form.get("КлючУникальности"),
            Some(&Value::String("Ключ:Отчёт с контекстом".into()))
        );
        assert_eq!(
            form.get("XMLНастройки"),
            Some(&Value::String("<настройки/>".into()))
        );
        assert_eq!(form.get("Отбор"), Some(&Value::String("отбор-1".into())));
        assert_eq!(
            form.parameter("Период"),
            Some(&Value::String("2026".into()))
        );
        assert!(form
            .messages
            .iter()
            .any(|m| m.contains("форма=Отчет.ОтчетФормы.Форма.ФормаОтчета;период=2026")));
        assert!(form
            .messages
            .iter()
            .any(|m| m.contains("заголовок=Отчёт с контекстом")));
        // Object-module exported procedures are listed and callable.
        assert!(form.find_procedure("ЭкспортныйВызов").is_some());
        assert!(form.find_procedure("СлужебныйТекст").is_some());
        form.apply_command("сформировать", &mut db)
            .expect("run command using object module and template");
        assert!(form.last_error.is_none(), "{:?}", form.last_error);
        assert!(form
            .messages
            .iter()
            .any(|m| m.contains("объект=прямой:служебный")));
        assert!(form
            .messages
            .iter()
            .any(|m| m.contains("объект=метод:служебный")));
        assert!(form.messages.iter().any(|m| m.contains("возврат:прямой")));
        assert!(form.messages.iter().any(|m| m.contains("возврат:метод")));
        assert_eq!(
            form.object_property("Состояние"),
            Some(&Value::String("готово:метод".into()))
        );
        let table = form.result_table.clone().expect("template result table");
        assert_eq!(form.result_source.as_deref(), Some("ТабДок"));
        assert_eq!(table.rows, vec![vec!["Номер=7".to_string()]]);
        // Object-module exported procedure can also be run directly.
        form.run_procedure(&mut db, "СлужебныйТекст").unwrap();
    }

    #[test]
    fn report_form_dcs_variant_produces_styled_result_and_styled_exports() {
        let schema_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<SchemaFile xmlns="" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema">
    <dataSet xsi:type="DataSetQuery">
      <name>НаборДанных1</name>
      <field xsi:type="DataSetFieldField"><dataPath>Наименование</dataPath><field>Наименование</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Цена</dataPath><field>Цена</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Артикул</dataPath><field>Артикул</field></field>
      <query>ВЫБРАТЬ Наименование, Цена, Артикул ИЗ Номенклатура</query>
    </dataSet>
    <settingsVariant><name>Основной</name></settingsVariant>
  </dataCompositionSchema>
</SchemaFile>"#;
        let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xmlns:dcscor="http://v8.1c.ru/8.1/data-composition-system/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <appearance>
    <dcscor:item xsi:type="SettingsParameterValue">
      <dcscor:parameter>ЦветФона</dcscor:parameter>
      <dcscor:value xsi:type="xs:string">#F0F0F0</dcscor:value>
    </dcscor:item>
  </appearance>
  <conditionalAppearance>
    <item>
      <use>true</use>
      <selection><item><field>Цена</field></item></selection>
      <filter>
        <item xsi:type="FilterItemComparison">
          <left xsi:type="dcscor:Field">Цена</left>
          <comparisonType>GreaterOrEqual</comparisonType>
          <right xsi:type="xs:decimal">100</right>
        </item>
      </filter>
      <appearance>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>ЦветТекста</dcscor:parameter>
          <dcscor:value xsi:type="v8ui:Color">#FF0000</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>ЦветФона</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">#FFFF00</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Жирный</dcscor:parameter>
          <dcscor:value xsi:type="xs:boolean">true</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Курсив</dcscor:parameter>
          <dcscor:value xsi:type="xs:boolean">true</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>ГоризонтальноеПоложение</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">Right</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Формат</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">ЧДЦ=2</dcscor:value>
        </dcscor:item>
      </appearance>
    </item>
    <item>
      <use>true</use>
      <selection><item><field>Цена</field></item></selection>
      <filter>
        <item xsi:type="FilterItemComparison">
          <left xsi:type="dcscor:Field">Цена</left>
          <comparisonType>Less</comparisonType>
          <right xsi:type="xs:decimal">100</right>
        </item>
      </filter>
      <appearance>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Текст</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">дешево</dcscor:value>
        </dcscor:item>
      </appearance>
    </item>
    <item>
      <use>true</use>
      <selection/>
      <filter>
        <item xsi:type="FilterItemComparison">
          <left xsi:type="dcscor:Field">Наименование</left>
          <comparisonType>Equal</comparisonType>
          <right xsi:type="xs:string">Скрытая</right>
        </item>
      </filter>
      <appearance>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Видимость</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">false</dcscor:value>
        </dcscor:item>
      </appearance>
    </item>
    <item>
      <use>true</use>
      <selection><item><field>Артикул</field></item></selection>
      <filter/>
      <appearance>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Видимость</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">false</dcscor:value>
        </dcscor:item>
      </appearance>
    </item>
  </conditionalAppearance>
  <selection>
    <item xsi:type="SelectedItemField"><field>Наименование</field></item>
    <item xsi:type="SelectedItemField"><field>Цена</field></item>
    <item xsi:type="SelectedItemField"><field>Артикул</field></item>
  </selection>
</Settings>"#;
        let mut config = crate::meta::demo::demo_configuration();
        config.objects.push(MetadataObject {
            name: "ОтчетСтиль".into(),
            synonym: "Отчёт со стилем".into(),
            kind: ObjectKind::Report,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        });
        config.object_extras.insert(
            "ОтчетСтиль".into(),
            crate::meta::ObjectExtras {
                dcs_templates: vec![crate::meta::DcsTemplateDef {
                    guid: "eeeeeeee-0000-0000-0000-000000000013".into(),
                    name: "СхемаСоСтилем".into(),
                    synonym: "Схема со стилем".into(),
                    schema_xml: Some(schema_xml.into()),
                    settings_xml: vec![settings_xml.into()],
                }],
                ..Default::default()
            },
        );
        let mut db = db_with(config);
        for (name, price, article) in [
            ("Товар", 200.0, "A-1"),
            ("Дешёвый", 60.0, "A-2"),
            ("Скрытая", 300.0, "A-3"),
        ] {
            let item = db.create_catalog_item("Номенклатура", "", name).unwrap();
            let attrs = &mut db.catalog_item_mut("Номенклатура", &item.key).unwrap().attrs;
            attrs.insert("Цена".into(), Value::Number(price));
            attrs.insert("Артикул".into(), Value::String(article.into()));
        }
        let mut form = ObjectForm::open(&mut db, "ОтчетСтиль", None).expect("open report form");
        form.run_data_composition(&mut db).expect("run styled DCS");

        let styled = form.styled_result().expect("styled DCS result");
        assert!(styled.appearance.is_column_hidden(2));
        assert_eq!(
            styled.appearance.hidden_rows.iter().filter(|hidden| **hidden).count(),
            1
        );
        let visible = form.visible_result_table().expect("visible table");
        assert_eq!(visible.columns, vec!["Наименование", "Цена"]);
        assert!(visible.rows.iter().any(|row| row == &vec!["Товар".to_string(), "200.00".to_string()]));
        assert!(visible.rows.iter().any(|row| row == &vec!["Дешёвый".to_string(), "дешево".to_string()]));
        assert!(visible.rows.iter().all(|row| !row.iter().any(|cell| cell == "Скрытая")));
        let price_row = styled
            .table
            .rows
            .iter()
            .position(|row| row.first().map(String::as_str) == Some("Товар"))
            .expect("Товар row");
        let price_cell = styled.appearance.cell(price_row, 1).expect("price cell");
        assert_eq!(price_cell.color.as_deref(), Some("#FF0000"));
        assert_eq!(price_cell.background.as_deref(), Some("#FFFF00"));
        assert_eq!(price_cell.bold, Some(true));
        assert_eq!(price_cell.italic, Some(true));
        assert_eq!(price_cell.horizontal_align.as_deref(), Some("Right"));
        assert_eq!(price_cell.format.as_deref(), Some("ЧДЦ=2"));

        let html = form.result_export_html("Отчёт СКД").expect("HTML export");
        assert!(html.contains("color:#FF0000"), "{}", html);
        assert!(html.contains("background-color:#FFFF00"));
        assert!(html.contains("font-weight:bold"));
        assert!(html.contains("font-style:italic"));
        assert!(html.contains("text-align:right"));
        assert!(html.contains(">200.00</td>"));
        assert!(html.contains(">дешево</td>"));
        assert!(!html.contains("<th>Артикул</th>"));
        assert!(!html.contains("Скрытая"));

        let csv = form.result_export_csv().expect("CSV export");
        assert!(csv.starts_with("\u{feff}Наименование,Цена\r\n"), "{:?}", csv);
        assert!(csv.contains("Товар,200.00"));
        assert!(csv.contains("Дешёвый,дешево"));
        assert!(!csv.contains("Артикул"));
        assert!(!csv.contains("Скрытая"));

        let xml = form
            .result_export_spreadsheet_xml("Отчёт СКД")
            .expect("SpreadsheetML export");
        assert!(xml.contains("ss:Color=\"#FF0000\""), "{}", xml);
        assert!(xml.contains("ss:Color=\"#FFFF00\""));
        assert!(xml.contains("ss:Bold=\"1\""));
        assert!(xml.contains("ss:Italic=\"1\""));
        assert!(xml.contains("ss:Horizontal=\"Right\""));
        assert!(xml.contains(">200.00</Data>"));
        assert!(xml.contains(">дешево</Data>"));
        assert!(!xml.contains("Артикул"));
        assert!(!xml.contains("Скрытая"));
    }

    #[test]
    fn complex_form_attribute_hints_initialize_runtime_objects() {
        let module = r#"
        Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
            Список.Параметры.УстановитьЗначениеПараметра("Ключ", 1);
            Сообщить("Пар=" + Строка(Список.Параметры.ПолучитьЗначениеПараметра("Ключ")));
            Список.Отбор.Элементы.Очистить();
            Элемент = Список.Отбор.Элементы.Добавить();
            Элемент.ЛевоеЗначение = "Организация";
            Сообщить("Отбор=" + Строка(Список.Отбор.Элементы.Количество()));
            СписокЗначений.Очистить();
            СписокЗначений.Добавить("А");
            Сообщить("Список=" + Строка(СписокЗначений.Количество()));
            Таблица.Колонки.Добавить("Кол1");
            Сообщить("Таблица=" + Строка(Таблица.Количество()));
            Дерево.Колонки.Добавить("Колонка1");
            Дерево.Строки.Добавить();
            Сообщить("Дерево=" + Строка(Дерево.Строки.Количество()));
            ТабДок.Вывести("Ячейка");
            Сообщить("ТабДок=" + ТабДок.ПолучитьТекст());
        КонецПроцедуры
        "#;
        let layout = FormLayout {
            title: Some("Форма со сложными реквизитами".into()),
            attributes: vec![
                layout_attr("Список", "DynamicList", true),
                layout_attr("СписокЗначений", VALUE_LIST_TYPE_GUID, false),
                layout_attr("Таблица", TABLE_VALUE_TYPE_GUID, false),
                layout_attr("Дерево", VALUE_TREE_TYPE_GUID, false),
                layout_attr("ТабДок", SPREADSHEET_TYPE_GUID, false),
                layout_attr("Ид", UUID_TYPE_GUID, false),
            ],
            ..Default::default()
        };
        let obj = MetadataObject {
            name: "ОбработкаГипотезы".into(),
            synonym: "Обработка".into(),
            kind: ObjectKind::DataProcessor,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: vec![FormMeta {
                name: "Форма".into(),
                kind: FormKind::Item,
                module: module.to_string(),
                layout: Some(layout),
            }],
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let cfg = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            objects: vec![obj],
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let mut db = db_with(cfg);
        let form = ObjectForm::open(&mut db, "ОбработкаГипотезы", Some("Форма")).unwrap();
        assert!(form.open_error.is_none(), "{:?}", form.open_error);
        assert!(form.messages.iter().any(|m| m == "Пар=1"), "{:?}", form.messages);
        assert!(form.messages.iter().any(|m| m == "Отбор=1"), "{:?}", form.messages);
        assert!(form.messages.iter().any(|m| m == "Список=1"), "{:?}", form.messages);
        assert!(form.messages.iter().any(|m| m == "Таблица=0"), "{:?}", form.messages);
        assert!(form.messages.iter().any(|m| m == "Дерево=1"), "{:?}", form.messages);
        assert!(form.messages.iter().any(|m| m == "ТабДок=Ячейка"), "{:?}", form.messages);
    }

    #[test]
    fn object_metadata_marker_exposes_attributes_forms_and_methods() {
        let module = r#"
        Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
            М = ОбработкаОбъект.Метаданные();
            Сообщить(М.ПолноеИмя());
            Сообщить(Строка(М.Реквизиты.Параметр.Тип.Типы()[0]));
            Сообщить(Строка(М.Формы.Количество()));
            Сообщить(Строка(М.Формы.Форма.ПолноеИмя()));
        КонецПроцедуры
        "#;
        let obj = MetadataObject {
            name: "ОбработкаМета".into(),
            synonym: "Обработка".into(),
            kind: ObjectKind::DataProcessor,
            attributes: vec![meta_attr(
                "Параметр",
                TypeDef::Number {
                    length: 10,
                    precision: 2,
                },
            )],
            tabular_sections: Vec::new(),
            forms: vec![FormMeta {
                name: "Форма".into(),
                kind: FormKind::Item,
                module: module.to_string(),
                layout: None,
            }],
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let cfg = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            objects: vec![obj],
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let mut db = db_with(cfg);
        let form = ObjectForm::open(&mut db, "ОбработкаМета", Some("Форма")).unwrap();
        assert!(form.open_error.is_none(), "{:?}", form.open_error);
        assert!(
            form.messages.iter().any(|m| m == "Обработка.ОбработкаМета"),
            "{:?}",
            form.messages
        );
        assert!(form.messages.iter().any(|m| m == "Число"), "{:?}", form.messages);
        assert!(form.messages.iter().any(|m| m == "1"), "{:?}", form.messages);
        assert!(
            form.messages
                .iter()
                .any(|m| m == "Обработка.ОбработкаМета.Форма.Форма"),
            "{:?}",
            form.messages
        );
    }

    #[test]
    fn cancelled_open_keeps_database_configuration_usable() {
        let module = r#"
        Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
            Отказ = Истина;
        КонецПроцедуры
        "#;
        let obj = MetadataObject {
            name: "ОтчетОтмена".into(),
            synonym: "Отмена".into(),
            kind: ObjectKind::Report,
            attributes: vec![meta_attr("Параметр", TypeDef::String { length: 10 })],
            tabular_sections: Vec::new(),
            forms: vec![FormMeta {
                name: "Форма".into(),
                kind: FormKind::Item,
                module: module.to_string(),
                layout: None,
            }],
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let cfg = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            objects: vec![obj],
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let mut db = db_with(cfg);
        let form = ObjectForm::open(&mut db, "ОтчетОтмена", None).unwrap();
        assert!(form.cancelled);
        assert!(db.config.object("ОтчетОтмена").is_some());
        assert_eq!(db.config.name, "Тест");
        let second = ObjectForm::open(&mut db, "ОтчетОтмена", None).unwrap();
        assert!(second.cancelled);
        assert!(db.config.object("ОтчетОтмена").is_some());
    }

    /// Guarded real-configuration probe: runs only with
    /// `REMOVE1C_REAL_BASE_TEST=1` and skips configurations that are absent.
    /// It opens every managed form of Report/DataProcessor/Catalog/Document
    /// objects from UAT/ZUP/UPP `.cf` files and runs the first executable
    /// command of each opened form (bounded by
    /// `REMOVE1C_REAL_PROBE_MAX_FORMS` / `REMOVE1C_REAL_PROBE_CMD_MAX`).
    #[test]
    fn guarded_real_config_managed_forms_probe() {
        use crate::meta::loader::load_configuration_from_cf;
        use std::path::{Path, PathBuf};
        use std::time::Instant;

        if std::env::var("REMOVE1C_REAL_BASE_TEST").ok().as_deref() != Some("1") {
            return;
        }
        fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
            let entries = std::fs::read_dir(dir).ok()?;
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    if entry.file_name().to_string_lossy().eq_ignore_ascii_case(name) {
                        return Some(path);
                    }
                } else if path.is_dir() {
                    if let Some(found) = find_file(&path, name) {
                        return Some(found);
                    }
                }
            }
            None
        }
        let config_dir = std::env::var("REMOVE1C_REAL_CONFIG_DIR").unwrap_or_else(|_| {
            r"C:\Users\victor\Desktop\Projects\1c\configs".to_string()
        });
        let max_forms: usize = std::env::var("REMOVE1C_REAL_PROBE_MAX_FORMS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(usize::MAX);
        let cmd_max: usize = std::env::var("REMOVE1C_REAL_PROBE_CMD_MAX")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(usize::MAX);
        let configs = [
            ("UAT", "UATProf_2.2.31.1.cf"),
            ("ZUP", "HRM_3_1_40_24_cf.cf"),
            ("UPP", "Enterprise_1_3_290_1_cf.cf"),
        ];
        let only_configs: Vec<String> = std::env::var("REMOVE1C_REAL_PROBE_CONFIGS")
            .ok()
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let mut any = false;
        for (label, file_name) in configs {
            if !only_configs.is_empty()
                && !only_configs.iter().any(|w| w.eq_ignore_ascii_case(label))
            {
                continue;
            }
            let Some(path) = find_file(Path::new(&config_dir), file_name) else {
                println!("REAL_PROBE {}: skipped ({} not found)", label, file_name);
                continue;
            };
            any = true;
            let started = Instant::now();
            let config = load_configuration_from_cf(&path).expect("load real cf");
            let load_secs = started.elapsed().as_secs_f64();
            let mut cases: Vec<(String, String)> = Vec::new();
            for obj in &config.objects {
                if !matches!(
                    obj.kind,
                    ObjectKind::Report
                        | ObjectKind::DataProcessor
                        | ObjectKind::Catalog
                        | ObjectKind::Document
                ) {
                    continue;
                }
                for form in &obj.forms {
                    if cases.len() >= max_forms {
                        break;
                    }
                    cases.push((obj.name.clone(), form.name.clone()));
                }
            }
            let mut db = Db::new(config);
            let mut opened = 0usize;
            let mut clean = 0usize;
            let mut with_error = 0usize;
            let mut failed = 0usize;
            let mut error_cats: BTreeMap<String, usize> = BTreeMap::new();
            let mut cmd_tried = 0usize;
            let mut cmd_ok = 0usize;
            let mut cmd_err = 0usize;
            let mut cmd_cats: BTreeMap<String, usize> = BTreeMap::new();
            let probe_started = Instant::now();
            for (obj_name, form_name) in &cases {
                match ObjectForm::open(&mut db, obj_name, Some(form_name)) {
                    Ok(mut form) => {
                        opened += 1;
                        if let Some(err) = &form.open_error {
                            with_error += 1;
                            let key: String = err.lines().next().unwrap_or(err).chars().take(160).collect();
                            *error_cats.entry(key).or_insert(0) += 1;
                        } else if form.model.module_error.is_none() && form.object_module_error.is_none() {
                            clean += 1;
                        }
                        if cmd_tried < cmd_max {
                            if let Some(cmd) = form.executable_commands().into_iter().next() {
                                cmd_tried += 1;
                                match form.apply_command(&cmd.action, &mut db) {
                                    Ok(()) => cmd_ok += 1,
                                    Err(e) => {
                                        if form.cancelled {
                                            cmd_ok += 1;
                                        } else {
                                            cmd_err += 1;
                                            let text = e.to_string();
                                            let key: String = text.lines().next().unwrap_or(&text).chars().take(160).collect();
                                            *cmd_cats.entry(key).or_insert(0) += 1;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        failed += 1;
                        let text = e.to_string();
                        let key: String = text.lines().next().unwrap_or(&text).chars().take(160).collect();
                        *error_cats.entry(format!("open_failed: {}", key)).or_insert(0) += 1;
                    }
                }
            }
            let mut top: Vec<(String, usize)> = error_cats.into_iter().collect();
            top.sort_by(|a, b| b.1.cmp(&a.1));
            println!(
                "REAL_PROBE {}: load={:.1}s forms={} opened={} clean={} with_error={} failed={} cmd_tried={} cmd_ok={} cmd_err={} time={:.1}s",
                label,
                load_secs,
                cases.len(),
                opened,
                clean,
                with_error,
                failed,
                cmd_tried,
                cmd_ok,
                cmd_err,
                probe_started.elapsed().as_secs_f64()
            );
            for (cat, count) in top.into_iter().take(8) {
                println!("REAL_PROBE {}   {:5}  {}", label, count, cat);
            }
            let mut top_cmd: Vec<(String, usize)> = cmd_cats.into_iter().collect();
            top_cmd.sort_by(|a, b| b.1.cmp(&a.1));
            for (cat, count) in top_cmd.into_iter().take(5) {
                println!("REAL_PROBE {}   cmd {:5}  {}", label, count, cat);
            }
            assert!(opened > 0, "real config {} produced no opened forms", label);
        }
        if !any {
            println!("REAL_PROBE: no real configuration files found under {}", config_dir);
        }
    }

    #[test]
    fn decoded_layout_types_initialize_form_attributes_and_parameters() {
        fn assert_marker(form: &ObjectForm, name: &str, kind: &str) -> BTreeMap<String, Value> {
            let value = form.get(name).unwrap_or_else(|| panic!("missing {}", name));
            let Value::Structure(s) = value else {
                panic!("{} expected marker structure, got {:?}", name, value);
            };
            assert_eq!(
                s.get(MARKER_KEY).and_then(|v| v.as_str()),
                Some(kind),
                "{} marker kind",
                name
            );
            s.clone()
        }
        let resolved_guid = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let unresolved_guid = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
        let composite_hint = format!("{}|String(20)", TABLE_VALUE_TYPE_GUID);
        let layout = FormLayout {
            title: Some("Типы реквизитов".into()),
            attributes: vec![
                layout_attr("Строка", "String", false),
                layout_attr("Число", "Number(10,2)", false),
                layout_attr("Дата", "Date", false),
                layout_attr("Флаг", "Boolean", false),
                layout_attr("Таблица", TABLE_VALUE_TYPE_GUID, false),
                layout_attr("СписокЗначений", VALUE_LIST_TYPE_GUID, false),
                layout_attr("Дерево", VALUE_TREE_TYPE_GUID, false),
                layout_attr("ТабДок", SPREADSHEET_TYPE_GUID, false),
                layout_attr("Ид", UUID_TYPE_GUID, false),
                layout_attr("ДинСписок", "DynamicList", true),
                layout_attr("Структура", "Structure", false),
                layout_attr("Массив", "Array", false),
                layout_attr("Соответствие", "Map", false),
                layout_attr(
                    "Цвет",
                    "#9cd510c7-abfc-11d4-9434-004095e12fc7",
                    false,
                ),
                layout_attr(
                    "Шрифт",
                    "#9cd510c8-abfc-11d4-9434-004095e12fc7",
                    false,
                ),
                layout_attr(
                    "ФорматированнаяСтрока",
                    "#140b5ff4-37b1-4df5-b5ec-a0bfd2b94f8f",
                    false,
                ),
                layout_attr(
                    "ФорматированныйДокумент",
                    "#151f8778-e2d0-496a-9f02-d9ffd93b57ec",
                    false,
                ),
                layout_attr(
                    "ТекстовыйДокумент",
                    "#ebf766b1-f32c-11d3-9851-008048da1252",
                    false,
                ),
                layout_attr(
                    "Период",
                    "#2fdc88ec-7c9b-43cd-8ba5-873f043bdd88",
                    false,
                ),
                layout_attr(
                    "Компоновщик",
                    "#cab0d12b-3c88-4993-8edc-8c3827cadc7d",
                    false,
                ),
                layout_attr(
                    "СсылкаСправочник",
                    "#e61ef7b8-f3e1-4f4b-8ac7-676e90524997",
                    false,
                ),
                layout_attr(
                    "СсылкаДокумент",
                    "#38bfd075-3e63-4aaa-a93e-94521380d579",
                    false,
                ),
                layout_attr(
                    "СсылкаНаОбъект",
                    "#280f5f0e-9c8a-49cc-bf6d-4d296cc17a63",
                    false,
                ),
                layout_attr("РешеннаяСсылка", &format!("#{}", resolved_guid), false),
                layout_attr("НеизвестнаяСсылка", &format!("#{}", unresolved_guid), false),
                layout_attr("Объединение", &composite_hint, false),
            ],
            parameters: vec![
                crate::meta::form_layout::FormLayoutParameter {
                    name: "Организация".into(),
                    title: Some("Организация".into()),
                    ty_hint: Some(format!("#{}", resolved_guid)),
                },
                crate::meta::form_layout::FormLayoutParameter {
                    name: "СтрокаПараметр".into(),
                    title: None,
                    ty_hint: Some("String(20)".into()),
                },
            ],
            ..Default::default()
        };
        assert_eq!(
            layout.attributes[0].form_type(),
            FormType::String { length: 0 }
        );
        assert_eq!(
            layout.attributes.iter().find(|a| a.name == "Цвет").unwrap().form_type(),
            FormType::Color
        );
        assert_eq!(
            layout.parameters.iter().find(|p| p.name == "Организация").unwrap().form_type(),
            FormType::UnknownRef {
                guid: resolved_guid.into()
            }
        );
        assert_eq!(
            layout.parameters[1].form_type(),
            FormType::String { length: 20 }
        );
        let obj = MetadataObject {
            name: "ОбработкаТипов".into(),
            synonym: "Обработка типов".into(),
            kind: ObjectKind::DataProcessor,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: vec![FormMeta {
                name: "Форма".into(),
                kind: FormKind::Item,
                module: String::new(),
                layout: Some(layout),
            }],
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let cfg = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            objects: vec![obj],
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: vec![MetadataRef {
                guid: resolved_guid.into(),
                kind_code: 56,
                name: "КаталогТест".into(),
                synonym: "Каталог тест".into(),
            }],
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let mut db = db_with(cfg);
        let form = ObjectForm::open(&mut db, "ОбработкаТипов", Some("Форма")).unwrap();
        assert!(form.open_error.is_none(), "{:?}", form.open_error);
        assert_eq!(form.get("Строка"), Some(&Value::String(String::new())));
        assert_eq!(form.get("Число"), Some(&Value::Number(0.0)));
        assert_eq!(form.get("Дата"), Some(&Value::Date(String::new())));
        assert_eq!(form.get("Флаг"), Some(&Value::Bool(false)));
        assert!(matches!(form.get("Таблица"), Some(Value::ValueTable(_))));
        assert_eq!(
            value_display(form.get("Таблица").unwrap()),
            "ТаблицаЗначений"
        );
        assert_marker(&form, "СписокЗначений", "СписокЗначений");
        assert_marker(&form, "Дерево", "ДеревоЗначений");
        let sheet = assert_marker(&form, "ТабДок", "ТабличныйДокумент");
        assert!(matches!(sheet.get("Области"), Some(Value::Array(a)) if a.is_empty()));
        assert_marker(&form, "Ид", "УникальныйИдентификатор");
        assert_marker(&form, "ДинСписок", "ДинамическийСписок");
        assert_eq!(form.get("Структура"), Some(&Value::Structure(BTreeMap::new())));
        assert_eq!(form.get("Массив"), Some(&Value::Array(Vec::new())));
        assert_eq!(form.get("Соответствие"), Some(&Value::Map(Vec::new())));
        let color = assert_marker(&form, "Цвет", "Цвет");
        assert_eq!(color.get("Красный"), Some(&Value::Number(0.0)));
        assert_eq!(color.get("Зеленый"), Some(&Value::Number(0.0)));
        assert_eq!(color.get("Синий"), Some(&Value::Number(0.0)));
        assert_marker(&form, "Шрифт", "Шрифт");
        let formatted = assert_marker(&form, "ФорматированнаяСтрока", "ФорматированнаяСтрока");
        assert!(matches!(formatted.get("Части"), Some(Value::Array(a)) if a.is_empty()));
        assert_eq!(formatted.get("Текст"), Some(&Value::String(String::new())));
        assert_marker(&form, "ФорматированныйДокумент", "ФорматированныйДокумент");
        assert_marker(&form, "ТекстовыйДокумент", "ТекстовыйДокумент");
        let period = assert_marker(&form, "Период", "СтандартныйПериод");
        assert_eq!(period.get("ДатаНачала"), Some(&Value::Date(String::new())));
        assert_eq!(period.get("ДатаОкончания"), Some(&Value::Date(String::new())));
        assert_marker(
            &form,
            "Компоновщик",
            "КомпоновщикНастроекКомпоновкиДанных",
        );
        let empty_ref = Value::Ref(crate::core::Ref::new("", ""));
        assert_eq!(form.get("СсылкаСправочник"), Some(&empty_ref));
        assert_eq!(form.get("СсылкаДокумент"), Some(&empty_ref));
        assert_eq!(form.get("СсылкаНаОбъект"), Some(&empty_ref));
        assert_eq!(
            form.get("РешеннаяСсылка"),
            Some(&Value::Ref(crate::core::Ref::new("КаталогТест", "")))
        );
        assert_eq!(form.get("НеизвестнаяСсылка"), Some(&Value::Undefined));
        assert_eq!(form.get("Объединение"), Some(&Value::Undefined));
        // Declared parameters without a supplied value receive their type's
        // default value (empty reference, empty string, ...), as in 1C.
        assert_eq!(
            form.parameter("Организация"),
            Some(&Value::Ref(crate::core::Ref::new("КаталогТест", "")))
        );
        assert_eq!(
            form.parameter("СтрокаПараметр"),
            Some(&Value::String(String::new()))
        );
    }

    #[test]
    fn metadata_type_guid_map_resolves_form_attributes_and_parameters() {
        let catalog_guid = "aabbcccc-1111-1111-1111-111111111111";
        let enum_guid = "aabbcccc-2222-2222-2222-222222222222";
        let unknown_guid = "aabbcccc-3333-3333-3333-333333333333";
        let layout = FormLayout {
            title: Some("Типы метаданных".into()),
            attributes: vec![
                layout_attr("Ссылка", &format!("#{}", catalog_guid), false),
                layout_attr("Перечисление", &format!("#{}", enum_guid), false),
                layout_attr("Неизвестная", &format!("#{}", unknown_guid), false),
            ],
            parameters: vec![
                crate::meta::form_layout::FormLayoutParameter {
                    name: "Организация".into(),
                    title: Some("Организация".into()),
                    ty_hint: Some(format!("#{}", catalog_guid.to_ascii_uppercase())),
                },
                crate::meta::form_layout::FormLayoutParameter {
                    name: "Режим".into(),
                    title: None,
                    ty_hint: Some(format!("#{}", enum_guid)),
                },
            ],
            ..Default::default()
        };
        let obj = MetadataObject {
            name: "ОбработкаТипов".into(),
            synonym: "Обработка типов".into(),
            kind: ObjectKind::DataProcessor,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: vec![FormMeta {
                name: "Форма".into(),
                kind: FormKind::Item,
                module: String::new(),
                layout: Some(layout),
            }],
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let mut cfg = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            objects: vec![obj],
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let mut type_guids = std::collections::HashMap::new();
        type_guids.insert(catalog_guid.into(), "Номенклатура".to_string());
        type_guids.insert(enum_guid.into(), "ВидыТуров".to_string());
        cfg.set_form_type_guids(type_guids);
        let mut db = db_with(cfg);
        let form = ObjectForm::open(&mut db, "ОбработкаТипов", Some("Форма")).unwrap();
        assert!(form.open_error.is_none(), "{:?}", form.open_error);
        let model_ty = |name: &str| {
            form.model
                .attributes
                .iter()
                .find(|a| a.name == name)
                .and_then(|a| a.ty.clone())
        };
        assert_eq!(
            model_ty("Ссылка"),
            Some(TypeDef::Ref {
                object: "Номенклатура".into()
            })
        );
        assert_eq!(
            model_ty("Перечисление"),
            Some(TypeDef::Ref {
                object: "ВидыТуров".into()
            })
        );
        assert_eq!(model_ty("Неизвестная"), None);
        assert_eq!(
            form.get("Ссылка"),
            Some(&Value::Ref(crate::core::Ref::new("Номенклатура", "")))
        );
        assert_eq!(
            form.get("Перечисление"),
            Some(&Value::Ref(crate::core::Ref::new("ВидыТуров", "")))
        );
        assert_eq!(form.get("Неизвестная"), Some(&Value::Undefined));
        assert_eq!(
            form.parameter("Организация"),
            Some(&Value::Ref(crate::core::Ref::new("Номенклатура", "")))
        );
        assert_eq!(
            form.parameter("Режим"),
            Some(&Value::Ref(crate::core::Ref::new("ВидыТуров", "")))
        );
    }

    #[test]
    fn table_attribute_is_value_table_with_columns_and_standard_form_properties() {
        let module = r#"
        Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
            Колонки = ЭтаФорма.ПолучитьРеквизиты("Таблица");
            Сообщить("колонок=" + Строка(Колонки.Количество()));
            Для Каждого Колонка Из Колонки Цикл
                Сообщить("колонка=" + Колонка.Имя);
            КонецЦикла;
            Т = РеквизитФормыВЗначение("Таблица");
            Сообщить("строк=" + Строка(Т.Количество()) + ";полей=" + Строка(Т.Колонки.Количество()));
            ОписаниеОповещенияОЗакрытии = Новый ОписаниеОповещения("Закрытие", ЭтотОбъект);
            Модифицированность = Истина;
            ТолькоПросмотр = Истина;
        КонецПроцедуры
        Процедура Проверить()
            Сообщить("м=" + Строка(Модифицированность) + ";т=" + Строка(ТолькоПросмотр) + ";о=" + Строка(ОписаниеОповещенияОЗакрытии <> Неопределено));
        КонецПроцедуры
        "#;
        let table_attr = FormLayoutAttribute {
            id: 1,
            name: "Таблица".into(),
            title: Some("Таблица данных".into()),
            ty_hint: Some(TABLE_VALUE_TYPE_GUID.into()),
            main: false,
            columns: vec![
                FormLayoutAttribute {
                    id: 2,
                    name: "Код".into(),
                    title: Some("Код строки".into()),
                    ty_hint: Some("String(10)".into()),
                    main: false,
                    columns: Vec::new(),
                },
                FormLayoutAttribute {
                    id: 3,
                    name: "Сумма".into(),
                    title: Some("Сумма строки".into()),
                    ty_hint: Some("Number(10,2)".into()),
                    main: false,
                    columns: Vec::new(),
                },
            ],
        };
        let layout = FormLayout {
            title: Some("Обработка таблицы".into()),
            attributes: vec![table_attr],
            parameters: vec![crate::meta::form_layout::FormLayoutParameter {
                name: "Отбор".into(),
                title: Some("Отбор данных".into()),
                ty_hint: Some("Structure".into()),
            }],
            ..Default::default()
        };
        let obj = MetadataObject {
            name: "ОбработкаТаблицы".into(),
            synonym: "Обработка таблицы".into(),
            kind: ObjectKind::DataProcessor,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: vec![FormMeta {
                name: "Форма".into(),
                kind: FormKind::Item,
                module: module.to_string(),
                layout: Some(layout),
            }],
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        let cfg = Configuration {
            name: "Тест".into(),
            synonym: "Тест".into(),
            version: "1.0".into(),
            objects: vec![obj],
            object_tables: Vec::new(),
            subsystems: Vec::new(),
            subsystem_defs: Vec::new(),
            metadata_refs: Vec::new(),
            object_extras: Default::default(),
            common_modules: Vec::new(),
            templates: Vec::new(),
        };
        let mut db = db_with(cfg);
        let mut form = ObjectForm::open(&mut db, "ОбработкаТаблицы", Some("Форма")).unwrap();
        assert!(form.open_error.is_none(), "{:?}", form.open_error);
        assert!(matches!(form.get("Таблица"), Some(Value::ValueTable(_))));
        let cols: Vec<String> = form
            .table("Таблица")
            .map(|t| t.columns.clone())
            .unwrap_or_default();
        assert_eq!(cols, vec!["Код".to_string(), "Сумма".to_string()]);
        assert_eq!(form.attribute_title("таблица"), Some("Таблица данных"));
        assert_eq!(form.parameter_title("отбор"), Some("Отбор данных"));
        assert_eq!(
            form.parameter("Отбор"),
            Some(&Value::Structure(BTreeMap::new()))
        );
        assert_eq!(form.full_form_name(), "Обработка.ОбработкаТаблицы.Форма.Форма");
        assert_eq!(form.get("Модифицированность"), Some(&Value::Bool(true)));
        assert_eq!(form.get("ТолькоПросмотр"), Some(&Value::Bool(true)));
        assert_ne!(
            form.get("ОписаниеОповещенияОЗакрытии"),
            Some(&Value::Undefined)
        );
        let messages: Vec<&str> = form.messages.iter().map(String::as_str).collect();
        assert!(messages.contains(&"колонок=2"), "{:?}", messages);
        assert!(messages.contains(&"колонка=Код"), "{:?}", messages);
        assert!(messages.contains(&"колонка=Сумма"), "{:?}", messages);
        assert!(messages.contains(&"строк=0;полей=2"), "{:?}", messages);
        form.run_procedure(&mut db, "Проверить").unwrap();
        assert!(form.messages.iter().any(|m| m == "м=Да;т=Да;о=Да"), "{:?}", form.messages);
    }
}
