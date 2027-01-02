//! Data and editing layer for the 1C:Enterprise 8.3 configurator
//! object-editing window (for example «Справочник Номенклатура» or
//! «Документ Заказы»).
//!
//! The module is UI-agnostic: it only reads [`Project`] and changes it through
//! the [`super::editor`] wrappers (or through existing [`super::model`]
//! methods where the editor has no wrapper yet). Every mutation returns
//! `Result<(), String>` with a Russian error message, marks the project dirty
//! only on success, and leaves the model and dirty flag untouched on error.
//!
//! # What is backed by real data
//!
//! * Identity, kind label and window title come from the editable model or
//!   from a [`PreservedObject`]'s decoded [`meta::MetadataObject`].
//! * Tabs follow the real 1C page lists per object kind.
//! * «Основные» has the eight 1C fields in order. Only `Имя` and `Синоним`
//!   exist in the current model/metadata; the other six are returned with an
//!   empty value and `editable = false` (never fabricated).
//! * «Данные» is built from model attributes/tabular sections, register
//!   dimensions/resources or decoded preserved metadata.
//! * «Формы» is built from model forms or decoded preserved metadata forms.
//! * «Нумерация» shows real catalog `code_length` / document `number_length`,
//!   `number_auto` and `number_periodicity` from the model (read-only for
//!   preserved snapshots).
//! * «Движения» shows the real document `posting` flag; with configuration
//!   context it also lists the registers decoded from the document's movement
//!   list.
//! * «Прочее» shows real service flags: module presence, accumulation register
//!   kind and information register periodicity.
//! * With configuration context ([`tab_content_with_config`], backed by
//!   `Configuration::object_extras`): «Функциональные опции» (options whose
//!   content includes the object), «Команды» (embedded object commands),
//!   «Макеты» (referenced templates), «Иерархия» (catalog hierarchy flag),
//!   «Владельцы» (owner catalogs), «Поле ввода» (input-by-string fields),
//!   «Ввод на основании» (based-on objects), «Журналы» (document journals),
//!   «Регистраторы» (documents moving an accumulation register),
//!   «Обмен данными» (exchange plans including the object),
//!   «Последовательности» (document sequences) and «Права» (roles with
//!   granted rights on the object). [`tab_content`] has no configuration
//!   context and therefore leaves these tabs empty.
//!
//! Tabs whose data is not represented in [`super::model::ConfigModel`] or
//! [`meta::MetadataObject`] (`Подсистемы`, `Адресация`) return an empty
//! [`TabContent`] (no invented rows); `Подсистемы` is drawn by the GUI from
//! subsystem metadata separately. The same holds for preserved objects when
//! their V8 snapshot cannot be decoded.

use crate::meta::{self, ObjectKind};

use super::editor;
use super::model::{
    AccKind, AccumulationRegisterDef, AttrDef, CatalogDef, DocumentDef, FormDef, FormKind,
    InformationRegisterDef, ModelError, NumberPeriodicity, ObjectRef, PreservedObject,
    RegisterRef, TabularDef, TypeDef,
};
use super::project::Project;

// ---------------------------------------------------------------------------
// Object identification
// ---------------------------------------------------------------------------

/// Where an object's data comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectSource {
    /// Editable collection of [`super::model::ConfigModel`].
    Model,
    /// Verbatim [`PreservedObject`] snapshot decoded on demand.
    Preserved,
}

/// Identity of a metadata object shown in the object-editing window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectInfo {
    pub name: String,
    pub kind: ObjectKind,
    /// Russian 1C kind label, for example `Справочник`.
    pub kind_label: &'static str,
    /// Window caption, for example `Справочник Номенклатура`.
    pub window_title: String,
    pub source: ObjectSource,
    /// Whether [`rename_object`] supports this object.
    pub renamable: bool,
}

/// Russian 1C kind label (`Справочник`, `Документ`, ...).
pub fn kind_label(kind: &ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Catalog => "Справочник",
        ObjectKind::Document => "Документ",
        ObjectKind::DocumentJournal => "Журнал документов",
        ObjectKind::BusinessProcess => "Бизнес-процесс",
        ObjectKind::Task => "Задача",
        ObjectKind::Enumeration => "Перечисление",
        ObjectKind::AccumulationRegister => "Регистр накопления",
        ObjectKind::InformationRegister => "Регистр сведений",
        ObjectKind::Report => "Отчет",
        ObjectKind::DataProcessor => "Обработка",
        ObjectKind::Constant => "Константа",
        ObjectKind::ChartOfAccounts => "План счетов",
        ObjectKind::ChartOfCharacteristicTypes => "План видов характеристик",
        ObjectKind::ChartOfCalculationTypes => "План видов расчета",
        ObjectKind::AccountingRegister => "Регистр бухгалтерии",
        ObjectKind::CalculationRegister => "Регистр расчета",
        ObjectKind::ExchangePlan => "План обмена",
        ObjectKind::FilterCriterion => "Критерий отбора",
        ObjectKind::Sequence => "Последовательность",
        ObjectKind::ExternalDataSource => "Внешний источник данных",
    }
}

/// Accept both a plain object name and the tree key `obj:<name>`.
fn strip_key(object: &str) -> &str {
    object.strip_prefix("obj:").unwrap_or(object)
}

/// Object name, or `None` for a tree child key (`obj:X:attr:Y`) / empty name.
fn object_name(object: &str) -> Option<&str> {
    let name = strip_key(object);
    if name.is_empty() || name.contains(':') {
        None
    } else {
        Some(name)
    }
}

#[derive(Debug, Clone, Copy)]
enum Tag {
    Catalog,
    Document,
    Acc,
    Info,
    Preserved,
}

impl Tag {
    fn source(self) -> ObjectSource {
        match self {
            Tag::Preserved => ObjectSource::Preserved,
            _ => ObjectSource::Model,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Resolved<'a> {
    Catalog(&'a CatalogDef),
    Document(&'a DocumentDef),
    Acc(&'a AccumulationRegisterDef),
    Info(&'a InformationRegisterDef),
    Preserved(&'a PreservedObject),
}

impl<'a> Resolved<'a> {
    fn tag(self) -> Tag {
        match self {
            Resolved::Catalog(_) => Tag::Catalog,
            Resolved::Document(_) => Tag::Document,
            Resolved::Acc(_) => Tag::Acc,
            Resolved::Info(_) => Tag::Info,
            Resolved::Preserved(_) => Tag::Preserved,
        }
    }

    fn source(self) -> ObjectSource {
        self.tag().source()
    }

    fn name(self) -> &'a str {
        match self {
            Resolved::Catalog(c) => &c.name,
            Resolved::Document(d) => &d.name,
            Resolved::Acc(r) => &r.name,
            Resolved::Info(r) => &r.name,
            Resolved::Preserved(p) => &p.name,
        }
    }

    fn kind(self) -> ObjectKind {
        match self {
            Resolved::Catalog(_) => ObjectKind::Catalog,
            Resolved::Document(_) => ObjectKind::Document,
            Resolved::Acc(_) => ObjectKind::AccumulationRegister,
            Resolved::Info(_) => ObjectKind::InformationRegister,
            Resolved::Preserved(p) => p.kind.clone(),
        }
    }
}

fn resolve<'a>(project: &'a Project, object: &str) -> Option<Resolved<'a>> {
    let name = object_name(object)?;
    if let Some(c) = project.model.catalog(name) {
        return Some(Resolved::Catalog(c));
    }
    if let Some(d) = project.model.document(name) {
        return Some(Resolved::Document(d));
    }
    if let Some(r) = project.model.accumulation_register(name) {
        return Some(Resolved::Acc(r));
    }
    if let Some(r) = project.model.information_register(name) {
        return Some(Resolved::Info(r));
    }
    project
        .model
        .preserved_object(name)
        .map(Resolved::Preserved)
}

fn require_name(object: &str) -> Result<&str, String> {
    object_name(object).ok_or_else(|| format!("Объект «{}» не найден", strip_key(object)))
}

fn tag_of(project: &Project, name: &str) -> Result<Tag, String> {
    resolve(project, name)
        .map(Resolved::tag)
        .ok_or_else(|| format!("Объект «{}» не найден", name))
}

fn model_error(err: ModelError) -> String {
    fn kind_ru(kind: &str) -> &str {
        match kind {
            "catalog" => "справочник",
            "document" => "документ",
            "accumulation register" => "регистр накопления",
            "information register" => "регистр сведений",
            "object" => "объект",
            "attribute" => "реквизит",
            "tabular section" => "табличная часть",
            "form" => "форма",
            "form attribute" => "реквизит формы",
            "form command" => "команда формы",
            "form element" => "элемент формы",
            "dimension" => "измерение",
            "resource" => "ресурс",
            other => other,
        }
    }
    match err {
        ModelError::EmptyName => "Имя не может быть пустым".to_string(),
        ModelError::DuplicateName { kind, name } => {
            format!("Имя «{}» уже занято ({})", name, kind_ru(kind))
        }
        ModelError::NotFound { kind, name } => {
            format!("Не найдено: {} «{}»", kind_ru(kind), name)
        }
        ModelError::InvalidValue { field, value } => {
            format!("Недопустимое значение «{}» для поля «{}»", value, field)
        }
    }
}

/// Object identity and window caption for the selected tree object.
///
/// `object` may be the bare name or the config-tree key `obj:<name>`.
pub fn object_info(project: &Project, object: &str) -> Option<ObjectInfo> {
    let resolved = resolve(project, object)?;
    let kind = resolved.kind();
    let label = kind_label(&kind);
    let name = resolved.name().to_string();
    let source = resolved.source();
    Some(ObjectInfo {
        window_title: format!("{} {}", label, name),
        name,
        kind_label: label,
        kind,
        source,
        renamable: source == ObjectSource::Model,
    })
}

/// Window caption (`Справочник Номенклатура`, `Документ Заказы`, ...).
pub fn window_title(project: &Project, object: &str) -> Option<String> {
    object_info(project, object).map(|info| info.window_title)
}

// ---------------------------------------------------------------------------
// Tabs
// ---------------------------------------------------------------------------

/// Stable identifier of an object-editor page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObjTabId {
    Main,
    Subsystems,
    FunctionalOptions,
    Hierarchy,
    Owners,
    Data,
    Numbering,
    Forms,
    InputField,
    Commands,
    Templates,
    BasedOn,
    Rights,
    DataExchange,
    Other,
    Movements,
    Sequences,
    Journals,
    Registrars,
    Addressing,
}

impl ObjTabId {
    /// Russian page title exactly as in 1C:Enterprise 8.3.
    pub fn title(self) -> &'static str {
        match self {
            ObjTabId::Main => "Основные",
            ObjTabId::Subsystems => "Подсистемы",
            ObjTabId::FunctionalOptions => "Функциональные опции",
            ObjTabId::Hierarchy => "Иерархия",
            ObjTabId::Owners => "Владельцы",
            ObjTabId::Data => "Данные",
            ObjTabId::Numbering => "Нумерация",
            ObjTabId::Forms => "Формы",
            ObjTabId::InputField => "Поле ввода",
            ObjTabId::Commands => "Команды",
            ObjTabId::Templates => "Макеты",
            ObjTabId::BasedOn => "Ввод на основании",
            ObjTabId::Rights => "Права",
            ObjTabId::DataExchange => "Обмен данными",
            ObjTabId::Other => "Прочее",
            ObjTabId::Movements => "Движения",
            ObjTabId::Sequences => "Последовательности",
            ObjTabId::Journals => "Журналы",
            ObjTabId::Registrars => "Регистраторы",
            ObjTabId::Addressing => "Адресация",
        }
    }
}

/// One page in the left vertical page list of the object-editing window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObjTab {
    pub id: ObjTabId,
    pub title: &'static str,
}

impl ObjTab {
    fn of(id: ObjTabId) -> ObjTab {
        ObjTab {
            id,
            title: id.title(),
        }
    }
}

fn tabs_for_kind(kind: &ObjectKind) -> Vec<ObjTab> {
    use ObjTabId::*;
    let ids: &[ObjTabId] = match kind {
        ObjectKind::Catalog => &[
            Main,
            Subsystems,
            FunctionalOptions,
            Hierarchy,
            Owners,
            Data,
            Numbering,
            Forms,
            InputField,
            Commands,
            Templates,
            BasedOn,
            Rights,
            DataExchange,
            Other,
        ],
        ObjectKind::Document => &[
            Main,
            Subsystems,
            FunctionalOptions,
            Data,
            Numbering,
            Movements,
            Sequences,
            Journals,
            Forms,
            InputField,
            Commands,
            Templates,
            BasedOn,
            Rights,
            DataExchange,
            Other,
        ],
        ObjectKind::AccumulationRegister => &[
            Main,
            Subsystems,
            FunctionalOptions,
            Data,
            Registrars,
            Forms,
            InputField,
            Commands,
            Templates,
            Rights,
            DataExchange,
            Other,
        ],
        ObjectKind::InformationRegister
        | ObjectKind::Enumeration
        | ObjectKind::Report
        | ObjectKind::DataProcessor
        | ObjectKind::BusinessProcess
        | ObjectKind::DocumentJournal
        | ObjectKind::ChartOfAccounts
        | ObjectKind::ChartOfCharacteristicTypes
        | ObjectKind::ChartOfCalculationTypes
        | ObjectKind::AccountingRegister
        | ObjectKind::CalculationRegister
        | ObjectKind::ExchangePlan
        | ObjectKind::FilterCriterion
        | ObjectKind::Sequence
        | ObjectKind::ExternalDataSource => &[
            Main,
            Subsystems,
            FunctionalOptions,
            Data,
            Forms,
            InputField,
            Commands,
            Templates,
            Rights,
            DataExchange,
            Other,
        ],
        ObjectKind::Constant => &[
            Main,
            Subsystems,
            FunctionalOptions,
            Data,
            Forms,
            Rights,
            DataExchange,
            Other,
        ],
        ObjectKind::Task => &[
            Main,
            Subsystems,
            FunctionalOptions,
            Data,
            Addressing,
            Forms,
            InputField,
            Commands,
            Templates,
            Rights,
            DataExchange,
            Other,
        ],
    };
    ids.iter().map(|&id| ObjTab::of(id)).collect()
}

/// Tabs of the object-editing window for `object` (bare name or `obj:<name>`).
///
/// Returns an empty list when the object is not found.
pub fn tabs_for(project: &Project, object: &str) -> Vec<ObjTab> {
    match resolve(project, object) {
        Some(resolved) => tabs_for_kind(&resolved.kind()),
        None => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// «Основные» page
// ---------------------------------------------------------------------------

/// Stable identifier of a field on the «Основные» page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MainFieldId {
    Name,
    Synonym,
    Comment,
    ObjectPresentation,
    ObjectExtendedPresentation,
    ListPresentation,
    ListExtendedPresentation,
    Explanation,
}

impl MainFieldId {
    /// The eight fields in 1C order.
    pub const ALL: [MainFieldId; 8] = [
        MainFieldId::Name,
        MainFieldId::Synonym,
        MainFieldId::Comment,
        MainFieldId::ObjectPresentation,
        MainFieldId::ObjectExtendedPresentation,
        MainFieldId::ListPresentation,
        MainFieldId::ListExtendedPresentation,
        MainFieldId::Explanation,
    ];

    /// Stable machine key of the field (used by [`TabField::id`] and
    /// [`set_main_field_by_key`]).
    pub fn key(self) -> &'static str {
        match self {
            MainFieldId::Name => "name",
            MainFieldId::Synonym => "synonym",
            MainFieldId::Comment => "comment",
            MainFieldId::ObjectPresentation => "object_presentation",
            MainFieldId::ObjectExtendedPresentation => "object_extended_presentation",
            MainFieldId::ListPresentation => "list_presentation",
            MainFieldId::ListExtendedPresentation => "list_extended_presentation",
            MainFieldId::Explanation => "explanation",
        }
    }

    /// Russian label exactly as in 1C:Enterprise 8.3.
    pub fn label(self) -> &'static str {
        match self {
            MainFieldId::Name => "Имя",
            MainFieldId::Synonym => "Синоним",
            MainFieldId::Comment => "Комментарий",
            MainFieldId::ObjectPresentation => "Представление объекта",
            MainFieldId::ObjectExtendedPresentation => "Расширенное представление объекта",
            MainFieldId::ListPresentation => "Представление списка",
            MainFieldId::ListExtendedPresentation => "Расширенное представление списка",
            MainFieldId::Explanation => "Пояснение",
        }
    }

    /// Whether the field is a multiline editor (`Пояснение`).
    pub fn multiline(self) -> bool {
        matches!(self, MainFieldId::Explanation)
    }

    /// Parse a machine key or a Russian label.
    pub fn from_key(key: &str) -> Option<MainFieldId> {
        match key.trim() {
            "name" | "Имя" => Some(MainFieldId::Name),
            "synonym" | "Синоним" => Some(MainFieldId::Synonym),
            "comment" | "Комментарий" => Some(MainFieldId::Comment),
            "object_presentation" | "Представление объекта" => {
                Some(MainFieldId::ObjectPresentation)
            }
            "object_extended_presentation" | "Расширенное представление объекта" => {
                Some(MainFieldId::ObjectExtendedPresentation)
            }
            "list_presentation" | "Представление списка" => Some(MainFieldId::ListPresentation),
            "list_extended_presentation" | "Расширенное представление списка" => {
                Some(MainFieldId::ListExtendedPresentation)
            }
            "explanation" | "Пояснение" => Some(MainFieldId::Explanation),
            _ => None,
        }
    }
}

/// A field on the «Основные» page with its real value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainField {
    pub id: MainFieldId,
    pub key: &'static str,
    pub label: &'static str,
    /// Real value, or an empty string when the field is absent from the model.
    pub value: String,
    pub multiline: bool,
    /// Whether [`set_main_field`] can change this field for this object.
    pub editable: bool,
    /// Reason why a field is not editable (always `None` when `editable`).
    pub note: Option<&'static str>,
}

const NOTE_NOT_STORED: &str = "Поле не хранится в модели конфигурации";
const NOTE_PRESERVED_RENAME: &str = "Переименование сохранённого объекта не поддерживается";
const NOTE_PRESERVED_RAW: &str = "Метаданные сохранённого объекта не декодируются";

/// Ordered fields of the «Основные» page for `object`.
///
/// Returns an empty list when the object is not found.
pub fn main_fields(project: &Project, object: &str) -> Vec<MainField> {
    let Some(resolved) = resolve(project, object) else {
        return Vec::new();
    };
    let name = resolved.name().to_string();
    let (synonym, decode_ok) = match resolved {
        Resolved::Catalog(c) => (c.synonym.clone(), true),
        Resolved::Document(d) => (d.synonym.clone(), true),
        Resolved::Acc(r) => (r.synonym.clone(), true),
        Resolved::Info(r) => (r.synonym.clone(), true),
        Resolved::Preserved(p) => match p.to_metadata_arc() {
            Some(meta) => (meta.synonym.clone(), true),
            None => (p.synonym.clone(), false),
        },
    };
    let renamable = resolved.source() == ObjectSource::Model;

    MainFieldId::ALL
        .iter()
        .map(|&id| {
            let (value, editable, note) = match id {
                MainFieldId::Name => (
                    name.clone(),
                    renamable,
                    if renamable {
                        None
                    } else {
                        Some(NOTE_PRESERVED_RENAME)
                    },
                ),
                MainFieldId::Synonym => (
                    synonym.clone(),
                    decode_ok,
                    if decode_ok {
                        None
                    } else {
                        Some(NOTE_PRESERVED_RAW)
                    },
                ),
                _ => (String::new(), false, Some(NOTE_NOT_STORED)),
            };
            MainField {
                id,
                key: id.key(),
                label: id.label(),
                value,
                multiline: id.multiline(),
                editable,
                note,
            }
        })
        .collect()
}

/// Change a field on the «Основные» page.
///
/// Supported: `Имя` (rename, via [`rename_object`]) and `Синоним`. The other
/// six 1C fields are not represented in the editable model or in
/// [`meta::MetadataObject`]; changing them returns a Russian error instead of
/// silently dropping the value.
pub fn set_main_field(
    project: &mut Project,
    object: &str,
    field: MainFieldId,
    value: &str,
) -> Result<(), String> {
    let name = require_name(object)?;
    tag_of(project, name)?;
    match field {
        MainFieldId::Name => rename_object(project, name, value),
        MainFieldId::Synonym => set_synonym(project, name, value),
        other => Err(format!(
            "Поле «{}» не поддерживается: оно не хранится в модели конфигурации",
            other.label()
        )),
    }
}

/// Same as [`set_main_field`] but accepts a stable key or Russian label.
pub fn set_main_field_by_key(
    project: &mut Project,
    object: &str,
    field_id: &str,
    value: &str,
) -> Result<(), String> {
    let id = MainFieldId::from_key(field_id)
        .ok_or_else(|| format!("Неизвестное поле «{}»", field_id))?;
    set_main_field(project, object, id, value)
}

fn set_synonym(project: &mut Project, name: &str, value: &str) -> Result<(), String> {
    match tag_of(project, name)? {
        Tag::Catalog => {
            editor::set_object_synonym(project, &ObjectRef::catalog(name), value)
                .map_err(model_error)
        }
        Tag::Document => {
            editor::set_object_synonym(project, &ObjectRef::document(name), value)
                .map_err(model_error)
        }
        // No `editor` wrapper or `ConfigModel` setter exists for register
        // synonyms; update the public field and mark the project dirty.
        Tag::Acc => {
            let register = project
                .model
                .accumulation_registers
                .iter_mut()
                .find(|r| r.name == name)
                .ok_or_else(|| format!("Объект «{}» не найден", name))?;
            register.synonym = value.to_string();
            project.mark_dirty();
            Ok(())
        }
        Tag::Info => {
            let register = project
                .model
                .information_registers
                .iter_mut()
                .find(|r| r.name == name)
                .ok_or_else(|| format!("Объект «{}» не найден", name))?;
            register.synonym = value.to_string();
            project.mark_dirty();
            Ok(())
        }
        Tag::Preserved => editor::set_preserved_object_synonym(project, name, value)
            .map_err(model_error),
    }
}

/// Rename a catalog, document or register. References to the object follow the
/// rename (see the model's rename methods). Preserved snapshots cannot be
/// renamed.
pub fn rename_object(project: &mut Project, object: &str, new_name: &str) -> Result<(), String> {
    let name = require_name(object)?;
    match tag_of(project, name)? {
        Tag::Catalog => editor::rename_object(project, &ObjectRef::catalog(name), new_name)
            .map_err(model_error),
        Tag::Document => editor::rename_object(project, &ObjectRef::document(name), new_name)
            .map_err(model_error),
        Tag::Acc => {
            project
                .model
                .rename_accumulation_register(name, new_name)
                .map_err(model_error)?;
            project.mark_dirty();
            Ok(())
        }
        Tag::Info => {
            project
                .model
                .rename_information_register(name, new_name)
                .map_err(model_error)?;
            project.mark_dirty();
            Ok(())
        }
        Tag::Preserved => Err(format!(
            "Переименование сохранённого объекта «{}» не поддерживается",
            name
        )),
    }
}

// ---------------------------------------------------------------------------
// Types in 1C syntax
// ---------------------------------------------------------------------------

fn ref_type_name(project: &Project, target: &str) -> String {
    match resolve(project, target).map(Resolved::kind) {
        Some(ObjectKind::Catalog) => format!("СправочникСсылка.{}", target),
        Some(ObjectKind::Document) => format!("ДокументСсылка.{}", target),
        Some(ObjectKind::AccumulationRegister) => {
            format!("РегистрНакопленияСсылка.{}", target)
        }
        Some(ObjectKind::InformationRegister) => format!("РегистрСведенийСсылка.{}", target),
        Some(ObjectKind::Enumeration) => format!("ПеречислениеСсылка.{}", target),
        Some(ObjectKind::BusinessProcess) => format!("БизнесПроцессСсылка.{}", target),
        Some(ObjectKind::Task) => format!("ЗадачаСсылка.{}", target),
        Some(ObjectKind::DocumentJournal) => format!("ЖурналДокументовСсылка.{}", target),
        _ => format!("Ссылка.{}", target),
    }
}

/// 1C type text for an editable-model [`TypeDef`].
///
/// The model `TypeDef::String` carries no length, so it renders as `Строка`;
/// a number renders as `Число(<precision>,<scale>)`; a reference renders as
/// `СправочникСсылка.Номенклатура`, `ДокументСсылка.Заказы`, etc. when the
/// target object is known in `project`.
pub fn type_to_1c(project: &Project, ty: &TypeDef) -> String {
    match ty {
        TypeDef::String => "Строка".to_string(),
        TypeDef::Number { precision, scale } => format!("Число({},{})", precision, scale),
        TypeDef::Date => "Дата".to_string(),
        TypeDef::Bool => "Булево".to_string(),
        TypeDef::Ref { to } => ref_type_name(project, to),
        TypeDef::Any => "Любой".to_string(),
    }
}

/// 1C type text for a decoded [`meta::TypeDef`] (preserved objects). Unlike
/// the model type it keeps string and number lengths.
pub fn meta_type_to_1c(project: &Project, ty: &meta::TypeDef) -> String {
    match ty {
        meta::TypeDef::String { length } => {
            if *length == 0 {
                "Строка".to_string()
            } else {
                format!("Строка({})", length)
            }
        }
        meta::TypeDef::Number { length, precision } => {
            format!("Число({},{})", length, precision)
        }
        meta::TypeDef::Date | meta::TypeDef::DateOnly => "Дата".to_string(),
        meta::TypeDef::Boolean => "Булево".to_string(),
        meta::TypeDef::Uuid => "УникальныйИдентификатор".to_string(),
        meta::TypeDef::Ref { object } => ref_type_name(project, object),
        meta::TypeDef::Any => "Любой".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Tab content
// ---------------------------------------------------------------------------

/// A property row inside a [`TabSection`] (label/value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabField {
    pub id: String,
    pub label: String,
    pub value: String,
    pub multiline: bool,
    /// Whether [`set_tab_field`] can change this field for this object.
    pub editable: bool,
}

impl TabField {
    fn new(
        id: &str,
        label: &str,
        value: String,
        multiline: bool,
        editable: bool,
    ) -> TabField {
        TabField {
            id: id.to_string(),
            label: label.to_string(),
            value,
            multiline,
            editable,
        }
    }
}

/// A table/list row inside a [`TabSection`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabRow {
    /// Stable row identifier: attribute/section/form name, or
    /// `<section>.<attribute>` for a tabular-section attribute.
    pub id: String,
    /// Cells aligned with [`TabSection::columns`].
    pub cells: Vec<String>,
    /// Whether any row-level action (rename/remove/type/...) is supported.
    pub editable: bool,
}

/// One section of a tab: either key/value fields or a table of rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabSection {
    pub title: String,
    /// Column headers for [`TabSection::rows`] (empty for field sections).
    pub columns: Vec<String>,
    pub rows: Vec<TabRow>,
    /// Property rows (empty for table sections).
    pub fields: Vec<TabField>,
}

impl TabSection {
    fn fields(title: impl Into<String>, fields: Vec<TabField>) -> TabSection {
        TabSection {
            title: title.into(),
            columns: Vec::new(),
            rows: Vec::new(),
            fields,
        }
    }

    fn rows(title: impl Into<String>, columns: Vec<String>, rows: Vec<TabRow>) -> TabSection {
        TabSection {
            title: title.into(),
            columns,
            rows,
            fields: Vec::new(),
        }
    }
}

/// Rendered data of one object-editor tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabContent {
    pub tab: ObjTabId,
    pub title: &'static str,
    pub sections: Vec<TabSection>,
    /// Mutations supported for this object on this tab.
    pub actions: Vec<ObjAction>,
}

impl TabContent {
    /// No real data is available for this tab/object.
    pub fn is_empty(&self) -> bool {
        self.sections.is_empty()
    }
}

/// Discrete mutations exposed by this module. Use [`supported_actions`] to
/// decide which buttons can be enabled; fields carry their own `editable` flag
/// for [`set_tab_field`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObjAction {
    RenameObject,
    SetMainField,
    AddAttribute,
    RemoveAttribute,
    RenameAttribute,
    SetAttributeType,
    SetAttributeSynonym,
    SetAttributeRequired,
    AddTabularSection,
    RemoveTabularSection,
    RenameTabularSection,
    SetTabularSectionSynonym,
    AddTabularAttribute,
    RemoveTabularAttribute,
    RenameTabularAttribute,
    SetTabularAttributeType,
    SetTabularAttributeSynonym,
    SetTabularAttributeRequired,
    AddForm,
    RemoveForm,
    RenameForm,
    SetFormSynonym,
    SetFormKind,
    AddDimension,
    RemoveDimension,
    RenameDimension,
    SetDimensionType,
    AddResource,
    RemoveResource,
    RenameResource,
    SetResourceType,
}

impl ObjAction {
    /// Russian button caption/description.
    pub fn label(self) -> &'static str {
        match self {
            ObjAction::RenameObject => "Переименовать объект",
            ObjAction::SetMainField => "Изменить поле",
            ObjAction::AddAttribute => "Добавить реквизит",
            ObjAction::RemoveAttribute => "Удалить реквизит",
            ObjAction::RenameAttribute => "Переименовать реквизит",
            ObjAction::SetAttributeType => "Изменить тип реквизита",
            ObjAction::SetAttributeSynonym => "Изменить синоним реквизита",
            ObjAction::SetAttributeRequired => "Изменить обязательность реквизита",
            ObjAction::AddTabularSection => "Добавить табличную часть",
            ObjAction::RemoveTabularSection => "Удалить табличную часть",
            ObjAction::RenameTabularSection => "Переименовать табличную часть",
            ObjAction::SetTabularSectionSynonym => "Изменить синоним табличной части",
            ObjAction::AddTabularAttribute => "Добавить реквизит табличной части",
            ObjAction::RemoveTabularAttribute => "Удалить реквизит табличной части",
            ObjAction::RenameTabularAttribute => "Переименовать реквизит табличной части",
            ObjAction::SetTabularAttributeType => "Изменить тип реквизита табличной части",
            ObjAction::SetTabularAttributeSynonym => {
                "Изменить синоним реквизита табличной части"
            }
            ObjAction::SetTabularAttributeRequired => {
                "Изменить обязательность реквизита табличной части"
            }
            ObjAction::AddForm => "Добавить форму",
            ObjAction::RemoveForm => "Удалить форму",
            ObjAction::RenameForm => "Переименовать форму",
            ObjAction::SetFormSynonym => "Изменить синоним формы",
            ObjAction::SetFormKind => "Изменить вид формы",
            ObjAction::AddDimension => "Добавить измерение",
            ObjAction::RemoveDimension => "Удалить измерение",
            ObjAction::RenameDimension => "Переименовать измерение",
            ObjAction::SetDimensionType => "Изменить тип измерения",
            ObjAction::AddResource => "Добавить ресурс",
            ObjAction::RemoveResource => "Удалить ресурс",
            ObjAction::RenameResource => "Переименовать ресурс",
            ObjAction::SetResourceType => "Изменить тип ресурса",
        }
    }
}

fn yes_no(value: bool) -> String {
    if value { "Да" } else { "Нет" }.to_string()
}

fn attr_columns() -> Vec<String> {
    vec![
        "Имя".to_string(),
        "Синоним".to_string(),
        "Тип".to_string(),
        "Обязательный".to_string(),
    ]
}

fn model_attr_rows(
    project: &Project,
    attrs: &[AttrDef],
    id_prefix: Option<&str>,
) -> Vec<TabRow> {
    attrs
        .iter()
        .map(|a| TabRow {
            id: match id_prefix {
                Some(prefix) => format!("{}.{}", prefix, a.name),
                None => a.name.clone(),
            },
            cells: vec![
                a.name.clone(),
                a.synonym.clone(),
                type_to_1c(project, &a.ty),
                yes_no(a.required),
            ],
            editable: true,
        })
        .collect()
}

fn meta_attr_rows(
    project: &Project,
    attrs: &[meta::Attribute],
    id_prefix: Option<&str>,
    editable: bool,
) -> Vec<TabRow> {
    attrs
        .iter()
        .map(|a| TabRow {
            id: match id_prefix {
                Some(prefix) => format!("{}.{}", prefix, a.name),
                None => a.name.clone(),
            },
            cells: vec![
                a.name.clone(),
                a.synonym.clone(),
                meta_type_to_1c(project, &a.ty),
                yes_no(a.required),
            ],
            editable,
        })
        .collect()
}

fn model_data_sections(
    project: &Project,
    attrs: &[AttrDef],
    tabular: &[TabularDef],
) -> Vec<TabSection> {
    let mut out = Vec::new();
    if !attrs.is_empty() {
        out.push(TabSection::rows(
            "Реквизиты",
            attr_columns(),
            model_attr_rows(project, attrs, None),
        ));
    }
    if !tabular.is_empty() {
        let rows = tabular
            .iter()
            .map(|s| TabRow {
                id: s.name.clone(),
                cells: vec![
                    s.name.clone(),
                    s.synonym.clone(),
                    s.attributes.len().to_string(),
                ],
                editable: true,
            })
            .collect();
        out.push(TabSection::rows(
            "Табличные части",
            vec![
                "Имя".to_string(),
                "Синоним".to_string(),
                "Реквизитов".to_string(),
            ],
            rows,
        ));
        for section in tabular {
            if !section.attributes.is_empty() {
                out.push(TabSection::rows(
                    format!("Реквизиты табличной части «{}»", section.name),
                    attr_columns(),
                    model_attr_rows(project, &section.attributes, Some(&section.name)),
                ));
            }
        }
    }
    out
}

fn register_data_sections(
    project: &Project,
    dimensions: &[AttrDef],
    resources: &[AttrDef],
) -> Vec<TabSection> {
    let mut out = Vec::new();
    if !dimensions.is_empty() {
        out.push(TabSection::rows(
            "Измерения",
            attr_columns(),
            model_attr_rows(project, dimensions, None),
        ));
    }
    if !resources.is_empty() {
        out.push(TabSection::rows(
            "Ресурсы",
            attr_columns(),
            model_attr_rows(project, resources, None),
        ));
    }
    out
}

fn preserved_data_sections(project: &Project, preserved: &PreservedObject) -> Vec<TabSection> {
    let Some(meta) = preserved.to_metadata_arc() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if !meta.attributes.is_empty() {
        out.push(TabSection::rows(
            "Реквизиты",
            attr_columns(),
            meta_attr_rows(project, &meta.attributes, None, true),
        ));
    }
    if !meta.tabular_sections.is_empty() {
        let rows = meta
            .tabular_sections
            .iter()
            .map(|s| TabRow {
                id: s.name.clone(),
                cells: vec![
                    s.name.clone(),
                    s.synonym.clone(),
                    s.attributes.len().to_string(),
                ],
                editable: true,
            })
            .collect();
        out.push(TabSection::rows(
            "Табличные части",
            vec![
                "Имя".to_string(),
                "Синоним".to_string(),
                "Реквизитов".to_string(),
            ],
            rows,
        ));
        for section in &meta.tabular_sections {
            if !section.attributes.is_empty() {
                out.push(TabSection::rows(
                    format!("Реквизиты табличной части «{}»", section.name),
                    attr_columns(),
                    meta_attr_rows(project, &section.attributes, Some(&section.name), true),
                ));
            }
        }
    }
    out
}

fn model_form_kind_label(kind: &FormKind) -> String {
    match kind {
        FormKind::Item => "Форма элемента".to_string(),
        FormKind::List => "Форма списка".to_string(),
        FormKind::Choice => "Форма выбора".to_string(),
        FormKind::Other(name) => {
            if name.trim().is_empty() {
                "Другая".to_string()
            } else {
                name.clone()
            }
        }
    }
}

fn meta_form_kind_label(kind: &meta::FormKind) -> &'static str {
    match kind {
        meta::FormKind::Item => "Форма элемента",
        meta::FormKind::List => "Форма списка",
        meta::FormKind::Choice => "Форма выбора",
    }
}

fn model_forms_sections(forms: &[FormDef]) -> Vec<TabSection> {
    if forms.is_empty() {
        return Vec::new();
    }
    let rows = forms
        .iter()
        .map(|f| TabRow {
            id: f.name.clone(),
            cells: vec![
                f.name.clone(),
                f.synonym.clone(),
                model_form_kind_label(&f.kind),
            ],
            editable: true,
        })
        .collect();
    vec![TabSection::rows(
        "Формы",
        vec!["Имя".to_string(), "Синоним".to_string(), "Вид".to_string()],
        rows,
    )]
}

fn preserved_forms_sections(preserved: &PreservedObject) -> Vec<TabSection> {
    let Some(meta) = preserved.to_metadata_arc() else {
        return Vec::new();
    };
    if meta.forms.is_empty() {
        return Vec::new();
    }
    let rows = meta
        .forms
        .iter()
        .map(|f| TabRow {
            id: f.name.clone(),
            // `meta::FormMeta` has no synonym field.
            cells: vec![
                f.name.clone(),
                String::new(),
                meta_form_kind_label(&f.kind).to_string(),
            ],
            editable: true,
        })
        .collect();
    vec![TabSection::rows(
        "Формы",
        vec!["Имя".to_string(), "Синоним".to_string(), "Вид".to_string()],
        rows,
    )]
}

fn periodicity_label(periodicity: NumberPeriodicity) -> &'static str {
    match periodicity {
        NumberPeriodicity::NonPeriodic => "Непериодический",
        NumberPeriodicity::Year => "Год",
        NumberPeriodicity::Quarter => "Квартал",
        NumberPeriodicity::Month => "Месяц",
        NumberPeriodicity::Day => "День",
    }
}

fn numbering_sections(resolved: &Resolved) -> Vec<TabSection> {
    let fields = match resolved {
        Resolved::Catalog(c) => vec![TabField::new(
            "code_length",
            "Длина кода",
            c.code_length.to_string(),
            false,
            true,
        )],
        Resolved::Document(d) => vec![
            TabField::new(
                "number_length",
                "Длина номера",
                d.number_length.to_string(),
                false,
                true,
            ),
            TabField::new(
                "number_auto",
                "Автонумерация",
                yes_no(d.number_auto),
                false,
                true,
            ),
            TabField::new(
                "number_periodicity",
                "Периодичность",
                periodicity_label(d.number_periodicity).to_string(),
                false,
                true,
            ),
        ],
        Resolved::Preserved(p) => match &p.kind {
            ObjectKind::Catalog => p
                .to_metadata_arc()
                .map(|m| {
                    vec![TabField::new(
                        "code_length",
                        "Длина кода",
                        m.number_length.to_string(),
                        false,
                        false,
                    )]
                })
                .unwrap_or_default(),
            ObjectKind::Document => p
                .to_metadata_arc()
                .map(|m| {
                    vec![
                        TabField::new(
                            "number_length",
                            "Длина номера",
                            m.number_length.to_string(),
                            false,
                            false,
                        ),
                        TabField::new(
                            "number_auto",
                            "Автонумерация",
                            yes_no(m.number_auto),
                            false,
                            false,
                        ),
                    ]
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    if fields.is_empty() {
        Vec::new()
    } else {
        vec![TabSection::fields("Нумерация", fields)]
    }
}

fn posting_label(posting: bool) -> String {
    if posting { "Разрешить" } else { "Запретить" }.to_string()
}

fn movements_sections(
    resolved: &Resolved,
    config: Option<&meta::Configuration>,
    object: &str,
) -> Vec<TabSection> {
    let field = match resolved {
        Resolved::Document(d) => Some(TabField::new(
            "posting",
            "Проведение",
            posting_label(d.posting),
            false,
            true,
        )),
        Resolved::Preserved(p) => match &p.kind {
            ObjectKind::Document => p.to_metadata_arc().map(|m| {
                TabField::new(
                    "posting",
                    "Проведение",
                    posting_label(m.posting),
                    false,
                    false,
                )
            }),
            _ => None,
        },
        _ => None,
    };
    let mut sections = match field {
        Some(field) => vec![TabSection::fields("Проведение", vec![field])],
        None => Vec::new(),
    };
    if let Some(extra) = object_extra(config, object) {
        sections.extend(ref_extra_sections("Регистры", &extra.registers));
    }
    sections
}

fn module_presence(module: &str) -> String {
    if module.trim().is_empty() {
        "нет".to_string()
    } else {
        "есть".to_string()
    }
}

fn other_sections(resolved: &Resolved) -> Vec<TabSection> {
    let mut fields = Vec::new();
    match resolved {
        Resolved::Catalog(c) => fields.push(TabField::new(
            "module",
            "Модуль объекта",
            module_presence(&c.module),
            false,
            false,
        )),
        Resolved::Document(d) => fields.push(TabField::new(
            "module",
            "Модуль объекта",
            module_presence(&d.module),
            false,
            false,
        )),
        Resolved::Acc(r) => fields.push(TabField::new(
            "register_kind",
            "Вид регистра",
            match r.kind {
                AccKind::Balances => "Остатки",
                AccKind::Turnovers => "Обороты",
            }
            .to_string(),
            false,
            true,
        )),
        Resolved::Info(r) => fields.push(TabField::new(
            "periodic",
            "Периодический",
            yes_no(r.periodic),
            false,
            true,
        )),
        Resolved::Preserved(p) => {
            if let Some(meta) = p.to_metadata_arc() {
                fields.push(TabField::new(
                    "module",
                    "Модуль объекта",
                    module_presence(&meta.module),
                    false,
                    false,
                ));
                match &p.kind {
                    ObjectKind::InformationRegister => fields.push(TabField::new(
                        "periodic",
                        "Периодический",
                        yes_no(meta.periodic),
                        false,
                        false,
                    )),
                    ObjectKind::Catalog => {
                        fields.push(TabField::new(
                            "code_length",
                            "Длина кода",
                            meta.number_length.to_string(),
                            false,
                            false,
                        ));
                        fields.push(TabField::new(
                            "number_auto",
                            "Автонумерация",
                            yes_no(meta.number_auto),
                            false,
                            false,
                        ));
                    }
                    ObjectKind::Document | ObjectKind::DocumentJournal => {
                        fields.push(TabField::new(
                            "number_length",
                            "Длина номера",
                            meta.number_length.to_string(),
                            false,
                            false,
                        ));
                        fields.push(TabField::new(
                            "number_auto",
                            "Автонумерация",
                            yes_no(meta.number_auto),
                            false,
                            false,
                        ));
                    }
                    _ => {}
                }
            }
        }
    }
    if fields.is_empty() {
        Vec::new()
    } else {
        vec![TabSection::fields("Прочее", fields)]
    }
}

fn object_extra<'a>(
    config: Option<&'a meta::Configuration>,
    object: &str,
) -> Option<&'a meta::ObjectExtras> {
    config?.object_extras.get(object)
}

/// A read-only two-column «Имя / Синоним» list section, or no section when
/// the decoded metadata has no entries for this object.
fn extra_sections(title: &str, rows: Vec<TabRow>) -> Vec<TabSection> {
    if rows.is_empty() {
        Vec::new()
    } else {
        vec![TabSection::rows(
            title,
            vec!["Имя".to_string(), "Синоним".to_string()],
            rows,
        )]
    }
}

fn extra_row(id: impl Into<String>, name: &str, synonym: &str) -> TabRow {
    TabRow {
        id: id.into(),
        cells: vec![name.to_string(), synonym.to_string()],
        editable: false,
    }
}

fn functional_option_sections(
    config: Option<&meta::Configuration>,
    object: &str,
) -> Vec<TabSection> {
    let Some(extra) = object_extra(config, object) else {
        return Vec::new();
    };
    extra_sections(
        "Функциональные опции",
        extra
            .functional_options
            .iter()
            .map(|r| extra_row(r.guid.clone(), &r.name, &r.synonym))
            .collect(),
    )
}

fn command_sections(config: Option<&meta::Configuration>, object: &str) -> Vec<TabSection> {
    let Some(extra) = object_extra(config, object) else {
        return Vec::new();
    };
    extra_sections(
        "Команды",
        extra
            .commands
            .iter()
            .map(|c| extra_row(c.name.clone(), &c.name, &c.synonym))
            .collect(),
    )
}

fn template_sections(config: Option<&meta::Configuration>, object: &str) -> Vec<TabSection> {
    let Some(extra) = object_extra(config, object) else {
        return Vec::new();
    };
    extra_sections(
        "Макеты",
        extra
            .templates
            .iter()
            .map(|t| extra_row(t.name.clone(), &t.name, &t.synonym))
            .collect(),
    )
}

fn ref_extra_sections(title: &str, refs: &[meta::MetadataRef]) -> Vec<TabSection> {
    extra_sections(
        title,
        refs.iter()
            .map(|r| extra_row(r.guid.clone(), &r.name, &r.synonym))
            .collect(),
    )
}

fn hierarchy_sections(config: Option<&meta::Configuration>, object: &str) -> Vec<TabSection> {
    let Some(extra) = object_extra(config, object) else {
        return Vec::new();
    };
    let Some(hierarchical) = extra.hierarchical else {
        return Vec::new();
    };
    vec![TabSection::fields(
        "Иерархия",
        vec![TabField::new(
            "hierarchical",
            "Иерархический",
            yes_no(hierarchical),
            false,
            false,
        )],
    )]
}

fn owners_sections(config: Option<&meta::Configuration>, object: &str) -> Vec<TabSection> {
    let Some(extra) = object_extra(config, object) else {
        return Vec::new();
    };
    ref_extra_sections("Владельцы", &extra.owners)
}

fn based_on_sections(config: Option<&meta::Configuration>, object: &str) -> Vec<TabSection> {
    let Some(extra) = object_extra(config, object) else {
        return Vec::new();
    };
    ref_extra_sections("Ввод на основании", &extra.based_on)
}

fn input_field_sections(
    config: Option<&meta::Configuration>,
    object: &str,
) -> Vec<TabSection> {
    let Some(extra) = object_extra(config, object) else {
        return Vec::new();
    };
    extra_sections(
        "Поле ввода",
        extra
            .input_fields
            .iter()
            .map(|f| extra_row(f.name.clone(), &f.name, &f.synonym))
            .collect(),
    )
}

fn journals_sections(config: Option<&meta::Configuration>, object: &str) -> Vec<TabSection> {
    let Some(extra) = object_extra(config, object) else {
        return Vec::new();
    };
    ref_extra_sections("Журналы", &extra.journals)
}

fn registrars_sections(config: Option<&meta::Configuration>, object: &str) -> Vec<TabSection> {
    let Some(extra) = object_extra(config, object) else {
        return Vec::new();
    };
    ref_extra_sections("Регистраторы", &extra.registrars)
}

fn exchange_sections(config: Option<&meta::Configuration>, object: &str) -> Vec<TabSection> {
    let Some(extra) = object_extra(config, object) else {
        return Vec::new();
    };
    ref_extra_sections("Обмен данными", &extra.exchange_plans)
}

fn sequences_sections(config: Option<&meta::Configuration>, object: &str) -> Vec<TabSection> {
    let Some(extra) = object_extra(config, object) else {
        return Vec::new();
    };
    ref_extra_sections("Последовательности", &extra.sequences)
}

/// Russian labels for the core object-rights GUIDs observed in the role
/// rights files. Other granted rights are counted as «и ещё N» so no right is
/// silently dropped and no unverified name is invented.
fn core_right_label(guid: &str, kind: &ObjectKind) -> Option<&'static str> {
    match guid {
        "aa6448f2-be0f-42ea-ba26-1af7f52b5b65" => Some(match kind {
            ObjectKind::Report => "Просмотр",
            ObjectKind::DataProcessor => "Использование",
            _ => "Чтение",
        }),
        "b5f861d3-d9c5-45ec-98bf-0ed4d489a351" => Some("Просмотр"),
        "33200740-82b0-4de7-8556-d3fb25ca4328" => Some("Добавление"),
        "287b74b8-3a66-4a76-ba27-4f1f6a93770e" => Some("Изменение"),
        _ => None,
    }
}

fn rights_sections(
    config: Option<&meta::Configuration>,
    object: &str,
    kind: &ObjectKind,
) -> Vec<TabSection> {
    let Some(extra) = object_extra(config, object) else {
        return Vec::new();
    };
    if extra.rights.is_empty() {
        return Vec::new();
    }
    const RIGHT_READ: &str = "aa6448f2-be0f-42ea-ba26-1af7f52b5b65";
    const RIGHT_VIEW: &str = "b5f861d3-d9c5-45ec-98bf-0ed4d489a351";
    const RIGHT_ADD: &str = "33200740-82b0-4de7-8556-d3fb25ca4328";
    const RIGHT_UPDATE: &str = "287b74b8-3a66-4a76-ba27-4f1f6a93770e";
    const KNOWN: [&str; 4] = [RIGHT_READ, RIGHT_VIEW, RIGHT_ADD, RIGHT_UPDATE];
    let read_label = core_right_label(RIGHT_READ, kind).unwrap_or("Чтение");
    let ordered = [
        (RIGHT_READ, read_label),
        (RIGHT_VIEW, "Просмотр"),
        (RIGHT_ADD, "Добавление"),
        (RIGHT_UPDATE, "Изменение"),
    ];
    let rows = extra
        .rights
        .iter()
        .map(|rr| {
            let mut labels: Vec<&'static str> = Vec::new();
            for (guid, label) in ordered {
                let granted = rr
                    .granted_rights
                    .iter()
                    .any(|g| g.eq_ignore_ascii_case(guid));
                if granted && !labels.contains(&label) {
                    labels.push(label);
                }
            }
            let other = rr
                .granted_rights
                .iter()
                .filter(|g| !KNOWN.iter().any(|k| g.eq_ignore_ascii_case(k)))
                .count();
            let mut text = labels.join(", ");
            if other > 0 {
                if text.is_empty() {
                    text = format!("предоставлено прав: {}", other);
                } else {
                    text.push_str(&format!(", и ещё {}", other));
                }
            }
            extra_row(rr.role_guid.clone(), &rr.role_name, &text)
        })
        .collect();
    vec![TabSection::rows(
        "Права",
        vec!["Роль".to_string(), "Права".to_string()],
        rows,
    )]
}

/// Structured content of an object-editor tab. Tabs without real data have no
/// sections (`is_empty() == true`) and never contain fabricated rows.
pub fn tab_content(project: &Project, object: &str, tab: ObjTabId) -> TabContent {
    tab_content_impl(project, None, object, tab)
}

/// Same as [`tab_content`], with the loaded configuration's decoded extras
/// (`Configuration::object_extras`): functional options, embedded commands and
/// referenced templates become visible on their object-editor tabs.
pub fn tab_content_with_config(
    project: &Project,
    config: &meta::Configuration,
    object: &str,
    tab: ObjTabId,
) -> TabContent {
    tab_content_impl(project, Some(config), object, tab)
}

fn tab_content_impl(
    project: &Project,
    config: Option<&meta::Configuration>,
    object: &str,
    tab: ObjTabId,
) -> TabContent {
    let title = tab.title();
    let Some(resolved) = resolve(project, object) else {
        return TabContent {
            tab,
            title,
            sections: Vec::new(),
            actions: Vec::new(),
        };
    };
    let name = resolved.name().to_string();
    let kind = resolved.kind();
    let sections = match tab {
        ObjTabId::Main => {
            let fields: Vec<TabField> = main_fields(project, object)
                .into_iter()
                .map(|f| {
                    TabField::new(
                        f.key,
                        f.label,
                        f.value,
                        f.multiline,
                        f.editable,
                    )
                })
                .collect();
            if fields.is_empty() {
                Vec::new()
            } else {
                vec![TabSection::fields("Основные", fields)]
            }
        }
        ObjTabId::Data => match resolved {
            Resolved::Catalog(c) => {
                model_data_sections(project, &c.attributes, &c.tabular_sections)
            }
            Resolved::Document(d) => {
                model_data_sections(project, &d.attributes, &d.tabular_sections)
            }
            Resolved::Acc(r) => register_data_sections(project, &r.dimensions, &r.resources),
            Resolved::Info(r) => register_data_sections(project, &r.dimensions, &r.resources),
            Resolved::Preserved(p) => preserved_data_sections(project, p),
        },
        ObjTabId::Forms => match resolved {
            Resolved::Catalog(c) => model_forms_sections(&c.forms),
            Resolved::Document(d) => model_forms_sections(&d.forms),
            Resolved::Preserved(p) => preserved_forms_sections(p),
            Resolved::Acc(_) | Resolved::Info(_) => Vec::new(),
        },
        ObjTabId::Numbering => numbering_sections(&resolved),
        ObjTabId::Movements => movements_sections(&resolved, config, &name),
        ObjTabId::Other => other_sections(&resolved),
        ObjTabId::FunctionalOptions => functional_option_sections(config, &name),
        ObjTabId::Commands => command_sections(config, &name),
        ObjTabId::Templates => template_sections(config, &name),
        ObjTabId::Hierarchy => hierarchy_sections(config, &name),
        ObjTabId::Owners => owners_sections(config, &name),
        ObjTabId::InputField => input_field_sections(config, &name),
        ObjTabId::BasedOn => based_on_sections(config, &name),
        ObjTabId::Journals => journals_sections(config, &name),
        ObjTabId::Registrars => registrars_sections(config, &name),
        ObjTabId::DataExchange => exchange_sections(config, &name),
        ObjTabId::Sequences => sequences_sections(config, &name),
        ObjTabId::Rights => rights_sections(config, &name, &kind),
        _ => Vec::new(),
    };
    let actions = supported_actions(project, object, tab);
    TabContent {
        tab,
        title,
        sections,
        actions,
    }
}

/// Mutations supported for `object` on `tab`. Empty for tabs/objects without
/// mutation support, so the UI does not need to show disabled fake buttons.
pub fn supported_actions(project: &Project, object: &str, tab: ObjTabId) -> Vec<ObjAction> {
    use ObjAction::*;
    let Some(resolved) = resolve(project, object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match tab {
        ObjTabId::Main => {
            if main_fields(project, object).iter().any(|f| f.editable) {
                out.push(SetMainField);
            }
            if resolved.source() == ObjectSource::Model {
                out.push(RenameObject);
            }
        }
        ObjTabId::Data => match resolved {
            Resolved::Catalog(_) | Resolved::Document(_) => {
                out.extend([
                    AddAttribute,
                    RemoveAttribute,
                    RenameAttribute,
                    SetAttributeType,
                    SetAttributeSynonym,
                    SetAttributeRequired,
                    AddTabularSection,
                    RemoveTabularSection,
                    RenameTabularSection,
                    SetTabularSectionSynonym,
                    AddTabularAttribute,
                    RemoveTabularAttribute,
                    RenameTabularAttribute,
                    SetTabularAttributeType,
                    SetTabularAttributeSynonym,
                    SetTabularAttributeRequired,
                ]);
            }
            Resolved::Acc(_) | Resolved::Info(_) => {
                out.extend([
                    AddDimension,
                    RemoveDimension,
                    RenameDimension,
                    SetDimensionType,
                    AddResource,
                    RemoveResource,
                    RenameResource,
                    SetResourceType,
                ]);
            }
            Resolved::Preserved(p) => {
                if p.to_metadata_arc().is_some() {
                    out.extend([
                        AddAttribute,
                        RemoveAttribute,
                        RenameAttribute,
                        SetAttributeType,
                        SetAttributeSynonym,
                        SetAttributeRequired,
                        AddTabularSection,
                        RemoveTabularSection,
                        RenameTabularSection,
                        SetTabularSectionSynonym,
                        AddTabularAttribute,
                        RemoveTabularAttribute,
                        RenameTabularAttribute,
                        SetTabularAttributeType,
                        SetTabularAttributeSynonym,
                        SetTabularAttributeRequired,
                    ]);
                }
            }
        },
        ObjTabId::Forms => match resolved {
            Resolved::Catalog(_) | Resolved::Document(_) => {
                out.extend([
                    AddForm,
                    RemoveForm,
                    RenameForm,
                    SetFormSynonym,
                    SetFormKind,
                ]);
            }
            Resolved::Preserved(p) => {
                if p.to_metadata_arc().is_some() {
                    out.extend([AddForm, RemoveForm, RenameForm]);
                }
            }
            Resolved::Acc(_) | Resolved::Info(_) => {}
        },
        _ => {}
    }
    out
}

// ---------------------------------------------------------------------------
// Simple read helpers for the UI / tests
// ---------------------------------------------------------------------------

/// One attribute row of an object (including tabular-section columns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeRow {
    pub name: String,
    pub synonym: String,
    pub type_name: String,
    pub required: bool,
    /// Tabular section containing this attribute, or `None` for top-level.
    pub tabular_section: Option<String>,
}

/// Flat list of real attributes of `object` (top-level first, then tabular
/// section columns). Register dimensions and resources are included as
/// top-level rows here; use [`tab_content`] to see their role sections.
pub fn attribute_rows(project: &Project, object: &str) -> Vec<AttributeRow> {
    let Some(resolved) = resolve(project, object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match resolved {
        Resolved::Catalog(c) => {
            push_model_attr_rows(project, &mut out, &c.attributes, None);
            push_model_tabular_rows(project, &mut out, &c.tabular_sections);
        }
        Resolved::Document(d) => {
            push_model_attr_rows(project, &mut out, &d.attributes, None);
            push_model_tabular_rows(project, &mut out, &d.tabular_sections);
        }
        Resolved::Acc(r) => {
            push_model_attr_rows(project, &mut out, &r.dimensions, None);
            push_model_attr_rows(project, &mut out, &r.resources, None);
        }
        Resolved::Info(r) => {
            push_model_attr_rows(project, &mut out, &r.dimensions, None);
            push_model_attr_rows(project, &mut out, &r.resources, None);
        }
        Resolved::Preserved(p) => {
            if let Some(meta) = p.to_metadata_arc() {
                for a in &meta.attributes {
                    out.push(AttributeRow {
                        name: a.name.clone(),
                        synonym: a.synonym.clone(),
                        type_name: meta_type_to_1c(project, &a.ty),
                        required: a.required,
                        tabular_section: None,
                    });
                }
                for section in &meta.tabular_sections {
                    for a in &section.attributes {
                        out.push(AttributeRow {
                            name: a.name.clone(),
                            synonym: a.synonym.clone(),
                            type_name: meta_type_to_1c(project, &a.ty),
                            required: a.required,
                            tabular_section: Some(section.name.clone()),
                        });
                    }
                }
            }
        }
    }
    out
}

fn push_model_attr_rows(
    project: &Project,
    out: &mut Vec<AttributeRow>,
    attrs: &[AttrDef],
    section: Option<&str>,
) {
    for a in attrs {
        out.push(AttributeRow {
            name: a.name.clone(),
            synonym: a.synonym.clone(),
            type_name: type_to_1c(project, &a.ty),
            required: a.required,
            tabular_section: section.map(str::to_string),
        });
    }
}

fn push_model_tabular_rows(
    project: &Project,
    out: &mut Vec<AttributeRow>,
    tabular: &[TabularDef],
) {
    for section in tabular {
        push_model_attr_rows(project, out, &section.attributes, Some(&section.name));
    }
}

// ---------------------------------------------------------------------------
// Mutations: attributes
// ---------------------------------------------------------------------------

fn require_attr_target(project: &Project, name: &str) -> Result<Tag, String> {
    match tag_of(project, name)? {
        Tag::Catalog | Tag::Document | Tag::Preserved => Ok(tag_of(project, name)?),
        Tag::Acc | Tag::Info => Err(
            "У регистра нет реквизитов: используйте измерения и ресурсы".to_string(),
        ),
    }
}

/// Add an attribute to a catalog, document or preserved object.
pub fn add_attribute(project: &mut Project, object: &str, attribute: AttrDef) -> Result<(), String> {
    let name = require_name(object)?;
    match require_attr_target(project, name)? {
        Tag::Catalog => editor::add_attribute(project, &ObjectRef::catalog(name), attribute)
            .map_err(model_error),
        Tag::Document => editor::add_attribute(project, &ObjectRef::document(name), attribute)
            .map_err(model_error),
        Tag::Preserved => editor::add_preserved_attribute(project, name, attribute)
            .map_err(model_error),
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Remove an attribute from a catalog, document or preserved object.
pub fn remove_attribute(project: &mut Project, object: &str, attribute: &str) -> Result<(), String> {
    let name = require_name(object)?;
    match require_attr_target(project, name)? {
        Tag::Catalog => editor::remove_attribute(project, &ObjectRef::catalog(name), attribute)
            .map_err(model_error),
        Tag::Document => editor::remove_attribute(project, &ObjectRef::document(name), attribute)
            .map_err(model_error),
        Tag::Preserved => editor::remove_preserved_attribute(project, name, attribute)
            .map_err(model_error),
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Rename an attribute of a catalog, document or preserved object.
pub fn rename_attribute(
    project: &mut Project,
    object: &str,
    old: &str,
    new: &str,
) -> Result<(), String> {
    let name = require_name(object)?;
    match require_attr_target(project, name)? {
        Tag::Catalog => {
            editor::rename_attribute(project, &ObjectRef::catalog(name), old, new)
                .map_err(model_error)
        }
        Tag::Document => {
            editor::rename_attribute(project, &ObjectRef::document(name), old, new)
                .map_err(model_error)
        }
        Tag::Preserved => editor::rename_preserved_attribute(project, name, old, new)
            .map_err(model_error),
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Set the type of an attribute of a catalog, document or preserved object.
pub fn set_attribute_type(
    project: &mut Project,
    object: &str,
    attribute: &str,
    ty: TypeDef,
) -> Result<(), String> {
    let name = require_name(object)?;
    match require_attr_target(project, name)? {
        Tag::Catalog => editor::set_attribute_type(project, &ObjectRef::catalog(name), attribute, ty)
            .map_err(model_error),
        Tag::Document => {
            editor::set_attribute_type(project, &ObjectRef::document(name), attribute, ty)
                .map_err(model_error)
        }
        Tag::Preserved => editor::set_preserved_attribute_type(project, name, attribute, ty)
            .map_err(model_error),
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Set the synonym of an attribute of a catalog, document or preserved object.
pub fn set_attribute_synonym(
    project: &mut Project,
    object: &str,
    attribute: &str,
    synonym: &str,
) -> Result<(), String> {
    let name = require_name(object)?;
    match require_attr_target(project, name)? {
        Tag::Catalog => editor::set_attribute_synonym(
            project,
            &ObjectRef::catalog(name),
            None,
            attribute,
            synonym,
        )
        .map_err(model_error),
        Tag::Document => editor::set_attribute_synonym(
            project,
            &ObjectRef::document(name),
            None,
            attribute,
            synonym,
        )
        .map_err(model_error),
        Tag::Preserved => {
            editor::set_preserved_attribute_synonym(project, name, attribute, synonym)
                .map_err(model_error)
        }
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Set the `Обязательный` flag of an attribute of a catalog, document or
/// preserved object.
pub fn set_attribute_required(
    project: &mut Project,
    object: &str,
    attribute: &str,
    required: bool,
) -> Result<(), String> {
    let name = require_name(object)?;
    match require_attr_target(project, name)? {
        Tag::Catalog => {
            editor::set_attribute_required(project, &ObjectRef::catalog(name), attribute, required)
                .map_err(model_error)
        }
        Tag::Document => editor::set_attribute_required(
            project,
            &ObjectRef::document(name),
            attribute,
            required,
        )
        .map_err(model_error),
        Tag::Preserved => {
            editor::set_preserved_attribute_required(project, name, attribute, required)
                .map_err(model_error)
        }
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

// ---------------------------------------------------------------------------
// Mutations: tabular sections
// ---------------------------------------------------------------------------

fn require_tabular_target(project: &Project, name: &str) -> Result<Tag, String> {
    match tag_of(project, name)? {
        Tag::Catalog | Tag::Document | Tag::Preserved => tag_of(project, name),
        Tag::Acc | Tag::Info => {
            Err("Табличные части не поддерживаются для регистров".to_string())
        }
    }
}

/// Add a tabular section to a catalog, document or preserved object.
pub fn add_tabular_section(
    project: &mut Project,
    object: &str,
    section: TabularDef,
) -> Result<(), String> {
    let name = require_name(object)?;
    match require_tabular_target(project, name)? {
        Tag::Catalog => editor::add_tabular_section(project, &ObjectRef::catalog(name), section)
            .map_err(model_error),
        Tag::Document => editor::add_tabular_section(project, &ObjectRef::document(name), section)
            .map_err(model_error),
        Tag::Preserved => editor::add_preserved_tabular_section(project, name, section)
            .map_err(model_error),
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Remove a tabular section from a catalog, document or preserved object.
pub fn remove_tabular_section(
    project: &mut Project,
    object: &str,
    section: &str,
) -> Result<(), String> {
    let name = require_name(object)?;
    match require_tabular_target(project, name)? {
        Tag::Catalog => {
            editor::remove_tabular_section(project, &ObjectRef::catalog(name), section)
                .map_err(model_error)
        }
        Tag::Document => {
            editor::remove_tabular_section(project, &ObjectRef::document(name), section)
                .map_err(model_error)
        }
        Tag::Preserved => editor::remove_preserved_tabular_section(project, name, section)
            .map_err(model_error),
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Rename a tabular section of a catalog, document or preserved object.
pub fn rename_tabular_section(
    project: &mut Project,
    object: &str,
    old: &str,
    new: &str,
) -> Result<(), String> {
    let name = require_name(object)?;
    match require_tabular_target(project, name)? {
        Tag::Catalog => {
            editor::rename_tabular_section(project, &ObjectRef::catalog(name), old, new)
                .map_err(model_error)
        }
        Tag::Document => {
            editor::rename_tabular_section(project, &ObjectRef::document(name), old, new)
                .map_err(model_error)
        }
        Tag::Preserved => editor::rename_preserved_tabular_section(project, name, old, new)
            .map_err(model_error),
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Set the synonym of a tabular section.
pub fn set_tabular_section_synonym(
    project: &mut Project,
    object: &str,
    section: &str,
    synonym: &str,
) -> Result<(), String> {
    let name = require_name(object)?;
    match require_tabular_target(project, name)? {
        Tag::Catalog => editor::set_tabular_section_synonym(
            project,
            &ObjectRef::catalog(name),
            section,
            synonym,
        )
        .map_err(model_error),
        Tag::Document => editor::set_tabular_section_synonym(
            project,
            &ObjectRef::document(name),
            section,
            synonym,
        )
        .map_err(model_error),
        Tag::Preserved => {
            editor::set_preserved_tabular_section_synonym(project, name, section, synonym)
                .map_err(model_error)
        }
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Add an attribute (column) to a tabular section.
pub fn add_tabular_attribute(
    project: &mut Project,
    object: &str,
    section: &str,
    attribute: AttrDef,
) -> Result<(), String> {
    let name = require_name(object)?;
    match require_tabular_target(project, name)? {
        Tag::Catalog => {
            editor::add_tabular_attribute(project, &ObjectRef::catalog(name), section, attribute)
                .map_err(model_error)
        }
        Tag::Document => {
            editor::add_tabular_attribute(project, &ObjectRef::document(name), section, attribute)
                .map_err(model_error)
        }
        Tag::Preserved => {
            editor::add_preserved_tabular_attribute(project, name, section, attribute)
                .map_err(model_error)
        }
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Remove an attribute (column) from a tabular section.
pub fn remove_tabular_attribute(
    project: &mut Project,
    object: &str,
    section: &str,
    attribute: &str,
) -> Result<(), String> {
    let name = require_name(object)?;
    match require_tabular_target(project, name)? {
        Tag::Catalog => editor::remove_tabular_attribute(
            project,
            &ObjectRef::catalog(name),
            section,
            attribute,
        )
        .map_err(model_error),
        Tag::Document => editor::remove_tabular_attribute(
            project,
            &ObjectRef::document(name),
            section,
            attribute,
        )
        .map_err(model_error),
        Tag::Preserved => {
            editor::remove_preserved_tabular_attribute(project, name, section, attribute)
                .map_err(model_error)
        }
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Rename an attribute (column) of a tabular section.
pub fn rename_tabular_attribute(
    project: &mut Project,
    object: &str,
    section: &str,
    old: &str,
    new: &str,
) -> Result<(), String> {
    let name = require_name(object)?;
    match require_tabular_target(project, name)? {
        Tag::Catalog => editor::rename_tabular_attribute(
            project,
            &ObjectRef::catalog(name),
            section,
            old,
            new,
        )
        .map_err(model_error),
        Tag::Document => editor::rename_tabular_attribute(
            project,
            &ObjectRef::document(name),
            section,
            old,
            new,
        )
        .map_err(model_error),
        Tag::Preserved => {
            editor::rename_preserved_tabular_attribute(project, name, section, old, new)
                .map_err(model_error)
        }
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Set the type of a tabular-section attribute.
pub fn set_tabular_attribute_type(
    project: &mut Project,
    object: &str,
    section: &str,
    attribute: &str,
    ty: TypeDef,
) -> Result<(), String> {
    let name = require_name(object)?;
    match require_tabular_target(project, name)? {
        Tag::Catalog => editor::set_tabular_attribute_type(
            project,
            &ObjectRef::catalog(name),
            section,
            attribute,
            ty,
        )
        .map_err(model_error),
        Tag::Document => editor::set_tabular_attribute_type(
            project,
            &ObjectRef::document(name),
            section,
            attribute,
            ty,
        )
        .map_err(model_error),
        Tag::Preserved => editor::set_preserved_tabular_attribute_type(
            project, name, section, attribute, ty,
        )
        .map_err(model_error),
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Set the synonym of a tabular-section attribute.
pub fn set_tabular_attribute_synonym(
    project: &mut Project,
    object: &str,
    section: &str,
    attribute: &str,
    synonym: &str,
) -> Result<(), String> {
    let name = require_name(object)?;
    match require_tabular_target(project, name)? {
        Tag::Catalog => editor::set_attribute_synonym(
            project,
            &ObjectRef::catalog(name),
            Some(section),
            attribute,
            synonym,
        )
        .map_err(model_error),
        Tag::Document => editor::set_attribute_synonym(
            project,
            &ObjectRef::document(name),
            Some(section),
            attribute,
            synonym,
        )
        .map_err(model_error),
        Tag::Preserved => editor::set_preserved_tabular_attribute_synonym(
            project, name, section, attribute, synonym,
        )
        .map_err(model_error),
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Set the `Обязательный` flag of a tabular-section attribute.
pub fn set_tabular_attribute_required(
    project: &mut Project,
    object: &str,
    section: &str,
    attribute: &str,
    required: bool,
) -> Result<(), String> {
    let name = require_name(object)?;
    match require_tabular_target(project, name)? {
        Tag::Catalog => editor::set_tabular_attribute_required(
            project,
            &ObjectRef::catalog(name),
            section,
            attribute,
            required,
        )
        .map_err(model_error),
        Tag::Document => editor::set_tabular_attribute_required(
            project,
            &ObjectRef::document(name),
            section,
            attribute,
            required,
        )
        .map_err(model_error),
        Tag::Preserved => editor::set_preserved_tabular_attribute_required(
            project, name, section, attribute, required,
        )
        .map_err(model_error),
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

// ---------------------------------------------------------------------------
// Mutations: forms
// ---------------------------------------------------------------------------

fn require_form_target(project: &Project, name: &str) -> Result<Tag, String> {
    match tag_of(project, name)? {
        Tag::Catalog | Tag::Document | Tag::Preserved => tag_of(project, name),
        Tag::Acc | Tag::Info => Err("Формы регистров не поддерживаются моделью".to_string()),
    }
}

/// Add a form. For preserved snapshots only `Форма элемента` with an empty
/// synonym is supported because [`meta::FormMeta`] stores neither synonym nor
/// arbitrary kind; other requests return an error before mutating anything.
pub fn add_form(
    project: &mut Project,
    object: &str,
    name: &str,
    synonym: &str,
    kind: FormKind,
) -> Result<(), String> {
    let target = require_name(object)?;
    match require_form_target(project, target)? {
        Tag::Catalog => {
            editor::add_form(project, &ObjectRef::catalog(target), name, synonym, kind)
                .map_err(model_error)
        }
        Tag::Document => {
            editor::add_form(project, &ObjectRef::document(target), name, synonym, kind)
                .map_err(model_error)
        }
        Tag::Preserved => {
            if kind != FormKind::Item {
                return Err(
                    "Для сохранённого объекта можно добавить только форму элемента: \
                     вид формы не поддерживается метаданными сохранённого объекта"
                        .to_string(),
                );
            }
            if !synonym.is_empty() {
                return Err(
                    "Для сохранённого объекта синоним формы не поддерживается: \
                     метаданные формы не хранят синоним"
                        .to_string(),
                );
            }
            editor::add_preserved_form(project, target, name).map_err(model_error)
        }
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Remove a form.
pub fn remove_form(project: &mut Project, object: &str, form: &str) -> Result<(), String> {
    let target = require_name(object)?;
    match require_form_target(project, target)? {
        Tag::Catalog => editor::remove_form(project, &ObjectRef::catalog(target), form)
            .map_err(model_error),
        Tag::Document => editor::remove_form(project, &ObjectRef::document(target), form)
            .map_err(model_error),
        Tag::Preserved => editor::remove_preserved_form(project, target, form)
            .map_err(model_error),
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Rename a form.
pub fn rename_form(
    project: &mut Project,
    object: &str,
    old: &str,
    new: &str,
) -> Result<(), String> {
    let target = require_name(object)?;
    match require_form_target(project, target)? {
        Tag::Catalog => {
            editor::rename_form(project, &ObjectRef::catalog(target), old, new)
                .map_err(model_error)
        }
        Tag::Document => {
            editor::rename_form(project, &ObjectRef::document(target), old, new)
                .map_err(model_error)
        }
        Tag::Preserved => editor::rename_preserved_form(project, target, old, new)
            .map_err(model_error),
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Set the synonym of a form (catalog/document forms only).
pub fn set_form_synonym(
    project: &mut Project,
    object: &str,
    form: &str,
    synonym: &str,
) -> Result<(), String> {
    let target = require_name(object)?;
    match require_form_target(project, target)? {
        Tag::Catalog => {
            editor::set_form_synonym(project, &ObjectRef::catalog(target), form, synonym)
                .map_err(model_error)
        }
        Tag::Document => {
            editor::set_form_synonym(project, &ObjectRef::document(target), form, synonym)
                .map_err(model_error)
        }
        Tag::Preserved => Err(format!(
            "Синоним формы сохранённого объекта «{}» не поддерживается",
            target
        )),
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

/// Change the kind of a form (catalog/document forms only).
pub fn set_form_kind(
    project: &mut Project,
    object: &str,
    form: &str,
    kind: FormKind,
) -> Result<(), String> {
    let target = require_name(object)?;
    match require_form_target(project, target)? {
        Tag::Catalog => {
            editor::set_form_kind(project, &ObjectRef::catalog(target), form, kind)
                .map_err(model_error)
        }
        Tag::Document => {
            editor::set_form_kind(project, &ObjectRef::document(target), form, kind)
                .map_err(model_error)
        }
        Tag::Preserved => Err(format!(
            "Вид формы сохранённого объекта «{}» не поддерживается",
            target
        )),
        Tag::Acc | Tag::Info => unreachable!("filtered above"),
    }
}

// ---------------------------------------------------------------------------
// Form editor (draft, apply, validation)
// ---------------------------------------------------------------------------

/// User-facing label of a model form kind.
pub fn form_kind_label(kind: &FormKind) -> String {
    model_form_kind_label(kind)
}

/// Names of the model forms of a catalog or document, in model order.
pub fn form_list(project: &Project, object: &str) -> Vec<String> {
    let Ok(target) = require_name(object) else {
        return Vec::new();
    };
    match tag_of(project, target) {
        Ok(Tag::Catalog) => project
            .model
            .catalog(target)
            .map(|c| c.forms.iter().map(|f| f.name.clone()).collect())
            .unwrap_or_default(),
        Ok(Tag::Document) => project
            .model
            .document(target)
            .map(|d| d.forms.iter().map(|f| f.name.clone()).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Load a model catalog/document form as an editable draft.
pub fn form_draft(project: &Project, object: &str, form: &str) -> Option<FormDef> {
    let target = require_name(object).ok()?;
    match tag_of(project, target).ok()? {
        Tag::Catalog => project
            .model
            .catalog(target)?
            .forms
            .iter()
            .find(|f| f.name == form)
            .cloned(),
        Tag::Document => project
            .model
            .document(target)?
            .forms
            .iter()
            .find(|f| f.name == form)
            .cloned(),
        _ => None,
    }
}

fn normalize_opt(value: &mut Option<String>) {
    if value.as_deref().is_some_and(|text| text.trim().is_empty()) {
        *value = None;
    }
}

/// Normalize an edited form draft before comparing or applying it: empty
/// optional strings mean "no value".
pub fn normalize_form_draft(form: &mut FormDef) {
    for attribute in &mut form.attributes {
        normalize_opt(&mut attribute.ty_hint);
    }
    for command in &mut form.commands {
        normalize_opt(&mut command.action);
    }
    for element in &mut form.elements {
        normalize_opt(&mut element.data_path);
        normalize_opt(&mut element.title);
    }
}

/// Apply an edited form draft to a model catalog/document form atomically.
///
/// All model checks (name validity/uniqueness, duplicate form attributes,
/// commands or elements) run before the project is left changed: on error the
/// model and dirty flag are restored. Returns data-path warnings for form
/// elements whose path does not resolve to object data (the path is still
/// stored, matching [`editor::set_form_element_data_path`]).
pub fn apply_form_draft(
    project: &mut Project,
    object: &str,
    orig_name: &str,
    draft: &FormDef,
) -> Result<Vec<String>, String> {
    let target = require_name(object)?.to_string();
    let tag = tag_of(project, &target)?;
    let object_ref = match tag {
        Tag::Catalog => ObjectRef::catalog(&target),
        Tag::Document => ObjectRef::document(&target),
        Tag::Preserved => {
            return Err(format!(
                "Форма «{}» сохранённого объекта «{}» не редактируется в редакторе форм",
                orig_name, target
            ))
        }
        Tag::Acc | Tag::Info => {
            return Err("Формы регистров не поддерживаются моделью".to_string())
        }
    };
    let mut form = draft.clone();
    normalize_form_draft(&mut form);
    let current = form_draft(project, &target, orig_name)
        .ok_or_else(|| format!("Форма «{}» не найдена у объекта «{}»", orig_name, target))?;
    if form == current {
        return Ok(Vec::new());
    }
    let before_model = project.model.clone();
    let before_dirty = project.dirty;
    let result = (|| -> Result<Vec<String>, String> {
        if orig_name != form.name {
            editor::rename_form(project, &object_ref, orig_name, &form.name)
                .map_err(model_error)?;
        }
        editor::set_form_synonym(project, &object_ref, &form.name, &form.synonym)
            .map_err(model_error)?;
        editor::set_form_kind(project, &object_ref, &form.name, form.kind.clone())
            .map_err(model_error)?;
        editor::set_form_module(project, &object_ref, &form.name, &form.module)
            .map_err(model_error)?;
        editor::set_form_attributes(
            project,
            &object_ref,
            &form.name,
            form.attributes.clone(),
        )
        .map_err(model_error)?;
        editor::set_form_commands(project, &object_ref, &form.name, form.commands.clone())
            .map_err(model_error)?;
        let outcome = editor::set_form_elements(
            project,
            &object_ref,
            &form.name,
            form.elements.clone(),
        )
        .map_err(model_error)?;
        Ok(outcome.warnings)
    })();
    match result {
        Ok(warnings) => {
            project.mark_dirty();
            Ok(warnings)
        }
        Err(error) => {
            project.model = before_model;
            project.dirty = before_dirty;
            Err(error)
        }
    }
}

/// Validate a form draft without mutating the project: returns model errors
/// (empty/duplicate names, missing form) and issues of
/// [`crate::designer::check::check_model`] attributed to this form (module
/// syntax errors and unresolved element data paths).
pub fn check_form_draft(
    project: &Project,
    object: &str,
    orig_name: &str,
    draft: &FormDef,
) -> Vec<String> {
    let mut clone = project.clone();
    let mut form = draft.clone();
    normalize_form_draft(&mut form);
    if let Err(error) = apply_form_draft(&mut clone, object, orig_name, &form) {
        return vec![error];
    }
    let object_name = require_name(object)
        .map(str::to_string)
        .unwrap_or_else(|_| object.to_string());
    let mut out = Vec::new();
    for issue in crate::designer::check::check_model(&clone.model) {
        if issue.object != object_name {
            continue;
        }
        if issue.field.as_deref() != Some(form.name.as_str()) {
            continue;
        }
        let kind = if issue.severity == crate::designer::check::CheckSeverity::Error {
            "Ошибка"
        } else {
            "Предупреждение"
        };
        let line = issue
            .line
            .map(|line| format!(" (строка {})", line))
            .unwrap_or_default();
        out.push(format!("{}: {}{}", kind, issue.message, line));
    }
    out
}

// ---------------------------------------------------------------------------
// Mutations: register dimensions and resources
// ---------------------------------------------------------------------------

fn register_ref(project: &Project, name: &str) -> Result<RegisterRef, String> {
    match tag_of(project, name)? {
        Tag::Acc => Ok(RegisterRef::accumulation(name)),
        Tag::Info => Ok(RegisterRef::information(name)),
        Tag::Preserved => Err(format!(
            "Операция с измерениями и ресурсами не поддерживается для сохранённого объекта «{}»",
            name
        )),
        Tag::Catalog | Tag::Document => {
            Err(format!("Объект «{}» не является регистром", name))
        }
    }
}

/// Add a dimension to an accumulation or information register.
pub fn add_dimension(project: &mut Project, object: &str, field: AttrDef) -> Result<(), String> {
    let name = require_name(object)?;
    let reg = register_ref(project, name)?;
    project
        .model
        .add_register_dimension(&reg, field)
        .map_err(model_error)?;
    project.mark_dirty();
    Ok(())
}

/// Remove a dimension from an accumulation or information register.
pub fn remove_dimension(project: &mut Project, object: &str, field: &str) -> Result<(), String> {
    let name = require_name(object)?;
    let reg = register_ref(project, name)?;
    project
        .model
        .remove_register_dimension(&reg, field)
        .map_err(model_error)?;
    project.mark_dirty();
    Ok(())
}

/// Rename a dimension of an accumulation or information register.
pub fn rename_dimension(
    project: &mut Project,
    object: &str,
    old: &str,
    new: &str,
) -> Result<(), String> {
    let name = require_name(object)?;
    let reg = register_ref(project, name)?;
    project
        .model
        .rename_register_dimension(&reg, old, new)
        .map_err(model_error)?;
    project.mark_dirty();
    Ok(())
}

/// Set the type of a register dimension.
pub fn set_dimension_type(
    project: &mut Project,
    object: &str,
    field: &str,
    ty: TypeDef,
) -> Result<(), String> {
    let name = require_name(object)?;
    let reg = register_ref(project, name)?;
    project
        .model
        .set_register_dimension_type(&reg, field, ty)
        .map_err(model_error)?;
    project.mark_dirty();
    Ok(())
}

/// Add a resource to an accumulation or information register.
pub fn add_resource(project: &mut Project, object: &str, field: AttrDef) -> Result<(), String> {
    let name = require_name(object)?;
    let reg = register_ref(project, name)?;
    project
        .model
        .add_register_resource(&reg, field)
        .map_err(model_error)?;
    project.mark_dirty();
    Ok(())
}

/// Remove a resource from an accumulation or information register.
pub fn remove_resource(project: &mut Project, object: &str, field: &str) -> Result<(), String> {
    let name = require_name(object)?;
    let reg = register_ref(project, name)?;
    project
        .model
        .remove_register_resource(&reg, field)
        .map_err(model_error)?;
    project.mark_dirty();
    Ok(())
}

/// Rename a resource of an accumulation or information register.
pub fn rename_resource(
    project: &mut Project,
    object: &str,
    old: &str,
    new: &str,
) -> Result<(), String> {
    let name = require_name(object)?;
    let reg = register_ref(project, name)?;
    project
        .model
        .rename_register_resource(&reg, old, new)
        .map_err(model_error)?;
    project.mark_dirty();
    Ok(())
}

/// Set the type of a register resource.
pub fn set_resource_type(
    project: &mut Project,
    object: &str,
    field: &str,
    ty: TypeDef,
) -> Result<(), String> {
    let name = require_name(object)?;
    let reg = register_ref(project, name)?;
    project
        .model
        .set_register_resource_type(&reg, field, ty)
        .map_err(model_error)?;
    project.mark_dirty();
    Ok(())
}

// ---------------------------------------------------------------------------
// Mutations: tab fields (numbering, posting, register flags)
// ---------------------------------------------------------------------------

fn parse_usize(value: &str, label: &str) -> Result<usize, String> {
    value.trim().parse::<usize>().map_err(|_| {
        format!(
            "Недопустимое значение «{}» для поля «{}»: ожидается целое число",
            value, label
        )
    })
}

fn parse_bool(value: &str, label: &str) -> Result<bool, String> {
    match value.trim().to_lowercase().as_str() {
        "да" | "true" | "1" | "разрешить" | "yes" => Ok(true),
        "нет" | "false" | "0" | "запретить" | "no" => Ok(false),
        _ => Err(format!(
            "Недопустимое значение «{}» для поля «{}»: ожидается «Да» или «Нет»",
            value, label
        )),
    }
}

fn parse_periodicity(value: &str) -> Result<NumberPeriodicity, String> {
    match value.trim().to_lowercase().as_str() {
        "непериодический" | "none" | "nonperiodic" => Ok(NumberPeriodicity::NonPeriodic),
        "год" | "year" => Ok(NumberPeriodicity::Year),
        "квартал" | "quarter" => Ok(NumberPeriodicity::Quarter),
        "месяц" | "month" => Ok(NumberPeriodicity::Month),
        "день" | "day" => Ok(NumberPeriodicity::Day),
        _ => Err(format!(
            "Недопустимое значение «{}» для поля «Периодичность»: ожидается \
             «Непериодический», «Год», «Квартал», «Месяц» или «День»",
            value
        )),
    }
}

/// Change an editable field of a tab: catalog `code_length`, document
/// `number_length` / `number_auto` / `number_periodicity` / `posting` (on
/// «Движения»), accumulation register `register_kind` and information register
/// `periodic` (on «Прочее»). Unsupported fields return a Russian error and
/// leave the project untouched.
pub fn set_tab_field(
    project: &mut Project,
    object: &str,
    tab: ObjTabId,
    field_id: &str,
    value: &str,
) -> Result<(), String> {
    let name = require_name(object)?;
    let tag = tag_of(project, name)?;
    match (tag, tab, field_id) {
        (Tag::Catalog, ObjTabId::Numbering, "code_length") => {
            let length = parse_usize(value, "Длина кода")?;
            project
                .model
                .set_catalog_code_length(name, length)
                .map_err(model_error)?;
            project.mark_dirty();
            Ok(())
        }
        (Tag::Document, ObjTabId::Numbering, "number_length") => {
            let length = parse_usize(value, "Длина номера")?;
            project
                .model
                .set_document_number_length(name, length)
                .map_err(model_error)?;
            project.mark_dirty();
            Ok(())
        }
        (Tag::Document, ObjTabId::Numbering, "number_auto") => {
            let auto = parse_bool(value, "Автонумерация")?;
            project
                .model
                .set_document_number_auto(name, auto)
                .map_err(model_error)?;
            project.mark_dirty();
            Ok(())
        }
        (Tag::Document, ObjTabId::Numbering, "number_periodicity") => {
            let periodicity = parse_periodicity(value)?;
            project
                .model
                .set_document_number_periodicity(name, periodicity)
                .map_err(model_error)?;
            project.mark_dirty();
            Ok(())
        }
        (Tag::Document, ObjTabId::Movements, "posting") => {
            let posting = parse_bool(value, "Проведение")?;
            project
                .model
                .set_document_posting(name, posting)
                .map_err(model_error)?;
            project.mark_dirty();
            Ok(())
        }
        (Tag::Acc, ObjTabId::Other, "register_kind") => {
            let kind = match value.trim().to_lowercase().as_str() {
                "остатки" | "balances" => AccKind::Balances,
                "обороты" | "turnovers" => AccKind::Turnovers,
                _ => {
                    return Err(format!(
                        "Недопустимое значение «{}» для поля «Вид регистра»: \
                         ожидается «Остатки» или «Обороты»",
                        value
                    ))
                }
            };
            project
                .model
                .set_accumulation_register_kind(name, kind)
                .map_err(model_error)?;
            project.mark_dirty();
            Ok(())
        }
        (Tag::Info, ObjTabId::Other, "periodic") => {
            let periodic = parse_bool(value, "Периодический")?;
            project
                .model
                .set_information_register_periodic(name, periodic)
                .map_err(model_error)?;
            project.mark_dirty();
            Ok(())
        }
        (Tag::Preserved, _, _) => Err(format!(
            "Поле «{}» недоступно для изменения: сохранённый объект «{}» не поддерживает \
             изменение этой вкладки",
            field_id, name
        )),
        _ => Err(format!(
            "Поле «{}» вкладки «{}» не поддерживается для объекта «{}»",
            field_id,
            tab.title(),
            name
        )),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::designer::model::{ConfigModel, FormAttrDef};
    use crate::meta::demo::demo_configuration;

    fn demo_project() -> Project {
        Project::new(ConfigModel::from_configuration(&demo_configuration()))
    }

    fn temp_file(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "remove1c-obj-editor-{}-{}-{}.txt",
            std::process::id(),
            tag,
            nanos
        ))
    }

    fn titles(project: &Project, object: &str) -> Vec<&'static str> {
        tabs_for(project, object).iter().map(|t| t.title).collect()
    }

    fn section<'a>(content: &'a TabContent, title: &str) -> Option<&'a TabSection> {
        content.sections.iter().find(|s| s.title == title)
    }

    fn field<'a>(section: &'a TabSection, id: &str) -> Option<&'a TabField> {
        section.fields.iter().find(|f| f.id == id)
    }

    fn row<'a>(section: &'a TabSection, id: &str) -> Option<&'a TabRow> {
        section.rows.iter().find(|r| r.id == id)
    }

    fn small_attribute(name: &str, synonym: &str, ty: TypeDef) -> AttrDef {
        AttrDef::new(name, synonym, ty)
    }

    fn preserved_enumeration() -> PreservedObject {
        let metadata = meta::MetadataObject {
            name: "ВидыЦен".into(),
            synonym: "Виды цен".into(),
            kind: ObjectKind::Enumeration,
            attributes: vec![meta::Attribute {
                name: "Код".into(),
                synonym: "Код".into(),
                ty: meta::TypeDef::String { length: 50 },
                required: true,
                role: meta::AttributeRole::Attribute,
            }],
            tabular_sections: vec![meta::TabularSection {
                name: "Значения".into(),
                synonym: "Значения".into(),
                attributes: vec![meta::Attribute {
                    name: "Цена".into(),
                    synonym: "Цена".into(),
                    ty: meta::TypeDef::Number {
                        length: 10,
                        precision: 2,
                    },
                    required: false,
                    role: meta::AttributeRole::Attribute,
                }],
            }],
            forms: vec![meta::FormMeta {
                name: "ФормаСписка".into(),
                kind: meta::FormKind::List,
                module: String::new(),
                layout: None,
            }],
            module: "Процедура Тест()\nКонецПроцедуры".into(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        PreservedObject::from_metadata(&metadata).expect("encode preserved object")
    }

    fn project_with_preserved() -> Project {
        let mut project = demo_project();
        project.model.preserved_objects.push(preserved_enumeration());
        project
    }

    // -- identification and tabs -------------------------------------------

    #[test]
    fn catalog_and_document_tabs_match_1c() {
        let project = demo_project();

        let catalog = tabs_for(&project, "obj:Номенклатура");
        let catalog_titles: Vec<&str> = catalog.iter().map(|t| t.title).collect();
        assert_eq!(
            catalog_titles,
            vec![
                "Основные",
                "Подсистемы",
                "Функциональные опции",
                "Иерархия",
                "Владельцы",
                "Данные",
                "Нумерация",
                "Формы",
                "Поле ввода",
                "Команды",
                "Макеты",
                "Ввод на основании",
                "Права",
                "Обмен данными",
                "Прочее",
            ]
        );
        assert_eq!(catalog[0].id, ObjTabId::Main);
        assert_eq!(catalog[4].id, ObjTabId::Owners);
        assert_eq!(catalog.last().unwrap().id, ObjTabId::Other);
        // Bare name works the same as the tree key.
        assert_eq!(tabs_for(&project, "Номенклатура"), catalog);

        let document = tabs_for(&project, "obj:Заказы");
        let document_titles: Vec<&str> = document.iter().map(|t| t.title).collect();
        assert_eq!(
            document_titles,
            vec![
                "Основные",
                "Подсистемы",
                "Функциональные опции",
                "Данные",
                "Нумерация",
                "Движения",
                "Последовательности",
                "Журналы",
                "Формы",
                "Поле ввода",
                "Команды",
                "Макеты",
                "Ввод на основании",
                "Права",
                "Обмен данными",
                "Прочее",
            ]
        );
        assert_eq!(document[5].id, ObjTabId::Movements);
        assert_eq!(tabs_for(&project, "НетТакого"), Vec::new());
        assert!(titles(&project, "obj:Номенклатура:attr:Цена").is_empty());
    }

    #[test]
    fn other_kinds_have_sensible_tabs() {
        let project = demo_project();
        let register = tabs_for(&project, "ОстаткиТоваров");
        let register_titles: Vec<&str> = register.iter().map(|t| t.title).collect();
        assert!(register_titles.starts_with(&["Основные", "Подсистемы"]));
        assert!(register_titles.contains(&"Данные"));
        assert!(register_titles.contains(&"Регистраторы"));
        assert_eq!(register_titles.last(), Some(&"Прочее"));

        let report = tabs_for(&project, "РасчетСтоимостиЗаказа");
        let report_titles: Vec<&str> = report.iter().map(|t| t.title).collect();
        assert_eq!(report_titles[0], "Основные");
        assert!(report_titles.contains(&"Формы"));
        assert!(report_titles.contains(&"Макеты"));
        assert!(!report_titles.contains(&"Нумерация"));

        let project = project_with_preserved();
        let enumeration = project.model.preserved_object("ВидыЦен").unwrap();
        let enum_titles: Vec<&str> = tabs_for(&project, &enumeration.name)
            .iter()
            .map(|t| t.title)
            .collect();
        assert!(enum_titles.contains(&"Данные"));
        assert!(enum_titles.contains(&"Формы"));
        assert!(!enum_titles.contains(&"Нумерация"));
    }

    #[test]
    fn object_identity_and_window_title() {
        let project = demo_project();

        let catalog = object_info(&project, "obj:Номенклатура").unwrap();
        assert_eq!(catalog.name, "Номенклатура");
        assert_eq!(catalog.kind, ObjectKind::Catalog);
        assert_eq!(catalog.kind_label, "Справочник");
        assert_eq!(catalog.window_title, "Справочник Номенклатура");
        assert_eq!(catalog.source, ObjectSource::Model);
        assert!(catalog.renamable);

        let document = object_info(&project, "obj:Заказы").unwrap();
        assert_eq!(document.kind_label, "Документ");
        assert_eq!(document.window_title, "Документ Заказы");

        assert_eq!(
            window_title(&project, "obj:ОстаткиТоваров").as_deref(),
            Some("Регистр накопления ОстаткиТоваров")
        );
        let report = object_info(&project, "РасчетСтоимостиЗаказа").unwrap();
        assert_eq!(report.kind_label, "Отчет");
        assert_eq!(report.source, ObjectSource::Preserved);
        assert!(!report.renamable);

        assert!(object_info(&project, "obj:Нет").is_none());
        assert!(object_info(&project, "obj:Номенклатура:attr:Цена").is_none());
        assert!(window_title(&project, "obj:Нет").is_none());
    }

    // -- «Основные» --------------------------------------------------------

    #[test]
    fn demo_main_fields_have_real_values_and_exact_labels() {
        let project = demo_project();
        let fields = main_fields(&project, "obj:Номенклатура");
        let labels: Vec<&str> = fields.iter().map(|f| f.label).collect();
        assert_eq!(
            labels,
            vec![
                "Имя",
                "Синоним",
                "Комментарий",
                "Представление объекта",
                "Расширенное представление объекта",
                "Представление списка",
                "Расширенное представление списка",
                "Пояснение",
            ]
        );
        assert_eq!(fields[0].value, "Номенклатура");
        assert_eq!(fields[1].value, "Номенклатура");
        for f in &fields[2..] {
            // Not represented in the model: empty, never invented.
            assert_eq!(f.value, "");
            assert!(!f.editable);
            assert!(f.note.is_some());
        }
        assert!(fields[0].editable);
        assert!(fields[1].editable);
        assert!(fields[7].multiline);
        assert!(!fields[2].multiline);

        // Page content mirrors main_fields.
        let main = tab_content(&project, "obj:Номенклатура", ObjTabId::Main);
        let main_section = section(&main, "Основные").unwrap();
        assert_eq!(main_section.fields.len(), 8);
        assert_eq!(field(main_section, "name").unwrap().value, "Номенклатура");
        assert!(main_section
            .fields
            .iter()
            .any(|f| f.id == "explanation" && f.multiline && !f.editable));
        assert_eq!(main_section.columns, Vec::<String>::new());

        let document = main_fields(&project, "obj:Заказы");
        assert_eq!(document[0].value, "Заказы");
        assert_eq!(document[1].value, "Заказы");
    }

    #[test]
    fn preserved_main_fields_are_decoded_from_metadata() {
        let project = project_with_preserved();
        let fields = main_fields(&project, "ВидыЦен");
        assert_eq!(fields[0].value, "ВидыЦен");
        assert_eq!(fields[1].value, "Виды цен");
        assert!(!fields[0].editable, "preserved objects cannot be renamed");
        assert!(fields[0].note.is_some());
        assert!(fields[1].editable, "preserved synonym is editable");
        assert_eq!(fields[2].value, "");
        assert!(!fields[2].editable);
    }

    // -- tab content -------------------------------------------------------

    #[test]
    fn data_tab_lists_attributes_and_tabular_sections_with_1c_types() {
        let project = demo_project();

        let catalog = tab_content(&project, "obj:Номенклатура", ObjTabId::Data);
        let attrs = section(&catalog, "Реквизиты").unwrap();
        assert_eq!(
            attrs.columns,
            vec!["Имя", "Синоним", "Тип", "Обязательный"]
        );
        let name = row(attrs, "Наименование").unwrap();
        assert_eq!(name.cells, vec!["Наименование", "Наименование", "Строка", "Нет"]);
        let price = row(attrs, "Цена").unwrap();
        assert_eq!(price.cells[2], "Число(15,2)");
        assert!(price.editable);

        let document = tab_content(&project, "obj:Заказы", ObjTabId::Data);
        let top = section(&document, "Реквизиты").unwrap();
        assert_eq!(row(top, "Комментарий").unwrap().cells[2], "Строка");
        let tabular = section(&document, "Табличные части").unwrap();
        assert_eq!(
            row(tabular, "Товары").unwrap().cells,
            vec!["Товары", "Товары", "5"]
        );
        let cols = section(&document, "Реквизиты табличной части «Товары»").unwrap();
        assert_eq!(
            row(cols, "Товары.Номенклатура").unwrap().cells,
            vec![
                "Номенклатура",
                "Номенклатура",
                "СправочникСсылка.Номенклатура",
                "Нет"
            ]
        );
        assert_eq!(row(cols, "Товары.Цена").unwrap().cells[2], "Число(15,2)");
        assert_eq!(row(cols, "Товары.Количество").unwrap().cells[2], "Число(15,0)");

        let flat = attribute_rows(&project, "obj:Заказы");
        assert!(flat
            .iter()
            .any(|a| a.name == "Номенклатура"
                && a.tabular_section.as_deref() == Some("Товары")
                && a.type_name == "СправочникСсылка.Номенклатура"));
        assert!(flat.iter().any(|a| a.name == "Комментарий" && a.tabular_section.is_none()));
    }

    #[test]
    fn register_data_tab_shows_dimensions_and_resources() {
        let project = demo_project();
        let data = tab_content(&project, "ОстаткиТоваров", ObjTabId::Data);
        let dims = section(&data, "Измерения").unwrap();
        assert_eq!(
            row(dims, "Номенклатура").unwrap().cells,
            vec![
                "Номенклатура",
                "Номенклатура",
                "СправочникСсылка.Номенклатура",
                "Нет"
            ]
        );
        let resources = section(&data, "Ресурсы").unwrap();
        assert_eq!(row(resources, "Количество").unwrap().cells[2], "Число(15,0)");

        let actions = supported_actions(&project, "ОстаткиТоваров", ObjTabId::Data);
        assert!(actions.contains(&ObjAction::AddDimension));
        assert!(actions.contains(&ObjAction::AddResource));
        assert!(!actions.contains(&ObjAction::AddAttribute));

        let other = tab_content(&project, "ОстаткиТоваров", ObjTabId::Other);
        let other_section = section(&other, "Прочее").unwrap();
        let kind = field(other_section, "register_kind").unwrap();
        assert_eq!(kind.value, "Остатки");
        assert!(kind.editable);
    }

    #[test]
    fn forms_numbering_and_empty_tabs_are_truthful() {
        let project = demo_project();

        let forms = tab_content(&project, "Номенклатура", ObjTabId::Forms);
        let rows = section(&forms, "Формы").unwrap();
        assert_eq!(
            row(rows, "ФормаСписка").unwrap().cells,
            vec!["ФормаСписка", "", "Форма списка"]
        );
        assert_eq!(
            row(rows, "ФормаЭлемента").unwrap().cells[2],
            "Форма элемента"
        );

        let numbering = tab_content(&project, "Номенклатура", ObjTabId::Numbering);
        let n = section(&numbering, "Нумерация").unwrap();
        let code = field(n, "code_length").unwrap();
        assert_eq!(code.value, "9");
        assert!(code.editable);

        let doc_numbering = tab_content(&project, "Заказы", ObjTabId::Numbering);
        let n = section(&doc_numbering, "Нумерация").unwrap();
        assert_eq!(field(n, "number_length").unwrap().value, "8");
        assert_eq!(field(n, "number_auto").unwrap().value, "Да");
        assert_eq!(field(n, "number_periodicity").unwrap().value, "Непериодический");

        let movements = tab_content(&project, "Заказы", ObjTabId::Movements);
        let m = section(&movements, "Проведение").unwrap();
        let posting = field(m, "posting").unwrap();
        assert_eq!(posting.value, "Разрешить");
        assert!(posting.editable);
        // Registrar registers are not stored in the model: no invented rows.
        assert!(movements.sections.iter().all(|s| s.rows.is_empty()));

        // Tabs without data in this metadata model are empty, not fabricated.
        for tab in [
            ObjTabId::Subsystems,
            ObjTabId::FunctionalOptions,
            ObjTabId::Hierarchy,
            ObjTabId::Owners,
            ObjTabId::InputField,
            ObjTabId::Commands,
            ObjTabId::Templates,
            ObjTabId::BasedOn,
            ObjTabId::Rights,
            ObjTabId::DataExchange,
        ] {
            let content = tab_content(&project, "Номенклатура", tab);
            assert!(content.is_empty(), "tab {:?} should be empty", tab);
            assert!(content.actions.is_empty());
        }
        for tab in [
            ObjTabId::Sequences,
            ObjTabId::Journals,
            ObjTabId::DataExchange,
        ] {
            assert!(tab_content(&project, "Заказы", tab).is_empty());
        }
        assert!(tab_content(&project, "ОстаткиТоваров", ObjTabId::Registrars).is_empty());

        // Module presence on «Прочее» is a real flag.
        let other = tab_content(&project, "Номенклатура", ObjTabId::Other);
        let o = section(&other, "Прочее").unwrap();
        assert_eq!(field(o, "module").unwrap().value, "нет");
    }

    #[test]
    fn preserved_object_tabs_decode_real_metadata() {
        let project = project_with_preserved();

        let data = tab_content(&project, "ВидыЦен", ObjTabId::Data);
        let attrs = section(&data, "Реквизиты").unwrap();
        assert_eq!(
            row(attrs, "Код").unwrap().cells,
            vec!["Код", "Код", "Строка(50)", "Да"]
        );
        let tabular = section(&data, "Табличные части").unwrap();
        assert_eq!(
            row(tabular, "Значения").unwrap().cells,
            vec!["Значения", "Значения", "1"]
        );
        let cols = section(&data, "Реквизиты табличной части «Значения»").unwrap();
        assert_eq!(
            row(cols, "Значения.Цена").unwrap().cells[2],
            "Число(10,2)"
        );

        let forms = tab_content(&project, "ВидыЦен", ObjTabId::Forms);
        let form_rows = section(&forms, "Формы").unwrap();
        assert_eq!(
            row(form_rows, "ФормаСписка").unwrap().cells,
            vec!["ФормаСписка", "", "Форма списка"]
        );

        let other = tab_content(&project, "ВидыЦен", ObjTabId::Other);
        let o = section(&other, "Прочее").unwrap();
        assert_eq!(field(o, "module").unwrap().value, "есть");
        assert!(!field(o, "module").unwrap().editable);

        // Data and forms actions exist for decodable preserved snapshots.
        let actions = supported_actions(&project, "ВидыЦен", ObjTabId::Data);
        assert!(actions.contains(&ObjAction::AddAttribute));
        assert!(actions.contains(&ObjAction::AddTabularSection));
        let form_actions = supported_actions(&project, "ВидыЦен", ObjTabId::Forms);
        assert!(form_actions.contains(&ObjAction::AddForm));
        assert!(!form_actions.contains(&ObjAction::SetFormKind));
    }

    #[test]
    fn object_tabs_show_config_extras_commands_templates_and_options() {
        let project = demo_project();
        let mut config = demo_configuration();
        config.object_extras.insert(
            "Номенклатура".into(),
            meta::ObjectExtras {
                commands: vec![meta::MetaCommand {
                    name: "КомандаОткрытияФормыСчетов".into(),
                    synonym: "Правила определения счетов учета".into(),
                }],
                templates: vec![meta::MetaTemplate {
                    guid: String::new(),
                    name: "ПФ_MXL_Номенклатура".into(),
                    synonym: "Номенклатура".into(),
                }],
                functional_options: vec![meta::MetadataRef {
                    guid: "opt-1".into(),
                    kind_code: 2,
                    name: "ИнтерфейсИнтеграцииСБанком".into(),
                    synonym: "Интерфейс интеграции с банком".into(),
                }],
                ..Default::default()
            },
        );
        // Without configuration context the tabs stay empty (no fabricated rows).
        for tab in [
            ObjTabId::FunctionalOptions,
            ObjTabId::Commands,
            ObjTabId::Templates,
        ] {
            assert!(tab_content(&project, "Номенклатура", tab).is_empty());
            let with_cfg =
                tab_content_with_config(&project, &config, "obj:Номенклатура", tab);
            assert!(!with_cfg.is_empty());
            assert!(with_cfg.actions.is_empty());
        }
        let opts = tab_content_with_config(
            &project,
            &config,
            "obj:Номенклатура",
            ObjTabId::FunctionalOptions,
        );
        let sec = section(&opts, "Функциональные опции").expect("options section");
        assert_eq!(sec.columns, vec!["Имя", "Синоним"]);
        let r = row(sec, "opt-1").expect("option row");
        assert_eq!(
            r.cells,
            vec![
                "ИнтерфейсИнтеграцииСБанком",
                "Интерфейс интеграции с банком"
            ]
        );
        assert!(!r.editable);

        let cmds =
            tab_content_with_config(&project, &config, "Номенклатура", ObjTabId::Commands);
        let sec = section(&cmds, "Команды").expect("commands section");
        assert_eq!(
            row(sec, "КомандаОткрытияФормыСчетов").unwrap().cells,
            vec![
                "КомандаОткрытияФормыСчетов",
                "Правила определения счетов учета"
            ]
        );

        let tmpl =
            tab_content_with_config(&project, &config, "Номенклатура", ObjTabId::Templates);
        let sec = section(&tmpl, "Макеты").expect("templates section");
        assert_eq!(
            row(sec, "ПФ_MXL_Номенклатура").unwrap().cells,
            vec!["ПФ_MXL_Номенклатура", "Номенклатура"]
        );

        // Objects without extras remain empty.
        assert!(tab_content_with_config(&project, &config, "Заказы", ObjTabId::Commands).is_empty());
        // Decoded extras are read-only: no mutation actions are advertised.
        for tab in [
            ObjTabId::FunctionalOptions,
            ObjTabId::Commands,
            ObjTabId::Templates,
        ] {
            assert!(supported_actions(&project, "Номенклатура", tab).is_empty());
        }
    }

    #[test]
    fn object_tabs_show_links_hierarchy_input_fields_and_movements() {
        let project = demo_project();
        let mut config = demo_configuration();
        let link = |guid: &str, name: &str, kind_code: i64| meta::MetadataRef {
            guid: guid.into(),
            kind_code,
            name: name.into(),
            synonym: match name {
                "Артикул" => "Артикул товара".into(),
                _ => format!("{} (синоним)", name),
            },
        };
        config.object_extras.insert(
            "Номенклатура".into(),
            meta::ObjectExtras {
                hierarchical: Some(true),
                owners: vec![link("owner-1", "Контрагенты", 56)],
                based_on: vec![link("base-1", "ДокументОснование", 40)],
                input_fields: vec![
                    meta::InputFieldDef {
                        name: "Наименование".into(),
                        synonym: "Наименование".into(),
                    },
                    meta::InputFieldDef {
                        name: "Артикул".into(),
                        synonym: "Артикул товара".into(),
                    },
                ],
                exchange_plans: vec![link("plan-1", "Обмен с сайтом", 35)],
                ..Default::default()
            },
        );
        const RIGHT_READ: &str = "aa6448f2-be0f-42ea-ba26-1af7f52b5b65";
        const RIGHT_VIEW: &str = "b5f861d3-d9c5-45ec-98bf-0ed4d489a351";
        const RIGHT_ADD: &str = "33200740-82b0-4de7-8556-d3fb25ca4328";
        const RIGHT_UNKNOWN: &str = "99999999-9999-9999-9999-999999999999";
        config.object_extras.insert(
            "Заказы".into(),
            meta::ObjectExtras {
                registers: vec![link("reg-1", "ОстаткиТоваров", 28)],
                journals: vec![link("journal-1", "ЖурналЗаказов", 26)],
                input_fields: vec![meta::InputFieldDef {
                    name: "Номер".into(),
                    synonym: "Номер".into(),
                }],
                sequences: vec![link("seq-1", "ПоследовательностьЗаказов", 14)],
                rights: vec![
                    meta::RoleRights {
                        role_guid: "role-1".into(),
                        role_name: "ЧтениеЗаказов".into(),
                        granted_rights: vec![RIGHT_READ.into(), RIGHT_VIEW.into()],
                    },
                    meta::RoleRights {
                        role_guid: "role-2".into(),
                        role_name: "ПолныеПрава".into(),
                        granted_rights: vec![
                            RIGHT_READ.into(),
                            RIGHT_ADD.into(),
                            RIGHT_UNKNOWN.into(),
                        ],
                    },
                ],
                ..Default::default()
            },
        );
        config.object_extras.insert(
            "ОстаткиТоваров".into(),
            meta::ObjectExtras {
                registrars: vec![link("doc-1", "Заказы", 40)],
                ..Default::default()
            },
        );

        // Without configuration context the tabs remain empty.
        for (object, tab) in [
            ("Номенклатура", ObjTabId::Hierarchy),
            ("Номенклатура", ObjTabId::Owners),
            ("Номенклатура", ObjTabId::InputField),
            ("Номенклатура", ObjTabId::BasedOn),
            ("Номенклатура", ObjTabId::DataExchange),
            ("Заказы", ObjTabId::Journals),
            ("Заказы", ObjTabId::Sequences),
            ("Заказы", ObjTabId::Rights),
            ("ОстаткиТоваров", ObjTabId::Registrars),
        ] {
            assert!(
                tab_content(&project, object, tab).is_empty(),
                "{:?} must stay empty without config",
                tab
            );
        }

        let hier = tab_content_with_config(&project, &config, "Номенклатура", ObjTabId::Hierarchy);
        let sec = section(&hier, "Иерархия").expect("hierarchy section");
        let f = field(sec, "hierarchical").expect("hierarchical field");
        assert_eq!(f.value, "Да");
        assert!(!f.editable);

        let owners = tab_content_with_config(&project, &config, "Номенклатура", ObjTabId::Owners);
        let sec = section(&owners, "Владельцы").expect("owners section");
        assert_eq!(
            row(sec, "owner-1").unwrap().cells,
            vec!["Контрагенты", "Контрагенты (синоним)"]
        );

        let based = tab_content_with_config(&project, &config, "Номенклатура", ObjTabId::BasedOn);
        let sec = section(&based, "Ввод на основании").expect("based-on section");
        assert_eq!(
            row(sec, "base-1").unwrap().cells,
            vec!["ДокументОснование", "ДокументОснование (синоним)"]
        );

        let input = tab_content_with_config(&project, &config, "Номенклатура", ObjTabId::InputField);
        let sec = section(&input, "Поле ввода").expect("input-field section");
        assert_eq!(
            row(sec, "Наименование").unwrap().cells,
            vec!["Наименование", "Наименование"]
        );
        assert_eq!(
            row(sec, "Артикул").unwrap().cells,
            vec!["Артикул", "Артикул товара"]
        );
        assert!(!row(sec, "Артикул").unwrap().editable);

        let exchange = tab_content_with_config(&project, &config, "Номенклатура", ObjTabId::DataExchange);
        let sec = section(&exchange, "Обмен данными").expect("exchange section");
        assert_eq!(
            row(sec, "plan-1").unwrap().cells,
            vec!["Обмен с сайтом", "Обмен с сайтом (синоним)"]
        );

        // Document: «Движения» shows the decoded register list after the
        // posting field, and «Журналы» lists the document journals.
        let movements = tab_content_with_config(&project, &config, "Заказы", ObjTabId::Movements);
        assert!(section(&movements, "Проведение").is_some());
        let regs = section(&movements, "Регистры").expect("registers section");
        assert_eq!(
            row(regs, "reg-1").unwrap().cells,
            vec!["ОстаткиТоваров", "ОстаткиТоваров (синоним)"]
        );
        assert!(section(&tab_content(&project, "Заказы", ObjTabId::Movements), "Регистры").is_none());
        let journals = tab_content_with_config(&project, &config, "Заказы", ObjTabId::Journals);
        let sec = section(&journals, "Журналы").expect("journals section");
        assert_eq!(
            row(sec, "journal-1").unwrap().cells,
            vec!["ЖурналЗаказов", "ЖурналЗаказов (синоним)"]
        );
        let doc_input = tab_content_with_config(&project, &config, "Заказы", ObjTabId::InputField);
        let sec = section(&doc_input, "Поле ввода").expect("document input field");
        assert_eq!(row(sec, "Номер").unwrap().cells, vec!["Номер", "Номер"]);

        // Document: sequences listing the document and roles with rights.
        let sequences = tab_content_with_config(&project, &config, "Заказы", ObjTabId::Sequences);
        let sec = section(&sequences, "Последовательности").expect("sequences section");
        assert_eq!(
            row(sec, "seq-1").unwrap().cells,
            vec![
                "ПоследовательностьЗаказов",
                "ПоследовательностьЗаказов (синоним)"
            ]
        );
        let rights = tab_content_with_config(&project, &config, "Заказы", ObjTabId::Rights);
        let sec = section(&rights, "Права").expect("rights section");
        assert_eq!(sec.columns, vec!["Роль", "Права"]);
        let read_role = row(sec, "role-1").expect("read role row");
        assert_eq!(
            read_role.cells,
            vec!["ЧтениеЗаказов", "Чтение, Просмотр"]
        );
        assert!(!read_role.editable);
        let full_role = row(sec, "role-2").expect("full role row");
        assert_eq!(
            full_role.cells,
            vec!["ПолныеПрава", "Чтение, Добавление, и ещё 1"]
        );
        assert_eq!(
            core_right_label(RIGHT_READ, &ObjectKind::Report),
            Some("Просмотр")
        );
        assert_eq!(
            core_right_label(RIGHT_READ, &ObjectKind::DataProcessor),
            Some("Использование")
        );
        assert_eq!(
            core_right_label(RIGHT_READ, &ObjectKind::Catalog),
            Some("Чтение")
        );

        // Accumulation register: registrars are documents moving it.
        let registrars =
            tab_content_with_config(&project, &config, "ОстаткиТоваров", ObjTabId::Registrars);
        let sec = section(&registrars, "Регистраторы").expect("registrars section");
        assert_eq!(
            row(sec, "doc-1").unwrap().cells,
            vec!["Заказы", "Заказы (синоним)"]
        );

        // All decoded tabs are read-only: no mutation actions are advertised.
        for tab in [
            ObjTabId::Hierarchy,
            ObjTabId::Owners,
            ObjTabId::BasedOn,
            ObjTabId::InputField,
            ObjTabId::Journals,
            ObjTabId::Registrars,
            ObjTabId::DataExchange,
            ObjTabId::Sequences,
            ObjTabId::Rights,
        ] {
            assert!(supported_actions(&project, "Номенклатура", tab).is_empty());
        }
    }

    // -- mutations: main fields, rename -----------------------------------

    #[test]
    fn synonym_change_is_dirty_and_saved() {
        let mut project = demo_project();
        assert!(!project.is_dirty());

        set_main_field(&mut project, "obj:Номенклатура", MainFieldId::Synonym, "Товары")
            .unwrap();
        assert!(project.is_dirty());
        assert_eq!(
            project.model.catalog("Номенклатура").unwrap().synonym,
            "Товары"
        );

        let path = temp_file("synonym");
        project.save_as(&path).unwrap();
        assert!(!project.is_dirty());
        let reopened = Project::open(&path).unwrap();
        assert_eq!(
            reopened.model.catalog("Номенклатура").unwrap().synonym,
            "Товары"
        );
        let _ = std::fs::remove_file(&path);

        // Key-based entry point accepts Russian labels and stable keys.
        set_main_field_by_key(&mut project, "Номенклатура", "Синоним", "Номенклатура 2")
            .unwrap();
        assert_eq!(
            project.model.catalog("Номенклатура").unwrap().synonym,
            "Номенклатура 2"
        );
        assert!(set_main_field_by_key(&mut project, "Номенклатура", "НетПоля", "X").is_err());
    }

    #[test]
    fn unsupported_main_fields_return_errors_without_changes() {
        let mut project = demo_project();
        let before = project.model.clone();
        for field in [
            MainFieldId::Comment,
            MainFieldId::ObjectPresentation,
            MainFieldId::ObjectExtendedPresentation,
            MainFieldId::ListPresentation,
            MainFieldId::ListExtendedPresentation,
            MainFieldId::Explanation,
        ] {
            let err = set_main_field(&mut project, "Номенклатура", field, "значение").unwrap_err();
            assert!(err.contains(field.label()), "message should name the field: {}", err);
            assert_eq!(project.model, before);
            assert!(!project.is_dirty());
        }
        assert!(set_main_field(&mut project, "Нет", MainFieldId::Synonym, "X").is_err());
        assert!(!project.is_dirty());
    }

    #[test]
    fn rename_catalog_document_and_register() {
        let mut project = demo_project();
        assert!(!project.is_dirty());

        // Demo document has a tabular attribute referencing Номенклатура.
        rename_object(&mut project, "obj:Номенклатура", "Товары").unwrap();
        assert!(project.is_dirty());
        assert!(project.model.catalog("Номенклатура").is_none());
        assert!(project.model.catalog("Товары").is_some());
        let doc_ref = attribute_rows(&project, "Заказы")
            .into_iter()
            .find(|a| a.name == "Номенклатура")
            .unwrap();
        assert_eq!(doc_ref.type_name, "СправочникСсылка.Товары");
        assert_eq!(
            window_title(&project, "Товары").as_deref(),
            Some("Справочник Товары")
        );

        project.dirty = false;
        set_main_field(&mut project, "Заказы", MainFieldId::Name, "ЗаказыПокупателей").unwrap();
        assert!(project.is_dirty());
        assert!(project.model.document("Заказы").is_none());
        assert!(project.model.document("ЗаказыПокупателей").is_some());

        project.dirty = false;
        rename_object(&mut project, "ОстаткиТоваров", "Остатки").unwrap();
        assert!(project.is_dirty());
        assert!(project.model.accumulation_register("Остатки").is_some());
        assert!(project.model.accumulation_register("ОстаткиТоваров").is_none());

        // Errors keep model and dirty flag.
        project.dirty = false;
        project.model.add_catalog("Услуги", "Услуги").unwrap();
        project.dirty = false;
        let before = project.model.clone();
        assert!(rename_object(&mut project, "Товары", "Услуги").is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
        assert!(rename_object(&mut project, "Товары", "  ").is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    // -- mutations: attributes and tabular sections -----------------------

    #[test]
    fn add_edit_and_remove_attributes() {
        let mut project = demo_project();
        assert!(!project.is_dirty());

        add_attribute(
            &mut project,
            "Заказы",
            AttrDef::new(
                "СуммаДокумента",
                "Сумма документа",
                TypeDef::Number {
                    precision: 12,
                    scale: 2,
                },
            ),
        )
        .unwrap();
        assert!(project.is_dirty());
        let data = tab_content(&project, "Заказы", ObjTabId::Data);
        let attrs = section(&data, "Реквизиты").unwrap();
        let row_ = row(attrs, "СуммаДокумента").unwrap();
        assert_eq!(row_.cells[2], "Число(12,2)");
        assert_eq!(row_.cells[3], "Нет");

        set_attribute_type(
            &mut project,
            "Заказы",
            "СуммаДокумента",
            TypeDef::Number {
                precision: 15,
                scale: 2,
            },
        )
        .unwrap();
        set_attribute_synonym(&mut project, "Заказы", "СуммаДокумента", "Итог").unwrap();
        set_attribute_required(&mut project, "Заказы", "СуммаДокумента", true).unwrap();
        rename_attribute(&mut project, "Заказы", "СуммаДокумента", "ИтогЗаказа").unwrap();
        let data = tab_content(&project, "Заказы", ObjTabId::Data);
        let attrs = section(&data, "Реквизиты").unwrap();
        assert_eq!(
            row(attrs, "ИтогЗаказа").unwrap().cells,
            vec!["ИтогЗаказа", "Итог", "Число(15,2)", "Да"]
        );

        remove_attribute(&mut project, "Заказы", "ИтогЗаказа").unwrap();
        let data = tab_content(&project, "Заказы", ObjTabId::Data);
        assert!(row(section(&data, "Реквизиты").unwrap(), "ИтогЗаказа").is_none());

        // Duplicate names fail without touching the model or dirty flag.
        project.dirty = false;
        let before = project.model.clone();
        assert!(add_attribute(
            &mut project,
            "Заказы",
            AttrDef::new("Комментарий", "", TypeDef::String)
        )
        .is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());

        // Registers have no plain attributes.
        assert!(add_attribute(
            &mut project,
            "ОстаткиТоваров",
            AttrDef::new("X", "", TypeDef::String)
        )
        .is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn tabular_sections_and_columns_can_be_added_edited_and_removed() {
        let mut project = demo_project();
        assert!(!project.is_dirty());

        add_tabular_section(
            &mut project,
            "Номенклатура",
            TabularDef::new("Услуги", "Услуги"),
        )
        .unwrap();
        assert!(project.is_dirty());
        let data = tab_content(&project, "Номенклатура", ObjTabId::Data);
        let tabular = section(&data, "Табличные части").unwrap();
        assert_eq!(row(tabular, "Услуги").unwrap().cells[2], "0");

        add_tabular_attribute(
            &mut project,
            "Номенклатура",
            "Услуги",
            small_attribute("Стоимость", "Стоимость", TypeDef::Number { precision: 10, scale: 2 }),
        )
        .unwrap();
        set_tabular_attribute_type(
            &mut project,
            "Номенклатура",
            "Услуги",
            "Стоимость",
            TypeDef::Number { precision: 15, scale: 2 },
        )
        .unwrap();
        set_tabular_attribute_synonym(&mut project, "Номенклатура", "Услуги", "Стоимость", "Цена услуги")
            .unwrap();
        set_tabular_attribute_required(&mut project, "Номенклатура", "Услуги", "Стоимость", true)
            .unwrap();
        rename_tabular_attribute(
            &mut project,
            "Номенклатура",
            "Услуги",
            "Стоимость",
            "ЦенаУслуги",
        )
        .unwrap();
        set_tabular_section_synonym(&mut project, "Номенклатура", "Услуги", "Доп. услуги").unwrap();

        let data = tab_content(&project, "Номенклатура", ObjTabId::Data);
        let cols = section(&data, "Реквизиты табличной части «Услуги»").unwrap();
        assert_eq!(
            row(cols, "Услуги.ЦенаУслуги").unwrap().cells,
            vec!["ЦенаУслуги", "Цена услуги", "Число(15,2)", "Да"]
        );
        let tabular = section(&data, "Табличные части").unwrap();
        assert_eq!(
            row(tabular, "Услуги").unwrap().cells,
            vec!["Услуги", "Доп. услуги", "1"]
        );

        rename_tabular_section(&mut project, "Номенклатура", "Услуги", "Работы").unwrap();
        remove_tabular_attribute(&mut project, "Номенклатура", "Работы", "ЦенаУслуги").unwrap();
        remove_tabular_section(&mut project, "Номенклатура", "Работы").unwrap();
        let data = tab_content(&project, "Номенклатура", ObjTabId::Data);
        assert!(section(&data, "Табличные части").is_none());

        // Registers reject tabular mutations.
        project.dirty = false;
        let before = project.model.clone();
        assert!(add_tabular_section(
            &mut project,
            "ОстаткиТоваров",
            TabularDef::new("X", "X")
        )
        .is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn forms_can_be_added_edited_and_removed() {
        let mut project = demo_project();
        assert!(!project.is_dirty());

        add_form(
            &mut project,
            "Номенклатура",
            "ФормаВыбора",
            "Форма выбора",
            FormKind::Choice,
        )
        .unwrap();
        assert!(project.is_dirty());
        let forms = tab_content(&project, "Номенклатура", ObjTabId::Forms);
        let rows = section(&forms, "Формы").unwrap();
        assert_eq!(
            row(rows, "ФормаВыбора").unwrap().cells,
            vec!["ФормаВыбора", "Форма выбора", "Форма выбора"]
        );

        set_form_synonym(&mut project, "Номенклатура", "ФормаВыбора", "Выбор товара").unwrap();
        set_form_kind(&mut project, "Номенклатура", "ФормаВыбора", FormKind::Item).unwrap();
        rename_form(&mut project, "Номенклатура", "ФормаВыбора", "ФормаПодбора").unwrap();
        let forms = tab_content(&project, "Номенклатура", ObjTabId::Forms);
        let rows = section(&forms, "Формы").unwrap();
        assert_eq!(
            row(rows, "ФормаПодбора").unwrap().cells,
            vec!["ФормаПодбора", "Выбор товара", "Форма элемента"]
        );

        remove_form(&mut project, "Номенклатура", "ФормаПодбора").unwrap();
        let forms = tab_content(&project, "Номенклатура", ObjTabId::Forms);
        assert!(row(section(&forms, "Формы").unwrap(), "ФормаПодбора").is_none());

        // Registers have no modeled forms.
        project.dirty = false;
        let before = project.model.clone();
        assert!(add_form(
            &mut project,
            "ОстаткиТоваров",
            "Форма",
            "",
            FormKind::Item
        )
        .is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    // -- mutations: registers and tab fields ------------------------------

    #[test]
    fn register_dimensions_and_resources_mutations() {
        let mut project = demo_project();
        assert!(!project.is_dirty());

        add_dimension(
            &mut project,
            "ОстаткиТоваров",
            small_attribute("Склад", "Склад", TypeDef::String),
        )
        .unwrap();
        assert!(project.is_dirty());
        rename_dimension(&mut project, "ОстаткиТоваров", "Склад", "Место").unwrap();
        set_dimension_type(&mut project, "ОстаткиТоваров", "Место", TypeDef::Bool).unwrap();
        let data = tab_content(&project, "ОстаткиТоваров", ObjTabId::Data);
        let dims = section(&data, "Измерения").unwrap();
        assert_eq!(row(dims, "Место").unwrap().cells[2], "Булево");
        remove_dimension(&mut project, "ОстаткиТоваров", "Место").unwrap();

        add_resource(
            &mut project,
            "ОстаткиТоваров",
            small_attribute("Сумма", "Сумма", TypeDef::Number { precision: 15, scale: 2 }),
        )
        .unwrap();
        rename_resource(&mut project, "ОстаткиТоваров", "Сумма", "Стоимость").unwrap();
        set_resource_type(
            &mut project,
            "ОстаткиТоваров",
            "Стоимость",
            TypeDef::Number { precision: 10, scale: 2 },
        )
        .unwrap();
        let data = tab_content(&project, "ОстаткиТоваров", ObjTabId::Data);
        let resources = section(&data, "Ресурсы").unwrap();
        assert_eq!(row(resources, "Стоимость").unwrap().cells[2], "Число(10,2)");
        remove_resource(&mut project, "ОстаткиТоваров", "Стоимость").unwrap();

        project.dirty = false;
        let before = project.model.clone();
        assert!(add_dimension(&mut project, "Номенклатура", small_attribute("X", "", TypeDef::String)).is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn tab_fields_numbering_posting_and_register_flags() {
        let mut project = demo_project();
        assert!(!project.is_dirty());

        set_tab_field(&mut project, "Номенклатура", ObjTabId::Numbering, "code_length", "12")
            .unwrap();
        assert!(project.is_dirty());
        assert_eq!(project.model.catalog("Номенклатура").unwrap().code_length, 12);

        set_tab_field(&mut project, "Заказы", ObjTabId::Numbering, "number_length", "10").unwrap();
        set_tab_field(&mut project, "Заказы", ObjTabId::Numbering, "number_auto", "Нет").unwrap();
        set_tab_field(
            &mut project,
            "Заказы",
            ObjTabId::Numbering,
            "number_periodicity",
            "Год",
        )
        .unwrap();
        set_tab_field(&mut project, "Заказы", ObjTabId::Movements, "posting", "Запретить")
            .unwrap();
        let doc = project.model.document("Заказы").unwrap();
        assert_eq!(doc.number_length, 10);
        assert!(!doc.number_auto);
        assert_eq!(doc.number_periodicity, NumberPeriodicity::Year);
        assert!(!doc.posting);

        set_tab_field(&mut project, "ОстаткиТоваров", ObjTabId::Other, "register_kind", "Обороты")
            .unwrap();
        assert_eq!(
            project.model.accumulation_register("ОстаткиТоваров").unwrap().kind,
            AccKind::Turnovers
        );

        project.model.add_information_register("КурсыВалют", "Курсы валют", false).unwrap();
        set_tab_field(&mut project, "КурсыВалют", ObjTabId::Other, "periodic", "Да").unwrap();
        assert!(project.model.information_register("КурсыВалют").unwrap().periodic);

        // Invalid/unsupported values keep the model and dirty flag.
        project.dirty = false;
        let before = project.model.clone();
        assert!(set_tab_field(&mut project, "Номенклатура", ObjTabId::Numbering, "code_length", "abc").is_err());
        assert!(set_tab_field(&mut project, "Номенклатура", ObjTabId::Numbering, "code_length", "9999").is_err());
        assert!(set_tab_field(&mut project, "Заказы", ObjTabId::Numbering, "number_auto", "может быть").is_err());
        assert!(set_tab_field(&mut project, "Заказы", ObjTabId::Numbering, "number_periodicity", "век").is_err());
        assert!(set_tab_field(&mut project, "Заказы", ObjTabId::Data, "posting", "Да").is_err());
        assert!(set_tab_field(&mut project, "ОстаткиТоваров", ObjTabId::Other, "register_kind", "нечто").is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    // -- preserved objects: mutations and unsupported errors --------------

    #[test]
    fn preserved_object_synonym_and_data_mutations() {
        let mut project = project_with_preserved();
        assert!(!project.is_dirty());

        set_main_field(&mut project, "ВидыЦен", MainFieldId::Synonym, "Типы цен").unwrap();
        assert!(project.is_dirty());
        let decoded = project
            .model
            .preserved_object("ВидыЦен")
            .unwrap()
            .to_metadata()
            .unwrap();
        assert_eq!(decoded.synonym, "Типы цен");
        assert_eq!(main_fields(&project, "ВидыЦен")[1].value, "Типы цен");
        let round_trip =
            ConfigModel::load_from_str(&project.model.save_to_str()).unwrap();
        assert_eq!(
            round_trip
                .preserved_object("ВидыЦен")
                .unwrap()
                .to_metadata()
                .unwrap()
                .synonym,
            "Типы цен"
        );

        // Attributes.
        project.dirty = false;
        add_attribute(
            &mut project,
            "ВидыЦен",
            AttrDef::new("Наименование", "Наименование", TypeDef::String),
        )
        .unwrap();
        assert!(project.is_dirty());
        set_attribute_synonym(&mut project, "ВидыЦен", "Наименование", "Название").unwrap();
        set_attribute_type(&mut project, "ВидыЦен", "Наименование", TypeDef::Date).unwrap();
        set_attribute_required(&mut project, "ВидыЦен", "Наименование", true).unwrap();
        rename_attribute(&mut project, "ВидыЦен", "Наименование", "Название").unwrap();
        let data = tab_content(&project, "ВидыЦен", ObjTabId::Data);
        let attrs = section(&data, "Реквизиты").unwrap();
        assert_eq!(
            row(attrs, "Название").unwrap().cells,
            vec!["Название", "Название", "Дата", "Да"]
        );
        remove_attribute(&mut project, "ВидыЦен", "Название").unwrap();

        // Tabular section and column.
        add_tabular_section(&mut project, "ВидыЦен", TabularDef::new("Доп", "Доп")).unwrap();
        add_tabular_attribute(
            &mut project,
            "ВидыЦен",
            "Доп",
            small_attribute("Поле", "Поле", TypeDef::String),
        )
        .unwrap();
        rename_tabular_attribute(&mut project, "ВидыЦен", "Доп", "Поле", "Поле2").unwrap();
        set_tabular_attribute_type(&mut project, "ВидыЦен", "Доп", "Поле2", TypeDef::Bool).unwrap();
        set_tabular_attribute_synonym(&mut project, "ВидыЦен", "Доп", "Поле2", "Флаг").unwrap();
        set_tabular_attribute_required(&mut project, "ВидыЦен", "Доп", "Поле2", true).unwrap();
        rename_tabular_section(&mut project, "ВидыЦен", "Доп", "Доп2").unwrap();
        set_tabular_section_synonym(&mut project, "ВидыЦен", "Доп2", "Дополнительно").unwrap();
        let data = tab_content(&project, "ВидыЦен", ObjTabId::Data);
        let tabular = section(&data, "Табличные части").unwrap();
        assert_eq!(
            row(tabular, "Доп2").unwrap().cells,
            vec!["Доп2", "Дополнительно", "1"]
        );
        let cols = section(&data, "Реквизиты табличной части «Доп2»").unwrap();
        assert_eq!(
            row(cols, "Доп2.Поле2").unwrap().cells,
            vec!["Поле2", "Флаг", "Булево", "Да"]
        );
        remove_tabular_attribute(&mut project, "ВидыЦен", "Доп2", "Поле2").unwrap();
        remove_tabular_section(&mut project, "ВидыЦен", "Доп2").unwrap();

        // Forms: only item form without synonym is supported for preserved.
        project.dirty = false;
        let before = project.model.clone();
        let err = add_form(&mut project, "ВидыЦен", "ФормаЭлемента", "", FormKind::List).unwrap_err();
        assert!(err.contains("Форма элемента") || err.contains("вид формы"));
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
        let err = add_form(&mut project, "ВидыЦен", "ФормаЭлемента", "Синоним", FormKind::Item)
            .unwrap_err();
        assert!(err.contains("синоним"));
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());

        add_form(&mut project, "ВидыЦен", "ФормаЭлемента", "", FormKind::Item).unwrap();
        assert!(project.is_dirty());
        rename_form(&mut project, "ВидыЦен", "ФормаЭлемента", "ФормаЭл2").unwrap();
        let forms = tab_content(&project, "ВидыЦен", ObjTabId::Forms);
        let rows = section(&forms, "Формы").unwrap();
        assert_eq!(
            row(rows, "ФормаЭл2").unwrap().cells,
            vec!["ФормаЭл2", "", "Форма элемента"]
        );
        remove_form(&mut project, "ВидыЦен", "ФормаЭл2").unwrap();
    }

    #[test]
    fn preserved_unsupported_actions_return_russian_errors() {
        let mut project = project_with_preserved();
        project.dirty = false;
        let before = project.model.clone();

        let err = rename_object(&mut project, "ВидыЦен", "Другое").unwrap_err();
        assert!(err.contains("не поддерживается"), "{}", err);
        let err = set_main_field(&mut project, "ВидыЦен", MainFieldId::Name, "Другое").unwrap_err();
        assert!(err.contains("не поддерживается"), "{}", err);
        let err = set_main_field(&mut project, "ВидыЦен", MainFieldId::Comment, "X").unwrap_err();
        assert!(err.contains("не поддерживается"), "{}", err);
        let err = set_form_synonym(&mut project, "ВидыЦен", "ФормаСписка", "X").unwrap_err();
        assert!(err.contains("не поддерживается"), "{}", err);
        let err = set_form_kind(&mut project, "ВидыЦен", "ФормаСписка", FormKind::Item).unwrap_err();
        assert!(err.contains("не поддерживается"), "{}", err);
        let err = set_tab_field(&mut project, "ВидыЦен", ObjTabId::Data, "x", "y").unwrap_err();
        assert!(err.contains("недоступно") || err.contains("не поддерживается"), "{}", err);
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());

        // Actions list mirrors real support.
        let main_actions = supported_actions(&project, "ВидыЦен", ObjTabId::Main);
        assert!(main_actions.contains(&ObjAction::SetMainField));
        assert!(!main_actions.contains(&ObjAction::RenameObject));
    }

    #[test]
    fn unknown_objects_and_subkeys_are_rejected_cleanly() {
        let mut project = demo_project();
        assert!(main_fields(&project, "НетТакого").is_empty());
        assert!(tab_content(&project, "НетТакого", ObjTabId::Main).is_empty());
        assert!(attribute_rows(&project, "obj:Нет:attr:X").is_empty());
        assert!(set_main_field(&mut project, "Нет", MainFieldId::Synonym, "X").is_err());
        assert!(!project.is_dirty());
        assert!(set_tab_field(&mut project, "Номенклатура", ObjTabId::Numbering, "code_length", "1").is_ok());
        // Both unknown names and tree subkeys are refused before touching the model.
        project.dirty = false;
        let before = project.model.clone();
        assert!(rename_object(&mut project, "obj:Номенклатура:attr:Цена", "X").is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn actions_expose_supported_ui_buttons() {
        let project = demo_project();
        let cat_main = supported_actions(&project, "Номенклатура", ObjTabId::Main);
        assert!(cat_main.contains(&ObjAction::SetMainField));
        assert!(cat_main.contains(&ObjAction::RenameObject));

        let cat_data = supported_actions(&project, "Номенклатура", ObjTabId::Data);
        for action in [
            ObjAction::AddAttribute,
            ObjAction::RemoveAttribute,
            ObjAction::RenameAttribute,
            ObjAction::SetAttributeType,
            ObjAction::AddTabularSection,
            ObjAction::RemoveTabularSection,
            ObjAction::AddTabularAttribute,
        ] {
            assert!(cat_data.contains(&action), "missing {:?}", action);
        }
        let cat_forms = supported_actions(&project, "Номенклатура", ObjTabId::Forms);
        assert!(cat_forms.contains(&ObjAction::AddForm));
        assert!(cat_forms.contains(&ObjAction::RemoveForm));
        assert!(supported_actions(&project, "Номенклатура", ObjTabId::Commands).is_empty());
        assert!(supported_actions(&project, "ОстаткиТоваров", ObjTabId::Forms).is_empty());
        assert!(ObjAction::AddAttribute.label().contains("реквизит"));
    }

    // -- form editor draft / apply / validation -------------------------------

    #[test]
    fn form_draft_round_trips_project_file_and_apply() {
        use crate::designer::model::{FormCommandDef, FormElementDef};

        let mut project = demo_project();
        let forms = form_list(&project, "Номенклатура");
        assert_eq!(forms.len(), 2);
        assert!(forms.iter().any(|name| name == "ФормаЭлемента"));
        assert!(form_list(&project, "Заказы").contains(&"ФормаДокумента".to_string()));
        assert!(form_list(&project, "ОстаткиТоваров").is_empty());

        let mut draft = form_draft(&project, "Номенклатура", "ФормаЭлемента").unwrap();
        draft.name = "ФормаКарточки".into();
        draft.synonym = "Карточка номенклатуры".into();
        draft.kind = FormKind::List;
        draft.module = "&НаКлиенте\nПроцедура ПриОткрытии()\nКонецПроцедуры".into();
        let mut main_attr = FormAttrDef::new("Объект", "Объект");
        main_attr.ty_hint = Some("СправочникСсылка.Номенклатура".into());
        main_attr.main = true;
        draft.attributes.push(main_attr);
        let mut command = FormCommandDef::new("Записать", "Записать");
        command.action = Some("ЗаписатьОбработка".into());
        draft.commands.push(command);
        let mut element = FormElementDef::new("ПолеНаименование", "field");
        element.data_path = Some("Наименование".into());
        element.title = Some("Наименование".into());
        draft.elements.push(element);
        let mut empty_hint = FormElementDef::new("Группа", "group");
        empty_hint.data_path = Some("   ".into());
        draft.elements.push(empty_hint);

        let warnings =
            apply_form_draft(&mut project, "Номенклатура", "ФормаЭлемента", &draft).unwrap();
        assert!(warnings.is_empty(), "{:?}", warnings);
        assert!(project.is_dirty());
        let saved = form_draft(&project, "Номенклатура", "ФормаКарточки").unwrap();
        assert_eq!(saved.kind, FormKind::List);
        assert_eq!(saved.synonym, "Карточка номенклатуры");
        assert_eq!(saved.attributes.len(), 1);
        assert!(saved.attributes[0].main);
        assert_eq!(saved.commands.len(), 1);
        assert_eq!(saved.commands[0].action.as_deref(), Some("ЗаписатьОбработка"));
        assert_eq!(saved.elements.len(), 2);
        assert_eq!(saved.elements[0].data_path.as_deref(), Some("Наименование"));
        assert_eq!(saved.elements[1].data_path, None);
        assert!(form_draft(&project, "Номенклатура", "ФормаЭлемента").is_none());

        // The project text format keeps the form layout data.
        let dir = std::env::temp_dir().join(format!("remove1c-form-editor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("project.txt");
        project.save_as(&path).unwrap();
        let reopened = Project::open(&path).unwrap();
        let reopened_form = form_draft(&reopened, "Номенклатура", "ФормаКарточки").unwrap();
        assert_eq!(reopened_form, saved);
        let _ = std::fs::remove_dir_all(&dir);

        // Applying the unchanged draft is a no-op that does not dirty the project.
        project.dirty = false;
        let before = project.model.clone();
        let warnings =
            apply_form_draft(&mut project, "Номенклатура", "ФормаКарточки", &saved).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn form_draft_apply_is_atomic_on_errors() {
        use crate::designer::model::FormElementDef;

        let mut project = demo_project();
        project.dirty = false;
        let before = project.model.clone();
        let mut draft = form_draft(&project, "Номенклатура", "ФормаЭлемента").unwrap();

        // Empty form name.
        let original = draft.clone();
        draft.name = "   ".into();
        assert!(apply_form_draft(&mut project, "Номенклатура", "ФормаЭлемента", &draft).is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());

        // Duplicate form rename.
        draft = original.clone();
        draft.name = "ФормаСписка".into();
        assert!(apply_form_draft(&mut project, "Номенклатура", "ФормаЭлемента", &draft).is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());

        // Duplicate form attribute names after a valid rename/synonym change:
        // the whole edit rolls back.
        draft = original.clone();
        draft.name = "НоваяФорма".into();
        draft.synonym = "Новый синоним".into();
        draft.attributes = vec![
            FormAttrDef::new("А", "А"),
            FormAttrDef::new("А", "Б"),
        ];
        assert!(apply_form_draft(&mut project, "Номенклатура", "ФормаЭлемента", &draft).is_err());
        assert_eq!(project.model, before);
        assert!(!project.dirty);

        // Duplicate/empty element names and commands are rejected too.
        draft = original.clone();
        draft.elements = vec![
            FormElementDef::new("Э", "field"),
            FormElementDef::new("Э", "button"),
        ];
        assert!(apply_form_draft(&mut project, "Номенклатура", "ФормаЭлемента", &draft).is_err());
        draft = original.clone();
        draft.elements = vec![FormElementDef::new("  ", "field")];
        assert!(apply_form_draft(&mut project, "Номенклатура", "ФормаЭлемента", &draft).is_err());
        draft = original.clone();
        draft.commands = vec![
            crate::designer::model::FormCommandDef::new("К", "К"),
            crate::designer::model::FormCommandDef::new("К", "К2"),
        ];
        assert!(apply_form_draft(&mut project, "Номенклатура", "ФормаЭлемента", &draft).is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());

        // Preserved objects and missing forms are rejected without mutation.
        let mut project = project_with_preserved();
        project.dirty = false;
        let preserved = project.model.preserved_object("ВидыЦен").unwrap().name.clone();
        let before = project.model.clone();
        let mut preserved_draft = FormDef::new("ФормаСписка", "", FormKind::List);
        preserved_draft.module = "Процедура А()\nКонецПроцедуры".into();
        assert!(apply_form_draft(&mut project, &preserved, "ФормаСписка", &preserved_draft).is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
        assert!(apply_form_draft(&mut project, "Номенклатура", "НетТакой", &original).is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn form_draft_validation_reports_module_and_data_path_issues() {
        use crate::designer::model::FormElementDef;

        let mut project = demo_project();
        let before = project.model.clone();
        let mut draft = form_draft(&project, "Номенклатура", "ФормаЭлемента").unwrap();
        assert!(check_form_draft(&project, "Номенклатура", "ФормаЭлемента", &draft).is_empty());

        draft.module = "Процедура Тест()\n\t? = ;\nКонецПроцедуры".into();
        let mut element = FormElementDef::new("ПолеСсылка", "field");
        element.data_path = Some("НесуществующийРеквизит".into());
        draft.elements.push(element);
        let issues = check_form_draft(&project, "Номенклатура", "ФормаЭлемента", &draft);
        assert!(
            issues.iter().any(|issue| issue.contains("Ошибка")),
            "{:?}",
            issues
        );
        assert!(
            issues.iter().any(|issue| {
                issue.contains("Предупреждение") && issue.contains("НесуществующийРеквизит")
            }),
            "{:?}",
            issues
        );
        // Validation never mutates the project.
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());

        // Invalid draft names are reported as model errors.
        let mut duplicate = draft.clone();
        duplicate.module.clear();
        duplicate.elements.clear();
        duplicate.attributes.push(FormAttrDef::new("Объект", "А"));
        duplicate.attributes.push(FormAttrDef::new("Объект", "Б"));
        let issues = check_form_draft(&project, "Номенклатура", "ФормаЭлемента", &duplicate);
        assert_eq!(issues.len(), 1, "{:?}", issues);
        assert!(issues[0].contains("уже занято"), "{:?}", issues);
    }
}
