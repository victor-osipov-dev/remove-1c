//! Interpreter for the 1C built-in language (third slice).
//!
//! Supported: module variables, procedures/functions (recursion included),
//! assignments, arithmetic/string/comparison/logical expressions, `Если`,
//! `Пока`, `Для`, `Для Каждого`, `Попытка`/`Исключение`, `ВызватьИсключение`,
//! `Новый Массив`/`Новый Структура`/`Новый Соответствие`/`Новый Запрос`,
//! string/array/structure/map/query methods and core builtins (`Сообщить`,
//! `Строка`, `Число`, `Дата`, `ЗначениеЗаполнено`, string/date functions,
//! `Окр`, `Формат`, ...). Query objects execute against an optional read-only
//! `Db` context passed via [`Interp::run_with_db`]. Server form events and
//! command procedures run through [`Interp::run_form_event`] (read-only),
//! [`Interp::run_form_event_mut`] and [`Interp::run_form_procedure`].
//! Identifiers and builtins are matched case-insensitively (1C rule).

use super::ast::*;
use super::debug::{Debugger, DebugTrace, TraceEntry};
use crate::core::locks::{LockError, LockKey, LockManager, LockMode};
use crate::core::{CatalogItem, Db, DocumentObject, Ref, Value};
use crate::meta::mxl::{self, MxlParams};
use crate::meta::{CommonModule, MetadataObject, ObjectKind, TypeDef};
use crate::query::QueryResult as EngineQueryResult;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::rc::Rc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LangError {
    Parse(String),
    Runtime(String),
}

impl fmt::Display for LangError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LangError::Parse(s) => write!(f, "parse error: {}", s),
            LangError::Runtime(s) => write!(f, "runtime error: {}", s),
        }
    }
}

impl std::error::Error for LangError {}

#[derive(Debug, Clone, Default)]
pub struct RunResult {
    pub output: Vec<String>,
    pub globals: BTreeMap<String, Value>,
    /// User messages accumulated via `Сообщить` and
    /// `СообщениеПользователю.СообщитьПользователю()` (modeled
    /// `ПолучитьСообщенияПользователю` representation).
    pub messages: Vec<Value>,
}

/// Document object module event executed by the core write/posting pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentEvent {
    /// `ПередЗаписью(Отказ)` / `BeforeWrite(Cancel)`: before the object is
    /// persisted; may cancel the write.
    BeforeWrite,
    /// `ПриЗаписи()` / `OnWrite()`: after the object is persisted; in 1C 8.3
    /// it has no `Отказ` parameter and cannot cancel the write.
    OnWrite,
    /// `ОбработкаПроведения(Отказ)` / `Posting(Cancel)`: during posting before
    /// the document is marked posted; may cancel posting.
    Posting,
}

impl DocumentEvent {
    /// Russian 1C handler name (used in error messages).
    pub fn handler_name(self) -> &'static str {
        match self {
            DocumentEvent::BeforeWrite => "ПередЗаписью",
            DocumentEvent::OnWrite => "ПриЗаписи",
            DocumentEvent::Posting => "ОбработкаПроведения",
        }
    }

    /// 1C 8.3 passes `Отказ` only to `ПередЗаписью` and `ОбработкаПроведения`.
    pub fn passes_cancel(self) -> bool {
        !matches!(self, DocumentEvent::OnWrite)
    }

    /// Accepted Russian and English handler names (matched case-insensitively).
    fn aliases(self) -> &'static [&'static str] {
        match self {
            DocumentEvent::BeforeWrite => &["ПередЗаписью", "BeforeWrite"],
            DocumentEvent::OnWrite => &["ПриЗаписи", "OnWrite"],
            DocumentEvent::Posting => &["ОбработкаПроведения", "Posting"],
        }
    }
}

/// Result of one document object module event.
#[derive(Debug, Clone)]
pub struct DocumentEventOutcome {
    /// The object as the handler left it; the caller applies the changes.
    pub document: DocumentObject,
    /// `Отказ` was set to a truthy value (always false for `ПриЗаписи`).
    pub cancel: bool,
}

/// Standard server-side form events executed by the logical form runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormEvent {
    /// `ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)`.
    CreateAtServer,
    /// `ПриЧтенииНаСервере(ТекущийОбъект)`.
    ReadAtServer,
    /// `ПередЗаписьюНаСервере(Отказ, ТекущийОбъект)`.
    BeforeWriteAtServer,
    /// `ПриЗаписиНаСервере(Отказ, ТекущийОбъект)`.
    OnWriteAtServer,
    /// `ПослеЗаписиНаСервере(ТекущийОбъект, ПараметрыЗаписи)`.
    AfterWriteAtServer,
    /// `ПриОткрытии(Отказ)`.
    OnOpen,
}

impl FormEvent {
    /// All standard server form events in 1C execution order.
    pub const ALL: [FormEvent; 6] = [
        FormEvent::CreateAtServer,
        FormEvent::ReadAtServer,
        FormEvent::BeforeWriteAtServer,
        FormEvent::OnWriteAtServer,
        FormEvent::AfterWriteAtServer,
        FormEvent::OnOpen,
    ];

    /// Canonical Russian 1C handler name (used as the form model event key).
    pub fn handler_name(self) -> &'static str {
        match self {
            FormEvent::CreateAtServer => "ПриСозданииНаСервере",
            FormEvent::ReadAtServer => "ПриЧтенииНаСервере",
            FormEvent::BeforeWriteAtServer => "ПередЗаписьюНаСервере",
            FormEvent::OnWriteAtServer => "ПриЗаписиНаСервере",
            FormEvent::AfterWriteAtServer => "ПослеЗаписиНаСервере",
            FormEvent::OnOpen => "ПриОткрытии",
        }
    }

    /// Russian and English names accepted when looking up the handler.
    pub fn aliases(self) -> &'static [&'static str] {
        match self {
            FormEvent::CreateAtServer => &["ПриСозданииНаСервере", "OnCreateAtServer"],
            FormEvent::ReadAtServer => &["ПриЧтенииНаСервере", "OnReadAtServer"],
            FormEvent::BeforeWriteAtServer => &["ПередЗаписьюНаСервере", "BeforeWriteAtServer"],
            FormEvent::OnWriteAtServer => &["ПриЗаписиНаСервере", "OnWriteAtServer"],
            FormEvent::AfterWriteAtServer => {
                &["ПослеЗаписиНаСервере", "AfterWriteAtServer"]
            }
            FormEvent::OnOpen => &["ПриОткрытии", "OnOpen"],
        }
    }

    /// Events whose handler has an `Отказ` parameter that can cancel the
    /// operation (`ПриЗаписиНаСервере` also accepts `Отказ` in 1C forms).
    pub fn passes_cancel(self) -> bool {
        matches!(
            self,
            FormEvent::CreateAtServer
                | FormEvent::BeforeWriteAtServer
                | FormEvent::OnWriteAtServer
                | FormEvent::OnOpen
        )
    }
}

/// State passed into a form module procedure: the owner object (catalog item
/// or document) and the form attributes/variables visible in the module.
#[derive(Debug, Clone)]
pub struct FormEventInput {
    pub object_kind: ObjectKind,
    pub object_name: String,
    /// Document state (documents only).
    pub document: Option<DocumentObject>,
    /// Catalog item state (catalogs only).
    pub catalog: Option<CatalogItem>,
    /// Form attributes and special variables keyed by lowercase 1C name.
    pub variables: BTreeMap<String, Value>,
}

/// State returned by a form module procedure after the handler ran.
#[derive(Debug, Clone)]
pub struct FormEventOutcome {
    pub document: Option<DocumentObject>,
    pub catalog: Option<CatalogItem>,
    pub variables: BTreeMap<String, Value>,
    /// `Отказ` was set to a truthy value by a cancelling event handler.
    pub cancel: bool,
}

/// One form element supplied to [`FormContext`] (`Элементы.<name>`).
#[derive(Debug, Clone, Default)]
pub struct FormElementContext {
    pub name: String,
    pub title: String,
    /// Element type name (`ПолеВвода`, `Таблица`, `Кнопка`, ...), modeled as
    /// `ЭлементФормы` when empty.
    pub kind: String,
    pub data_path: String,
    pub visible: bool,
    pub enabled: bool,
    pub read_only: bool,
}

impl FormElementContext {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            visible: true,
            enabled: true,
            ..Default::default()
        }
    }
}

/// One form command supplied to [`FormContext`] (`Команды.<name>`).
#[derive(Debug, Clone, Default)]
pub struct FormCommandContext {
    pub name: String,
    pub title: String,
    pub action: String,
    pub visible: bool,
    pub enabled: bool,
}

impl FormCommandContext {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            visible: true,
            enabled: true,
            ..Default::default()
        }
    }
}

/// Context of an open managed form passed to the interpreter by
/// [`super::run_module_with_db_mut_with_form`] (or [`Interp::apply_form_context`]).
///
/// The interpreter exposes the context through the standard managed-form
/// globals: `ИмяФормы`, `ЭтаФорма` (`Имя`, `Заголовок`, `Объект`, `Параметры`,
/// `Элементы`, `Команды`, `Реквизиты`), `Элементы`, `Команды`, `Реквизиты`,
/// `Параметры`, `ЭтотОбъект`/`ОбработкаОбъект`/`ОтчетОбъект`. Form attributes
/// are also predeclared as module-level variables so both
/// `ВладелецФормы = ...` and `Реквизиты.ВладелецФормы.Значение = ...` work.
#[derive(Debug, Clone, Default)]
pub struct FormContext {
    /// Form name (`ИмяФормы`), e.g. `ФормаОтчета`.
    pub name: String,
    /// Form title (`ЭтаФорма.Заголовок`).
    pub title: String,
    /// Form owner object (`ЭтаФорма.Объект` / `ПолучитьОбъект()`).
    pub object: Value,
    /// Metadata object name (used by `ПолучитьМакет` and the object module).
    pub object_name: String,
    /// Metadata object kind (reports/data processors get the modeled object
    /// module; catalogs/documents may bind concrete object handles).
    pub object_kind: Option<ObjectKind>,
    /// Source of the object module (`Модуль объекта` of a report/data
    /// processor). Exported routines become callable from the form module and
    /// as methods of `ЭтотОбъект`/`ОбработкаОбъект`/`ОтчетОбъект`.
    pub object_module: String,
    /// Form parameters (`Параметры.<name>`), original-case names.
    pub parameters: BTreeMap<String, Value>,
    /// Form attributes (predeclared variables), original-case names.
    pub attributes: BTreeMap<String, Value>,
    /// Declared form elements (`Элементы.<name>`).
    pub elements: Vec<FormElementContext>,
    /// Declared form commands (`Команды.<name>`).
    pub commands: Vec<FormCommandContext>,
    /// Properties/variables of the modeled owner object (`ЭтотОбъект`).
    pub object_properties: BTreeMap<String, Value>,
}

impl FormContext {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Default::default()
        }
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    pub fn with_object(mut self, object: Value) -> Self {
        self.object = object;
        self
    }

    pub fn with_object_name(mut self, object_name: impl Into<String>) -> Self {
        self.object_name = object_name.into();
        self
    }

    pub fn with_object_kind(mut self, kind: ObjectKind) -> Self {
        self.object_kind = Some(kind);
        self
    }

    pub fn with_object_module(mut self, source: impl Into<String>) -> Self {
        self.object_module = source.into();
        self
    }

    pub fn set_parameter(&mut self, name: impl Into<String>, value: Value) {
        self.parameters.insert(name.into(), value);
    }

    pub fn set_attribute(&mut self, name: impl Into<String>, value: Value) {
        self.attributes.insert(name.into(), value);
    }

    pub fn add_element(&mut self, element: FormElementContext) {
        self.elements.push(element);
    }

    pub fn add_command(&mut self, command: FormCommandContext) {
        self.commands.push(command);
    }
}

/// Result of running one form module source with a [`FormContext`]: the usual
/// interpreter result plus the form context after the run (title, parameters,
/// attributes and object properties written by the module).
#[derive(Debug, Clone)]
pub struct FormRunOutcome {
    pub result: RunResult,
    pub context: FormContext,
}

enum Flow {
    None,
    Return(Value),
    Break,
    Continue,
}

fn norm(name: &str) -> String {
    name.to_lowercase()
}

fn is_object_binding_name(name: &str) -> bool {
    matches!(
        norm(name).as_str(),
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

fn is_known_root_name(key: &str) -> bool {
    matches!(
        key,
        "справочники"
            | "catalogs"
            | "документы"
            | "documents"
            | "перечисления"
            | "enumerations"
            | "константы"
            | "constants"
            | "регистрысведений"
            | "informationregisters"
            | "регистрынакопления"
            | "accumulationregisters"
            | "метаданные"
            | "metadata"
            | "параметрысеанса"
            | "sessionparameters"
            | "символы"
            | "symbols"
            | "хранилищеобщихнастроек"
            | "commonstoragesettings"
            | "commonsettingsstorage"
            | "хранилищесистемныхнастроек"
            | "systemsettingsstorage"
            | "systemstoragesettings"
            | "параметрыприложения"
            | "applicationsettings"
            | "способкодированиястроки"
            | "stringencodingmethod"
            | "видсравнения"
            | "comparisontype"
            | "направлениепоиска"
            | "searchdirection"
            | "скоростьклиентскогосоединения"
            | "clientconnectionspeed"
            | "пользователиинформационнойбазы"
            | "infobaseusers"
            | "режимдиалогавыборафайла"
            | "filedialogmode"
            | "режимоткрытияокна"
            | "windowopeningmode"
            | "кодвозвратадиалога"
            | "dialogreturncode"
            | "режимдиалогавопрос"
            | "questiondialogmode"
            | "направлениесортировки"
            | "sortdirection"
            | "режимсортировки"
            | "sortmode"
            | "видлинии"
            | "linetype"
            | "видграницы"
            | "bordertype"
            | "отчеты"
            | "reports"
            | "обработки"
            | "dataprocessors"
            | "планысчетов"
            | "chartsofaccounts"
            | "планывидовхарактеристик"
            | "chartsofcharacteristictypes"
            | "планывидоврасчета"
            | "chartsofcalculationtypes"
            | "планыобмена"
            | "exchangeplans"
            | "регистрыбухгалтерии"
            | "accountingregisters"
            | "регистрырасчета"
            | "calculationregisters"
            | "журналыдокументов"
            | "documentjournals"
            | "бизнеспроцессы"
            | "businessprocesses"
            | "задачи"
            | "tasks"
            | "критерииотбора"
            | "filtercriteria"
            | "последовательности"
            | "sequences"
            | "внешниисточникиданных"
            | "externaldatasources"
            | "этотменеджер"
            | "thismanager"
            | "фабрикаxdto"
            | "фабрикахдто"
            | "xdtofactory"
            | "сериализаторxdto"
            | "сериализаторхдто"
            | "xdtoserializer"
            | "позициявпотоке"
            | "streamposition"
            | "кодировкатекста"
            | "textencoding"
            | "порядокбайтов"
            | "byteorder"
            | "типрезультатаdomxpath"
            | "domxpathresulttype"
            | "этаформа"
            | "thisform"
            | "имяформы"
            | "formname"
            | "элементы"
            | "элементыформы"
            | "formitems"
            | "команды"
            | "командыформы"
            | "formcommands"
            | "реквизиты"
            | "реквизитыформы"
            | "formattributes"
            | "параметры"
            | "parameters"
            | "библиотекакартинок"
            | "picturelibrary"
            | "обработкаобъект"
            | "dataprocessorobject"
            | "отчетобъект"
            | "reportobject"
            | "этотобъект"
            | "thisobject"
            | "регламентныезадания"
            | "scheduledjobs"
            | "цветастиля"
            | "stylecolors"
            | "webцвета"
            | "webcolors"
            | "клавиша"
            | "key"
            | "типкнопкикоманднойпанели"
            | "buttontypeofcommandbar"
            | "отображениекнопкикоманднойпанели"
            | "buttonrepresentationofcommandbar"
            | "режимзапускаклиентскогоприложения"
            | "clientapplicationrunmode"
            | "режимиспользованиямодальности"
            | "usemodality"
    )
}

/// Internal key used to tag modeled platform objects stored as structures.
/// The control character makes collisions with user keys impossible.
const MARKER_KEY: &str = "\u{1}1c_kind";
const NAME_KEY: &str = "\u{1}1c_name";
const ITEMS_KEY: &str = "\u{1}1c_items";
const MARKER_KEY_TYPES: &str = "\u{1}1c_types";
const PATH_KEY: &str = "\u{1}1c_path";
const ID_KEY: &str = "\u{1}1c_id";
const INDEX_KEY: &str = "\u{1}1c_index";
const ROW_KEY: &str = "\u{1}1c_row";
const ELEM_KEY: &str = "\u{1}1c_elem";
const PARENT_KEY: &str = "\u{1}1c_parent";
const DISPLAY_KEY: &str = "\u{1}1c_display";
const OBJ_KIND_KEY: &str = "\u{1}1c_object_collection";
const XDTO_VALUE_KEY: &str = "\u{1}1c_xdto_value";
const NODE_KEY: &str = "\u{1}1c_node";

fn marker_with_args(kind: &str, vals: &[Value]) -> Value {
    let mut s = BTreeMap::new();
    s.insert(MARKER_KEY.to_string(), Value::String(kind.to_string()));
    if !vals.is_empty() {
        s.insert("\u{1}1c_args".to_string(), Value::Array(vals.to_vec()));
    }
    Value::Structure(s)
}

fn marker_object(kind: &str) -> Value {
    let mut s = BTreeMap::new();
    s.insert(MARKER_KEY.to_string(), Value::String(kind.to_string()));
    Value::Structure(s)
}

fn named_marker(kind: &str, name: &str) -> Value {
    let mut s = BTreeMap::new();
    s.insert(MARKER_KEY.to_string(), Value::String(kind.to_string()));
    s.insert(NAME_KEY.to_string(), Value::String(name.to_string()));
    Value::Structure(s)
}

fn marker_kind(v: &Value) -> Option<&str> {
    match v {
        Value::Structure(s) => s.get(MARKER_KEY).and_then(|v| v.as_str()),
        _ => None,
    }
}

fn marker_name(v: &Value) -> &str {
    match v {
        Value::Structure(s) => s.get(NAME_KEY).and_then(|v| v.as_str()).unwrap_or(""),
        _ => "",
    }
}

fn is_marker(v: &Value, kind: &str) -> bool {
    marker_kind(v).map(|k| names_eq(k, kind)).unwrap_or(false)
}

/// Text presentation of values that behave like strings (currently
/// `ФорматированнаяСтрока`); `None` for ordinary values.
fn formatted_text_of(v: &Value) -> Option<String> {
    let Value::Structure(s) = v else {
        return None;
    };
    let kind = s.get(MARKER_KEY).and_then(|k| k.as_str())?;
    if !names_eq(kind, "ФорматированнаяСтрока") {
        return None;
    }
    if let Some(Value::Array(parts)) = s.get("Части") {
        let mut out = String::new();
        for part in parts {
            match part {
                Value::Structure(fields) => {
                    if let Some(Value::String(text)) = fields.get("Текст") {
                        out.push_str(text);
                    } else if let Some(text) = formatted_text_of(part) {
                        out.push_str(&text);
                    } else {
                        out.push_str(&part.to_1c_string());
                    }
                }
                other => out.push_str(&other.to_1c_string()),
            }
        }
        return Some(out);
    }
    s.get("Текст")
        .map(|v| v.to_1c_string())
        .or_else(|| Some(String::new()))
}

fn formatted_part_text(part: &Value) -> String {
    match part {
        Value::Structure(fields) => fields
            .get("Текст")
            .map(|v| v.to_1c_string())
            .or_else(|| formatted_text_of(part))
            .unwrap_or_default(),
        other => formatted_text_of(other).unwrap_or_else(|| other.to_1c_string()),
    }
}

/// Converts a value into a fragment structure of `ФорматированнаяСтрока`.
fn make_formatted_part(args: &[Value]) -> BTreeMap<String, Value> {
    let mut s = BTreeMap::new();
    let text = args
        .first()
        .map(|v| formatted_text_of(v).unwrap_or_else(|| v.to_1c_string()))
        .unwrap_or_default();
    s.insert("Текст".to_string(), Value::String(text));
    let field_names = ["Формат", "ЦветТекста", "ЦветФона", "Гиперссылка", "Ссылка"];
    for (i, name) in field_names.iter().enumerate() {
        if let Some(v) = args.get(i + 1) {
            if !matches!(v, Value::Undefined | Value::Null) {
                s.insert((*name).to_string(), v.clone());
            }
        }
    }
    if args.len() > 1 {
        s.insert("Аргументы".to_string(), Value::Array(args.to_vec()));
    }
    s
}

fn formatted_part_fields(v: &Value) -> BTreeMap<String, Value> {
    match v {
        Value::Structure(fields)
            if fields.contains_key("Текст")
                && !fields
                    .get(MARKER_KEY)
                    .and_then(|k| k.as_str())
                    .map(|k| names_eq(k, "ФорматированнаяСтрока"))
                    .unwrap_or(false) =>
        {
            fields.clone()
        }
        other => make_formatted_part(&[other.clone()]),
    }
}

fn formatted_string_parts(v: &Value) -> Option<Vec<Value>> {
    let Value::Structure(s) = v else {
        return None;
    };
    if !marker_kind(v)
        .map(|k| names_eq(k, "ФорматированнаяСтрока"))
        .unwrap_or(false)
    {
        return None;
    }
    match s.get("Части") {
        Some(Value::Array(parts)) => Some(parts.clone()),
        _ => Some(Vec::new()),
    }
}

fn build_formatted_string_marker(parts: Vec<Value>) -> Value {
    let normalized: Vec<Value> = parts
        .into_iter()
        .map(|p| Value::Structure(formatted_part_fields(&p)))
        .collect();
    let mut s = BTreeMap::new();
    s.insert(
        MARKER_KEY.to_string(),
        Value::String("ФорматированнаяСтрока".into()),
    );
    let mut text = String::new();
    for part in &normalized {
        text.push_str(&formatted_part_text(part));
    }
    s.insert("Части".to_string(), Value::Array(normalized));
    s.insert("Текст".to_string(), Value::String(text));
    Value::Structure(s)
}

fn recompute_formatted_string(s: &mut BTreeMap<String, Value>) {
    let mut text = String::new();
    if let Some(Value::Array(parts)) = s.get("Части") {
        for part in parts {
            text.push_str(&formatted_part_text(part));
        }
    }
    s.insert("Текст".to_string(), Value::String(text));
}

fn streaming_marker(kind: &str, id: usize) -> Value {
    let mut s = BTreeMap::new();
    s.insert(MARKER_KEY.to_string(), Value::String(kind.to_string()));
    s.insert(ID_KEY.to_string(), Value::Number(id as f64));
    Value::Structure(s)
}

fn streaming_id(v: &Value) -> Option<usize> {
    let Value::Structure(s) = v else {
        return None;
    };
    s.get(ID_KEY)
        .and_then(|v| v.as_number())
        .filter(|n| *n >= 0.0)
        .map(|n| n as usize)
}

/// Extracts display text from client dialog function arguments: a structure
/// with `Текст`/`Text` (e.g. `ОписаниеОповещения`), or the first non-empty
/// string argument.
/// Parses a common module merging the default (server) preprocessor context
/// with the managed thick-client context. Real configurations keep
/// client-only routines under `#Если Клиент Тогда` / `#Если ... И Клиент
/// Тогда` branches, while form modules executed headlessly use the default
/// parser context. Routines already present in the server branch keep
/// priority; client-only routines are added so calls from managed form
/// modules resolve.
fn parse_common_module_merged(source: &str) -> Result<super::ast::Module, String> {
    let mut module = super::parser::parse_module_with_context(
        source,
        &super::lexer::PreprocContext::default(),
    )?;
    let client_ctx = super::lexer::PreprocContext {
        server: false,
        thick_client: false,
        external_connection: false,
        client: true,
        thin_client: false,
        web_client: false,
    };
    if let Ok(client_module) = super::parser::parse_module_with_context(source, &client_ctx) {
        for f in client_module.functions {
            if !module
                .functions
                .iter()
                .any(|existing| names_eq(&existing.name, &f.name))
            {
                module.functions.push(f);
            }
        }
        for v in client_module.vars {
            if !module.vars.iter().any(|existing| names_eq(existing, &v)) {
                module.vars.push(v);
            }
        }
    }
    Ok(module)
}

fn ui_dialog_text(args: &[Value]) -> String {
    for a in args {
        if let Value::Structure(s) = a {
            if let Some((_, v)) = s
                .iter()
                .find(|(k, _)| names_eq(k, "Текст") || names_eq(k, "Text"))
            {
                let text = v.to_1c_string();
                if !text.trim().is_empty() {
                    return text;
                }
            }
        }
    }
    for a in args {
        if let Value::String(s) = a {
            if !s.trim().is_empty() {
                return s.clone();
            }
        }
    }
    String::new()
}

fn value_text_plain(v: &Value) -> String {
    if let Some(text) = formatted_text_of(v) {
        return text;
    }
    if let Some(text) = marker_display_text(v) {
        return text;
    }
    v.to_1c_string()
}

/// Text presentation for modeled platform objects that are not plain values:
/// UUIDs print their canonical string form, list elements print their
/// presentation (falling back to the value text).
fn marker_display_text(v: &Value) -> Option<String> {
    let Value::Structure(s) = v else {
        return None;
    };
    let kind = s.get(MARKER_KEY).and_then(|k| k.as_str())?;
    if names_eq(kind, "УникальныйИдентификатор") {
        return Some(
            s.get("Строка")
                .or_else(|| s.get("UUID"))
                .map(|v| v.to_1c_string())
                .unwrap_or_default(),
        );
    }
    if names_eq(kind, "ЭлементСпискаЗначений") {
        if let Some(text) = s.get(DISPLAY_KEY) {
            return Some(text.to_1c_string());
        }
    }
    None
}

fn uuid_text(v: &Value) -> Option<String> {
    if let Value::Structure(s) = v {
        if s.get(MARKER_KEY)
            .and_then(|k| k.as_str())
            .map(|k| names_eq(k, "УникальныйИдентификатор"))
            .unwrap_or(false)
        {
            return Some(
                s.get("Строка")
                    .or_else(|| s.get("UUID"))
                    .map(|v| v.to_1c_string())
                    .unwrap_or_default(),
            );
        }
    }
    None
}

/// Canonical lowercase hyphenated UUID from a string (accepts braces, spaces
/// and missing hyphens); `None` for anything that is not 32 hex digits.
fn normalize_uuid_text(raw: &str) -> Option<String> {
    let mut hex = String::new();
    for ch in raw.chars() {
        if ch == '-' || ch == '{' || ch == '}' || ch.is_whitespace() {
            continue;
        }
        if !ch.is_ascii_hexdigit() {
            return None;
        }
        hex.push(ch.to_ascii_lowercase());
    }
    if hex.len() != 32 {
        return None;
    }
    Some(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

fn make_uuid_marker(uuid: &str) -> Value {
    let mut s = BTreeMap::new();
    s.insert(
        MARKER_KEY.to_string(),
        Value::String("УникальныйИдентификатор".into()),
    );
    s.insert("Строка".to_string(), Value::String(uuid.to_string()));
    Value::Structure(s)
}

fn attr_value_text(v: &Value) -> String {
    match v {
        Value::Undefined | Value::Null => String::new(),
        Value::String(_) => value_text_plain(v),
        Value::Date(_) | Value::Bool(_) | Value::Number(_) => xml_string(v),
        other => value_text_plain(other),
    }
}

fn binary_data_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Structure(s) => {
            let kind = s.get(MARKER_KEY).and_then(|v| v.as_str()).unwrap_or("");
            if let Some(Value::Array(items)) = s.get("Байты") {
                return Some(String::from_utf8_lossy(&bytes_from_array(items)).into_owned());
            }
            if names_eq(kind, "Файл") {
                let path = s
                    .get(PATH_KEY)
                    .map(|v| v.to_1c_string())
                    .unwrap_or_default();
                return std::fs::read_to_string(path).ok();
            }
            if names_eq(kind, "ХранилищеЗначения") {
                return s.get("Значение").and_then(binary_data_text);
            }
            for key in ["Данные", "Текст", "Значение", "Содержимое"] {
                if let Some(inner) = s.get(key) {
                    if let Some(text) = binary_data_text(inner) {
                        return Some(text);
                    }
                }
            }
            None
        }
        Value::Array(items) => {
            let mut bytes = Vec::new();
            for item in items {
                match item {
                    Value::Number(n) => bytes.push(*n as u8),
                    Value::String(s) => bytes.extend_from_slice(s.as_bytes()),
                    _ => {}
                }
            }
            Some(String::from_utf8_lossy(&bytes).into_owned())
        }
        _ => None,
    }
}

/// Canonical spelling for well-known platform type names; unknown names are
/// returned trimmed as-is so user types like `СправочникСсылка.X` keep their
/// original casing.
fn canonical_type_name(raw: &str) -> String {
    let t = raw.trim();
    let key = t.to_lowercase();
    match key.as_str() {
        "число" | "number" => "Число".into(),
        "строка" | "string" => "Строка".into(),
        "дата" | "date" => "Дата".into(),
        "булево" | "boolean" => "Булево".into(),
        "неопределено" | "undefined" => "Неопределено".into(),
        "null" => "Null".into(),
        "массив" | "array" => "Массив".into(),
        "структура" | "structure" => "Структура".into(),
        "соответствие" | "map" => "Соответствие".into(),
        "таблицазначений" | "valuetable" => "ТаблицаЗначений".into(),
        "строкатаблицызначений" => "СтрокаТаблицыЗначений".into(),
        "колонкитаблицызначений" => "КолонкиТаблицыЗначений".into(),
        "списокзначений" | "valuelist" => "СписокЗначений".into(),
        "элементсписказначений" | "valuelistelement" => "ЭлементСпискаЗначений".into(),
        "деревозначений" | "valuetree" => "ДеревоЗначений".into(),
        "строкадеревазначений" | "valuetreerow" => "СтрокаДереваЗначений".into(),
        "строкидеревазначений" | "valuetreerows" => "СтрокиДереваЗначений".into(),
        "колонкидеревазначений" | "valuetreecolumns" => "КолонкиДереваЗначений".into(),
        "фиксированнаяструктура" | "fixedstructure" => "ФиксированнаяСтруктура".into(),
        "фиксированныймассив" | "fixedarray" => "ФиксированныйМассив".into(),
        "фиксированноесоответствие" | "fixedmap" => "ФиксированноеСоответствие".into(),
        "менеджервременныхтаблиц" | "temptablesmanager" => {
            "МенеджерВременныхТаблиц".into()
        }
        "чтениетекста" | "textreader" => "ЧтениеТекста".into(),
        "записьтекста" | "textwriter" => "ЗаписьТекста".into(),
        "потоквпамяти" | "memorystream" => "ПотокВПамяти".into(),
        "буфердвоичныхданных" | "binarybuffer" | "binarydatabuffer" => {
            "БуферДвоичныхДанных".into()
        }
        "чтениеданных" | "datareader" => "ЧтениеДанных".into(),
        "записьданных" | "datawriter" => "ЗаписьДанных".into(),
        "результатчтенияданных" | "datareadresult" => "РезультатЧтенияДанных".into(),
        "построительdom" | "dombuilder" => "ПостроительDOM".into(),
        "записьdom" | "domwriter" => "ЗаписьDOM".into(),
        "чтениеhtml" | "htmlreader" => "ЧтениеHTML".into(),
        "записьhtml" | "htmlwriter" => "ЗаписьHTML".into(),
        "документdom" | "domdocument" => "ДокументDOM".into(),
        "элементdom" | "domelement" => "ЭлементDOM".into(),
        "атрибутdom" | "domattribute" => "АтрибутDOM".into(),
        "текстdom" | "domtext" => "ТекстDOM".into(),
        "комментарийdom" | "domcomment" => "КомментарийDOM".into(),
        "узелdom" | "domnode" => "УзелDOM".into(),
        "списокузловdom" | "domnodelist" => "СписокУзловDOM".into(),
        "коллекцияатрибутовdom" | "domattributecollection" => "КоллекцияАтрибутовDOM".into(),
        "полекомпоновкиданных" | "datacompositionfield" => "ПолеКомпоновкиДанных".into(),
        "параметркомпоновкиданных" | "datacompositionparameter" => {
            "ПараметрКомпоновкиДанных".into()
        }
        "параметрвыбора" | "choiceparameter" => "ПараметрВыбора".into(),
        "результатdomxpath" | "domxpathresult" => "РезультатDOMXPath".into(),
        "разыменовательпространствименdom" => "РазыменовательПространствИменDOM".into(),
        "параметрычтенияxml" => "ПараметрыЧтенияXML".into(),
        "параметрызаписиxml" => "ПараметрыЗаписиXML".into(),
        "запрос" | "query" => "Запрос".into(),
        "результатзапроса" | "queryresult" => "РезультатЗапроса".into(),
        "выборкаизрезультатазапроса" => "ВыборкаИзРезультатаЗапроса".into(),
        "описаниетипов" | "typedescription" => "ОписаниеТипов".into(),
        "тип" | "type" => "Тип".into(),
        "табличнаячасть" => "ТабличнаяЧасть".into(),
        "строкатабличнойчасти" => "СтрокаТабличнойЧасти".into(),
        "описаниеоповещения" => "ОписаниеОповещения".into(),
        "уникальныйидентификатор" | "uuid" => "УникальныйИдентификатор".into(),
        "файл" | "file" => "Файл".into(),
        "блокировкаданных" | "datablock" => "БлокировкаДанных".into(),
        "элементблокировкиданных" => "ЭлементБлокировкиДанных".into(),
        "форма" | "form" => "Форма".into(),
        "макет" | "layout" => "Макет".into(),
        "типданныхxml" | "xmldatatype" => "ТипДанныхXML".into(),
        "записьjson" | "jsonwriter" => "ЗаписьJSON".into(),
        "чтениеjson" | "jsonreader" => "ЧтениеJSON".into(),
        "записьxml" | "xmlwriter" => "ЗаписьXML".into(),
        "чтениеxml" | "xmlreader" => "ЧтениеXML".into(),
        "форматированнаястрока" | "formattedstring" => "ФорматированнаяСтрока".into(),
        "конструкторформатнойстроки" => "КонструкторФорматнойСтроки".into(),
        "генераторслучайныхчисел" => "ГенераторСлучайныхЧисел".into(),
        "хранилищезначения" | "valuestorage" => "ХранилищеЗначения".into(),
        "двоичныеданные" | "binarydata" => "ДвоичныеДанные".into(),
        "сеансинформационнойбазы" => "СеансИнформационнойБазы".into(),
        "сообщениепользователю" | "usermessage" => "СообщениеПользователю".into(),
        "пользовательинформационнойбазы" => "ПользовательИнформационнойБазы".into(),
        "пользователиинформационнойбазы" => "ПользователиИнформационнойБазы".into(),
        "параметрыприложения" => "ПараметрыПриложения".into(),
        _ => t.to_string(),
    }
}

fn new_uuid_like(counter: u64) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let a = nanos.wrapping_mul(6364136223846793005).wrapping_add(counter);
    let b = a.rotate_left(17) ^ 0x9e3779b97f4a7c15;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        (a >> 32) as u32,
        ((a >> 16) & 0xffff) as u16,
        (a & 0x0fff) as u16 | 0x4000,
        (((b >> 48) & 0x3fff) as u16) | 0x8000,
        b & 0xffff_ffff_ffff
    )
}

#[derive(Debug, Clone, Default)]
struct QueryObject {
    text: String,
    params: BTreeMap<String, Value>,
    /// Optional `МенеджерВременныхТаблиц` handle id.
    temp_manager: Option<usize>,
}

/// Modeled `МенеджерВременныхТаблиц`: replayable history of the statements
/// that create/destroy temporary tables in this manager.
#[derive(Debug, Clone, Default)]
struct TempTableManagerState {
    history: Vec<String>,
}

/// Element of a modeled `СписокЗначений` with a stable id.
#[derive(Debug, Clone)]
struct ValueListElement {
    id: usize,
    value: Value,
    presentation: Option<String>,
    marked: bool,
    picture: Value,
    identifier: String,
}

/// Modeled `СписокЗначений` state.
#[derive(Debug, Clone, Default)]
struct ValueListState {
    items: Vec<ValueListElement>,
    next_id: usize,
}

/// Row of a modeled `ДеревоЗначений`. Rows form a tree via indices into the
/// owning tree's `rows` vector; deletion marks the whole subtree dead.
#[derive(Debug, Clone)]
struct TreeRowState {
    parent: Option<usize>,
    children: Vec<usize>,
    values: BTreeMap<String, Value>,
    alive: bool,
}

/// Modeled `ДеревоЗначений`: columns of the whole tree, rows and top-level
/// row indices.
#[derive(Debug, Clone, Default)]
struct ValueTreeState {
    columns: Vec<String>,
    rows: Vec<TreeRowState>,
    top: Vec<usize>,
}

/// Modeled `ЧтениеТекста`: source text, current character position and open
/// flag.
#[derive(Debug, Clone, Default)]
struct TextReaderState {
    text: String,
    pos: usize,
    open: bool,
}

/// Modeled `ЗаписьТекста`: buffered output, optional target file, line
/// separator and open flag.
#[derive(Debug, Clone, Default)]
struct TextWriterState {
    buffer: String,
    file_path: Option<String>,
    append: bool,
    line_sep: String,
    open: bool,
    /// Target `ПотокВПамяти` id when the writer wraps a memory stream.
    target_stream: Option<usize>,
}

#[derive(Debug, Clone)]
struct QuerySelectionState {
    result_id: usize,
    /// Current row index; `-1` means before the first row.
    pos: isize,
}

#[derive(Debug, Clone)]
struct CatalogObjectState {
    meta: MetadataObject,
    code: String,
    description: String,
    marked: bool,
    attrs: BTreeMap<String, Value>,
    extra: BTreeMap<String, Value>,
    written: bool,
}

#[derive(Debug, Clone)]
struct DocumentObjectState {
    meta: MetadataObject,
    number: String,
    date: String,
    posted: bool,
    marked: bool,
    attrs: BTreeMap<String, Value>,
    extra: BTreeMap<String, Value>,
    /// section canonical name -> rows (each row is column canonical name -> value)
    sections: BTreeMap<String, Vec<BTreeMap<String, Value>>>,
    written: bool,
}

#[derive(Debug, Clone)]
struct TabularSectionState {
    doc_id: usize,
    section: String,
}

#[derive(Debug, Clone)]
struct TabularRowState {
    doc_id: usize,
    section: String,
    row: usize,
}

/// `ТаблицаЗначений`: ordered columns and rows; every row has a value for
/// every column (Undefined by default).
#[derive(Debug, Clone, Default)]
struct ValueTableState {
    columns: Vec<String>,
    rows: Vec<BTreeMap<String, Value>>,
}

/// Row handle of a value table; indexes into the owning table's row list, so
/// deleting rows invalidates handles to shifted rows (modeled).
#[derive(Debug, Clone)]
struct ValueTableRowState {
    table_id: usize,
    row: usize,
}

/// Element of a modeled `БлокировкаДанных` object.
#[derive(Debug, Clone)]
struct DataBlockElement {
    /// Full metadata object name as passed to `Добавить` (e.g.
    /// `Справочник.Номенклатура`).
    source: String,
    /// Metadata object name (last component of `source`).
    object: String,
    /// Dimension name -> value map filled by `УстановитьЗначение`.
    values: BTreeMap<String, Value>,
    mode: LockMode,
}

/// Modeled `БлокировкаДанных` object: its elements and the keys it acquired.
#[derive(Debug, Clone, Default)]
struct DataBlockState {
    elements: Vec<DataBlockElement>,
    acquired: Vec<LockKey>,
}

/// Modeled `ЧтениеJSON`: source text (file/string/stream) for the reader.
#[derive(Debug, Clone, Default)]
struct JsonReaderState {
    text: String,
    open: bool,
}

/// Frame of a low-level `ЗаписьJSON` object stream (`{` or `[`).
#[derive(Debug, Clone)]
struct JsonWriterFrame {
    is_object: bool,
    first: bool,
}

/// Modeled `ЗаписьJSON`: output buffer or target file and open containers.
#[derive(Debug, Clone, Default)]
struct JsonWriterState {
    buffer: String,
    file_path: Option<String>,
    open: bool,
    frames: Vec<JsonWriterFrame>,
    pending_name: Option<String>,
}

/// XML node returned by the modeled `ЧтениеXML` event stream.
#[derive(Debug, Clone)]
struct XmlEvent {
    kind: &'static str,
    name: String,
    value: String,
    attrs: Vec<(String, String)>,
}

/// Modeled `ЧтениеXML`: parsed event list and current cursor (`-1` before
/// the first node).
#[derive(Debug, Clone, Default)]
struct XmlReaderState {
    source_text: String,
    events: Vec<XmlEvent>,
    current: isize,
    open: bool,
}

/// Modeled `ЗаписьXML`: output buffer or target file and open elements.
#[derive(Debug, Clone, Default)]
struct XmlWriterState {
    buffer: String,
    file_path: Option<String>,
    open: bool,
    stack: Vec<String>,
    tag_open: bool,
}

/// Modeled `ПотокВПамяти`: raw bytes, current position and open flag.
#[derive(Debug, Clone, Default)]
struct MemoryStreamState {
    data: Vec<u8>,
    pos: usize,
    open: bool,
}

/// Modeled `БуферДвоичныхДанных`: fixed byte buffer and byte order.
#[derive(Debug, Clone, Default)]
struct BinaryBufferState {
    data: Vec<u8>,
    /// `ПорядокБайтов.BigEndian`; little-endian by default (1C default).
    big_endian: bool,
}

/// Result of a modeled `ДокументDOM.ВычислитьВыражениеXPath` call.
#[derive(Debug, Clone, Default)]
struct XPathResultState {
    /// Selected nodes as `(document id, node id)`.
    nodes: Vec<(usize, usize)>,
    pos: usize,
    /// Value returned for `ТипРезультатаDOMXPath.Строка`.
    string_value: String,
}

/// Modeled `ЧтениеДанных`: source bytes, cursor, encoding and byte order.
#[derive(Debug, Clone, Default)]
struct DataReaderState {
    data: Vec<u8>,
    pos: usize,
    /// Canonical encoding key (`utf-8`, `utf-16le`, `windows-1251`, ...).
    encoding: String,
    big_endian: bool,
    open: bool,
    line_sep: String,
    /// Original stream marker for `ИсходныйПоток()`.
    source_stream: Option<Value>,
}

/// Modeled `ЗаписьДанных`: target memory stream (or internal buffer).
#[derive(Debug, Clone, Default)]
struct DataWriterState {
    target_stream: Option<usize>,
    /// Bytes written when no target stream was supplied.
    buffer: Vec<u8>,
    encoding: String,
    big_endian: bool,
    open: bool,
}

/// Result of `ЧтениеДанных.Прочитать()` / `ПрочитатьДо()`.
#[derive(Debug, Clone, Default)]
struct DataReadResultState {
    data: Vec<u8>,
    marker_found: bool,
}

/// DOM node kind for the minimal DOM implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DomNodeKind {
    Document,
    Element,
    Attribute,
    Text,
    Comment,
    CData,
    ProcessingInstruction,
}

impl DomNodeKind {
    fn type_name(self) -> &'static str {
        match self {
            DomNodeKind::Document => "ДокументDOM",
            DomNodeKind::Element => "ЭлементDOM",
            DomNodeKind::Attribute => "АтрибутDOM",
            DomNodeKind::Text | DomNodeKind::CData => "ТекстDOM",
            DomNodeKind::Comment => "КомментарийDOM",
            DomNodeKind::ProcessingInstruction => "ИнструкцияОбработкиDOM",
        }
    }

    fn node_type_enum(self) -> &'static str {
        match self {
            DomNodeKind::Document => "Документ",
            DomNodeKind::Element => "Элемент",
            DomNodeKind::Attribute => "Атрибут",
            DomNodeKind::Text => "Текст",
            DomNodeKind::Comment => "Комментарий",
            DomNodeKind::CData => "СекцияCDATA",
            DomNodeKind::ProcessingInstruction => "ИнструкцияОбработки",
        }
    }

    fn node_name(self) -> &'static str {
        match self {
            DomNodeKind::Document => "#document",
            DomNodeKind::Element => "",
            DomNodeKind::Attribute => "",
            DomNodeKind::Text => "#text",
            DomNodeKind::Comment => "#comment",
            DomNodeKind::CData => "#cdata-section",
            DomNodeKind::ProcessingInstruction => "",
        }
    }
}

#[derive(Debug, Clone)]
struct DomNode {
    kind: DomNodeKind,
    /// Element/attribute/PI qualified name.
    name: String,
    /// Attribute value / text / comment / CDATA / PI data.
    value: String,
    /// Attribute node indices (elements only).
    attrs: Vec<usize>,
    /// Child node indices.
    children: Vec<usize>,
    parent: Option<usize>,
}

/// Modeled DOM document (minimal XML/HTML DOM tree).
#[derive(Debug, Clone, Default)]
struct DomDocumentState {
    nodes: Vec<DomNode>,
    html: bool,
}

impl DomDocumentState {
    fn new(html: bool) -> Self {
        DomDocumentState {
            nodes: vec![DomNode {
                kind: DomNodeKind::Document,
                name: String::new(),
                value: String::new(),
                attrs: Vec::new(),
                children: Vec::new(),
                parent: None,
            }],
            html,
        }
    }

    fn add_node(&mut self, parent: usize, kind: DomNodeKind, name: &str, value: &str) -> usize {
        let id = self.nodes.len();
        self.nodes.push(DomNode {
            kind,
            name: name.to_string(),
            value: value.to_string(),
            attrs: Vec::new(),
            children: Vec::new(),
            parent: Some(parent),
        });
        if kind != DomNodeKind::Attribute {
            self.nodes[parent].children.push(id);
        }
        id
    }

    /// Concatenates descendant text/CDATA node values.
    fn text_content(&self, node: usize) -> String {
        let Some(n) = self.nodes.get(node) else {
            return String::new();
        };
        match n.kind {
            DomNodeKind::Attribute
            | DomNodeKind::Text
            | DomNodeKind::Comment
            | DomNodeKind::CData
            | DomNodeKind::ProcessingInstruction => n.value.clone(),
            DomNodeKind::Document | DomNodeKind::Element => {
                let mut out = String::new();
                self.collect_text(node, &mut out);
                out
            }
        }
    }

    fn collect_text(&self, node: usize, out: &mut String) {
        let Some(n) = self.nodes.get(node) else {
            return;
        };
        for &child in &n.children {
            if let Some(c) = self.nodes.get(child) {
                match c.kind {
                    DomNodeKind::Text | DomNodeKind::CData => out.push_str(&c.value),
                    DomNodeKind::Element => self.collect_text(child, out),
                    _ => {}
                }
            }
        }
    }

    fn set_text_content(&mut self, node: usize, text: &str) {
        let Some(n) = self.nodes.get(node) else {
            return;
        };
        match n.kind {
            DomNodeKind::Attribute
            | DomNodeKind::Text
            | DomNodeKind::Comment
            | DomNodeKind::CData
            | DomNodeKind::ProcessingInstruction => {
                if let Some(n) = self.nodes.get_mut(node) {
                    n.value = text.to_string();
                }
            }
            DomNodeKind::Element | DomNodeKind::Document => {
                let old_children = self.nodes[node].children.clone();
                for child in old_children {
                    self.remove_node(child);
                }
                if !text.is_empty() {
                    self.add_node(node, DomNodeKind::Text, "", text);
                }
            }
        }
    }

    fn remove_node(&mut self, node: usize) {
        if let Some(parent) = self.nodes.get(node).and_then(|n| n.parent) {
            if let Some(p) = self.nodes.get_mut(parent) {
                p.children.retain(|c| *c != node);
            }
        }
        if let Some(n) = self.nodes.get_mut(node) {
            n.parent = None;
        }
    }

    fn detach_for_insert(&mut self, node: usize) {
        if let Some(parent) = self.nodes.get(node).and_then(|n| n.parent) {
            if let Some(p) = self.nodes.get_mut(parent) {
                p.children.retain(|c| *c != node);
            }
            if let Some(n) = self.nodes.get_mut(node) {
                n.parent = None;
            }
        }
    }

    fn normalize(&mut self, node: usize) {
        let children = self.nodes.get(node).map(|n| n.children.clone()).unwrap_or_default();
        let mut merged: Vec<usize> = Vec::new();
        for child in children {
            let is_empty_text = self
                .nodes
                .get(child)
                .map(|n| n.kind == DomNodeKind::Text && n.value.is_empty())
                .unwrap_or(false);
            if is_empty_text {
                self.remove_node(child);
                continue;
            }
            let prev_is_text = merged
                .last()
                .and_then(|p| self.nodes.get(*p))
                .map(|n| n.kind == DomNodeKind::Text)
                .unwrap_or(false);
            let cur_is_text = self
                .nodes
                .get(child)
                .map(|n| n.kind == DomNodeKind::Text)
                .unwrap_or(false);
            if prev_is_text && cur_is_text {
                let added = self.nodes.get(child).map(|n| n.value.clone()).unwrap_or_default();
                if let Some(prev) = merged.last().copied() {
                    if let Some(p) = self.nodes.get_mut(prev) {
                        p.value.push_str(&added);
                    }
                }
                self.remove_node(child);
            } else {
                merged.push(child);
            }
        }
        for child in merged {
            self.normalize(child);
        }
    }

    fn find_attr(&self, node: usize, name: &str) -> Option<usize> {
        self.nodes.get(node).and_then(|n| {
            n.attrs.iter().copied().find(|id| {
                self.nodes
                    .get(*id)
                    .map(|a| names_eq(&a.name, name))
                    .unwrap_or(false)
            })
        })
    }

    fn set_attr(&mut self, node: usize, name: &str, value: &str) -> usize {
        if let Some(existing) = self.find_attr(node, name) {
            if let Some(a) = self.nodes.get_mut(existing) {
                a.value = value.to_string();
            }
            return existing;
        }
        let attr = self.add_node(node, DomNodeKind::Attribute, name, value);
        if let Some(n) = self.nodes.get_mut(node) {
            n.attrs.push(attr);
        }
        attr
    }

    fn remove_attr(&mut self, node: usize, name: &str) -> Option<usize> {
        let attr = self.find_attr(node, name)?;
        if let Some(n) = self.nodes.get_mut(node) {
            n.attrs.retain(|a| *a != attr);
        }
        if let Some(a) = self.nodes.get_mut(attr) {
            a.parent = None;
        }
        Some(attr)
    }

    fn collect_descendant_elements(&self, node: usize, wanted: &str, out: &mut Vec<usize>) {
        let Some(n) = self.nodes.get(node) else {
            return;
        };
        for &child in &n.children {
            let Some(c) = self.nodes.get(child) else {
                continue;
            };
            if c.kind == DomNodeKind::Element
                && (wanted == "*"
                    || names_eq(&c.name, wanted)
                    || names_eq(&xml_local_name(&c.name), wanted)
                    || names_eq(&xml_local_name(&c.name), &xml_local_name(wanted)))
            {
                out.push(child);
            }
            self.collect_descendant_elements(child, wanted, out);
        }
    }

    fn serialize_node(&self, node: usize, out: &mut String, html: bool) {
        let Some(n) = self.nodes.get(node) else {
            return;
        };
        match n.kind {
            DomNodeKind::Document => {
                for &c in &n.children {
                    self.serialize_node(c, out, html);
                }
            }
            DomNodeKind::Element => {
                out.push('<');
                out.push_str(&n.name);
                for &aid in &n.attrs {
                    if let Some(a) = self.nodes.get(aid) {
                        out.push(' ');
                        out.push_str(&a.name);
                        out.push_str("=\"");
                        out.push_str(&xml_escape(&a.value));
                        out.push('"');
                    }
                }
                if n.children.is_empty() {
                    if html && is_html_void_tag(&n.name) {
                        out.push('>');
                    } else {
                        out.push_str("/>");
                    }
                } else {
                    out.push('>');
                    for &c in &n.children {
                        self.serialize_node(c, out, html);
                    }
                    out.push_str("</");
                    out.push_str(&n.name);
                    out.push('>');
                }
            }
            DomNodeKind::Text => out.push_str(&xml_escape(&n.value)),
            DomNodeKind::CData => {
                out.push_str("<![CDATA[");
                out.push_str(&n.value);
                out.push_str("]]>");
            }
            DomNodeKind::Comment => {
                out.push_str("<!--");
                out.push_str(&n.value);
                out.push_str("-->");
            }
            DomNodeKind::ProcessingInstruction => {
                out.push_str("<?");
                out.push_str(&n.name);
                if !n.value.is_empty() {
                    out.push(' ');
                    out.push_str(&n.value);
                }
                out.push_str("?>");
            }
            DomNodeKind::Attribute => {}
        }
    }
}

fn collect_dom_text_descendants(doc: &DomDocumentState, node: usize, out: &mut Vec<usize>) {
    if let Some(n) = doc.nodes.get(node) {
        for &child in &n.children {
            if let Some(c) = doc.nodes.get(child) {
                match c.kind {
                    DomNodeKind::Text | DomNodeKind::CData => out.push(child),
                    DomNodeKind::Element => collect_dom_text_descendants(doc, child, out),
                    _ => {}
                }
            }
        }
    }
}

fn is_html_void_tag(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

/// Parsed common module (общий модуль) cached for the interpreter session.
struct CommonModuleProgram {
    funcs: HashMap<String, FunctionDef>,
    vars: Vec<String>,
    error: Option<String>,
}

/// Active execution context of a common module routine.
struct CommonModuleContext {
    /// Lowercase module name (key of `common_module_vars`).
    key: String,
    program: Rc<CommonModuleProgram>,
    /// Call frames of the active path inside this module (module variables
    /// live separately in `common_module_vars`).
    frames: Vec<HashMap<String, Value>>,
}

/// Client notification recorded by modeled `Оповестить` /
/// `ОповеститьОбИзменении` calls (no interactive UI in the interpreter).
#[derive(Debug, Clone, PartialEq)]
pub struct FormNotification {
    pub event: String,
    pub data: Value,
}

/// Modeled idle handler registered with `ПодключитьОбработчикОжидания`.
#[derive(Debug, Clone, PartialEq)]
pub struct IdleHandler {
    pub procedure: String,
    pub interval: f64,
    pub once: bool,
}

/// Modeled managed-form item (element, command or attribute) state shared by
/// `Элементы`, `Команды`, `Реквизиты` and `ЭтаФорма.<collection>`.
#[derive(Debug, Clone, Default)]
struct FormItemState {
    name: String,
    /// Marker kind: `ЭлементФормы`, `КомандаФормы` or `РеквизитФормы`.
    kind: String,
    /// Property values by lowercase 1C name (original case preserved on write).
    props: std::collections::BTreeMap<String, Value>,
    /// Event handlers installed with `УстановитьДействие`.
    actions: std::collections::BTreeMap<String, String>,
}

pub struct Interp {
    funcs: HashMap<String, FunctionDef>,
    /// Frame stack; index 0 is the module (global) frame.
    frames: Vec<HashMap<String, Value>>,
    pub output: Vec<String>,
    steps: usize,
    max_steps: usize,
    /// Database working copy for the duration of `run_with_db(_mut)`.
    db: Option<Db>,
    db_writable: bool,
    queries: Vec<QueryObject>,
    query_results: Vec<EngineQueryResult>,
    selections: Vec<QuerySelectionState>,
    catalog_objects: Vec<CatalogObjectState>,
    document_objects: Vec<DocumentObjectState>,
    tab_sections: Vec<TabularSectionState>,
    tab_rows: Vec<TabularRowState>,
    value_tables: Vec<ValueTableState>,
    value_table_rows: Vec<ValueTableRowState>,
    /// Execution context of the running code (client/server boundary).
    context: RoutineDirective,
    /// Directives of the routines being executed (innermost last); `None`
    /// for code without a declared context (module body).
    routine_stack: Vec<Option<RoutineDirective>>,
    /// Name of the running routine (`None` in the module body).
    current_routine: Option<String>,
    /// Executed statements when tracing is enabled.
    trace: Option<Vec<TraceEntry>>,
    /// Interactive debugger state, when attached.
    debugger: Option<Debugger>,
    /// Called whenever the debugger pauses; receives the debugger and a
    /// snapshot of the current frame so it can inspect values and issue a
    /// `DebugCommand` directly.
    debug_hook: Option<Box<dyn FnMut(&mut Debugger, &HashMap<String, Value>)>>,
    /// Text of the error caught by the innermost exception handler; exposed
    /// through `ОписаниеОшибки`/`ИнформацияОбОшибке` while the handler runs.
    last_error: Option<String>,
    /// Modeled temporary storage used by `ПоместитьВоВременноеХранилище` /
    /// `ПолучитьИзВременногоХранилища`.
    temp_storage: HashMap<String, Value>,
    temp_counter: u64,
    /// Parsed common modules keyed by lowercase module name.
    common_module_cache: HashMap<String, Rc<CommonModuleProgram>>,
    /// Module-level variables of common modules (persist between calls within
    /// one interpreter session).
    common_module_vars: HashMap<String, HashMap<String, Value>>,
    /// Stack of active common module routine contexts.
    common_stack: Vec<CommonModuleContext>,
    /// Modeled session parameters (`ПараметрыСеанса`). Lowercase names.
    session_params: BTreeMap<String, Value>,
    /// Name of the managed form whose module is being executed (`ИмяФормы`).
    form_name: String,
    /// Form title set through `ЭтаФорма.Заголовок` (or the host API).
    form_title: String,
    /// Object bound to `ЭтаФорма.Объект` (form attribute / owner object).
    form_object: Value,
    /// Metadata object name of the open form (used by `ПолучитьМакет` and the
    /// object module).
    form_object_name: String,
    /// Metadata object kind of the open form.
    form_object_kind: Option<ObjectKind>,
    /// Parsed object module (`Модуль объекта`) of a report/data processor.
    form_object_module: Option<Rc<CommonModuleProgram>>,
    /// Parse error of the object module, if any.
    form_object_module_error: Option<String>,
    /// Cache key of the object module in `common_module_cache`/`_vars`.
    form_object_module_key: String,
    /// Form parameters (`Параметры` / `ЭтаФорма.Параметры`), lowercase names.
    form_parameters: BTreeMap<String, Value>,
    /// Original spelling of form parameter names (lowercase -> original).
    form_parameter_cases: BTreeMap<String, String>,
    /// Original spelling of form attribute names (lowercase -> original).
    form_attribute_cases: BTreeMap<String, String>,
    /// Arbitrary form properties assigned through `ЭтаФорма.<prop>`.
    form_props: BTreeMap<String, Value>,
    /// Modeled form elements keyed by lowercase name.
    form_elements: BTreeMap<String, FormItemState>,
    /// Modeled form commands keyed by lowercase name.
    form_commands: BTreeMap<String, FormItemState>,
    /// Modeled form attributes keyed by lowercase name.
    form_attributes: BTreeMap<String, FormItemState>,
    /// When true, accessing an element absent from `form_elements` is an error
    /// (metadata was supplied through `set_form_elements`); otherwise elements
    /// are auto-created on demand so real form modules without a bound layout
    /// model keep running.
    form_elements_declared: bool,
    form_commands_declared: bool,
    form_attributes_declared: bool,
    /// Modeled client notifications (`Оповестить`, `ОповеститьОбИзменении`, ...).
    form_notifications: Vec<FormNotification>,
    /// Modeled idle handlers (`ПодключитьОбработчикОжидания`).
    idle_handlers: Vec<IdleHandler>,
    /// Properties stored on the modeled form owner object (`ЭтотОбъект` /
    /// `ОбработкаОбъект` / `ОтчетОбъект`) when no real object is bound.
    form_object_props: BTreeMap<String, Value>,
    /// Values of `ЭтаФорма.Панель.Страницы[i].Значение` (used by real modules
    /// to keep per-form service data in the first page).
    form_pages: BTreeMap<usize, Value>,
    /// User messages accumulated for `ПолучитьСообщенияПользователю`
    /// (modeled `СообщениеПользователю` structures).
    user_messages: Vec<Value>,
    /// Modeled managed data locks shared by `БлокировкаДанных` and the
    /// `ЗаблокироватьДанныеДляРедактирования` family.
    lock_manager: LockManager,
    /// Lock owner used when no DB session user is available (also switchable
    /// in tests to model several sessions sharing one lock space).
    lock_owner: String,
    /// Modeled `БлокировкаДанных` object states.
    data_blocks: Vec<DataBlockState>,
    /// Modeled `ХранилищеОбщихНастроек` storage.
    common_settings: BTreeMap<String, Value>,
    /// Modeled `ХранилищеСистемныхНастроек` storage.
    system_settings: BTreeMap<String, Value>,
    json_readers: Vec<JsonReaderState>,
    json_writers: Vec<JsonWriterState>,
    xml_readers: Vec<XmlReaderState>,
    xml_writers: Vec<XmlWriterState>,
    /// States of modeled `ГенераторСлучайныхЧисел` objects (xorshift64).
    rng_states: Vec<u64>,
    /// Modeled `СписокЗначений` objects.
    value_lists: Vec<ValueListState>,
    /// Modeled `ДеревоЗначений` objects.
    value_trees: Vec<ValueTreeState>,
    /// Modeled `МенеджерВременныхТаблиц` objects.
    temp_table_managers: Vec<TempTableManagerState>,
    /// Modeled `ЧтениеТекста` objects.
    text_readers: Vec<TextReaderState>,
    /// Modeled `ЗаписьТекста` objects.
    text_writers: Vec<TextWriterState>,
    /// Modeled `ПотокВПамяти` objects.
    memory_streams: Vec<MemoryStreamState>,
    /// Modeled `БуферДвоичныхДанных` objects.
    binary_buffers: Vec<BinaryBufferState>,
    /// Modeled `ЧтениеДанных` objects.
    data_readers: Vec<DataReaderState>,
    /// Modeled `ЗаписьДанных` objects.
    data_writers: Vec<DataWriterState>,
    /// Results of `ЧтениеДанных.Прочитать()` / `ПрочитатьДо()`.
    data_read_results: Vec<DataReadResultState>,
    /// Modeled DOM documents and their nodes.
    dom_documents: Vec<DomDocumentState>,
    /// Last document produced by each `ПостроительDOM`.
    dom_builders: Vec<Option<usize>>,
    /// Modeled `ЧтениеHTML` source texts.
    html_readers: Vec<String>,
    /// Modeled `ЗаписьHTML` output buffers.
    html_writers: Vec<String>,
    /// Results of DOM XPath evaluations.
    xpath_results: Vec<XPathResultState>,
}

impl Default for Interp {
    fn default() -> Self {
        Interp::new()
    }
}

impl Interp {
    pub fn new() -> Self {
        Interp {
            funcs: HashMap::new(),
            frames: vec![HashMap::new()],
            output: Vec::new(),
            steps: 0,
            max_steps: 2_000_000,
            db: None,
            db_writable: false,
            queries: Vec::new(),
            query_results: Vec::new(),
            selections: Vec::new(),
            catalog_objects: Vec::new(),
            document_objects: Vec::new(),
            tab_sections: Vec::new(),
            tab_rows: Vec::new(),
            value_tables: Vec::new(),
            value_table_rows: Vec::new(),
            context: RoutineDirective::Server,
            routine_stack: Vec::new(),
            current_routine: None,
            trace: None,
            debugger: None,
            debug_hook: None,
            last_error: None,
            temp_storage: HashMap::new(),
            temp_counter: 0,
            common_module_cache: HashMap::new(),
            common_module_vars: HashMap::new(),
            common_stack: Vec::new(),
            session_params: BTreeMap::new(),
            form_name: String::new(),
            form_title: String::new(),
            form_object: Value::Undefined,
            form_object_name: String::new(),
            form_object_kind: None,
            form_object_module: None,
            form_object_module_error: None,
            form_object_module_key: String::new(),
            form_parameters: BTreeMap::new(),
            form_parameter_cases: BTreeMap::new(),
            form_attribute_cases: BTreeMap::new(),
            form_props: BTreeMap::new(),
            form_elements: BTreeMap::new(),
            form_commands: BTreeMap::new(),
            form_attributes: BTreeMap::new(),
            form_elements_declared: false,
            form_commands_declared: false,
            form_attributes_declared: false,
            form_notifications: Vec::new(),
            idle_handlers: Vec::new(),
            form_object_props: BTreeMap::new(),
            form_pages: BTreeMap::new(),
            user_messages: Vec::new(),
            lock_manager: LockManager::new("remove1c"),
            lock_owner: "default".to_string(),
            data_blocks: Vec::new(),
            common_settings: BTreeMap::new(),
            system_settings: BTreeMap::new(),
            json_readers: Vec::new(),
            json_writers: Vec::new(),
            xml_readers: Vec::new(),
            xml_writers: Vec::new(),
            rng_states: Vec::new(),
            value_lists: Vec::new(),
            value_trees: Vec::new(),
            temp_table_managers: Vec::new(),
            text_readers: Vec::new(),
            text_writers: Vec::new(),
            memory_streams: Vec::new(),
            binary_buffers: Vec::new(),
            data_readers: Vec::new(),
            data_writers: Vec::new(),
            data_read_results: Vec::new(),
            dom_documents: Vec::new(),
            dom_builders: Vec::new(),
            html_readers: Vec::new(),
            html_writers: Vec::new(),
            xpath_results: Vec::new(),
        }
    }

    /// Sets the session parameter `ПараметрыСеанса.<name>` (case-insensitive).
    pub fn set_session_param(&mut self, name: &str, value: Value) {
        self.session_params.insert(norm(name), value);
    }

    /// Returns the value of a session parameter, if explicitly set.
    pub fn session_param(&self, name: &str) -> Option<Value> {
        self.session_params.get(&norm(name)).cloned()
    }

    /// Sets the name of the current managed form (`ИмяФормы`,
    /// `ЭтаФорма.Имя`, `ЭтаФорма.ИмяФормы`). The default is an empty string,
    /// so form modules executed without a bound form still run.
    pub fn set_form_name(&mut self, name: impl Into<String>) {
        self.form_name = name.into();
    }

    /// Name of the current managed form (empty when not bound).
    pub fn form_name(&self) -> &str {
        &self.form_name
    }

    /// Sets the title of the current form (`ЭтаФорма.Заголовок`).
    pub fn set_form_title(&mut self, title: impl Into<String>) {
        self.form_title = title.into();
    }

    /// Current form title (empty by default).
    pub fn form_title(&self) -> &str {
        &self.form_title
    }

    /// Binds the owner object returned by `ЭтаФорма.Объект`/`ПолучитьОбъект()`.
    pub fn set_form_object(&mut self, value: Value) {
        self.form_object = value;
    }

    /// Value of `ЭтаФорма.Объект`.
    pub fn form_object(&self) -> &Value {
        &self.form_object
    }

    /// Sets one form parameter (`Параметры.<name>`).
    pub fn set_form_parameter(&mut self, name: &str, value: Value) {
        let key = norm(name);
        self.form_parameter_cases
            .entry(key.clone())
            .or_insert_with(|| name.to_string());
        self.form_parameters.insert(key, value);
    }

    /// Returns one form parameter, if set.
    pub fn form_parameter(&self, name: &str) -> Option<Value> {
        self.form_parameters.get(&norm(name)).cloned()
    }

    /// Name of the metadata object whose form is being executed.
    pub fn form_object_name(&self) -> &str {
        &self.form_object_name
    }

    /// Applies a [`FormContext`] to the interpreter: exposes the managed form
    /// globals/collections, predeclares form attributes/parameters and loads
    /// the report/data-processor object module.
    pub fn apply_form_context(&mut self, context: &FormContext) {
        if !context.name.is_empty() {
            self.form_name = context.name.clone();
        }
        self.form_title = context.title.clone();
        self.form_object = context.object.clone();
        self.form_object_name = context.object_name.clone();
        self.form_object_kind = context.object_kind.clone();

        self.form_parameters.clear();
        self.form_parameter_cases.clear();
        for (name, value) in &context.parameters {
            self.set_form_parameter(name, value.clone());
        }

        // Elements.
        self.form_elements.clear();
        for element in &context.elements {
            if element.name.trim().is_empty() {
                continue;
            }
            let key = norm(&element.name);
            let mut props = BTreeMap::new();
            if !element.title.is_empty() {
                props.insert("заголовок".to_string(), Value::String(element.title.clone()));
            }
            if !element.kind.is_empty() {
                props.insert(
                    "типэлемента".to_string(),
                    Value::String(element.kind.clone()),
                );
            }
            if !element.data_path.is_empty() {
                props.insert(
                    "путькданным".to_string(),
                    Value::String(element.data_path.clone()),
                );
            }
            props.insert("видимость".to_string(), Value::Bool(element.visible));
            props.insert("доступность".to_string(), Value::Bool(element.enabled));
            props.insert(
                "толькопросмотр".to_string(),
                Value::Bool(element.read_only),
            );
            self.form_elements.insert(
                key,
                FormItemState {
                    name: element.name.clone(),
                    kind: "ЭлементФормы".into(),
                    props,
                    actions: BTreeMap::new(),
                },
            );
        }
        self.form_elements_declared = !context.elements.is_empty();

        // Commands.
        self.form_commands.clear();
        for command in &context.commands {
            if command.name.trim().is_empty() {
                continue;
            }
            let key = norm(&command.name);
            let mut props = BTreeMap::new();
            if !command.title.is_empty() {
                props.insert("заголовок".to_string(), Value::String(command.title.clone()));
            }
            if !command.action.is_empty() {
                props.insert("действие".to_string(), Value::String(command.action.clone()));
            }
            props.insert("видимость".to_string(), Value::Bool(command.visible));
            props.insert("доступность".to_string(), Value::Bool(command.enabled));
            self.form_commands.insert(
                key,
                FormItemState {
                    name: command.name.clone(),
                    kind: "КомандаФормы".into(),
                    props,
                    actions: BTreeMap::new(),
                },
            );
        }
        self.form_commands_declared = !context.commands.is_empty();

        // Attributes: register the collection and predeclare each attribute as
        // a module-level variable (frame 0), preserving an existing value if
        // the host set one before applying the context.
        if !context.attributes.is_empty() {
            for (name, value) in &context.attributes {
                if name.trim().is_empty() {
                    continue;
                }
                let key = norm(name);
                self.form_attribute_cases
                    .insert(key.clone(), name.clone());
                self.form_attributes
                    .entry(key.clone())
                    .or_insert_with(|| FormItemState {
                        name: name.clone(),
                        kind: "РеквизитФормы".into(),
                        props: BTreeMap::new(),
                        actions: BTreeMap::new(),
                    });
                if let Some(state) = self.form_attributes.get_mut(&key) {
                    state.name = name.clone();
                    state
                        .props
                        .insert("значение".to_string(), value.clone());
                }
                self.frames[0].insert(key, value.clone());
            }
            self.form_attributes_declared = true;
        }

        // Object properties.
        self.form_object_props.clear();
        for (name, value) in &context.object_properties {
            self.form_object_props.insert(norm(name), value.clone());
        }

        // Object module (reports/data processors).
        self.form_object_module = None;
        self.form_object_module_error = None;
        self.form_object_module_key = if context.object_name.trim().is_empty() {
            String::new()
        } else {
            format!("\u{1}object:{}", norm(&context.object_name))
        };
        if !context.object_module.trim().is_empty() {
            match parse_common_module_merged(&context.object_module) {
                Ok(parsed) => {
                    let funcs = parsed
                        .functions
                        .into_iter()
                        .map(|f| (norm(&f.name), f))
                        .collect();
                    let vars: Vec<String> = parsed.vars.into_iter().map(|v| norm(&v)).collect();
                    let key = self.form_object_module_key.clone();
                    let vars_map = self.common_module_vars.entry(key).or_default();
                    for var in &vars {
                        vars_map.entry(var.clone()).or_insert(Value::Undefined);
                        self.form_object_props
                            .entry(var.clone())
                            .or_insert(Value::Undefined);
                    }
                    self.form_object_module = Some(Rc::new(CommonModuleProgram {
                        funcs,
                        vars,
                        error: None,
                    }));
                }
                Err(error) => {
                    let msg = format!(
                        "ошибка разбора модуля объекта {}: {}",
                        context.object_name, error
                    );
                    self.form_object_module_error = Some(msg);
                }
            }
        }

        // Attributes bound to the modeled owner object (`Объект`,
        // `ОбработкаОбъект`, `ОтчетОбъект`, ...) default to the object marker
        // when the host did not supply a concrete object value.
        let marker = self.form_object_marker();
        let marker_keys: Vec<String> = self
            .form_attributes
            .keys()
            .filter(|key| is_object_binding_name(key))
            .cloned()
            .collect();
        for key in marker_keys {
            let current = self.frames[0].get(&key).cloned();
            if matches!(current, None | Some(Value::Undefined) | Some(Value::Null)) {
                self.frames[0].insert(key.clone(), marker.clone());
                if let Some(state) = self.form_attributes.get_mut(&key) {
                    state
                        .props
                        .insert("значение".to_string(), marker.clone());
                }
            }
        }
    }

    fn object_module_program(&self) -> Option<Rc<CommonModuleProgram>> {
        self.form_object_module.clone()
    }

    fn object_module_routine(
        &self,
        method: &str,
    ) -> Result<Option<(Rc<CommonModuleProgram>, FunctionDef)>, LangError> {
        let Some(program) = self.object_module_program() else {
            return Ok(None);
        };
        if let Some(error) = &self.form_object_module_error {
            return Err(LangError::Runtime(error.clone()));
        }
        let key = norm(method);
        Ok(program
            .funcs
            .get(&key)
            .cloned()
            .map(|f| (program.clone(), f)))
    }

    fn invoke_object_module_routine(
        &mut self,
        _method: &str,
        f: FunctionDef,
        program: Rc<CommonModuleProgram>,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let key = if self.form_object_module_key.is_empty() {
            format!("\u{1}object:{}", norm(&self.form_object_name))
        } else {
            self.form_object_module_key.clone()
        };
        self.common_module_vars.entry(key.clone()).or_default();
        self.invoke_common_routine(&self.form_object_name.clone(), key, program, &f, args)
    }

    /// Captures the current managed form state as a [`FormContext`].
    pub fn form_context_snapshot(&self) -> FormContext {
        let mut object_properties = self.form_object_props.clone();
        self.merge_object_module_props(&mut object_properties);
        let mut context = FormContext {
            name: self.form_name.clone(),
            title: self.form_title.clone(),
            object: self.form_object.clone(),
            object_name: self.form_object_name.clone(),
            object_kind: self.form_object_kind.clone(),
            object_module: String::new(),
            parameters: BTreeMap::new(),
            attributes: BTreeMap::new(),
            elements: Vec::new(),
            commands: Vec::new(),
            object_properties,
        };
        for (key, value) in &self.form_parameters {
            let name = self
                .form_parameter_cases
                .get(key)
                .cloned()
                .unwrap_or_else(|| key.clone());
            context.parameters.insert(name, value.clone());
        }
        let mut attribute_keys: Vec<String> = self.form_attributes.keys().cloned().collect();
        for key in self.frames[0].keys() {
            if self.form_attribute_cases.contains_key(key) && !attribute_keys.contains(key) {
                attribute_keys.push(key.clone());
            }
        }
        for key in attribute_keys {
            let name = self
                .form_attributes
                .get(&key)
                .map(|st| st.name.clone())
                .or_else(|| self.form_attribute_cases.get(&key).cloned())
                .unwrap_or_else(|| key.clone());
            let value = self
                .frames
                .first()
                .and_then(|f| f.get(&key).cloned())
                .or_else(|| {
                    self.form_attributes
                        .get(&key)
                        .and_then(|st| st.props.get("значение").cloned())
                })
                .unwrap_or(Value::Undefined);
            context.attributes.insert(name, value);
        }
        for state in self.form_elements.values() {
            let prop_str = |key: &str| {
                state
                    .props
                    .get(key)
                    .map(|v| v.to_1c_string())
                    .unwrap_or_default()
            };
            let prop_bool = |key: &str, default: bool| {
                state
                    .props
                    .get(key)
                    .map(|v| v.truthy())
                    .unwrap_or(default)
            };
            context.elements.push(FormElementContext {
                name: state.name.clone(),
                title: prop_str("заголовок"),
                kind: prop_str("типэлемента"),
                data_path: prop_str("путькданным"),
                visible: prop_bool("видимость", true),
                enabled: prop_bool("доступность", true),
                read_only: prop_bool("толькопросмотр", false),
            });
        }
        for state in self.form_commands.values() {
            let prop_str = |key: &str| {
                state
                    .props
                    .get(key)
                    .map(|v| v.to_1c_string())
                    .unwrap_or_default()
            };
            let prop_bool = |key: &str, default: bool| {
                state
                    .props
                    .get(key)
                    .map(|v| v.truthy())
                    .unwrap_or(default)
            };
            context.commands.push(FormCommandContext {
                name: state.name.clone(),
                title: prop_str("заголовок"),
                action: prop_str("действие"),
                visible: prop_bool("видимость", true),
                enabled: prop_bool("доступность", true),
            });
        }
        context
    }

    /// Consumes the interpreter, returning both the run result and the final
    /// managed form context.
    pub fn into_form_outcome(self) -> FormRunOutcome {
        let context = self.form_context_snapshot();
        let result = self.into_result();
        FormRunOutcome { result, context }
    }

    /// Declares the names of the form elements (`Элементы.<name>`). After
    /// this call, accessing an undeclared element raises a runtime error
    /// instead of auto-creating a modeled element.
    pub fn set_form_elements<I, S>(&mut self, names: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.form_elements.clear();
        for name in names {
            let name = name.into();
            let key = norm(&name);
            self.form_elements.insert(
                key,
                FormItemState {
                    name: name.clone(),
                    kind: "ЭлементФормы".into(),
                    ..Default::default()
                },
            );
        }
        self.form_elements_declared = true;
    }

    /// Declares the names of the form commands (`Команды.<name>`).
    pub fn set_form_commands<I, S>(&mut self, names: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.form_commands.clear();
        for name in names {
            let name = name.into();
            let key = norm(&name);
            self.form_commands.insert(
                key,
                FormItemState {
                    name: name.clone(),
                    kind: "КомандаФормы".into(),
                    ..Default::default()
                },
            );
        }
        self.form_commands_declared = true;
    }

    /// Declares the names of the form attributes (`Реквизиты.<name>`).
    pub fn set_form_attributes<I, S>(&mut self, names: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.form_attributes.clear();
        for name in names {
            let name = name.into();
            let key = norm(&name);
            self.form_attributes.insert(
                key,
                FormItemState {
                    name: name.clone(),
                    kind: "РеквизитФормы".into(),
                    ..Default::default()
                },
            );
        }
        self.form_attributes_declared = true;
    }

    /// Value of `ЭтаФорма.<property>`; `None` when the property was never set.
    pub fn form_property(&self, name: &str) -> Option<Value> {
        let key = norm(name);
        match key.as_str() {
            "элементы" | "formitems" | "элементыформы" => {
                Some(self.form_collection_marker("ЭлементыФормы"))
            }
            "команды" | "командыформы" | "formcommands" => {
                Some(self.form_collection_marker("КомандыФормы"))
            }
            "реквизиты" | "реквизитыформы" | "formattributes" => {
                Some(self.form_collection_marker("РеквизитыФормы"))
            }
            "параметры" | "parameters" => Some(self.form_parameters_marker()),
            "заголовок" | "title" => Some(Value::String(self.form_title.clone())),
            "объект" | "object" => Some(self.form_object_marker()),
            "имя" | "имяформы" | "name" | "formname" => {
                Some(Value::String(self.form_name.clone()))
            }
            _ => self
                .form_attribute_current_value(&key)
                .or_else(|| self.form_props.get(&key).cloned()),
        }
    }

    fn form_attribute_current_value(&self, key: &str) -> Option<Value> {
        let key = norm(key);
        if !self.form_attributes.contains_key(&key)
            && !self.form_attribute_cases.contains_key(&key)
        {
            return None;
        }
        self.frames
            .first()
            .and_then(|f| f.get(&key).cloned())
            .or_else(|| {
                self.form_attributes
                    .get(&key)
                    .and_then(|st| st.props.get("значение").cloned())
            })
            .or(Some(Value::Undefined))
    }

    fn set_form_attribute(&mut self, name: &str, value: Value) {
        let key = norm(name);
        self.form_attribute_cases
            .entry(key.clone())
            .or_insert_with(|| name.to_string());
        let state = self
            .form_attributes
            .entry(key.clone())
            .or_insert_with(|| FormItemState {
                name: name.to_string(),
                kind: "РеквизитФормы".into(),
                props: BTreeMap::new(),
                actions: BTreeMap::new(),
            });
        state.props.insert("значение".to_string(), value.clone());
        if self.frames.is_empty() {
            self.frames.push(HashMap::new());
        }
        self.frames[0].insert(key, value);
    }

    fn assign_object_property(&mut self, name: &str, value: Value) {
        let key = norm(name);
        self.form_object_props.insert(key.clone(), value.clone());
        if !self.form_object_module_key.is_empty() {
            let vars = self
                .common_module_vars
                .entry(self.form_object_module_key.clone())
                .or_default();
            vars.insert(key, value);
        }
    }

    /// Notifications recorded by modeled `Оповестить`/`ОповеститьОбИзменении`.
    pub fn notifications(&self) -> &[FormNotification] {
        &self.form_notifications
    }

    /// Clears recorded notifications.
    pub fn clear_notifications(&mut self) {
        self.form_notifications.clear();
    }

    /// Idle handlers currently registered through modeled
    /// `ПодключитьОбработчикОжидания`.
    pub fn idle_handlers(&self) -> &[IdleHandler] {
        &self.idle_handlers
    }

    fn is_object_marker_kind(kind: &str) -> bool {
        let k = norm(kind);
        k == "объектформы"
            || k == "formobject"
            || k.starts_with("обработкаобъект")
            || k.starts_with("отчетобъект")
    }

    fn merge_object_module_props(&self, out: &mut BTreeMap<String, Value>) {
        if !self.form_object_module_key.is_empty() {
            if let Some(vars) = self.common_module_vars.get(&self.form_object_module_key) {
                for (key, value) in vars {
                    if !out.contains_key(key) || !matches!(value, Value::Undefined) {
                        out.insert(key.clone(), value.clone());
                    }
                }
            }
        }
    }

    /// Modeled form owner object (`ЭтотОбъект`, `ОбработкаОбъект`,
    /// `ОтчетОбъект`). When the host bound a concrete object handle it is
    /// returned as is; a modeled object marker is refreshed with the current
    /// properties and object-module variables.
    fn form_object_marker(&self) -> Value {
        if let Value::Structure(s) = &self.form_object {
            let kind = s.get(MARKER_KEY).and_then(|v| v.as_str()).unwrap_or("");
            if Self::is_object_marker_kind(kind) {
                let mut out = s.clone();
                for (key, value) in &self.form_object_props {
                    out.insert(key.clone(), value.clone());
                }
                self.merge_object_module_props(&mut out);
                return Value::Structure(out);
            }
            return self.form_object.clone();
        }
        if !matches!(self.form_object, Value::Undefined | Value::Null) {
            return self.form_object.clone();
        }
        let mut s = BTreeMap::new();
        s.insert(
            MARKER_KEY.to_string(),
            Value::String("ОбъектФормы".into()),
        );
        s.insert(
            NAME_KEY.to_string(),
            Value::String(self.form_object_name.clone()),
        );
        s.insert(
            "Имя".to_string(),
            Value::String(self.form_object_name.clone()),
        );
        for (key, value) in &self.form_object_props {
            s.insert(key.clone(), value.clone());
        }
        self.merge_object_module_props(&mut s);
        Value::Structure(s)
    }

    /// Modeled current form (`ЭтаФорма`/`ThisForm`).
    fn form_marker(&self) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("Форма".into()));
        s.insert(NAME_KEY.to_string(), Value::String(self.form_name.clone()));
        s.insert("Имя".to_string(), Value::String(self.form_name.clone()));
        s.insert("ИмяФормы".to_string(), Value::String(self.form_name.clone()));
        s.insert("Заголовок".to_string(), Value::String(self.form_title.clone()));
        s.insert("Объект".to_string(), self.form_object_marker());
        s.insert("Открыта".to_string(), Value::Bool(true));
        s.insert(
            "УникальныйИдентификатор".to_string(),
            Value::String("00000000-0000-4000-8000-000000000000".into()),
        );
        s.insert(
            "Элементы".to_string(),
            self.form_collection_marker("ЭлементыФормы"),
        );
        s.insert(
            "ЭлементыФормы".to_string(),
            self.form_collection_marker("ЭлементыФормы"),
        );
        s.insert(
            "Команды".to_string(),
            self.form_collection_marker("КомандыФормы"),
        );
        s.insert(
            "Реквизиты".to_string(),
            self.form_collection_marker("РеквизитыФормы"),
        );
        s.insert("Параметры".to_string(), self.form_parameters_marker());
        s.insert("Панель".to_string(), named_marker("ПанельФормы", ""));
        for (key, state) in &self.form_attributes {
            if let Some(value) = self.form_attribute_current_value(key) {
                s.insert(state.name.clone(), value);
            }
        }
        for (key, value) in &self.form_props {
            s.insert(key.clone(), value.clone());
        }
        Value::Structure(s)
    }

    fn form_collection_marker(&self, kind: &str) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String(kind.to_string()));
        Value::Structure(s)
    }

    fn form_parameters_marker(&self) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("ПараметрыФормы".into()));
        for (key, value) in &self.form_parameters {
            s.insert(key.clone(), value.clone());
        }
        Value::Structure(s)
    }

    fn form_items_map(&self, kind: &str) -> &BTreeMap<String, FormItemState> {
        match norm(kind).as_str() {
            "командаформы" => &self.form_commands,
            "реквизитформы" => &self.form_attributes,
            _ => &self.form_elements,
        }
    }

    fn form_items_map_mut(&mut self, kind: &str) -> &mut BTreeMap<String, FormItemState> {
        match norm(kind).as_str() {
            "командаформы" => &mut self.form_commands,
            "реквизитформы" => &mut self.form_attributes,
            _ => &mut self.form_elements,
        }
    }

    /// Marker for one element/command/attribute. With declared metadata an
    /// unknown name is a clear runtime error; otherwise (no layout model was
    /// supplied) the item is auto-created on demand.
    fn form_item_marker(&mut self, kind: &str, name: &str) -> Result<Value, LangError> {
        let key = norm(name);
        let declared = match norm(kind).as_str() {
            "командаформы" => self.form_commands_declared,
            "реквизитформы" => self.form_attributes_declared,
            _ => self.form_elements_declared,
        };
        if !self.form_items_map(kind).contains_key(&key) {
            if declared || name.trim().is_empty() {
                let what = match norm(kind).as_str() {
                    "командаформы" => "команда формы",
                    "реквизитформы" => "реквизит формы",
                    _ => "элемент формы",
                };
                return Err(LangError::Runtime(format!("{} не найден: {}", what, name)));
            }
            self.form_items_map_mut(kind).insert(
                key.clone(),
                FormItemState {
                    name: name.to_string(),
                    kind: kind.to_string(),
                    ..Default::default()
                },
            );
        }
        let state = self.form_items_map(kind).get(&key).unwrap();
        let mut marker = self.form_item_state_marker(state);
        if norm(kind) == "реквизитформы" {
            let frame_val = self
                .frames
                .first()
                .and_then(|f| f.get(&key).cloned())
                .or_else(|| self.get_var(&key));
            if let Some(v) = frame_val {
                if let Value::Structure(s) = &mut marker {
                    s.insert("Значение".into(), v);
                }
            }
        }
        Ok(marker)
    }

    fn form_item_state_marker(&self, state: &FormItemState) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String(state.kind.clone()));
        s.insert(NAME_KEY.to_string(), Value::String(state.name.clone()));
        s.insert("Имя".to_string(), Value::String(state.name.clone()));
        match norm(&state.kind).as_str() {
            "командаформы" => {
                s.insert("Заголовок".into(), Value::String(String::new()));
                s.insert("Видимость".into(), Value::Bool(true));
                s.insert("Доступность".into(), Value::Bool(true));
                s.insert("Действие".into(), Value::String(String::new()));
                s.insert("Подсказка".into(), Value::String(String::new()));
            }
            "реквизитформы" => {
                let value = self
                    .form_attributes
                    .get(&norm(&state.name))
                    .and_then(|st| st.props.get("значение").cloned())
                    .unwrap_or(Value::Undefined);
                s.insert("Значение".into(), value);
            }
            _ => {
                s.insert("Видимость".into(), Value::Bool(true));
                s.insert("Доступность".into(), Value::Bool(true));
                s.insert("ТолькоПросмотр".into(), Value::Bool(false));
                s.insert("Заголовок".into(), Value::String(String::new()));
                s.insert("Подсказка".into(), Value::String(String::new()));
                s.insert("Текст".into(), Value::String(String::new()));
                s.insert("ПутьКДанным".into(), Value::String(String::new()));
                s.insert("Значение".into(), Value::Undefined);
            }
        }
        for (key, value) in &state.props {
            let stale: Vec<String> = s
                .keys()
                .filter(|existing| names_eq(existing, key))
                .cloned()
                .collect();
            for k in stale {
                s.remove(&k);
            }
            s.insert(key.clone(), value.clone());
        }
        Value::Structure(s)
    }

    fn form_item_set(
        &mut self,
        kind: &str,
        item_name: &str,
        prop: &str,
        value: Value,
    ) -> Result<(), LangError> {
        let key = norm(item_name);
        let prop_key = norm(prop);
        if kind == "РеквизитФормы" && prop_key == "значение" {
            // `Реквизиты.<attr>.Значение` mirrors the module-level form
            // attribute variable when one exists in frame 0.
            if self.frames[0].contains_key(&key) {
                self.frames[0].insert(key.clone(), value.clone());
            }
        }
        let state = match self.form_items_map_mut(kind).get_mut(&key) {
            Some(st) => st,
            None => {
                let declared = match norm(kind).as_str() {
                    "командаформы" => self.form_commands_declared,
                    "реквизитформы" => self.form_attributes_declared,
                    _ => self.form_elements_declared,
                };
                if declared || item_name.trim().is_empty() {
                    let what = match norm(kind).as_str() {
                        "командаформы" => "команда формы",
                        "реквизитформы" => "реквизит формы",
                        _ => "элемент формы",
                    };
                    return Err(LangError::Runtime(format!(
                        "{} не найден: {}",
                        what, item_name
                    )));
                }
                self.form_items_map_mut(kind).insert(
                    key.clone(),
                    FormItemState {
                        name: item_name.to_string(),
                        kind: kind.to_string(),
                        ..Default::default()
                    },
                );
                self.form_items_map_mut(kind).get_mut(&key).unwrap()
            }
        };
        // Keep the original case of known properties for nicer output.
        state.props.insert(prop_key.clone(), value);
        if prop_key == "имя" || prop_key == "name" {
            state.name = state
                .props
                .get("имя")
                .map(|v| v.to_1c_string())
                .unwrap_or_else(|| state.name.clone());
        }
        Ok(())
    }

    fn form_item_action_set(
        &mut self,
        kind: &str,
        item_name: &str,
        event: &str,
        action: Option<String>,
    ) -> Result<(), LangError> {
        let key = norm(item_name);
        let ev = norm(event);
        let declared = match norm(kind).as_str() {
            "командаформы" => self.form_commands_declared,
            "реквизитформы" => self.form_attributes_declared,
            _ => self.form_elements_declared,
        };
        if !self.form_items_map_mut(kind).contains_key(&key) {
            if declared || item_name.trim().is_empty() {
                return Err(LangError::Runtime(format!(
                    "элемент формы не найден: {}",
                    item_name
                )));
            }
            self.form_items_map_mut(kind).insert(
                key.clone(),
                FormItemState {
                    name: item_name.to_string(),
                    kind: kind.to_string(),
                    ..Default::default()
                },
            );
        }
        let state = self.form_items_map_mut(kind).get_mut(&key).unwrap();
        match action {
            Some(a) => {
                state.actions.insert(ev, a);
            }
            None => {
                state.actions.remove(&ev);
            }
        }
        Ok(())
    }

    /// Evaluates a field of one of the modeled form collections
    /// (`Элементы`, `ЭлементыФормы`, `Команды`, `Реквизиты`, element columns).
    fn form_collection_field(
        &mut self,
        kind: &str,
        collection_name: &str,
        name: &str,
    ) -> Result<Value, LangError> {
        let k = norm(kind);
        match k.as_str() {
            "элементыформы" | "formitems" => self.form_item_marker("ЭлементФормы", name),
            "командыформы" | "formcommands" => self.form_item_marker("КомандаФормы", name),
            "реквизитыформы" | "formattributes" => {
                self.form_item_marker("РеквизитФормы", name)
            }
            "параметрыформы" => Ok(self
                .form_parameters
                .get(&norm(name))
                .cloned()
                .unwrap_or(Value::Undefined)),
            _ => {
                if let Some(part) = Self::form_collection_part(&k) {
                    let full = if collection_name.is_empty() {
                        name.to_string()
                    } else {
                        format!("{}.{}.{}", collection_name, part, name)
                    };
                    return self.form_item_marker("ЭлементФормы", &full);
                }
                Err(LangError::Runtime(format!(
                    "коллекция {} не поддерживается",
                    kind
                )))
            }
        }
    }

    fn form_collection_part(kind: &str) -> Option<&'static str> {
        match norm(kind).as_str() {
            "колонкиэлементаформы" | "formitemcolumns" | "колонкиелементаформы" => {
                Some("Колонки")
            }
            "кнопкиформы" | "formbuttons" => Some("Кнопки"),
            _ => None,
        }
    }

    fn form_collection_items(&self, kind: &str, parent: &str) -> Vec<Value> {
        let k = norm(kind);
        if let Some(part) = Self::form_collection_part(&k) {
            let prefix = format!("{}.{}.", norm(parent), part.to_lowercase());
            return self
                .form_elements
                .iter()
                .filter(|(key, _)| key.starts_with(&prefix))
                .map(|(_, st)| self.form_item_state_marker(st))
                .collect();
        }
        let map = match k.as_str() {
            "командыформы" | "formcommands" => &self.form_commands,
            "реквизитыформы" | "formattributes" => &self.form_attributes,
            _ => &self.form_elements,
        };
        map.values()
            .map(|st| self.form_item_state_marker(st))
            .collect()
    }

    fn form_collection_add(
        &mut self,
        kind: &str,
        parent: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let k = norm(kind);
        if let Some(part) = Self::form_collection_part(&k) {
            let base = if parent.trim().is_empty() {
                String::new()
            } else {
                format!("{}.{}", parent, part)
            };
            let explicit = args.iter().find_map(|v| match v {
                Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
                _ => None,
            });
            let short = match explicit {
                Some(n) => n,
                None => {
                    let mut counter = 1usize;
                    loop {
                        let prefix = if part == "Колонки" {
                            "Колонка"
                        } else {
                            "Кнопка"
                        };
                        let cand = format!("{}{}", prefix, counter);
                        let full = if base.is_empty() {
                            cand.clone()
                        } else {
                            format!("{}.{}", base, cand)
                        };
                        if !self.form_elements.contains_key(&norm(&full)) {
                            break cand;
                        }
                        counter += 1;
                    }
                }
            };
            let full = if base.is_empty() {
                short
            } else {
                format!("{}.{}", base, short)
            };
            let mut props = BTreeMap::new();
            props.insert(
                "типэлемента".into(),
                Value::String(
                    if part == "Колонки" {
                        "Колонка"
                    } else {
                        "КнопкаКоманднойПанели"
                    }
                    .into(),
                ),
            );
            self.form_elements.insert(
                norm(&full),
                FormItemState {
                    name: full.clone(),
                    kind: "ЭлементФормы".into(),
                    props,
                    actions: BTreeMap::new(),
                },
            );
            return self.form_item_marker("ЭлементФормы", &full);
        }
        let marker_kind = match k.as_str() {
            "командыформы" | "formcommands" => "КомандаФормы",
            "реквизитыформы" | "formattributes" => "РеквизитФормы",
            _ => "ЭлементФормы",
        };
        let mut props = BTreeMap::new();
        let name = if marker_kind == "ЭлементФормы" {
            let type_name = args
                .first()
                .map(|v| v.to_1c_string())
                .unwrap_or_else(|| "ПолеВвода".into());
            if !type_name.trim().is_empty() {
                props.insert("типэлемента".into(), Value::String(type_name));
            }
            match args.get(1).and_then(|v| match v {
                Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
                _ => None,
            }) {
                Some(n) => n,
                None => {
                    let mut i = self.form_elements.len() + 1;
                    loop {
                        let cand = format!("Элемент{}", i);
                        if !self.form_elements.contains_key(&norm(&cand)) {
                            break cand;
                        }
                        i += 1;
                    }
                }
            }
        } else {
            match args.iter().find_map(|v| match v {
                Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
                _ => None,
            }) {
                Some(n) => n,
                None => format!(
                    "{}{}",
                    if marker_kind == "КомандаФормы" {
                        "Команда"
                    } else {
                        "Реквизит"
                    },
                    self.form_items_map(marker_kind).len() + 1
                ),
            }
        };
        let key = norm(&name);
        self.form_items_map_mut(marker_kind).insert(
            key.clone(),
            FormItemState {
                name: name.clone(),
                kind: marker_kind.into(),
                props,
                actions: BTreeMap::new(),
            },
        );
        self.form_item_marker(marker_kind, &name)
    }

    fn form_collection_remove(
        &mut self,
        kind: &str,
        parent: &str,
        victim: &Value,
    ) -> Result<(), LangError> {
        let k = norm(kind);
        let name = marker_name(victim).trim().to_string();
        let raw = if name.is_empty() {
            victim.to_1c_string()
        } else {
            name
        };
        let key = if let Some(part) = Self::form_collection_part(&k) {
            let prefix = format!("{}.{}.", norm(parent), part.to_lowercase());
            if norm(&raw).starts_with(&prefix) {
                norm(&raw)
            } else {
                norm(&format!("{}{}", prefix, raw))
            }
        } else {
            norm(&raw)
        };
        match k.as_str() {
            "командыформы" | "formcommands" => {
                self.form_commands.remove(&key);
            }
            "реквизитыформы" | "formattributes" => {
                self.form_attributes.remove(&key);
            }
            _ => {
                self.form_elements.remove(&key);
            }
        }
        Ok(())
    }

    fn form_collection_clear(&mut self, kind: &str, parent: &str) {
        let k = norm(kind);
        if let Some(part) = Self::form_collection_part(&k) {
            let prefix = format!("{}.{}.", norm(parent), part.to_lowercase());
            self.form_elements
                .retain(|key, _| !key.starts_with(&prefix));
            return;
        }
        match k.as_str() {
            "командыформы" | "formcommands" => self.form_commands.clear(),
            "реквизитыформы" | "formattributes" => self.form_attributes.clear(),
            _ => self.form_elements.clear(),
        }
    }

    fn form_collection_index(&self, kind: &str, parent: &str, victim: &Value) -> f64 {
        let name = marker_name(victim).trim().to_string();
        let raw = if name.is_empty() {
            victim.to_1c_string()
        } else {
            name
        };
        let items = self.form_collection_items(kind, parent);
        items
            .iter()
            .position(|item| {
                let item_name = marker_name(item);
                names_eq(item_name, &raw)
                    || matches!(item, Value::Structure(s) if s.get("Имя").map(|v| names_eq(&v.to_1c_string(), &raw)).unwrap_or(false))
            })
            .map(|i| i as f64)
            .unwrap_or(-1.0)
    }

    /// Sets the owner used for modeled data locks (for tests with several
    /// virtual sessions; DB session user takes precedence when present).
    pub fn set_lock_owner(&mut self, owner: impl Into<String>) {
        self.lock_owner = owner.into();
    }

    /// User messages accumulated so far.
    pub fn messages(&self) -> &[Value] {
        &self.user_messages
    }

    fn effective_lock_owner(&self) -> String {
        if let Some(db) = &self.db {
            let user = db.session_user();
            if !user.trim().is_empty() {
                return user.to_string();
            }
        }
        self.lock_owner.clone()
    }

    /// Sets the execution context of the running code.
    pub fn set_context(&mut self, context: RoutineDirective) {
        self.context = context;
    }

    pub fn context(&self) -> RoutineDirective {
        self.context
    }

    /// Starts recording executed statements (see [`DebugTrace`]).
    pub fn enable_trace(&mut self) {
        if self.trace.is_none() {
            self.trace = Some(Vec::new());
        }
    }

    pub fn is_tracing(&self) -> bool {
        self.trace.is_some()
    }

    /// Attaches a debugger to be driven by statement execution.
    pub fn set_debugger(&mut self, debugger: Debugger) {
        self.debugger = Some(debugger);
    }

    pub fn debugger(&self) -> Option<&Debugger> {
        self.debugger.as_ref()
    }

    pub fn debugger_mut(&mut self) -> Option<&mut Debugger> {
        self.debugger.as_mut()
    }

    /// Registers a pause handler; call `Debugger::command` inside it to
    /// continue, step or stop.
    pub fn set_debug_hook(
        &mut self,
        hook: impl FnMut(&mut Debugger, &HashMap<String, Value>) + 'static,
    ) {
        self.debug_hook = Some(Box::new(hook));
    }

    /// Evaluates a conditional-breakpoint expression in the current frame.
    fn eval_debug_condition(&mut self, text: &str) -> bool {
        let Ok(expr) = crate::lang::parse_expression(text) else {
            return true;
        };
        match self.eval(&expr) {
            Ok(value) => value.truthy(),
            Err(_) => true,
        }
    }

    fn debug_statement(&mut self, line: usize) -> Result<(), LangError> {
        let Some(mut debugger) = self.debugger.take() else {
            return Ok(());
        };
        let paused = debugger.on_statement(line, |text| self.eval_debug_condition(text));
        if paused {
            let locals = self.current_frame_snapshot();
            if let Some(hook) = self.debug_hook.as_mut() {
                hook(&mut debugger, &locals);
            }
        }
        let stopped = debugger.is_stopped();
        let still_paused = debugger.is_paused();
        self.debugger = Some(debugger);
        if stopped {
            return Err(LangError::Runtime("отладка остановлена".into()));
        }
        if still_paused {
            return Err(LangError::Runtime(
                "отладчик остался на паузе без команды продолжения".into(),
            ));
        }
        Ok(())
    }

    /// Stops tracing and returns the recorded steps.
    pub fn take_trace(&mut self) -> DebugTrace {
        DebugTrace {
            entries: self.trace.take().unwrap_or_default(),
        }
    }

    pub fn into_result(mut self) -> RunResult {
        let globals: BTreeMap<String, Value> = self
            .frames
            .first_mut()
            .map(|f| f.drain().collect())
            .unwrap_or_default();
        RunResult {
            output: self.output,
            globals,
            messages: self.user_messages,
        }
    }

    pub fn run(&mut self, module: &Module) -> Result<(), LangError> {
        for f in &module.functions {
            self.funcs.insert(norm(&f.name), f.clone());
        }
        for v in &module.vars {
            self.frames[0].entry(norm(v)).or_insert(Value::Undefined);
        }
        if let Some(debugger) = self.debugger.as_mut() {
            if debugger.depth() == 0 {
                debugger.enter_routine(None, 1);
            }
        }
        match self.exec_block(&module.body)? {
            Flow::None | Flow::Return(_) => Ok(()),
            Flow::Break | Flow::Continue => {
                Err(LangError::Runtime("Прервать/Продолжить вне цикла".into()))
            }
        }
    }

    /// Run a module with a read-only `Db` context available to query objects.
    /// The DB is snapshotted (cloned) for the module run; data write methods
    /// raise a runtime error in this mode.
    pub fn run_with_db(&mut self, db: &Db, module: &Module) -> Result<(), LangError> {
        self.db = Some(db.clone());
        self.db_writable = false;
        let result = self.run(module);
        self.db = None;
        self.db_writable = false;
        result
    }

    /// Run a module with a mutable working copy of `db`. On success the
    /// working copy is committed back to `db`; on any error it is discarded,
    /// leaving the original `db` unchanged.
    pub fn run_with_db_mut(&mut self, db: &mut Db, module: &Module) -> Result<(), LangError> {
        self.db = Some(db.clone());
        self.db_writable = true;
        let result = self.run(module);
        let working = self.db.take();
        self.db_writable = false;
        match result {
            Ok(()) => {
                if let Some(working) = working {
                    *db = working;
                }
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// Run one document object module event against `db` (called by
    /// [`crate::core::Db`] on write/posting when a module is attached).
    ///
    /// `ЭтотОбъект`/`ThisObject` is bound to `doc`, the module body executes
    /// first (modeled: 1C runs it once when the object is created, here it runs
    /// before every event) and then the handler (`ПередЗаписью`, `ПриЗаписи`
    /// or `ОбработкаПроведения`; English aliases accepted) if it is defined.
    /// For events that have `Отказ` in 1C 8.3 it starts as `Ложь`; its value
    /// after the handler is returned as `cancel`.
    ///
    /// Modeled: `Отказ` is read back from the handler frame, so passing it to
    /// another procedure that sets it is not propagated (no by-reference
    /// arguments). Runtime errors carry no source line because the AST stores
    /// no spans; parse errors do.
    ///
    /// Db changes made by the module are committed to `db` on success and
    /// discarded on error.
    pub fn run_document_event(
        db: &mut Db,
        doc_type: &str,
        doc: &DocumentObject,
        module_source: &str,
        event: DocumentEvent,
    ) -> Result<DocumentEventOutcome, LangError> {
        let module = super::parser::parse_module(module_source).map_err(LangError::Parse)?;
        let meta = db
            .config
            .object(doc_type)
            .cloned()
            .ok_or_else(|| LangError::Runtime(format!("документ не найден: {}", doc_type)))?;
        let mut interp = Interp::new();
        interp.db = Some(db.clone());
        interp.db_writable = true;
        let id = interp.register_document_state(&meta, doc);
        interp
            .frames[0]
            .insert(norm("ЭтотОбъект"), Value::DocumentObject(id));
        interp
            .frames[0]
            .insert(norm("ThisObject"), Value::DocumentObject(id));
        for f in &module.functions {
            interp.funcs.insert(norm(&f.name), f.clone());
        }
        for v in &module.vars {
            interp.frames[0].entry(norm(v)).or_insert(Value::Undefined);
        }
        match interp.exec_block(&module.body)? {
            Flow::None | Flow::Return(_) => {}
            Flow::Break | Flow::Continue => {
                return Err(LangError::Runtime("Прервать/Продолжить вне цикла".into()))
            }
        }
        let handler = event
            .aliases()
            .iter()
            .find_map(|name| interp.funcs.get(&norm(name)).cloned());
        let mut cancel = false;
        if let Some(f) = handler {
            let cancel_param = f.params.first().map(|p| norm(p));
            let mut frame = HashMap::new();
            for (i, p) in f.params.iter().enumerate() {
                // 1C 8.3: only ПередЗаписью and ОбработкаПроведения get Отказ.
                let value = if i == 0 && event.passes_cancel() {
                    Value::Bool(false)
                } else {
                    Value::Undefined
                };
                frame.insert(norm(p), value);
            }
            interp.frames.push(frame);
            let result = interp.exec_block(&f.body);
            let final_frame = interp.frames.pop().unwrap_or_default();
            result?;
            if event.passes_cancel() {
                if let Some(param) = cancel_param {
                    cancel = final_frame
                        .get(&param)
                        .map(|v| v.truthy())
                        .unwrap_or(false);
                }
            }
        }
        let document = interp.document_state_to_object(id)?;
        if let Some(working) = interp.db.take() {
            *db = working;
        }
        Ok(DocumentEventOutcome { document, cancel })
    }

    /// Run one server form event (`ПриСозданииНаСервере`, `ПриЧтенииНаСервере`,
    /// `ПередЗаписьюНаСервере`, `ПриЗаписиНаСервере`, `ПослеЗаписиНаСервере`
    /// or `ПриОткрытии`) against a **read-only** copy of `db` (constructor /
    /// form opening phase). Handlers attempting to write data get a runtime
    /// error. The handler may modify the owner object and form variables; the
    /// resulting state is returned in [`FormEventOutcome`].
    pub fn run_form_event(
        db: &Db,
        input: FormEventInput,
        module_source: &str,
        event: FormEvent,
    ) -> Result<FormEventOutcome, LangError> {
        let mut interp = Interp::new();
        interp.db = Some(db.clone());
        interp.db_writable = false;
        interp.run_form_module_proc(&input, module_source, Some(event), None)
    }

    /// Run one server form event with a writable working copy of `db`. The
    /// working copy is committed back to `db` only when the handler succeeds
    /// and does not set `Отказ` (cancel rolls the transaction back).
    pub fn run_form_event_mut(
        db: &mut Db,
        input: FormEventInput,
        module_source: &str,
        event: FormEvent,
    ) -> Result<FormEventOutcome, LangError> {
        let mut interp = Interp::new();
        interp.db = Some(db.clone());
        interp.db_writable = true;
        let outcome = interp.run_form_module_proc(&input, module_source, Some(event), None)?;
        if !outcome.cancel {
            if let Some(working) = interp.db.take() {
                *db = working;
            }
        }
        Ok(outcome)
    }

    /// Run a user form command handler procedure (`Команда...`) with a
    /// writable working copy of `db`; commits only on success.
    pub fn run_form_procedure(
        db: &mut Db,
        input: FormEventInput,
        module_source: &str,
        procedure: &str,
    ) -> Result<FormEventOutcome, LangError> {
        let mut interp = Interp::new();
        interp.db = Some(db.clone());
        interp.db_writable = true;
        let outcome =
            interp.run_form_module_proc(&input, module_source, None, Some(procedure))?;
        if !outcome.cancel {
            if let Some(working) = interp.db.take() {
                *db = working;
            }
        }
        Ok(outcome)
    }

    /// Shared runner for form event handlers and command procedures.
    ///
    /// Binds `ЭтотОбъект`/`ThisObject`/`Объект`/`Object` to the document or
    /// catalog object state, form variables into the module frame (lowercase
    /// 1C names), executes the module body once, then the handler with
    /// parameters bound by convention names:
    /// `Отказ`/`Cancel` = `Ложь`, `ТекущийОбъект`/`CurrentObject` = object,
    /// `СтандартнаяОбработка`/`StandardProcessing` = `Истина`,
    /// `ПараметрыЗаписи`/`WriteParameters` and `Команда`/`Command` =
    /// `Неопределено` (modeled: no command/write-parameters object yet).
    fn run_form_module_proc(
        &mut self,
        input: &FormEventInput,
        module_source: &str,
        event: Option<FormEvent>,
        procedure: Option<&str>,
    ) -> Result<FormEventOutcome, LangError> {
        let module = super::parser::parse_module(module_source).map_err(LangError::Parse)?;
        let meta = self
            .db
            .as_ref()
            .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?
            .config
            .objects
            .iter()
            .find(|o| o.kind == input.object_kind && names_eq(&o.name, &input.object_name))
            .cloned()
            .ok_or_else(|| {
                LangError::Runtime(format!("объект не найден: {}", input.object_name))
            })?;

        let (object_value, object_id) = match input.object_kind {
            ObjectKind::Document => {
                let doc = input.document.clone().unwrap_or_default();
                let id = self.register_document_state(&meta, &doc);
                (Value::DocumentObject(id), id)
            }
            ObjectKind::Catalog => {
                let item = input.catalog.clone().unwrap_or(CatalogItem {
                    code: String::new(),
                    description: String::new(),
                    attrs: BTreeMap::new(),
                    marked: false,
                    tabular: BTreeMap::new(),
                });
                let id = self.register_catalog_state(&meta, &item);
                (Value::CatalogObject(id), id)
            }
            _ => {
                return Err(LangError::Runtime(format!(
                    "форма для объекта типа {:?} не поддерживается",
                    input.object_kind
                )))
            }
        };

        for f in &module.functions {
            self.funcs.insert(norm(&f.name), f.clone());
        }
        for v in &module.vars {
            self.frames[0].entry(norm(v)).or_insert(Value::Undefined);
        }
        for (k, v) in &input.variables {
            self.frames[0].insert(norm(k), v.clone());
        }
        for alias in ["этотобъект", "thisobject", "объект", "object"] {
            self.frames[0].insert(alias.to_string(), object_value.clone());
        }
        match self.exec_block(&module.body)? {
            Flow::None | Flow::Return(_) => {}
            Flow::Break | Flow::Continue => {
                return Err(LangError::Runtime("Прервать/Продолжить вне цикла".into()))
            }
        }

        let handler = if let Some(event) = event {
            event
                .aliases()
                .iter()
                .find_map(|name| self.funcs.get(&norm(name)).cloned())
        } else if let Some(procedure) = procedure {
            Some(self.funcs.get(&norm(procedure)).cloned().ok_or_else(|| {
                LangError::Runtime(format!("процедура не найдена: {}", procedure))
            })?)
        } else {
            None
        };

        let mut cancel = false;
        if let Some(f) = handler {
            let mut frame = HashMap::new();
            let mut cancel_key = None;
            for p in &f.params {
                let key = norm(p);
                let value = match key.as_str() {
                    "отказ" | "cancel" => {
                        cancel_key = Some(key.clone());
                        Value::Bool(false)
                    }
                    "текущийобъект" | "currentobject" => object_value.clone(),
                    "стандартнаяобработка" | "standardprocessing" => Value::Bool(true),
                    _ => Value::Undefined,
                };
                frame.insert(key, value);
            }
            self.frames.push(frame);
            let result = self.exec_block(&f.body);
            let final_frame = self.frames.pop().unwrap_or_default();
            result?;
            if event.map(|e| e.passes_cancel()).unwrap_or(false) {
                if let Some(key) = cancel_key {
                    cancel = final_frame
                        .get(&key)
                        .map(|v| v.truthy())
                        .unwrap_or(false);
                }
            }
        }

        let (document, catalog) = match input.object_kind {
            ObjectKind::Document => (Some(self.document_state_to_object(object_id)?), None),
            ObjectKind::Catalog => (None, Some(self.catalog_state_to_item(object_id)?)),
            _ => (None, None),
        };
        let mut variables: BTreeMap<String, Value> = self.frames[0]
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for alias in ["этотобъект", "thisobject", "объект", "object"] {
            variables.remove(alias);
        }
        Ok(FormEventOutcome {
            document,
            catalog,
            variables,
            cancel,
        })
    }

    // ---- Variable access --------------------------------------------------

    fn current_frame_snapshot(&self) -> HashMap<String, Value> {
        if let Some(ctx) = self.common_stack.last() {
            let mut out = HashMap::new();
            if let Some(vars) = self.common_module_vars.get(&ctx.key) {
                out.extend(vars.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
            if let Some(frame) = ctx.frames.last() {
                out.extend(frame.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
            out
        } else {
            self.frames.last().cloned().unwrap_or_default()
        }
    }

    fn frame_depth(&self) -> usize {
        if let Some(ctx) = self.common_stack.last() {
            self.frames.len().saturating_sub(1) + ctx.frames.len()
        } else {
            self.frames.len().saturating_sub(1)
        }
    }

    fn get_var(&self, name: &str) -> Option<Value> {
        let key = norm(name);
        if let Some(ctx) = self.common_stack.last() {
            for frame in ctx.frames.iter().rev() {
                if let Some(v) = frame.get(&key) {
                    return Some(v.clone());
                }
            }
            return self
                .common_module_vars
                .get(&ctx.key)
                .and_then(|vars| vars.get(&key))
                .cloned();
        }
        for frame in self.frames.iter().rev() {
            if let Some(v) = frame.get(&key) {
                return Some(v.clone());
            }
        }
        None
    }

    fn set_var(&mut self, name: &str, value: Value) {
        let key = norm(name);
        if let Some(module_key) = self.common_stack.last().map(|ctx| ctx.key.clone()) {
            if let Some(ctx) = self.common_stack.last_mut() {
                if let Some(frame) = ctx.frames.last_mut() {
                    if let Some(slot) = frame.get_mut(&key) {
                        *slot = value;
                        return;
                    }
                }
            }
            if let Some(vars) = self.common_module_vars.get_mut(&module_key) {
                if let Some(slot) = vars.get_mut(&key) {
                    *slot = value;
                    return;
                }
            }
            if let Some(ctx) = self.common_stack.last_mut() {
                if let Some(frame) = ctx.frames.last_mut() {
                    frame.insert(key, value);
                }
            }
            return;
        }
        if self.frames.len() == 1 {
            self.frames[0].insert(key, value);
            return;
        }
        let top_has = self.frames.last().unwrap().contains_key(&key);
        let global_has = self.frames[0].contains_key(&key);
        if top_has {
            self.frames.last_mut().unwrap().insert(key, value);
        } else if global_has {
            self.frames[0].insert(key, value);
        } else {
            self.frames.last_mut().unwrap().insert(key, value);
        }
    }

    fn declare(&mut self, name: &str) {
        let key = norm(name);
        if let Some(ctx) = self.common_stack.last_mut() {
            if let Some(frame) = ctx.frames.last_mut() {
                frame.entry(key).or_insert(Value::Undefined);
            }
            return;
        }
        let top = self.frames.last_mut().unwrap();
        top.entry(key).or_insert(Value::Undefined);
    }

    fn var_mut(&mut self, name: &str) -> Option<&mut Value> {
        let key = norm(name);
        if let Some(module_key) = self.common_stack.last().map(|ctx| ctx.key.clone()) {
            if let Some(ctx) = self.common_stack.last_mut() {
                for frame in ctx.frames.iter_mut().rev() {
                    if let Some(v) = frame.get_mut(&key) {
                        return Some(v);
                    }
                }
            }
            return self
                .common_module_vars
                .get_mut(&module_key)
                .and_then(|vars| vars.get_mut(&key));
        }
        for frame in self.frames.iter_mut().rev() {
            if let Some(v) = frame.get_mut(&key) {
                return Some(v);
            }
        }
        None
    }

    // ---- Statements -------------------------------------------------------

    fn exec_block(&mut self, stmts: &[Stmt]) -> Result<Flow, LangError> {
        for s in stmts {
            match self.exec_stmt(s)? {
                Flow::None => {}
                other => return Ok(other),
            }
        }
        Ok(Flow::None)
    }

    fn tick(&mut self) -> Result<(), LangError> {
        self.steps += 1;
        if self.steps > self.max_steps {
            Err(LangError::Runtime(
                "превышен лимит шагов выполнения (возможен бесконечный цикл)".into(),
            ))
        } else {
            Ok(())
        }
    }

    fn exec_stmt(&mut self, stmt: &Stmt) -> Result<Flow, LangError> {
        self.tick()?;
        match stmt {
            Stmt::Located(line, inner) => {
                self.debug_statement(*line)?;
                if self.trace.is_some() {
                    let locals: BTreeMap<String, Value> = self
                        .current_frame_snapshot()
                        .into_iter()
                        .collect();
                    let entry = TraceEntry {
                        line: *line,
                        routine: self.current_routine.clone(),
                        depth: self.frame_depth(),
                        locals,
                    };
                    if let Some(trace) = self.trace.as_mut() {
                        trace.push(entry);
                    }
                }
                self.exec_stmt(inner)
            }
            Stmt::VarDecl(names) => {
                for n in names {
                    self.declare(n);
                }
                Ok(Flow::None)
            }
            Stmt::Assign { target, value } => {
                // 1C knows all local assignment targets statically: `А = <expr>`
                // declares `А` before the right-hand side is evaluated. This
                // matters when the RHS fails inside `Попытка` and the variable
                // is tested as `А = Неопределено` in the handler.
                if let LValue::Var(name) = target {
                    if self.get_var(name).is_none() {
                        self.declare(name);
                    }
                }
                let v = self.eval(value)?;
                self.assign(target, v)?;
                Ok(Flow::None)
            }
            Stmt::ExprStmt(e) => {
                self.eval(e)?;
                Ok(Flow::None)
            }
            Stmt::If {
                branches,
                else_branch,
            } => {
                for (cond, body) in branches {
                    if self.eval(cond)?.truthy() {
                        return self.exec_block(body);
                    }
                }
                self.exec_block(else_branch)
            }
            Stmt::While { cond, body } => {
                loop {
                    self.tick()?;
                    if !self.eval(cond)?.truthy() {
                        break;
                    }
                    match self.exec_block(body)? {
                        Flow::None | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                    }
                }
                Ok(Flow::None)
            }
            Stmt::ForEach { var, iter, body } => {
                let items = match self.eval(iter)? {
                    Value::Array(a) => a,
                    Value::Structure(s) => {
                        let collection_kind = s
                            .get(MARKER_KEY)
                            .and_then(|v| v.as_str())
                            .map(|k| norm(k))
                            .unwrap_or_default();
                        let iter_items = matches!(
                            collection_kind.as_str(),
                            "метаданныеколлекция"
                                | "метаданныеподсистемы"
                                | "метаданныеопределяемыетипы"
                                | "метаданныеобщиемодули"
                                | "списокзначений"
                                | "строкидеревазначений"
                                | "колонкидеревазначений"
                                | "списокузловdom"
                                | "коллекцияатрибутовdom"
                        );
                        if matches!(
                            collection_kind.as_str(),
                            "элементыформы"
                                | "formitems"
                                | "командыформы"
                                | "formcommands"
                                | "реквизитыформы"
                                | "formattributes"
                                | "колонкиэлементаформы"
                                | "formitemcolumns"
                                | "кнопкиформы"
                                | "formbuttons"
                        ) {
                            let own = s
                                .get(NAME_KEY)
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            self.form_collection_items(&collection_kind, &own)
                        } else if collection_kind == "фиксированнаяструктура" {
                            let mut out = Vec::new();
                            for (k, v) in &s {
                                if !k.starts_with('\u{1}') {
                                    out.push(v.clone());
                                }
                            }
                            out
                        } else if iter_items {
                            if collection_kind == "строкадеревазначений" {
                                Vec::new()
                            } else if collection_kind == "списокзначений" {
                                self.marker_collection_items(&s)
                            } else if collection_kind == "строкидеревазначений" {
                                self.marker_collection_items(&s)
                            } else if collection_kind == "колонкидеревазначений" {
                                self.marker_collection_items(&s)
                            } else if collection_kind == "списокузловdom"
                                || collection_kind == "коллекцияатрибутовdom"
                            {
                                self.marker_collection_items(&s)
                            } else {
                                match s.get(ITEMS_KEY) {
                                    Some(Value::Array(items)) => items.clone(),
                                    _ => Vec::new(),
                                }
                            }
                        } else {
                            s.into_values().collect()
                        }
                    }
                    // 1C: `Для Каждого Ключ Из Соответствие` iterates keys.
                    Value::Map(m) => m.into_iter().map(|(k, _)| k).collect(),
                    // 1C: iterating a value table yields row handles.
                    Value::ValueTable(id) => {
                        let n = self
                            .value_tables
                            .get(id)
                            .map(|t| t.rows.len())
                            .unwrap_or(0);
                        let mut items = Vec::with_capacity(n);
                        for row in 0..n {
                            let handle = self.value_table_rows.len();
                            self.value_table_rows.push(ValueTableRowState {
                                table_id: id,
                                row,
                            });
                            items.push(Value::ValueTableRow(handle));
                        }
                        items
                    }
                    // 1C: iterating a tabular section yields row handles.
                    Value::TabularSection(id) => {
                        let (doc_id, section) = self.section_parts(id)?;
                        let n = self
                            .document_objects
                            .get(doc_id)
                            .and_then(|d| d.sections.get(&section))
                            .map(|r| r.len())
                            .unwrap_or(0);
                        let mut items = Vec::with_capacity(n);
                        for row in 0..n {
                            let handle = self.tab_rows.len();
                            self.tab_rows.push(TabularRowState {
                                doc_id,
                                section: section.clone(),
                                row,
                            });
                            items.push(Value::TabularRow(handle));
                        }
                        items
                    }
                    other => {
                        return Err(LangError::Runtime(format!(
                            "Для Каждого: значение не является коллекцией ({})",
                            other
                        )))
                    }
                };
                for item in items {
                    self.set_var(var, item);
                    match self.exec_block(body)? {
                        Flow::None | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                    }
                }
                Ok(Flow::None)
            }
            Stmt::ForRange {
                var,
                start,
                end,
                body,
            } => {
                let a = self.eval_number(start)?;
                let b = self.eval_number(end)?;
                let mut x = a;
                if a <= b {
                    while x <= b {
                        self.tick()?;
                        self.set_var(var, Value::Number(x));
                        match self.exec_block(body)? {
                            Flow::None | Flow::Continue => {}
                            Flow::Break => break,
                            Flow::Return(v) => return Ok(Flow::Return(v)),
                        }
                        x += 1.0;
                    }
                }
                Ok(Flow::None)
            }
            Stmt::Return(opt) => {
                let v = match opt {
                    Some(e) => self.eval(e)?,
                    None => Value::Undefined,
                };
                Ok(Flow::Return(v))
            }
            Stmt::Break => Ok(Flow::Break),
            Stmt::Continue => Ok(Flow::Continue),
            Stmt::Try { body, handler } => match self.exec_block(body) {
                Ok(flow) => Ok(flow),
                Err(LangError::Runtime(msg)) => {
                    // Expose the caught error to ОписаниеОшибки/
                    // ИнформацияОбОшибке inside the handler only; a nested
                    // try restores the outer error when its handler ends.
                    let previous = self.last_error.replace(msg);
                    let result = self.exec_block(handler);
                    self.last_error = previous;
                    result
                }
                Err(e) => Err(e),
            },
            Stmt::Raise(args) => {
                // Evaluate all arguments left-to-right (they may have side
                // effects); the first one carries the error text.
                let mut message = None;
                for (idx, e) in args.iter().enumerate() {
                    let value = self.eval(e)?;
                    if idx == 0 {
                        message = Some(value.to_1c_string());
                    }
                }
                let msg = match message {
                    Some(m) => m,
                    None => self
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "ВызватьИсключение".to_string()),
                };
                Err(LangError::Runtime(msg))
            }
        }
    }

    fn assign(&mut self, target: &LValue, value: Value) -> Result<(), LangError> {
        match target {
            LValue::Var(name) => {
                self.set_var(name, value);
                Ok(())
            }
            LValue::Field { target, name } => {
                if let Some((root, path)) = expr_field_chain(target) {
                    let mut assigned = false;
                    if let Some(slot) = self.var_mut(&root) {
                        if matches!(slot, Value::Structure(_)) {
                            assigned = assign_nested_structure_field(
                                slot,
                                &path,
                                name,
                                value.clone(),
                            )?;
                        }
                    }
                    if assigned {
                        return Ok(());
                    }
                }
                let t = self.eval(target)?;
                self.assign_property(&t, name, value)
            }
            LValue::Index { target, index } => {
                if let Expr::Var(var) = target.as_ref() {
                    let idx = self.eval(index)?;
                    // Object handles (value table rows, tabular section rows)
                    // are mutated through the interpreter registries.
                    if let Some(handle @ (Value::ValueTableRow(_) | Value::TabularRow(_))) =
                        self.get_var(var)
                    {
                        return self.assign_index(&handle, idx, value);
                    }
                    if let Some(handle) = self.get_var(var) {
                        if let Some(kind) = marker_kind(&handle) {
                            if matches!(
                                norm(kind).as_str(),
                                "строкадеревазначений"
                                    | "элементсписказначений"
                                    | "фиксированнаяструктура"
                                    | "уникальныйидентификатор"
                                    | "буфердвоичныхданных"
                            ) {
                                return self.assign_index(&handle, idx, value);
                            }
                        }
                    }
                    if !self.frames.iter().any(|f| f.contains_key(&norm(var))) {
                        match norm(var).as_str() {
                            "параметрысеанса" | "sessionparameters" => {
                                let key = idx.to_1c_string();
                                self.session_params.insert(norm(&key), value);
                                return Ok(());
                            }
                            "параметры" | "parameters" => {
                                let key = idx.to_1c_string();
                                self.set_form_parameter(&key, value);
                                return Ok(());
                            }
                            _ => {}
                        }
                    }
                    let slot = self
                        .var_mut(var)
                        .ok_or_else(|| LangError::Runtime(format!("переменная не найдена: {}", var)))?;
                    match (slot, idx) {
                        (Value::Array(a), Value::Number(n)) => {
                            let i = n as isize;
                            if i < 0 || i as usize >= a.len() {
                                return Err(LangError::Runtime(format!(
                                    "индекс {} вне границ массива (размер {})",
                                    i,
                                    a.len()
                                )));
                            }
                            a[i as usize] = value;
                            Ok(())
                        }
                        (Value::Structure(s), Value::String(k)) => {
                            s.insert(k, value);
                            Ok(())
                        }
                        (Value::Map(m), key @ (Value::String(_) | Value::Number(_))) => {
                            map_insert(m, key, value);
                            Ok(())
                        }
                        _ => Err(LangError::Runtime(
                            "присваивание по индексу поддерживается для Массив[число], Структура[\"ключ\"] и Соответствие[ключ]".into(),
                        )),
                    }
                } else {
                    let t = self.eval(target)?;
                    let idx = self.eval(index)?;
                    self.assign_index(&t, idx, value)
                }
            }
        }
    }

    // ---- Expressions ------------------------------------------------------

    fn eval_number(&mut self, e: &Expr) -> Result<f64, LangError> {
        match self.eval(e)? {
            Value::Number(n) => Ok(n),
            other => Err(LangError::Runtime(format!(
                "ожидалось число, получено {}",
                other
            ))),
        }
    }

    fn eval(&mut self, expr: &Expr) -> Result<Value, LangError> {
        match expr {
            Expr::Number(n) => Ok(Value::Number(*n)),
            Expr::Str(s) => Ok(Value::String(s.clone())),
            Expr::DateLit(s) => Ok(parse_date_literal(s)),
            Expr::Bool(b) => Ok(Value::Bool(*b)),
            Expr::Undefined => Ok(Value::Undefined),
            Expr::Null => Ok(Value::Null),
            Expr::Var(name) => {
                if let Some(v) = self.get_var(name) {
                    return Ok(v);
                }
                match norm(name).as_str() {
                    "справочники" | "catalogs" => {
                        self.require_db()?;
                        Ok(Value::CatalogsRoot)
                    }
                    "документы" | "documents" => {
                        self.require_db()?;
                        Ok(Value::DocumentsRoot)
                    }
                    "перечисления" | "enumerations" => Ok(marker_object("Перечисления")),
                    "константы" | "constants" => Ok(marker_object("Константы")),
                    "регистрысведений" | "informationregisters" => {
                        Ok(marker_object("РегистрыСведений"))
                    }
                    "регистрынакопления" | "accumulationregisters" => {
                        Ok(marker_object("РегистрыНакопления"))
                    }
                    "регистрыбухгалтерии" | "accountingregisters" => {
                        Ok(marker_object("РегистрыБухгалтерии"))
                    }
                    "регистрырасчета" | "calculationregisters" => {
                        Ok(marker_object("РегистрыРасчета"))
                    }
                    "отчеты" | "reports" => Ok(marker_object("Отчеты")),
                    "обработки" | "dataprocessors" => Ok(marker_object("Обработки")),
                    "планысчетов" | "chartsofaccounts" => Ok(marker_object("ПланыСчетов")),
                    "планывидовхарактеристик" | "chartsofcharacteristictypes" => {
                        Ok(marker_object("ПланыВидовХарактеристик"))
                    }
                    "планывидоврасчета" | "chartsofcalculationtypes" => {
                        Ok(marker_object("ПланыВидовРасчета"))
                    }
                    "планыобмена" | "exchangeplans" => Ok(marker_object("ПланыОбмена")),
                    "журналыдокументов" | "documentjournals" => {
                        Ok(marker_object("ЖурналыДокументов"))
                    }
                    "бизнеспроцессы" | "businessprocesses" => {
                        Ok(marker_object("БизнесПроцессы"))
                    }
                    "задачи" | "tasks" => Ok(marker_object("Задачи")),
                    "критерииотбора" | "filtercriteria" => {
                        Ok(marker_object("КритерииОтбора"))
                    }
                    "последовательности" | "sequences" => {
                        Ok(marker_object("Последовательности"))
                    }
                    "внешниисточникиданных" | "externaldatasources" => {
                        Ok(marker_object("ВнешниеИсточникиДанных"))
                    }
                    "фабрикаxdto" | "фабрикахдто" | "xdtofactory" => {
                        Ok(marker_object("ФабрикаXDTO"))
                    }
                    "сериализаторxdto" | "сериализаторхдто" | "xdtoserializer" => {
                        Ok(marker_object("СериализаторXDTO"))
                    }
                    "метаданные" | "metadata" => Ok(marker_object("Метаданные")),
                    "параметрысеанса" | "sessionparameters" => {
                        Ok(marker_object("ПараметрыСеанса"))
                    }
                    "символы" | "symbols" => Ok(marker_object("Символы")),
                    "хранилищеобщихнастроек"
                    | "commonstoragesettings"
                    | "commonsettingsstorage" => Ok(named_marker(
                        "ХранилищеОбщихНастроек",
                        "ХранилищеОбщихНастроек",
                    )),
                    "хранилищесистемныхнастроек"
                    | "systemsettingsstorage"
                    | "systemstoragesettings" => Ok(named_marker(
                        "ХранилищеСистемныхНастроек",
                        "ХранилищеСистемныхНастроек",
                    )),
                    "параметрыприложения" | "applicationsettings" => {
                        Ok(marker_object("ПараметрыПриложения"))
                    }
                    "способкодированиястроки" | "stringencodingmethod" => Ok(named_marker(
                        "Перечисление",
                        "СпособКодированияСтроки",
                    )),
                    "категорияошибки" | "errorcategory" => Ok(named_marker(
                        "Перечисление",
                        "КатегорияОшибки",
                    )),
                    "видсравнения" | "comparisontype" => {
                        Ok(named_marker("Перечисление", "ВидСравнения"))
                    }
                    "направлениепоиска" | "searchdirection" => {
                        Ok(named_marker("Перечисление", "НаправлениеПоиска"))
                    }
                    "скоростьклиентскогосоединения" | "clientconnectionspeed" => {
                        Ok(Value::Number(0.0))
                    }
                    "режимдиалогавыборафайла" | "filedialogmode" => {
                        Ok(named_marker("Перечисление", "РежимДиалогаВыбораФайла"))
                    }
                    "режимоткрытияокна" | "windowopeningmode" => {
                        Ok(named_marker("Перечисление", "РежимОткрытияОкна"))
                    }
                    "режимзапускаклиентскогоприложения" | "clientapplicationrunmode" => {
                        Ok(named_marker("Перечисление", "РежимЗапускаКлиентскогоПриложения"))
                    }
                    "режимиспользованиямодальности" | "usemodality" => {
                        Ok(named_marker("Перечисление", "РежимИспользованияМодальности"))
                    }
                    "кодвозвратадиалога" | "dialogreturncode" => {
                        Ok(named_marker("Перечисление", "КодВозвратаДиалога"))
                    }
                    "режимдиалогавопрос" | "questiondialogmode" => {
                        Ok(named_marker("Перечисление", "РежимДиалогаВопрос"))
                    }
                    "направлениесортировки" | "sortdirection" => {
                        Ok(named_marker("Перечисление", "НаправлениеСортировки"))
                    }
                    "режимсортировки" | "sortmode" => {
                        Ok(named_marker("Перечисление", "РежимСортировки"))
                    }
                    "видлинии" | "linetype" => {
                        Ok(named_marker("Перечисление", "ВидЛинии"))
                    }
                    "видграницы" | "bordertype" => {
                        Ok(named_marker("Перечисление", "ВидГраницы"))
                    }
                    "типузлаxml" | "xmlnodetype" => {
                        Ok(named_marker("Перечисление", "ТипУзлаXML"))
                    }
                    "типузлаdom" | "domnodetype" => {
                        Ok(named_marker("Перечисление", "ТипУзлаDOM"))
                    }
                    "позициявпотоке" | "streamposition" => {
                        Ok(named_marker("Перечисление", "ПозицияВПотоке"))
                    }
                    "кодировкатекста" | "textencoding" => {
                        Ok(named_marker("Перечисление", "КодировкаТекста"))
                    }
                    "порядокбайтов" | "byteorder" => {
                        Ok(named_marker("Перечисление", "ПорядокБайтов"))
                    }
                    "типрезультатаdomxpath" | "domxpathresulttype" => {
                        Ok(named_marker("Перечисление", "ТипРезультатаDOMXPath"))
                    }
                    "форматдатыjson" | "jsondateformat" => {
                        Ok(named_marker("Перечисление", "ФорматДатыJSON"))
                    }
                    "переносстрокjson" | "jsonlineterminator" => {
                        Ok(named_marker("Перечисление", "ПереносСтрокJSON"))
                    }
                    "способзаписиjson" | "jsonwritemethod" => {
                        Ok(named_marker("Перечисление", "СпособЗаписиJSON"))
                    }
                    "настройкисериализацииjson" | "jsonserializationsettings" => {
                        Ok(named_marker("Объект", "НастройкиСериализацииJSON"))
                    }
                    "пользователиинформационнойбазы" | "infobaseusers" => Ok(named_marker(
                        "ПользователиИнформационнойБазы",
                        "ПользователиИнформационнойБазы",
                    )),
                    "этаформа" | "thisform" => Ok(self.form_marker()),
                    "имяформы" | "formname" => Ok(Value::String(self.form_name.clone())),
                    "элементы" | "элементыформы" | "formitems" | "formelements" => {
                        Ok(self.form_collection_marker("ЭлементыФормы"))
                    }
                    "команды" | "командыформы" | "formcommands" => {
                        Ok(self.form_collection_marker("КомандыФормы"))
                    }
                    "реквизиты" | "реквизитыформы" | "formattributes" => {
                        Ok(self.form_collection_marker("РеквизитыФормы"))
                    }
                    "параметры" | "parameters" => Ok(self.form_parameters_marker()),
                    "библиотекакартинок" | "picturelibrary" => {
                        Ok(marker_object("БиблиотекаКартинок"))
                    }
                    "обработкаобъект" | "dataprocessorobject"
                    | "отчетобъект" | "reportobject" => Ok(self.form_object_marker()),
                    "регламентныезадания" | "scheduledjobs" => {
                        Ok(marker_object("РегламентныеЗадания"))
                    }
                    "типкнопкикоманднойпанели" | "buttontypeofcommandbar" => {
                        Ok(named_marker("Перечисление", "ТипКнопкиКоманднойПанели"))
                    }
                    "отображениекнопкикоманднойпанели"
                    | "buttonrepresentationofcommandbar" => Ok(named_marker(
                        "Перечисление",
                        "ОтображениеКнопкиКоманднойПанели",
                    )),
                    "цветастиля" | "stylecolors" => {
                        Ok(named_marker("ЦветаСтиля", "ЦветаСтиля"))
                    }
                    "webцвета" | "webcolors" => {
                        Ok(named_marker("WebЦвета", "WebЦвета"))
                    }
                    "клавиша" | "key" => Ok(named_marker("Перечисление", "Клавиша")),
                    "типкнопки" | "buttontype" => {
                        Ok(named_marker("Перечисление", "ТипКнопки"))
                    }
                    "этотобъект" | "thisobject" => Ok(self.form_object_marker()),
                    "этотменеджер" | "thismanager" => Ok(Value::Undefined),
                    _ => Err(LangError::Runtime(format!(
                        "переменная не определена: {}",
                        name
                    ))),
                }
            }
            Expr::Await(inner) => self.eval(inner),
            Expr::Unary { op, expr } => {
                let v = self.eval(expr)?;
                match op {
                    UnOp::Not => Ok(Value::Bool(!v.truthy())),
                    UnOp::Neg => match v {
                        Value::Number(n) => Ok(Value::Number(-n)),
                        other => Err(LangError::Runtime(format!("унарный минус для {}", other))),
                    },
                    UnOp::Pos => match v {
                        Value::Number(n) => Ok(Value::Number(n)),
                        other => Err(LangError::Runtime(format!("унарный плюс для {}", other))),
                    },
                }
            }
            Expr::Binary { op, left, right } => self.eval_binary(*op, left, right),
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                if self.eval(cond)?.truthy() {
                    self.eval(then_expr)
                } else {
                    self.eval(else_expr)
                }
            }
            Expr::Call { name, args } => {
                let key = norm(name);
                if !self.has_local_function(&key)
                    && (key == "заполнитьзначениясвойств" || key == "fillpropertyvalues")
                {
                    return self.call_fill_properties(args);
                }
                if !self.has_local_function(&key)
                    && matches!(
                        key.as_str(),
                        "заполнитьсвойствохдто"
                            | "заполнитьсвойствоxdto"
                            | "fillxdtoproperty"
                    )
                {
                    if args.len() < 3 {
                        return Err(LangError::Runtime(
                            "ЗаполнитьСвойствоХДТО: ожидались объект, имя свойства и значение"
                                .into(),
                        ));
                    }
                    let prop = self.eval(&args[1])?.to_1c_string();
                    let val = self.eval(&args[2])?;
                    if let Expr::Var(var) = &args[0] {
                        if let Some(Value::Structure(s)) = self.var_mut(var) {
                            s.insert(prop, val);
                            return Ok(Value::Undefined);
                        }
                    }
                    let object = self.eval(&args[0])?;
                    if let Value::Structure(mut s) = object {
                        s.insert(prop, val);
                        return Ok(Value::Structure(s));
                    }
                    return Ok(Value::Undefined);
                }
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval(a)?);
                }
                self.call_function(name, &vals)
            }
            Expr::Field { target, name } => {
                let t = self.eval(target)?;
                match t {
                    Value::Structure(s) => {
                        if let Some(v) = s
                            .get(name)
                            .or_else(|| s.iter().find(|(k, _)| names_eq(k, name)).map(|(_, v)| v))
                        {
                            return Ok(v.clone());
                        }
                        if let Some(kind) = s.get(MARKER_KEY).and_then(|v| v.as_str()) {
                            let k = norm(kind);
                            if matches!(
                                k.as_str(),
                                "элементыформы"
                                    | "formitems"
                                    | "командыформы"
                                    | "formcommands"
                                    | "реквизитыформы"
                                    | "formattributes"
                                    | "колонкиэлементаформы"
                                    | "formitemcolumns"
                                    | "кнопкиформы"
                                    | "formbuttons"
                                    | "параметрыформы"
                            ) {
                                let own = s
                                    .get(NAME_KEY)
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                return self.form_collection_field(&k, &own, name);
                            }
                            return self.marker_property_of(&s, name);
                        }
                        Err(LangError::Runtime(format!("поле не найдено: {}", name)))
                    }
                    Value::Ref(r) => self.ref_property(&r, name),
                    Value::QueryResult(id) => {
                        if matches!(norm(name).as_str(), "колонки" | "columns") {
                            let res = self.query_results.get(id).ok_or_else(|| {
                                LangError::Runtime("результат запроса не найден".into())
                            })?;
                            Ok(Value::Array(
                                res.columns
                                    .iter()
                                    .map(|c| Value::String(c.clone()))
                                    .collect(),
                            ))
                        } else {
                            Err(LangError::Runtime(format!(
                                "у результата запроса нет свойства {}",
                                name
                            )))
                        }
                    }
                    Value::Query(id) => {
                        let prop = norm(name);
                        if prop == "текст" || prop == "text" {
                            let q = self.queries.get(id).ok_or_else(|| {
                                LangError::Runtime("объект Запрос не найден".into())
                            })?;
                            Ok(Value::String(q.text.clone()))
                        } else if matches!(
                            prop.as_str(),
                            "менеджервременныхтаблиц" | "temptablesmanager" | "tempfilemanager"
                        ) {
                            let q = self.queries.get(id).ok_or_else(|| {
                                LangError::Runtime("объект Запрос не найден".into())
                            })?;
                            match q.temp_manager {
                                Some(mid) => Ok(self.temp_manager_marker(mid)),
                                None => Ok(Value::Undefined),
                            }
                        } else {
                            Err(LangError::Runtime(format!(
                                "у объекта Запрос нет свойства {}",
                                name
                            )))
                        }
                    }
                    Value::QuerySelection(id) => self.selection_field(id, name),
                    Value::CatalogsRoot => self.catalogs_root_property(name),
                    Value::DocumentsRoot => self.documents_root_property(name),
                    Value::CatalogObject(id) => self.get_catalog_property(id, name),
                    Value::DocumentObject(id) => self.get_document_property(id, name),
                    Value::TabularRow(id) => self.get_row_property(id, name),
                    Value::ValueTable(id) => match norm(name).as_str() {
                        "колонки" | "columns" => Ok(Value::ValueTableColumns(id)),
                        _ => Err(LangError::Runtime(format!(
                            "у таблицы значений нет свойства {}",
                            name
                        ))),
                    },
                    Value::ValueTableRow(id) => self.vt_row_get(id, name),
                    other => Err(LangError::Runtime(format!(
                        "обращение к полю {} у значения типа {}",
                        name, other
                    ))),
                }
            }
            Expr::Method { target, name, args } => {
                // `ИмяОбщегоМодуля.Функция(...)`: an unqualified identifier
                // that is not a local variable/known root resolves to a common
                // module from the active configuration.
                let common_module = match target.as_ref() {
                    Expr::Var(var)
                        if self.get_var(var).is_none() && !is_known_root_name(&norm(var)) =>
                    {
                        Some(var.clone())
                    }
                    _ => None,
                };
                if let Some(var) = common_module {
                    let exists = self
                        .db
                        .as_ref()
                        .map(|db| db.config.common_module(&var).is_some())
                        .unwrap_or(false);
                    if exists {
                        let mut vals = Vec::with_capacity(args.len());
                        for a in args {
                            vals.push(self.eval(a)?);
                        }
                        return self.call_common_module_exported(&var, name, &vals);
                    }
                    return Err(LangError::Runtime(format!(
                        "общий модуль не найден: {}",
                        var
                    )));
                }
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval(a)?);
                }
                // Mutating methods need a variable lvalue.
                if let Expr::Var(var) = target.as_ref() {
                    if let Some(result) = self.try_mutating_method(var, name, &vals)? {
                        return Ok(result);
                    }
                }
                if let Expr::Field { target: base, name: member } = target.as_ref() {
                    if let Some(result) =
                        self.try_mutating_field_method(base, member, name, &vals)?
                    {
                        return Ok(result);
                    }
                }
                let t = self.eval(target)?;
                self.call_method(&t, name, &vals)
            }
            Expr::Index { target, index } => {
                let t = self.eval(target)?;
                let i = self.eval(index)?;
                match (t, i) {
                    (Value::Array(a), Value::Number(n)) => {
                        let idx = n as isize;
                        if idx < 0 || idx as usize >= a.len() {
                            return Err(LangError::Runtime(format!(
                                "индекс {} вне границ массива (размер {})",
                                idx,
                                a.len()
                            )));
                        }
                        Ok(a[idx as usize].clone())
                    }
                    (Value::Structure(s), Value::String(k)) => {
                        let kind = s
                            .get(MARKER_KEY)
                            .and_then(|v| v.as_str())
                            .map(|x| norm(x))
                            .unwrap_or_default();
                        if matches!(
                            kind.as_str(),
                            "элементыформы"
                                | "formitems"
                                | "командыформы"
                                | "formcommands"
                                | "реквизитыформы"
                                | "formattributes"
                                | "колонкиэлементаформы"
                                | "formitemcolumns"
                                | "кнопкиформы"
                                | "formbuttons"
                        ) {
                            let own = s
                                .get(NAME_KEY)
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            return self.form_collection_field(&kind, &own, &k);
                        }
                        if kind == "элементсписказначений" {
                            let marker = Value::Structure(s);
                            return self.list_element_property(&marker, &k);
                        }
                        if kind == "строкадеревазначений" {
                            let marker = Value::Structure(s);
                            return self.tree_row_get_by_marker(&marker, &k);
                        }
                        if kind == "параметрысеанса" || kind == "sessionparameters" {
                            Ok(self
                                .session_params
                                .get(&norm(&k))
                                .cloned()
                                .unwrap_or(Value::Undefined))
                        } else if matches!(kind.as_str(), "параметрыприложения" | "applicationsettings")
                        {
                            Ok(Value::Undefined)
                        } else if matches!(
                            kind.as_str(),
                            "метаданныеколлекция"
                                | "метаданныеподсистемы"
                                | "метаданныеопределяемыетипы"
                                | "метаданныеобщиемодули"
                        ) {
                            if let Some(v) = s
                                .iter()
                                .find(|(key, _)| names_eq(key, &k))
                                .map(|(_, v)| v.clone())
                            {
                                return Ok(v);
                            }
                            let items = self.marker_collection_items(&s);
                            Ok(items
                                .into_iter()
                                .find(|item| {
                                    matches!(item, Value::Structure(m) if m
                                        .iter()
                                        .any(|(key, val)| names_eq(key, "Имя") && names_eq(&val.to_1c_string(), &k)))
                                })
                                .unwrap_or(Value::Undefined))
                        } else {
                            if s.contains_key(MARKER_KEY) {
                                return self.marker_property_of(&s, &k);
                            }
                            s.iter()
                                .find(|(key, _)| names_eq(key, &k))
                                .map(|(_, v)| v.clone())
                                .ok_or_else(|| {
                                    LangError::Runtime(format!("ключ не найден: {}", k))
                                })
                        }
                    }
                    (Value::Structure(s), Value::Number(n)) => {
                        let kind = s
                            .get(MARKER_KEY)
                            .and_then(|v| v.as_str())
                            .map(|x| norm(x))
                            .unwrap_or_default();
                        if kind == "буфердвоичныхданных" {
                            let id = streaming_id(&Value::Structure(s.clone()))
                                .filter(|id| *id < self.binary_buffers.len())
                                .ok_or_else(|| {
                                    LangError::Runtime(
                                        "объект БуферДвоичныхДанных не найден".into(),
                                    )
                                })?;
                            let idx = n as isize;
                            let data = &self.binary_buffers[id].data;
                            if idx < 0 || idx as usize >= data.len() {
                                return Err(LangError::Runtime(format!(
                                    "индекс {} вне границ буфера двоичных данных (размер {})",
                                    idx,
                                    data.len()
                                )));
                            }
                            return Ok(Value::Number(data[idx as usize] as f64));
                        }
                        if kind == "страницыформы" || kind == "formpages" {
                            let idx = n.max(0.0) as usize;
                            let mut page = BTreeMap::new();
                            page.insert(
                                MARKER_KEY.to_string(),
                                Value::String("СтраницаФормы".into()),
                            );
                            page.insert(INDEX_KEY.to_string(), Value::Number(idx as f64));
                            page.insert(
                                "Значение".to_string(),
                                self.form_pages
                                    .get(&idx)
                                    .cloned()
                                    .unwrap_or(Value::Undefined),
                            );
                            page.insert("Заголовок".to_string(), Value::String(String::new()));
                            page.insert("Видимость".to_string(), Value::Bool(true));
                            return Ok(Value::Structure(page));
                        }
                        if matches!(
                            kind.as_str(),
                            "элементыформы"
                                | "formitems"
                                | "командыформы"
                                | "formcommands"
                                | "реквизитыформы"
                                | "formattributes"
                                | "колонкиэлементаформы"
                                | "formitemcolumns"
                                | "кнопкиформы"
                                | "formbuttons"
                        ) {
                            let own = s
                                .get(NAME_KEY)
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let items = self.form_collection_items(&kind, &own);
                            let idx = n.max(0.0) as usize;
                            if idx < items.len() {
                                return Ok(items[idx].clone());
                            }
                            // No layout model is supplied in many real-form
                            // runs: materialize placeholder items up to the
                            // requested index instead of failing the event.
                            let mut items = items;
                            let mut guard = 0usize;
                            while items.len() <= idx && guard < 4096 {
                                self.form_collection_add(&kind, &own, &[])?;
                                items = self.form_collection_items(&kind, &own);
                                guard += 1;
                            }
                            if let Some(item) = items.get(idx) {
                                return Ok(item.clone());
                            }
                            return Err(LangError::Runtime(
                                "индекс вне границ коллекции".into(),
                            ));
                        }
                        if matches!(
                            kind.as_str(),
                            "метаданныеколлекция"
                                | "метаданныеподсистемы"
                                | "метаданныеопределяемыетипы"
                                | "метаданныеобщиемодули"
                                | "списокзначений"
                                | "строкидеревазначений"
                                | "колонкидеревазначений"
                                | "списокузловdom"
                                | "коллекцияатрибутовdom"
                        ) {
                            let items = self.marker_collection_items(&s);
                            let idx = n as isize;
                            if idx >= 0 && (idx as usize) < items.len() {
                                Ok(items[idx as usize].clone())
                            } else {
                                Err(LangError::Runtime(
                                    "индекс вне границ коллекции".into(),
                                ))
                            }
                        } else {
                            Err(LangError::Runtime(format!(
                                "индексация {} значением {} не поддерживается",
                                Value::Structure(s),
                                n
                            )))
                        }
                    }
                    (Value::Map(m), key @ (Value::String(_) | Value::Number(_))) => Ok(m
                        .into_iter()
                        .find(|(k, _)| *k == key)
                        .map(|(_, v)| v)
                        .unwrap_or(Value::Undefined)),
                    (Value::QuerySelection(id), Value::String(k)) => {
                        self.selection_field(id, &k)
                    }
                    (Value::TabularSection(id), Value::Number(n)) => {
                        self.section_row_handle(id, n as isize)
                    }
                    (Value::TabularRow(id), Value::String(k)) => {
                        self.get_row_property(id, &k)
                    }
                    (Value::CatalogsRoot, Value::String(k)) => {
                        self.catalogs_root_property(&k)
                    }
                    (Value::DocumentsRoot, Value::String(k)) => {
                        self.documents_root_property(&k)
                    }
                    (Value::ValueTable(id), Value::Number(n)) => {
                        self.vt_row_handle(id, n as isize)
                    }
                    (Value::ValueTableColumns(id), Value::Number(n)) => self
                        .value_tables
                        .get(id)
                        .and_then(|t| t.columns.get(n as usize))
                        .map(|c| Value::String(c.clone()))
                        .ok_or_else(|| {
                            LangError::Runtime("индекс вне границ колонок таблицы значений".into())
                        }),
                    (Value::ValueTableRow(id), Value::String(k)) => self.vt_row_get(id, &k),
                    (t, i) => Err(LangError::Runtime(format!(
                        "индексация {} значением {} не поддерживается",
                        t, i
                    ))),
                }
            }
            Expr::New { type_name, args } => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval(a)?);
                }
                let resolved_name = if type_name.trim().is_empty() {
                    match vals.first().cloned() {
                        Some(Value::String(s)) => {
                            let rest = vals.split_off(1);
                            vals = rest;
                            s
                        }
                        Some(other) => other.to_1c_string(),
                        None => {
                            return Err(LangError::Runtime(
                                "Новый(): не указан тип объекта".into(),
                            ))
                        }
                    }
                } else {
                    type_name.clone()
                };
                let type_name = &resolved_name;
                match norm(type_name).as_str() {
                    "массив" | "array" => {
                        if vals.len() == 1 {
                            if let Value::Number(n) = vals[0] {
                                if n < 0.0 || n > 10_000_000.0 {
                                    return Err(LangError::Runtime("недопустимый размер массива".into()));
                                }
                                return Ok(Value::Array(vec![Value::Undefined; n as usize]));
                            }
                        }
                        Ok(Value::Array(vals))
                    }
                    "структура" | "structure" => {
                        let mut s = BTreeMap::new();
                        if let Some(first) = vals.first() {
                            let keys = match first {
                                Value::String(text) => text.clone(),
                                other => {
                                    return Err(LangError::Runtime(format!(
                                        "Структура: ожидалась строка ключей, получено {}",
                                        other
                                    )))
                                }
                            };
                            let names: Vec<&str> = keys
                                .split(|c: char| c == ',' || c.is_whitespace())
                                .filter(|k| !k.is_empty())
                                .collect();
                            for (i, key) in names.iter().enumerate() {
                                let value = vals.get(i + 1).cloned().unwrap_or(Value::Undefined);
                                s.insert((*key).to_string(), value);
                            }
                        }
                        Ok(Value::Structure(s))
                    }
                    "соответствие" | "map" => Ok(Value::Map(Vec::new())),
                    "запрос" | "query" => {
                        let id = self.queries.len();
                        self.queries.push(QueryObject::default());
                        Ok(Value::Query(id))
                    }
                    "таблицазначений" | "valuetable" => Ok(self.vt_new_table()),
                    other => self.new_platform_object(other, vals),
                }
            }
        }
    }

    fn eval_binary(&mut self, op: BinOp, left: &Expr, right: &Expr) -> Result<Value, LangError> {
        // Short-circuit logical operators.
        if op == BinOp::And {
            let l = self.eval(left)?.truthy();
            return if !l {
                Ok(Value::Bool(false))
            } else {
                Ok(Value::Bool(self.eval(right)?.truthy()))
            };
        }
        if op == BinOp::Or {
            let l = self.eval(left)?.truthy();
            return if l {
                Ok(Value::Bool(true))
            } else {
                Ok(Value::Bool(self.eval(right)?.truthy()))
            };
        }
        let l = self.eval(left)?;
        let r = self.eval(right)?;
        // Date arithmetic: `Дата + Число` / `Дата - Число` add/subtract days
        // (fractional days allowed), `Дата1 - Дата2` returns seconds.
        if op == BinOp::Sub {
            match (&l, &r) {
                (Value::Date(a), Value::Number(n)) => {
                    return Ok(add_days_to_date(a, -*n));
                }
                (Value::Date(a), Value::Date(b)) => {
                    return Ok(Value::Number(date_diff_seconds(a, b)));
                }
                _ => {}
            }
        }
        match op {
            BinOp::Add => match (&l, &r) {
                (Value::Number(a), Value::Number(b)) => Ok(Value::Number(a + b)),
                (Value::Date(d), Value::Number(n)) => Ok(add_days_to_date(d, *n)),
                (Value::String(a), Value::String(b)) => Ok(Value::String(format!("{}{}", a, b))),
                (Value::String(_), _) | (_, Value::String(_)) => {
                    Ok(Value::String(format!(
                        "{}{}",
                        value_text_plain(&l),
                        value_text_plain(&r)
                    )))
                }
                _ => Err(LangError::Runtime(format!("сложение {} и {}", l, r))),
            },
            BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
                let (Some(a), Some(b)) = (l.as_number(), r.as_number()) else {
                    return Err(LangError::Runtime(format!(
                        "арифметическая операция над {} и {}",
                        l, r
                    )));
                };
                let v = match op {
                    BinOp::Sub => a - b,
                    BinOp::Mul => a * b,
                    BinOp::Div => {
                        if b == 0.0 {
                            return Err(LangError::Runtime("деление на ноль".into()));
                        }
                        a / b
                    }
                    BinOp::Mod => {
                        if b == 0.0 {
                            return Err(LangError::Runtime("деление на ноль".into()));
                        }
                        a % b
                    }
                    _ => unreachable!(),
                };
                Ok(Value::Number(v))
            }
            BinOp::Eq => Ok(Value::Bool(l == r)),
            BinOp::Ne => Ok(Value::Bool(l != r)),
            BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
                let ord = match (&l, &r) {
                    (Value::Number(a), Value::Number(b)) => a.partial_cmp(b),
                    (Value::String(a), Value::String(b)) => Some(a.cmp(b)),
                    (Value::Date(a), Value::Date(b)) => Some(a.cmp(b)),
                    _ => {
                        return Err(LangError::Runtime(format!(
                            "сравнение {} и {}",
                            l, r
                        )))
                    }
                };
                let Some(ord) = ord else {
                    return Ok(Value::Bool(false));
                };
                use std::cmp::Ordering::*;
                let res = match op {
                    BinOp::Lt => ord == Less,
                    BinOp::Gt => ord == Greater,
                    BinOp::Le => ord != Greater,
                    BinOp::Ge => ord != Less,
                    _ => unreachable!(),
                };
                Ok(Value::Bool(res))
            }
            BinOp::And | BinOp::Or => unreachable!(),
        }
    }

    // ---- Calls and methods ------------------------------------------------

    /// Applies a routine's compilation directive to the execution context.
    ///
    /// A client routine calling a server routine crosses the boundary: the
    /// server routine runs in the server context and the previous context is
    /// returned so the caller can restore it. A server routine calling client
    /// code is an error (1C has no direct server -> client call).
    fn enter_routine(
        &mut self,
        name: &str,
        f: &FunctionDef,
    ) -> Result<Option<RoutineDirective>, LangError> {
        let directive = f.directive;
        // Only an explicit server routine is forbidden to call client code;
        // the module body has no declared context.
        if let (Some(caller), Some(callee)) = (self.routine_stack.last().copied().flatten(), directive)
        {
            if !caller.is_client() && callee.is_client() {
                return Err(LangError::Runtime(format!(
                    "клиентская процедура `{}` не может быть вызвана из серверного контекста",
                    name
                )));
            }
        }
        self.routine_stack.push(directive);
        let Some(directive) = directive else {
            return Ok(None);
        };
        if self.context.is_client() && !directive.is_client() {
            let previous = self.context;
            self.context = if directive.can_access_database() {
                RoutineDirective::Server
            } else {
                directive
            };
            return Ok(Some(previous));
        }
        Ok(None)
    }

    fn local_function_def(&self, key: &str) -> Option<FunctionDef> {
        if let Some(ctx) = self.common_stack.last() {
            ctx.program.funcs.get(key).cloned()
        } else {
            self.funcs.get(key).cloned()
        }
    }

    fn has_local_function(&self, key: &str) -> bool {
        if let Some(ctx) = self.common_stack.last() {
            ctx.program.funcs.contains_key(key)
        } else {
            self.funcs.contains_key(key)
        }
    }

    fn push_call_frame(&mut self, frame: HashMap<String, Value>) {
        if let Some(ctx) = self.common_stack.last_mut() {
            ctx.frames.push(frame);
        } else {
            self.frames.push(frame);
        }
    }

    fn pop_call_frame(&mut self) {
        if let Some(ctx) = self.common_stack.last_mut() {
            ctx.frames.pop();
        } else {
            self.frames.pop();
        }
    }

    /// Loads and parses a common module from the active database configuration,
    /// caching the result (including parse errors) for this interpreter.
    fn common_module_program(
        &mut self,
        name: &str,
    ) -> Result<(String, Rc<CommonModuleProgram>), LangError> {
        let key = norm(name);
        if let Some(program) = self.common_module_cache.get(&key).cloned() {
            if let Some(err) = &program.error {
                return Err(LangError::Runtime(err.clone()));
            }
            return Ok((key, program));
        }
        let module: CommonModule = match self
            .db
            .as_ref()
            .and_then(|db| db.config.common_module(name))
        {
            Some(module) => module.clone(),
            None => {
                let msg = if self.db.is_none() {
                    format!("общий модуль не найден: {} (нет контекста базы данных)", name)
                } else {
                    format!("общий модуль не найден: {}", name)
                };
                return Err(LangError::Runtime(msg));
            }
        };
        let program = match parse_common_module_merged(&module.module) {
            Ok(parsed) => {
                let funcs = parsed
                    .functions
                    .into_iter()
                    .map(|f| (norm(&f.name), f))
                    .collect();
                let vars = parsed.vars.into_iter().map(|v| norm(&v)).collect();
                Rc::new(CommonModuleProgram {
                    funcs,
                    vars,
                    error: None,
                })
            }
            Err(e) => {
                let msg = format!("ошибка разбора общего модуля {}: {}", module.name, e);
                let failed = Rc::new(CommonModuleProgram {
                    funcs: HashMap::new(),
                    vars: Vec::new(),
                    error: Some(msg.clone()),
                });
                self.common_module_cache.insert(key, failed);
                return Err(LangError::Runtime(msg));
            }
        };
        let vars = self
            .common_module_vars
            .entry(key.clone())
            .or_default();
        for var in &program.vars {
            vars.entry(var.clone()).or_insert(Value::Undefined);
        }
        self.common_module_cache.insert(key.clone(), program.clone());
        Ok((key, program))
    }

    /// Loads and parses the manager module (Модуль менеджера) of an object,
    /// caching the AST (including parse errors) under a prefixed key in the
    /// common-module cache so exported routines run like common-module ones.
    fn manager_module_program(
        &mut self,
        kind: &ObjectKind,
        object_name: &str,
        method: &str,
    ) -> Result<(String, Rc<CommonModuleProgram>), LangError> {
        let (canonical_name, source) = {
            let db = self.db.as_ref().ok_or_else(|| {
                LangError::Runtime(format!(
                    "метод {} не найден: нет контекста базы данных",
                    method
                ))
            })?;
            let obj = db
                .config
                .objects
                .iter()
                .find(|o| &o.kind == kind && names_eq(&o.name, object_name))
                .or_else(|| {
                    db.config
                        .objects
                        .iter()
                        .find(|o| names_eq(&o.name, object_name))
                })
                .ok_or_else(|| {
                    LangError::Runtime(format!(
                        "объект метаданных не найден: {}",
                        object_name
                    ))
                })?;
            let mut source = db
                .config
                .object_extras_for(&obj.name)
                .map(|e| e.manager_module.clone())
                .unwrap_or_default();
            if source.trim().is_empty() && obj.kind == ObjectKind::Constant {
                // Constants store their value manager module in `.0`, which
                // the loader also keeps in `MetadataObject.module`.
                source = obj.module.clone();
            }
            if source.trim().is_empty() {
                return Err(LangError::Runtime(format!(
                    "метод {} не найден: у объекта {} нет модуля менеджера",
                    method, obj.name
                )));
            }
            (obj.name.clone(), source)
        };
        let cache_key = format!("\u{1}manager:{}:{:?}", norm(&canonical_name), kind);
        if let Some(program) = self.common_module_cache.get(&cache_key).cloned() {
            if let Some(err) = &program.error {
                return Err(LangError::Runtime(err.clone()));
            }
            return Ok((cache_key, program));
        }
        let program = match super::parser::parse_module(&source) {
            Ok(parsed) => {
                let funcs = parsed
                    .functions
                    .into_iter()
                    .map(|f| (norm(&f.name), f))
                    .collect();
                let vars = parsed.vars.into_iter().map(|v| norm(&v)).collect();
                Rc::new(CommonModuleProgram {
                    funcs,
                    vars,
                    error: None,
                })
            }
            Err(e) => {
                let msg = format!(
                    "ошибка разбора модуля менеджера {}: {}",
                    canonical_name, e
                );
                let failed = Rc::new(CommonModuleProgram {
                    funcs: HashMap::new(),
                    vars: Vec::new(),
                    error: Some(msg.clone()),
                });
                self.common_module_cache.insert(cache_key, failed);
                return Err(LangError::Runtime(msg));
            }
        };
        let vars = self
            .common_module_vars
            .entry(cache_key.clone())
            .or_default();
        for var in &program.vars {
            vars.entry(var.clone()).or_insert(Value::Undefined);
        }
        self.common_module_cache
            .insert(cache_key.clone(), program.clone());
        Ok((cache_key, program))
    }

    /// Dispatches common manager methods (`Метаданные`, `ПолучитьМакет`) and
    /// falls back to exported routines of the object manager module.
    fn call_manager_with_builtins(
        &mut self,
        kind: ObjectKind,
        object_name: &str,
        method: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        match norm(method).as_str() {
            "метаданные" | "metadata" => {
                if let Some(db) = &self.db {
                    if let Some(meta) = db
                        .config
                        .objects
                        .iter()
                        .find(|o| o.kind == kind && names_eq(&o.name, object_name))
                        .or_else(|| {
                            db.config
                                .objects
                                .iter()
                                .find(|o| names_eq(&o.name, object_name))
                        })
                    {
                        return Ok(self.meta_marker_from_meta(meta));
                    }
                }
                Err(LangError::Runtime(format!(
                    "объект метаданных не найден: {}",
                    object_name
                )))
            }
            "получитьмакет" | "getlayout" => {
                let layout = args
                    .first()
                    .map(|v| v.to_1c_string())
                    .unwrap_or_default();
                Ok(self.make_layout_marker(Some(object_name), &layout))
            }
            _ => self.call_manager_module_exported(kind, object_name, method, args),
        }
    }

    /// Calls an exported routine of an object's manager module. Built-in
    /// manager methods are dispatched before this fallback.
    fn call_manager_module_exported(
        &mut self,
        kind: ObjectKind,
        object_name: &str,
        method: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let (key, program) =
            self.manager_module_program(&kind, object_name, method)?;
        let f = program
            .funcs
            .get(&norm(method))
            .cloned()
            .ok_or_else(|| {
                LangError::Runtime(format!(
                    "метод {} не найден в модуле менеджера {}",
                    method, object_name
                ))
            })?;
        if !f.exported {
            return Err(LangError::Runtime(format!(
                "процедура/функция {} не экспортирована из модуля менеджера {}",
                method, object_name
            )));
        }
        self.invoke_common_routine(object_name, key, program, &f, args)
    }

    /// Calls an exported routine of a common module: `Модуль.Функция(...)`.
    fn call_common_module_exported(
        &mut self,
        module_name: &str,
        method: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let (key, program) = self.common_module_program(module_name)?;
        let f = program
            .funcs
            .get(&norm(method))
            .cloned()
            .ok_or_else(|| {
                LangError::Runtime(format!(
                    "функция/процедура {} не найдена в общем модуле {}",
                    method, module_name
                ))
            })?;
        if !f.exported {
            return Err(LangError::Runtime(format!(
                "процедура/функция {} не экспортирована из общего модуля {}",
                method, module_name
            )));
        }
        self.invoke_common_routine(module_name, key, program, &f, args)
    }

    fn build_routine_frame(
        &mut self,
        f: &FunctionDef,
        args: &[Value],
    ) -> Result<HashMap<String, Value>, LangError> {
        let mut frame = HashMap::new();
        for (i, p) in f.params.iter().enumerate() {
            let provided = match args.get(i) {
                Some(v) if !matches!(v, Value::Undefined) => Some(v.clone()),
                _ => None,
            };
            let value = match provided {
                Some(v) => v,
                None => match f.defaults.get(i).and_then(|d| d.as_ref()) {
                    Some(expr) => self.eval(expr)?,
                    None => Value::Undefined,
                },
            };
            frame.insert(norm(p), value);
        }
        Ok(frame)
    }

    fn invoke_common_routine(
        &mut self,
        _module_name: &str,
        key: String,
        program: Rc<CommonModuleProgram>,
        f: &FunctionDef,
        args: &[Value],
    ) -> Result<Value, LangError> {
        if self.routine_stack.len() >= 64 {
            return Err(LangError::Runtime(format!(
                "превышена допустимая глубина вложенности вызовов (рекурсия) при вызове {}",
                f.name
            )));
        }
        if let Some(directive) = f.directive {
            if directive.is_client() && !self.context.is_client() {
                return Err(LangError::Runtime(format!(
                    "клиентская процедура `{}` не может быть вызвана из серверного контекста",
                    f.name
                )));
            }
        }
        let previous_context = self.enter_routine(&f.name, f)?;
        let previous_routine = self.current_routine.replace(f.name.clone());
        let frame = match self.build_routine_frame(f, args) {
            Ok(frame) => frame,
            Err(e) => {
                self.routine_stack.pop();
                self.current_routine = previous_routine;
                if let Some(previous) = previous_context {
                    self.context = previous;
                }
                return Err(e);
            }
        };
        self.common_stack.push(CommonModuleContext {
            key,
            program,
            frames: vec![frame],
        });
        if let Some(debugger) = self.debugger.as_mut() {
            debugger.enter_routine(Some(&f.name), 1);
        }
        let result = self.exec_block(&f.body);
        if let Some(debugger) = self.debugger.as_mut() {
            debugger.leave_routine();
        }
        self.common_stack.pop();
        self.routine_stack.pop();
        self.current_routine = previous_routine;
        if let Some(previous) = previous_context {
            self.context = previous;
        }
        match result? {
            Flow::Return(v) => Ok(if f.is_function { v } else { Value::Undefined }),
            _ => Ok(Value::Undefined),
        }
    }

    fn invoke_function(
        &mut self,
        name: &str,
        f: &FunctionDef,
        args: &[Value],
    ) -> Result<Value, LangError> {
        if self.routine_stack.len() >= 64 {
            return Err(LangError::Runtime(format!(
                "превышена допустимая глубина вложенности вызовов (рекурсия) при вызове {}",
                name
            )));
        }
        if !self.common_stack.is_empty() {
            if let Some(directive) = f.directive {
                if directive.is_client() && !self.context.is_client() {
                    return Err(LangError::Runtime(format!(
                        "клиентская процедура `{}` не может быть вызвана из серверного контекста",
                        name
                    )));
                }
            }
        }
        let previous_context = self.enter_routine(name, f)?;
        let previous_routine = self.current_routine.replace(name.to_string());
        let frame = match self.build_routine_frame(f, args) {
            Ok(frame) => frame,
            Err(e) => {
                self.routine_stack.pop();
                self.current_routine = previous_routine;
                if let Some(previous) = previous_context {
                    self.context = previous;
                }
                return Err(e);
            }
        };
        self.push_call_frame(frame);
        if let Some(debugger) = self.debugger.as_mut() {
            debugger.enter_routine(Some(name), 1);
        }
        let result = self.exec_block(&f.body);
        if let Some(debugger) = self.debugger.as_mut() {
            debugger.leave_routine();
        }
        self.pop_call_frame();
        self.routine_stack.pop();
        self.current_routine = previous_routine;
        if let Some(previous) = previous_context {
            self.context = previous;
        }
        match result? {
            Flow::Return(v) => Ok(if f.is_function { v } else { Value::Undefined }),
            _ => Ok(Value::Undefined),
        }
    }

    fn call_function(&mut self, name: &str, args: &[Value]) -> Result<Value, LangError> {
        let key = norm(name);
        if let Some(f) = self.local_function_def(&key) {
            return self.invoke_function(name, &f, args);
        }
        // Exported routines of the report/data-processor object module are
        // callable from the form module (and from `ЭтотОбъект.<Method>()`).
        if self.common_stack.is_empty() {
            if let Some((program, f)) = self.object_module_routine(&key)? {
                if !f.exported {
                    return Err(LangError::Runtime(format!(
                        "процедура/функция {} не экспортирована из модуля объекта {}",
                        name, self.form_object_name
                    )));
                }
                return self.invoke_object_module_routine(name, f, program, args);
            }
        }
        // Builtins
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        match key.as_str() {
            "сообщить" | "message" => {
                let text = value_text_plain(&arg(0));
                self.output.push(text.clone());
                self.user_messages.push(Self::make_user_message(&text));
                Ok(Value::Undefined)
            }
            "строка" | "string" => {
                let value = arg(0);
                if let Some(kind) = marker_kind(&value) {
                    if names_eq(kind, "Файл") {
                        if let Some(path) = Self::file_path_text(&value) {
                            return Ok(Value::String(path));
                        }
                    }
                }
                Ok(Value::String(value_text_plain(&value)))
            }
            "число" | "number" => match arg(0) {
                Value::Number(n) => Ok(Value::Number(n)),
                Value::Bool(b) => Ok(Value::Number(if b { 1.0 } else { 0.0 })),
                Value::String(s) => {
                    let t = s.trim().replace(' ', "").replace(',', ".");
                    if t.is_empty() {
                        Ok(Value::Number(0.0))
                    } else {
                        t.parse::<f64>()
                            .map(Value::Number)
                            .map_err(|_| LangError::Runtime(format!("не удалось преобразовать '{}' в число", s)))
                    }
                }
                other => Err(LangError::Runtime(format!("Число({}) не поддерживается", other))),
            },
            "дата" | "date" => {
                if args.len() >= 3 {
                    let part = |i: usize| {
                        args.get(i).and_then(|v| v.as_number()).unwrap_or(0.0) as i64
                    };
                    return Ok(Value::Date(format_date_parts((
                        part(0),
                        part(1),
                        part(2),
                        part(3),
                        part(4),
                        part(5),
                    ))));
                }
                match arg(0) {
                    Value::Date(s) => Ok(Value::Date(s)),
                    Value::String(s) => Ok(parse_date_literal(&s)),
                    other => Err(LangError::Runtime(format!("Дата({}) не поддерживается", other))),
                }
            }
            "значениезаполнено" | "valueisfilled" => {
                let value = arg(0);
                if let Some(kind) = marker_kind(&value) {
                    if names_eq(kind, "Файл") {
                        let path = Self::file_path_text(&value).unwrap_or_default();
                        return Ok(Value::Bool(!path.trim().is_empty()));
                    }
                    if names_eq(kind, "ФиксированнаяСтруктура") {
                        if let Value::Structure(s) = &value {
                            return Ok(Value::Bool(
                                s.keys().any(|k| !k.starts_with('\u{1}')),
                            ));
                        }
                    }
                    if names_eq(kind, "УникальныйИдентификатор") {
                        return Ok(Value::Bool(
                            !uuid_text(&value).unwrap_or_default().is_empty(),
                        ));
                    }
                }
                Ok(Value::Bool(value.is_filled()))
            }
            "стрдлина" | "strlen" => {
                Ok(Value::Number(arg(0).to_1c_string().chars().count() as f64))
            }
            "сокрлп" | "trimall" => Ok(Value::String(arg(0).to_1c_string().trim().to_string())),
            "сокрл" | "triml" => Ok(Value::String(arg(0).to_1c_string().trim_start().to_string())),
            "сокрп" | "trimr" => Ok(Value::String(arg(0).to_1c_string().trim_end().to_string())),
            "пустаястрока" | "isblankstring" => {
                Ok(Value::Bool(arg(0).to_1c_string().trim().is_empty()))
            }
            "символ" | "char" => {
                let code = arg(0).as_number().unwrap_or(0.0);
                let ch = if code.is_finite() && code >= 0.0 && code <= 0x10FFFF as f64 {
                    char::from_u32(code as u32).map(|c| c.to_string()).unwrap_or_default()
                } else {
                    String::new()
                };
                Ok(Value::String(ch))
            }
            "кодсимвола" | "charcode" => {
                let s = arg(0).to_1c_string();
                let pos = args.get(1).and_then(|v| v.as_number()).unwrap_or(1.0);
                let code = if pos >= 1.0 && pos.fract() == 0.0 {
                    s.chars()
                        .nth(pos as usize - 1)
                        .map(|c| c as u32 as f64)
                        .unwrap_or(0.0)
                } else {
                    0.0
                };
                Ok(Value::Number(code))
            }
            "стрнайти" | "strfind" => {
                let s = arg(0).to_1c_string();
                let needle = arg(1).to_1c_string();
                let direction = args.get(2).and_then(|v| v.as_number()).unwrap_or(1.0);
                let backward = direction < 0.0;
                let start = args.get(3).and_then(|v| v.as_number());
                let pos = str_find(&s, &needle, backward, start);
                Ok(Value::Number(pos as f64))
            }
            "стрзаменить" | "strreplace" => {
                let s = arg(0).to_1c_string();
                let what = arg(1).to_1c_string();
                let with = arg(2).to_1c_string();
                // 1C: an empty search string leaves the source unchanged.
                if what.is_empty() {
                    Ok(Value::String(s))
                } else {
                    Ok(Value::String(s.replace(&what, &with)))
                }
            }
            "год" | "year" | "месяц" | "month" | "день" | "day" | "час" | "hour"
            | "минута" | "minute" | "секунда" | "second" => {
                let parts = date_arg_parts(&arg(0));
                let value = match (key.as_str(), parts) {
                    (_, None) => 0.0,
                    ("год" | "year", Some(p)) => p.0 as f64,
                    ("месяц" | "month", Some(p)) => p.1 as f64,
                    ("день" | "day", Some(p)) => p.2 as f64,
                    ("час" | "hour", Some(p)) => p.3 as f64,
                    ("минута" | "minute", Some(p)) => p.4 as f64,
                    ("секунда" | "second", Some(p)) => p.5 as f64,
                    _ => 0.0,
                };
                Ok(Value::Number(value))
            }
            "добавитьмесяц" | "addmonth" => {
                let date = arg(0).to_1c_string();
                let months = args.get(1).and_then(|v| v.as_number()).unwrap_or(0.0) as i64;
                Ok(add_months_to_date(&date, months))
            }
            "врег" | "upper" => Ok(Value::String(arg(0).to_1c_string().to_uppercase())),
            "нрег" | "lower" => Ok(Value::String(arg(0).to_1c_string().to_lowercase())),
            // Modeled error functions: the exception machinery carries only
            // the error text, so ИнформацияОбОшибке is a structure with
            // Описание/КраткоеПредставление (no module name or line number).
            "описаниеошибки" | "errordescription" => {
                Ok(Value::String(self.last_error.clone().unwrap_or_default()))
            }
            "информацияобошибке" | "errorinfo" => {
                let text = self.last_error.clone().unwrap_or_default();
                let mut info = BTreeMap::new();
                info.insert("Описание".to_string(), Value::String(text.clone()));
                info.insert("КраткоеПредставление".to_string(), Value::String(text));
                Ok(Value::Structure(info))
            }
            "краткоепредставлениеошибки" | "brieferrordescription" => {
                let text = match args.first() {
                    Some(Value::Structure(s)) => s
                        .get("КраткоеПредставление")
                        .or_else(|| s.get("Описание"))
                        .map(|v| v.to_1c_string())
                        .unwrap_or_default(),
                    Some(other) => other.to_1c_string(),
                    // Modeled convenience: without an argument use the last
                    // caught error.
                    None => self.last_error.clone().unwrap_or_default(),
                };
                Ok(Value::String(text))
            }
            "лев" | "left" => {
                let s = arg(0).to_1c_string();
                let n = args.get(1).and_then(|v| v.as_number()).unwrap_or(0.0).max(0.0) as usize;
                Ok(Value::String(s.chars().take(n).collect()))
            }
            "прав" | "right" => {
                let s = arg(0).to_1c_string();
                let n = args.get(1).and_then(|v| v.as_number()).unwrap_or(0.0).max(0.0) as usize;
                let count = s.chars().count();
                Ok(Value::String(s.chars().skip(count.saturating_sub(n)).collect()))
            }
            "сред" | "mid" => {
                let s = arg(0).to_1c_string();
                let start = args.get(1).and_then(|v| v.as_number()).unwrap_or(1.0) as isize;
                let len = args.get(2).and_then(|v| v.as_number()).unwrap_or(0.0).max(0.0) as usize;
                let chars: Vec<char> = s.chars().collect();
                // 1C Сред is 1-based.
                let from = (start - 1).max(0) as usize;
                Ok(Value::String(chars.into_iter().skip(from).take(len).collect()))
            }
            "цел" | "int" => {
                let n = arg(0).as_number().unwrap_or(0.0);
                Ok(Value::Number(n.trunc()))
            }
            "окр" | "round" => {
                let n = arg(0).as_number().unwrap_or(0.0);
                if args.len() < 2 {
                    // Keep 1-arg behavior unchanged: round to integer.
                    return Ok(Value::Number(n.round()));
                }
                // Моделируемая семантика: режим 0 — половина от нуля
                // (стандартное округление), режим 1 — к нулю (усечение).
                let digits = args.get(1).and_then(|v| v.as_number()).unwrap_or(0.0) as i32;
                let mode = args.get(2).and_then(|v| v.as_number()).unwrap_or(0.0) as i64;
                Ok(Value::Number(round_with_mode(n, digits, mode)))
            }
            "мин" | "min" => {
                let a = arg(0).as_number().unwrap_or(0.0);
                let b = arg(1).as_number().unwrap_or(0.0);
                Ok(Value::Number(a.min(b)))
            }
            "макс" | "max" => {
                let a = arg(0).as_number().unwrap_or(0.0);
                let b = arg(1).as_number().unwrap_or(0.0);
                Ok(Value::Number(a.max(b)))
            }
            "формат" | "format" => {
                if args.len() < 2 {
                    return Ok(Value::String(arg(0).to_1c_string()));
                }
                let fmt = arg(1).to_1c_string();
                Ok(Value::String(format_value(&arg(0), &fmt)))
            }
            "текущаядата" | "currentdate" => Ok(Value::Date(crate::app::now_date())),
            "текущаядатасеанса" | "currentsessiondate" => {
                let session = self
                    .db
                    .as_ref()
                    .map(|d| d.session_date().to_string())
                    .unwrap_or_default();
                if session.trim().is_empty() {
                    Ok(Value::Date(crate::app::now_date()))
                } else {
                    Ok(parse_date_literal(&session))
                }
            }
            "началомесяца" | "begofmonth" => {
                Ok(date_boundary(&arg(0), Boundary::MonthStart))
            }
            "конецмесяца" | "endofmonth" => Ok(date_boundary(&arg(0), Boundary::MonthEnd)),
            "началоквартала" | "begofquarter" => {
                Ok(date_boundary(&arg(0), Boundary::QuarterStart))
            }
            "конецквартала" | "endofquarter" => {
                Ok(date_boundary(&arg(0), Boundary::QuarterEnd))
            }
            "началогода" | "begofyear" => Ok(date_boundary(&arg(0), Boundary::YearStart)),
            "конецгода" | "endofyear" => Ok(date_boundary(&arg(0), Boundary::YearEnd)),
            "началодня" | "begofday" => Ok(date_boundary(&arg(0), Boundary::DayStart)),
            "конецдня" | "endofday" => Ok(date_boundary(&arg(0), Boundary::DayEnd)),
            "началочаса" | "begofhour" => Ok(date_boundary(&arg(0), Boundary::HourStart)),
            "конецчаса" | "endofhour" => Ok(date_boundary(&arg(0), Boundary::HourEnd)),
            "началонедели" | "begofweek" => Ok(date_boundary(&arg(0), Boundary::WeekStart)),
            "конецнедели" | "endofweek" => Ok(date_boundary(&arg(0), Boundary::WeekEnd)),
            "деньнедели" | "dayofweek" => {
                let day = date_arg_parts(&arg(0))
                    .map(|p| (days_from_civil(p.0, p.1, p.2) + 3).rem_euclid(7) + 1)
                    .unwrap_or(0);
                Ok(Value::Number(day as f64))
            }
            "деньгода" | "dayofyear" => {
                let day = date_arg_parts(&arg(0))
                    .map(|p| {
                        days_from_civil(p.0, p.1, p.2) - days_from_civil(p.0, 1, 1) + 1
                    })
                    .unwrap_or(0);
                Ok(Value::Number(day as f64))
            }
            "стршаблон" | "strtemplate" => {
                let template = arg(0).to_1c_string();
                let rest = if args.len() > 1 { &args[1..] } else { &[] };
                Ok(Value::String(str_template(&template, rest)))
            }
            "подставитьпараметрывстроку" | "substituteparametersinstring" => {
                let template = arg(0).to_1c_string();
                let params: Vec<Value> = if args.len() <= 2 {
                    match args.get(1) {
                        Some(Value::Array(items)) => items.clone(),
                        Some(Value::Structure(s))
                            if names_eq(marker_kind(&Value::Structure(s.clone())).unwrap_or(""), "СписокЗначений") =>
                        {
                            let id = s
                                .get(ID_KEY)
                                .and_then(|v| v.as_number())
                                .map(|n| n as usize);
                            match id.and_then(|id| self.value_lists.get(id)) {
                                Some(list) => list.items.iter().map(|el| el.value.clone()).collect(),
                                None => Vec::new(),
                            }
                        }
                        Some(Value::Undefined) | Some(Value::Null) | None => Vec::new(),
                        Some(other) => vec![other.clone()],
                    }
                } else {
                    args[1..].to_vec()
                };
                Ok(Value::String(str_template(&template, &params)))
            }
            "строкасчислом" | "stringwithnumber" => {
                let template = arg(0).to_1c_string();
                let number = match arg(1) {
                    Value::Number(n) => n,
                    Value::String(s) => s
                        .trim()
                        .replace(' ', "")
                        .replace(',', ".")
                        .parse::<f64>()
                        .unwrap_or(0.0),
                    other => other.as_number().unwrap_or(0.0),
                };
                let fmt = args
                    .get(3)
                    .filter(|v| !matches!(v, Value::Undefined | Value::Null))
                    .map(|v| v.to_1c_string())
                    .unwrap_or_default();
                let view = args.get(2).map(|v| v.to_1c_string()).unwrap_or_default();
                Ok(Value::String(string_with_number(
                    &template, number, &view, &fmt,
                )))
            }
            "прочитатьxml" | "readxml" => {
                let source = self.xml_source_value(&arg(0));
                if is_marker(&source, "XMLЭлемент") {
                    return Ok(source);
                }
                let Some(text) = xml_source_text(&source) else {
                    return Err(LangError::Runtime(
                        "ПрочитатьXML: ожидался текст XML, файл или объект ЧтениеXML с текстом"
                            .into(),
                    ));
                };
                match parse_xml_value(&text) {
                    Ok(v) => Ok(v),
                    Err(e) => Err(LangError::Runtime(format!("ПрочитатьXML: {}", e))),
                }
            }
            "записатьдатуjson" | "writedatejson" => {
                let (date, writer_id) = if let Some(id) = streaming_id(&arg(0)) {
                    if self.json_writers.get(id).is_some() {
                        (args.get(1).cloned().unwrap_or(Value::Undefined), Some(id))
                    } else {
                        (arg(0), None)
                    }
                } else {
                    let date = if matches!(arg(0), Value::Date(_)) {
                        arg(0)
                    } else {
                        args.last().cloned().unwrap_or(Value::Undefined)
                    };
                    (date, None)
                };
                let text = xml_string(&date);
                if let Some(id) = writer_id {
                    let state = self.json_writers.get_mut(id).ok_or_else(|| {
                        LangError::Runtime("объект ЗаписьJSON не найден".into())
                    })?;
                    state
                        .write_value_text(&json_quote(&text))
                        .map_err(|e| LangError::Runtime(format!("ЗаписатьДатуJSON: {}", e)))?;
                    return Ok(Value::Undefined);
                }
                Ok(Value::String(text))
            }
            "данныеформывзначение" | "formdatatovalue" => {
                let data = arg(0);
                if let Value::Structure(s) = &data {
                    if let Some(obj) = s
                        .iter()
                        .find(|(k, _)| names_eq(k, "Объект") || names_eq(k, "Object"))
                        .map(|(_, v)| v.clone())
                    {
                        return Ok(obj);
                    }
                }
                Ok(data)
            }
            "значениевданныеформы" | "valuetoformdata" => {
                let value = arg(0);
                let mut s = BTreeMap::new();
                s.insert(MARKER_KEY.to_string(), Value::String("ДанныеФормы".into()));
                s.insert("Объект".to_string(), value);
                Ok(Value::Structure(s))
            }
            "начатьпомещениефайла" | "startputfile" => {
                // Interactive file dialog is not available headless; modeled
                // as an accepted no-op (the completion handler is not invoked).
                Ok(Value::Undefined)
            }
            "получитьфайл" | "getfile" => {
                let source = arg(0);
                if let Some(path) = Self::file_path_text(&source) {
                    if std::path::Path::new(&path).is_file() {
                        return Ok(Self::make_file_marker(std::path::Path::new(&path)));
                    }
                }
                if let Some(Value::String(addr)) = args.first() {
                    if let Some(found) = self.temp_storage.get(addr) {
                        return Ok(found.clone());
                    }
                }
                Ok(Value::Undefined)
            }
            "состояние" | "status" => Ok(Value::Undefined),
            "метаданные" | "metadata" => Ok(marker_object("Метаданные")),
            "получитьcomобъект" | "getcomobject" => {
                // Headless interpreter: model a COM automation object with an
                // empty CommandLine instead of failing modules that probe the
                // process command line.
                let mut s = BTreeMap::new();
                s.insert(MARKER_KEY.to_string(), Value::String("COMОбъект".into()));
                s.insert("CommandLine".to_string(), Value::String(String::new()));
                s.insert("Имя".to_string(), Value::String(arg(0).to_1c_string()));
                Ok(Value::Structure(s))
            }
            "получитьрежимвнешнихресурсов" | "getexternalresourcesmode" => {
                Ok(Value::Undefined)
            }
            "получитьокна" | "getwindows" => Ok(Value::Array(Vec::new())),
            "реквизитформывзначение" | "formattributetovalue" => {
                let name = arg(0).to_1c_string();
                let key = norm(name.trim());
                if let Some(v) = self.get_var(&key) {
                    return Ok(v);
                }
                // Form attribute names are also accessible as form fields on
                // `Объект`/`Объект.<attribute>` in real configurations; keep
                // missing attributes as Undefined so modeled form code keeps
                // running, but never panic on a wrong argument type.
                Ok(Value::Undefined)
            }
            "значениевреквизитформы" | "valuetoformattribute" => {
                let value = arg(0);
                let name = arg(1).to_1c_string();
                let key = norm(name.trim());
                let target_idx = self
                    .frames
                    .iter()
                    .rposition(|f| f.contains_key(&key))
                    .unwrap_or(0);
                if let Some(frame) = self.frames.get_mut(target_idx) {
                    frame.insert(key.clone(), value.clone());
                    if matches!(key.as_str(), "объект" | "object") {
                        for alias in ["объект", "object", "этотобъект", "thisobject"] {
                            frame.insert(alias.to_string(), value.clone());
                        }
                    }
                }
                Ok(Value::Undefined)
            }
            "заполнитьсвойствохдто" | "заполнитьсвойствоxdto"
            | "fillxdtoproperty" => {
                let object = arg(0);
                let prop = arg(1).to_1c_string();
                let value = arg(2);
                let mut updated = object;
                if let Value::Structure(ref mut s) = updated {
                    if !prop.is_empty() {
                        s.insert(prop, value);
                    }
                }
                Ok(updated)
            }
            "значениесвойствахдто" | "значениесвойстваxdto"
            | "xdtopropertyvalue" => {
                let object = arg(0);
                let prop = arg(1).to_1c_string();
                if let Value::Structure(s) = &object {
                    if let Some((_, v)) = s.iter().find(|(k, _)| names_eq(k, &prop)) {
                        return Ok(v.clone());
                    }
                    if let Some(value) = s.get(XDTO_VALUE_KEY) {
                        if let Value::Structure(inner) = value {
                            if let Some((_, v)) = inner.iter().find(|(k, _)| names_eq(k, &prop)) {
                                return Ok(v.clone());
                            }
                        }
                    }
                }
                Ok(Value::Undefined)
            }
            "объектхдтопоименитипа" | "объектxdtoпоименитипа"
            | "xdtoobjectbytypename" => {
                let uri = arg(0).to_1c_string();
                let name = arg(1).to_1c_string();
                Ok(make_xdto_object(&uri, &name, args.get(2).cloned()))
            }
            "стрразделить" | "strsplit" => {
                let s = arg(0).to_1c_string();
                let sep = arg(1).to_1c_string();
                // 1C: Третий параметр `ВключатьПустые` = Истина по умолчанию.
                let include_empty = args
                    .get(2)
                    .map(|v| match v {
                        Value::Undefined => true,
                        other => other.truthy(),
                    })
                    .unwrap_or(true);
                Ok(str_split(&s, &sep, include_empty))
            }
            "стрсравнить" | "strcompare" => {
                let a = arg(0).to_1c_string();
                let b = arg(1).to_1c_string();
                let ord = match a.cmp(&b) {
                    std::cmp::Ordering::Less => -1.0,
                    std::cmp::Ordering::Equal => 0.0,
                    std::cmp::Ordering::Greater => 1.0,
                };
                Ok(Value::Number(ord))
            }
            "регистрсимволов" | "charcase" => {
                let s = arg(0).to_1c_string();
                let mode = arg(1).to_1c_string().trim().to_lowercase();
                match mode.as_str() {
                    "верхний" | "upper" => Ok(Value::String(s.to_uppercase())),
                    "нижний" | "lower" => Ok(Value::String(s.to_lowercase())),
                    _ => Err(LangError::Runtime(format!(
                        "РегистрСимволов: неизвестный вид регистра '{}'",
                        mode
                    ))),
                }
            }
            "нстр" | "nstr" => {
                let template = arg(0).to_1c_string();
                let lang = if args.len() > 1 {
                    args[1].to_1c_string()
                } else {
                    "ru".to_string()
                };
                Ok(Value::String(nstr(&template, &lang)))
            }
            "стрсоединить" | "strconcat" => {
                let arr = arg(0);
                let sep = arg(1).to_1c_string();
                str_concat(&arr, &sep)
            }
            "стрполучитьстроку" | "strgetline" => {
                let text = arg(0).to_1c_string();
                let line = args.get(1).and_then(|v| v.as_number()).unwrap_or(0.0);
                Ok(Value::String(if line >= 1.0 {
                    text.lines()
                        .nth(line as usize - 1)
                        .unwrap_or("")
                        .to_string()
                } else {
                    String::new()
                }))
            }
            "стрчисловхождений" | "strnumberofoccurrences" => {
                let text = arg(0).to_1c_string();
                let needle = arg(1).to_1c_string();
                let count = if needle.is_empty() {
                    0
                } else {
                    text.match_indices(&needle).count()
                };
                Ok(Value::Number(count as f64))
            }
            "стрначинаетсяс" | "strstartswith" => Ok(Value::Bool(
                arg(0).to_1c_string().starts_with(&arg(1).to_1c_string()),
            )),
            "стрзаканчиваетсяна" | "strendswith" => Ok(Value::Bool(
                arg(0).to_1c_string().ends_with(&arg(1).to_1c_string()),
            )),
            "xmlстрока" | "xmlstring" => Ok(Value::String(xml_string(&arg(0)))),
            "xmlзначение" | "xmlvalue" => {
                let type_name = xml_type_name_of(&arg(0));
                let text = arg(1).to_1c_string();
                Ok(xml_value(&type_name, &text))
            }
            "xmlтипзнч" | "xmltypeof" => Ok(self.xml_type_of_value(&arg(0))),
            "xmlтип" | "xmltype" => {
                let raw = xml_type_name_of(&arg(0));
                let normalized = normalize_xml_type_name(&raw);
                Ok(Self::make_xml_type_marker(
                    &normalized,
                    "http://www.w3.org/2001/XMLSchema",
                ))
            }
            "числопрописью" | "numberinwords" => {
                let number = arg(0).as_number().unwrap_or(0.0);
                Ok(Value::String(number_in_words(number.trunc() as i64)))
            }
            "типзнч" | "typeof" => Ok(Value::String(self.value_type_name(&arg(0)))),
            "тип" | "type" => Ok(Value::String(canonical_type_name(
                &arg(0).to_1c_string(),
            ))),
            "описаниетипов" | "typedescription" => Ok(self.description_of_types(args)),
            "предопределенноезначение" | "predefinedvalue" => {
                let text = arg(0).to_1c_string();
                let parts: Vec<&str> = text.trim().split('.').collect();
                if parts.len() >= 3 {
                    let object = parts[1];
                    let key = parts[2..].join(".");
                    Ok(Value::Ref(Ref::new(object, &key)))
                } else {
                    Ok(Value::Undefined)
                }
            }
            "стрчислострок" | "strlinecount" => {
                let text = arg(0).to_1c_string();
                let count = if text.is_empty() {
                    0
                } else {
                    text.lines().count()
                };
                Ok(Value::Number(count as f64))
            }
            "подробноепредставлениеошибки" | "detailerrordescription" => {
                let text = match args.first() {
                    Some(Value::Structure(s)) => s
                        .get("Описание")
                        .or_else(|| s.get("КраткоеПредставление"))
                        .map(|v| v.to_1c_string())
                        .unwrap_or_default(),
                    Some(other) => other.to_1c_string(),
                    None => self.last_error.clone().unwrap_or_default(),
                };
                Ok(Value::String(text))
            }
            "поместитьвовременноехранилище" | "puttemporarilystorage" => {
                self.temp_counter += 1;
                let address = format!("tmp:{:016x}", self.temp_counter);
                self.temp_storage.insert(address.clone(), arg(0));
                Ok(Value::String(address))
            }
            "получитьизвременногохранилища" | "getfromtemporarilystorage" => {
                let address = arg(0).to_1c_string();
                Ok(self
                    .temp_storage
                    .get(&address)
                    .cloned()
                    .unwrap_or(Value::Undefined))
            }
            "этоадресвременногохранилища" | "istemporarystorageaddress" => {
                let address = arg(0).to_1c_string();
                Ok(Value::Bool(
                    address.starts_with("tmp:") && self.temp_storage.contains_key(&address),
                ))
            }
            "очиститьсообщения" | "clearmessages" => {
                self.output.clear();
                self.user_messages.clear();
                Ok(Value::Undefined)
            }
            "праводоступа" | "accessright" => Ok(Value::Bool(true)),
            "получитьфункциональнуюопцию" | "getfunctionaloption" => {
                Ok(Value::Bool(false))
            }
            "получитьнавигационнуюссылку" | "getnavigationalink" => {
                Ok(Value::String(String::new()))
            }
            // Client notifications: recorded in the interpreter so callers and
            // tests can inspect them; there is no interactive shell.
            "оповестить" | "notify" => {
                let event = arg(0).to_1c_string();
                self.form_notifications.push(FormNotification {
                    event,
                    data: arg(1),
                });
                Ok(Value::Undefined)
            }
            "оповеститьовыборе" | "notifychoice" => {
                self.form_notifications.push(FormNotification {
                    event: "ОповеститьОВыборе".into(),
                    data: arg(0),
                });
                Ok(Value::Undefined)
            }
            "оповеститьобизменении" | "notifychange" => {
                self.form_notifications.push(FormNotification {
                    event: "ОповеститьОбИзменении".into(),
                    data: arg(0),
                });
                Ok(Value::Undefined)
            }
            "показатьвопрос" | "showquerybox" => {
                // Interactive question dialog: model the user confirming with
                // «Да» and record the question text for diagnostics.
                let text = ui_dialog_text(args);
                if !text.is_empty() {
                    self.form_notifications.push(FormNotification {
                        event: "ПоказатьВопрос".into(),
                        data: Value::String(text),
                    });
                }
                Ok(Value::Ref(Ref::new(
                    "Перечисление.КодВозвратаДиалога",
                    "Да",
                )))
            }
            "показатьпредупреждение" | "showmessagebox" => {
                let text = ui_dialog_text(args);
                if !text.is_empty() {
                    self.form_notifications.push(FormNotification {
                        event: "ПоказатьПредупреждение".into(),
                        data: Value::String(text.clone()),
                    });
                    self.output.push(text.clone());
                    self.user_messages.push(Self::make_user_message(&text));
                }
                Ok(Value::Undefined)
            }
            "показатьоповещениепользователя" | "showusernotification" => {
                let text = ui_dialog_text(args);
                self.form_notifications.push(FormNotification {
                    event: "ПоказатьОповещениеПользователя".into(),
                    data: Value::String(text.clone()),
                });
                if !text.is_empty() {
                    self.output.push(text.clone());
                    self.user_messages.push(Self::make_user_message(&text));
                }
                Ok(Value::Undefined)
            }
            "подключитьобработчикожидания" | "attachidlehandler" => {
                let procedure = arg(0).to_1c_string();
                if !procedure.trim().is_empty() {
                    let interval = arg(1).as_number().unwrap_or(0.0);
                    let once = args.get(2).map(|v| v.truthy()).unwrap_or(false);
                    self.idle_handlers
                        .retain(|h| !names_eq(&h.procedure, &procedure));
                    self.idle_handlers.push(IdleHandler {
                        procedure,
                        interval,
                        once,
                    });
                }
                Ok(Value::Undefined)
            }
            "отключитьобработчикожидания" | "detachidlehandler" => {
                let procedure = arg(0).to_1c_string();
                if procedure.trim().is_empty() {
                    self.idle_handlers.clear();
                } else {
                    self.idle_handlers
                        .retain(|h| !names_eq(&h.procedure, &procedure));
                }
                Ok(Value::Undefined)
            }
            // Modeled UI / transaction / diagnostic entry points: accepted as
            // no-ops (the headless interpreter has no interactive shell or
            // transaction manager) so object modules using them keep running.
            "установитьпривилегированныйрежим"
            | "setprivilegedmode"
            | "закрыть"
            | "close"
            | "показатьзначение"
            | "showvalue"
            | "выполнитьобработкуоповещения"
            | "запуститьприложение"
            | "runapplication"
            | "начатьтранзакцию"
            | "begintransaction"
            | "зафиксироватьтранзакцию"
            | "committransaction"
            | "отменитьтранзакцию"
            | "rollbacktransaction"
            | "записьжурналарегистрации"
            | "writeeventlog"
            | "проверитьзаполнение"
            | "checkfilled"
            | "установитьусловноеоформление"
            | "обновитьитоги"
            | "updatebalances"
            | "получитьпараметримпорта"
            | "getimportparameters"
            | "установитьсостояниедокумента"
            | "этоновый"
            | "isnew"
            | "установитьотключениебезопасногорежима"
            | "setdisableunsafemode"
            | "обновитьповторноиспользуемыезначения"
            | "refreshreusablevalues"
            | "завершитьработусистемы"
            | "terminatesystem"
            | "начатьзапускприложения"
            | "startapplication"
            | "выполнитьпроверкуправдоступа"
            | "checkaccessright"
            | "вопросасинх"
            | "questionasync"
            | "проверитьтекущиенапоминания"
            | "checkcurrentreminders"
            | "выполнить"
            | "execute" => Ok(Value::Undefined),
            "получитьидентификаторконфигурации" | "getconfigurationid" => {
                Ok(Value::String(
                    "00000000-0000-4000-8000-000000000001".into(),
                ))
            }
            "получитьимяклиенталицензирования" | "getlicensingclientname" => {
                Ok(Value::String("remove1c".into()))
            }
            "свойствоструктуры" | "structureproperty" => {
                let key = arg(1).to_1c_string();
                match arg(0) {
                    Value::Structure(s) => Ok(s
                        .iter()
                        .find(|(k, _)| names_eq(k, &key))
                        .map(|(_, v)| v.clone())
                        .unwrap_or(Value::Undefined)),
                    Value::Map(m) => Ok(m
                        .iter()
                        .find(|(k, _)| names_eq(&k.to_1c_string(), &key))
                        .map(|(_, v)| v.clone())
                        .unwrap_or(Value::Undefined)),
                    _ => Ok(Value::Undefined),
                }
            }
            "текущаяуниверсальнаядата" | "currentuniversaldate" => {
                Ok(Value::Date(crate::app::now_date()))
            }
            "представлениепериода" | "periodpresentation" => {
                let date = arg(0);
                let kind = arg(1).to_1c_string();
                Ok(Value::String(period_presentation(&date, &kind)))
            }
            "началопериода" | "begofperiod" => {
                let date = arg(0);
                let kind = arg(1).to_1c_string();
                Ok(period_boundary_by_kind(&date, &kind, false))
            }
            "конецпериода" | "endofperiod" => {
                let date = arg(0);
                let kind = arg(1).to_1c_string();
                Ok(period_boundary_by_kind(&date, &kind, true))
            }
            "началоминуты" | "begofminute" => {
                Ok(date_boundary(&arg(0), Boundary::MinuteStart))
            }
            "конецминуты" | "endofminute" => {
                Ok(date_boundary(&arg(0), Boundary::MinuteEnd))
            }
            "началосекунды" | "begofsecond" => {
                Ok(date_boundary(&arg(0), Boundary::SecondStart))
            }
            "конецсекунды" | "endofsecond" => {
                Ok(date_boundary(&arg(0), Boundary::SecondEnd))
            }
            "началодекады" | "begofdecade" => {
                Ok(date_boundary(&arg(0), Boundary::DecadeStart))
            }
            "конецдекады" | "endofdecade" => {
                Ok(date_boundary(&arg(0), Boundary::DecadeEnd))
            }
            "началополугодия" | "begofhalfyear" => {
                Ok(date_boundary(&arg(0), Boundary::HalfYearStart))
            }
            "конецполугодия" | "endofhalfyear" => {
                Ok(date_boundary(&arg(0), Boundary::HalfYearEnd))
            }
            "значениевстрокувнутр" | "valuetostringinternal" | "valueinternalstring" => {
                let text = value_to_internal_string(&arg(0), &self.value_tables)?;
                Ok(Value::String(text))
            }
            "значениеизстрокивнутр" | "valuefromstringinternal" | "valuefrominternalstring" => {
                let text = arg(0).to_1c_string();
                value_from_internal_string(&text, &mut self.value_tables)
            }
            "получитьсообщенияпользователю" | "getusermessages" => {
                let remove = args.first().map(|v| v.truthy()).unwrap_or(false);
                let result = Value::Array(self.user_messages.clone());
                if remove {
                    self.user_messages.clear();
                }
                Ok(result)
            }
            "заблокироватьданныедляредактирования" | "lockdataforediting" => {
                let target = arg(0);
                let key = self.resolve_lock_key(&target)?;
                let owner = self.effective_lock_owner();
                match self.lock_manager.acquire(&owner, key.clone(), LockMode::Exclusive) {
                    Ok(()) => Ok(Value::Undefined),
                    Err(LockError::Conflict { key, owner: held }) => {
                        Err(LangError::Runtime(format!(
                            "данные {} уже заблокированы пользователем {}",
                            key, held
                        )))
                    }
                }
            }
            "разблокироватьданныедляредактирования" | "unlockdataforediting" => {
                let target = arg(0);
                let key = self.resolve_lock_key(&target)?;
                let owner = self.effective_lock_owner();
                self.lock_manager.release(&owner, &key);
                Ok(Value::Undefined)
            }
            "получитьформу" | "getform" => {
                let name = arg(0).to_1c_string();
                Ok(Self::make_form_marker(&name))
            }
            "открытьформу" | "openform" | "открытьформумодально" | "openformmodal" => {
                let name = arg(0).to_1c_string();
                Ok(Self::make_form_marker(&name))
            }
            "получитьобщиймакет" | "getcommonlayout" => {
                let name = arg(0).to_1c_string();
                Ok(self.make_layout_marker(None, &name))
            }
            "получитьмакет" | "getlayout" => {
                let name = arg(0).to_1c_string();
                let object = if self.form_object_name.is_empty() {
                    None
                } else {
                    Some(self.form_object_name.clone())
                };
                Ok(self.make_layout_marker(object.as_deref(), &name))
            }
            "монопольныйрежим" | "exclusivemode" => Ok(Value::Bool(false)),
            "строкасоединенияинформационнойбазы" | "ibconnectionstring" => {
                Ok(Value::String("File=\"remove1c\";".into()))
            }
            "каталогпрограммы" | "programdirectory" => {
                let dir = std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                    .or_else(|| std::env::current_dir().ok())
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Ok(Value::String(dir))
            }
            "номерсеансаинформационнойбазы" | "infobasesessionnumber" => {
                Ok(Value::Number(1.0))
            }
            "получитьтекущийсеансинформационнойбазы" | "getcurrentinfobasesession" => {
                Ok(self.make_infobase_session_marker())
            }
            "получитьсеансыинформационнойбазы" | "getinfobasesessions" => {
                Ok(Value::Array(vec![self.make_infobase_session_marker()]))
            }
            "текущаяуниверсальнаядатавмиллисекундах"
            | "currentuniversaldateinmilliseconds" => {
                Ok(Value::Number(current_universal_ms()))
            }
            "кодязыка" | "languagecode" => Ok(Value::String("ru".into())),
            "значениевмассиве" | "valueinarray" => Ok(Value::Array(vec![arg(0)])),
            "удалитьизвременногохранилища" | "deletefromtemporarilystorage" => {
                let address = arg(0).to_1c_string();
                self.temp_storage.remove(&address);
                Ok(Value::Undefined)
            }
            "имякомпьютера" | "computername" => Ok(Value::String(
                std::env::var("COMPUTERNAME")
                    .or_else(|_| std::env::var("HOSTNAME"))
                    .unwrap_or_else(|_| "localhost".to_string()),
            )),
            "получитьдвоичныеданныеизстроки" | "getbinarydatafromstring" => {
                let text = arg(0).to_1c_string();
                let big = false;
                let enc = match args.get(1) {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        encoding_key_from_value(v, big)
                            .map_err(LangError::Runtime)?
                            .unwrap_or_else(|| "utf-8".into())
                    }
                    _ => "utf-8".to_string(),
                };
                let bytes = encode_text_bytes(&text, &enc).map_err(|e| {
                    LangError::Runtime(format!("ПолучитьДвоичныеДанныеИзСтроки: {}", e))
                })?;
                Ok(self.make_binary_data(&bytes))
            }
            "получитьстрокуиздвоичныхданных" | "getstringfrombinarydata" => {
                let bytes = self
                    .value_bytes(&arg(0))
                    .unwrap_or_else(|| arg(0).to_1c_string().into_bytes());
                let big = false;
                let enc = match args.get(1) {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        encoding_key_from_value(v, big)
                            .map_err(LangError::Runtime)?
                            .unwrap_or_else(|| "utf-8".into())
                    }
                    _ => "utf-8".to_string(),
                };
                Ok(Value::String(decode_text_bytes(&bytes, &enc)))
            }
            "base64строка" | "base64string" => {
                let bytes = self
                    .value_bytes(&arg(0))
                    .unwrap_or_else(|| arg(0).to_1c_string().into_bytes());
                Ok(Value::String(base64_encode(&bytes)))
            }
            "base64значение" | "base64value" => {
                let bytes = base64_decode(&arg(0).to_1c_string()).unwrap_or_default();
                Ok(self.make_binary_data(&bytes))
            }
            "получитьбуфердвоичныхданныхиздвоичныхданных"
            | "getbinarybufferfrombinarydata" => {
                let bytes = self
                    .value_bytes(&arg(0))
                    .unwrap_or_else(|| arg(0).to_1c_string().into_bytes());
                Ok(self.make_binary_buffer_marker(bytes, false))
            }
            "получитьбуфердвоичныхданныхизстроки" | "getbinarybufferfromstring" => {
                let text = arg(0).to_1c_string();
                let enc = match args.get(1) {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        encoding_key_from_value(v, false)
                            .map_err(LangError::Runtime)?
                            .unwrap_or_else(|| "utf-8".into())
                    }
                    _ => "utf-8".to_string(),
                };
                let mut bytes = encode_text_bytes(&text, &enc).map_err(|e| {
                    LangError::Runtime(format!("ПолучитьБуферДвоичныхДанныхИзСтроки: {}", e))
                })?;
                if args.get(2).map(|v| v.truthy()).unwrap_or(false) {
                    let bom: &[u8] = match enc.as_str() {
                        "utf-16le" => &[0xFF, 0xFE],
                        "utf-16be" => &[0xFE, 0xFF],
                        "utf-8" => &[0xEF, 0xBB, 0xBF],
                        _ => &[],
                    };
                    if !bom.is_empty() {
                        let mut with_bom = bom.to_vec();
                        with_bom.extend_from_slice(&bytes);
                        bytes = with_bom;
                    }
                }
                Ok(self.make_binary_buffer_marker(bytes, false))
            }
            "получитьбуфердвоичныхданныхизhexстроки" | "getbinarybufferfromhexstring" => {
                let bytes = hex_decode_bytes(&arg(0).to_1c_string()).map_err(|e| {
                    LangError::Runtime(format!("ПолучитьБуферДвоичныхДанныхИзHexСтроки: {}", e))
                })?;
                Ok(self.make_binary_buffer_marker(bytes, false))
            }
            "получитьбуфердвоичныхданныхизbase64строки"
            | "getbinarybufferfrombase64string" => {
                let bytes = base64_decode(&arg(0).to_1c_string()).ok_or_else(|| {
                    LangError::Runtime(
                        "ПолучитьБуферДвоичныхДанныхИзBase64Строки: некорректные данные Base64"
                            .into(),
                    )
                })?;
                Ok(self.make_binary_buffer_marker(bytes, false))
            }
            "получитьдвоичныеданныеизбуферадвоичныхданных"
            | "getbinarydatafrombinarybuffer" => {
                let bytes = self.value_bytes(&arg(0)).ok_or_else(|| {
                    LangError::Runtime(
                        "ПолучитьДвоичныеДанныеИзБуфераДвоичныхДанных: ожидался буфер"
                            .into(),
                    )
                })?;
                Ok(self.make_binary_data(&bytes))
            }
            "получитьстрокуизбуферадвоичныхданных" | "getstringfrombinarybuffer" => {
                let bytes = self.value_bytes(&arg(0)).ok_or_else(|| {
                    LangError::Runtime(
                        "ПолучитьСтрокуИзБуфераДвоичныхДанных: ожидался буфер".into(),
                    )
                })?;
                let enc = match args.get(1) {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        encoding_key_from_value(v, false)
                            .map_err(LangError::Runtime)?
                            .unwrap_or_else(|| "utf-8".into())
                    }
                    _ => "utf-8".to_string(),
                };
                Ok(Value::String(decode_text_bytes(&bytes, &enc)))
            }
            "pow" => Ok(Value::Number(
                arg(0).as_number().unwrap_or(0.0).powf(arg(1).as_number().unwrap_or(1.0)),
            )),
            "sqrt" => Ok(Value::Number(
                arg(0).as_number().unwrap_or(0.0).sqrt(),
            )),
            "exp" => Ok(Value::Number(
                arg(0).as_number().unwrap_or(0.0).exp(),
            )),
            "log" => Ok(Value::Number(
                arg(0).as_number().unwrap_or(0.0).ln(),
            )),
            "log10" => Ok(Value::Number(
                arg(0).as_number().unwrap_or(0.0).log10(),
            )),
            "sin" => Ok(Value::Number(
                arg(0).as_number().unwrap_or(0.0).sin(),
            )),
            "cos" => Ok(Value::Number(
                arg(0).as_number().unwrap_or(0.0).cos(),
            )),
            "tan" => Ok(Value::Number(
                arg(0).as_number().unwrap_or(0.0).tan(),
            )),
            "кодировкаurl" | "urlencode" => {
                Ok(Value::String(url_encode(&arg(0).to_1c_string())))
            }
            "получитьскоростьклиентскогосоединения"
            | "getclientconnectionspeed" => Ok(Value::Number(0.0)),
            "найти" | "find" => {
                let first = arg(0);
                let second = arg(1);
                if let Value::String(s) = &first {
                    let needle = second.to_1c_string();
                    let dir = args.get(2).and_then(|v| v.as_number()).unwrap_or(1.0);
                    let start = args.get(3).and_then(|v| v.as_number());
                    return Ok(Value::Number(
                        str_find(s, &needle, dir < 0.0, start) as f64,
                    ));
                }
                if let Value::Array(items) = &second {
                    if let Some(pos) = items.iter().position(|x| *x == first) {
                        return Ok(Value::Number(pos as f64));
                    }
                    return Ok(Value::Number(-1.0));
                }
                if let Value::Array(items) = &first {
                    if let Some(pos) = items.iter().position(|x| *x == second) {
                        return Ok(Value::Number(pos as f64));
                    }
                    return Ok(Value::Number(-1.0));
                }
                Ok(Value::Number(-1.0))
            }
            "вычислить" | "eval" => {
                let text = arg(0).to_1c_string();
                let expr = super::parser::parse_expression(&text).map_err(|e| {
                    LangError::Runtime(format!("Вычислить: ошибка разбора выражения: {}", e))
                })?;
                self.eval(&expr)
            }
            "прочитатьjson" | "readjson" => {
                let source = arg(0);
                let (text, read_as_map) = if let Some(text) = self.json_reader_text_of(&source) {
                    // `ПрочитатьJSON(ЧтениеJSON, ПрочитатьВСоответствие, ...)`:
                    // the second argument chooses Соответствие instead of
                    // Структура for JSON objects.
                    let as_map = args
                        .get(1)
                        .map(|v| v.truthy())
                        .unwrap_or(false);
                    (text, as_map)
                } else {
                    let as_map = args.get(1).map(|v| v.truthy()).unwrap_or(false);
                    (source.to_1c_string(), as_map)
                };
                match json_parse(text.trim()) {
                    Some(value) => {
                        if read_as_map {
                            Ok(json_value_to_map(value))
                        } else {
                            Ok(value)
                        }
                    }
                    None => Err(LangError::Runtime("ПрочитатьJSON: некорректный JSON".into())),
                }
            }
            "записатьjson" | "writejson" => {
                let first = arg(0);
                if is_marker(&first, "ЗаписьJSON") {
                    if let Some(id) = streaming_id(&first) {
                        let value = if args.len() >= 2 {
                            arg(1)
                        } else {
                            Value::Undefined
                        };
                        let state = self.json_writers.get_mut(id).ok_or_else(|| {
                            LangError::Runtime("объект ЗаписьJSON не найден".into())
                        })?;
                        if !state.open {
                            return Err(LangError::Runtime(
                                "ЗаписьJSON не открыт (вызовите УстановитьСтроку или ОткрытьФайл)"
                                    .into(),
                            ));
                        }
                        state
                            .write_value(&value)
                            .map_err(|e| LangError::Runtime(format!("ЗаписатьJSON: {}", e)))?;
                        return Ok(Value::Undefined);
                    }
                }
                Ok(Value::String(json_write(&first)))
            }
            "прочитатьдатуjson" | "readdatejson" => {
                let text = arg(0).to_1c_string();
                Ok(match xml_date_to_display(&text) {
                    value if value.contains('.') => Value::Date(value),
                    value => parse_date_literal(&value),
                })
            }
            "числоизшестнадцатеричнойстроки" | "числизшестнадцатеричнойстроки"
            | "numberfromhexstring" => {
                let text = arg(0).to_1c_string();
                let trimmed = text.trim().trim_start_matches("0x").trim_start_matches("0X");
                let n = u64::from_str_radix(trimmed, 16).unwrap_or(0) as f64;
                Ok(Value::Number(n))
            }
            "получитьhexстрокуиздвоичныхданных"
            | "получитьhexстрокуизбуферадвоичныхданных"
            | "gethexstringfrombinarydata" => {
                let bytes = self
                    .value_bytes(&arg(0))
                    .unwrap_or_else(|| arg(0).to_1c_string().into_bytes());
                Ok(Value::String(hex_encode(&bytes)))
            }
            "получитьbase64строкуиздвоичныхданных" | "getbase64stringfrombinarydata" => {
                let bytes = self
                    .value_bytes(&arg(0))
                    .unwrap_or_else(|| arg(0).to_1c_string().into_bytes());
                Ok(Value::String(base64_encode(&bytes)))
            }
            "получитьдвоичныеданныеизbase64строки" | "getbinarydatafrombase64string" => {
                let bytes = base64_decode(&arg(0).to_1c_string()).unwrap_or_default();
                Ok(self.make_binary_data(&bytes))
            }
            "кодироватьстроку" | "encodestring" | "раскодироватьстроку" | "decodestring" => {
                let text = arg(0).to_1c_string();
                let encode = matches!(key.as_str(), "кодироватьстроку" | "encodestring");
                let method = enum_choice_key(&arg(1)).unwrap_or_default();
                let out = match method.as_str() {
                    "base64" => {
                        if encode {
                            base64_encode(text.as_bytes())
                        } else {
                            match base64_decode(&text) {
                                Some(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                                None => {
                                    return Err(LangError::Runtime(
                                        "РаскодироватьСтроку: некорректные данные Base64"
                                            .into(),
                                    ))
                                }
                            }
                        }
                    }
                    "hex" => {
                        if encode {
                            hex_encode(text.as_bytes())
                        } else {
                            hex_decode_bytes(&text)
                                .map(|b| String::from_utf8_lossy(&b).into_owned())
                                .map_err(|e| {
                                    LangError::Runtime(format!("РаскодироватьСтроку: {}", e))
                                })?
                        }
                    }
                    "url" | "percent" => {
                        if encode {
                            url_encode(&text)
                        } else {
                            url_decode(&text).ok_or_else(|| {
                                LangError::Runtime(
                                    "РаскодироватьСтроку: некорректная URL-строка".into(),
                                )
                            })?
                        }
                    }
                    "" => {
                        return Err(LangError::Runtime(
                            "КодироватьСтроку/РаскодироватьСтроку: не указан способ кодирования"
                                .into(),
                        ))
                    }
                    other => {
                        return Err(LangError::Runtime(format!(
                            "КодироватьСтроку/РаскодироватьСтроку: неизвестный способ кодирования '{}'",
                            other
                        )))
                    }
                };
                Ok(Value::String(out))
            }
            "трег" => Ok(Value::String(title_case(&arg(0).to_1c_string()))),
            "текущийязык" | "currentlanguage" => {
                let mut lang = BTreeMap::new();
                lang.insert("Код".to_string(), Value::String("ru".into()));
                lang.insert(
                    "Наименование".to_string(),
                    Value::String("Русский".into()),
                );
                lang.insert("Представление".to_string(), Value::String("ru".into()));
                Ok(Value::Structure(lang))
            }
            "местноевремя" | "localdatetime" | "универсальноевремя" | "universaldatetime" => {
                Ok(arg(0))
            }
            "часовойпояссеанса" | "sessiontimezone" => Ok(Value::Number(0.0)),
            "текущийрежимзапуска" | "currentlaunchmode" => {
                Ok(Value::String("УправляемоеПриложение".into()))
            }
            "привилегированныйрежим" | "privilegedmode"
            | "безопасныйрежим" | "safemode"
            | "транзакцияактивна" | "transactionactive" => Ok(Value::Bool(false)),
            "установитьбезопасныйрежим" | "setsafemode" => Ok(Value::Undefined),
            "рольдоступна" | "isroleavailable" => Ok(Value::Bool(true)),
            "имяпользователя" | "username" => Ok(Value::String(
                self.db
                    .as_ref()
                    .map(|db| db.session_user().to_string())
                    .unwrap_or_default(),
            )),
            "получитьразделительпути" | "getpathseparator" => {
                Ok(Value::String(std::path::MAIN_SEPARATOR.to_string()))
            }
            "получитьмаскувсефайлы" | "getallfilesmask" => Ok(Value::String("*.*".into())),
            "каталогвременныхфайлов" | "tempfilesdir" => {
                Ok(Value::String(std::env::temp_dir().to_string_lossy().into_owned()))
            }
            "получитьимявременногофайла" | "gettempfilename" => {
                self.temp_counter += 1;
                let ext = arg(0).to_1c_string();
                let name = if ext.is_empty() {
                    format!("remove1c_{:016x}.tmp", self.temp_counter)
                } else {
                    let ext = ext.trim_start_matches('.');
                    format!("remove1c_{:016x}.{}", self.temp_counter, ext)
                };
                Ok(Value::String(
                    std::env::temp_dir().join(name).to_string_lossy().into_owned(),
                ))
            }
            "удалитьфайлы" | "deletefiles" => {
                let first = arg(0);
                let path_text = Self::file_path_text(&first).unwrap_or_else(|| first.to_1c_string());
                let path = std::path::Path::new(&path_text);
                let mask = match args.get(1) {
                    Some(Value::Undefined) | Some(Value::Null) | None => String::new(),
                    Some(v) => v.to_1c_string(),
                };
                if path.is_dir() && !mask.trim().is_empty() {
                    if let Ok(entries) = std::fs::read_dir(path) {
                        for entry in entries.flatten() {
                            let name = entry.file_name().to_string_lossy().into_owned();
                            if file_mask_matches(&mask, &name) {
                                let p = entry.path();
                                if p.is_dir() {
                                    let _ = std::fs::remove_dir_all(&p);
                                } else {
                                    let _ = std::fs::remove_file(&p);
                                }
                            }
                        }
                    }
                } else if path.is_dir() {
                    let _ = std::fs::remove_dir_all(path);
                } else {
                    let _ = std::fs::remove_file(path);
                }
                Ok(Value::Undefined)
            }
            "копироватьфайл" | "copyfile" => {
                let from_val = arg(0);
                let to_val = arg(1);
                let from = Self::file_path_text(&from_val).unwrap_or_else(|| from_val.to_1c_string());
                let mut to = Self::file_path_text(&to_val).unwrap_or_else(|| to_val.to_1c_string());
                let to_path = std::path::Path::new(&to);
                if to_path.is_dir() {
                    if let Some(name) = std::path::Path::new(&from).file_name() {
                        to = to_path.join(name).to_string_lossy().into_owned();
                    }
                }
                match std::fs::copy(&from, &to) {
                    Ok(_) => Ok(Value::Undefined),
                    Err(e) => Err(LangError::Runtime(format!(
                        "КопироватьФайл: {} -> {}: {}",
                        from, to, e
                    ))),
                }
            }
            "переместитьфайл" | "movefile" => {
                let from_val = arg(0);
                let to_val = arg(1);
                let from = Self::file_path_text(&from_val).unwrap_or_else(|| from_val.to_1c_string());
                let to = Self::file_path_text(&to_val).unwrap_or_else(|| to_val.to_1c_string());
                move_file_path(&from, &to)?;
                Ok(Value::Undefined)
            }
            "создатькаталог" | "createdirectory" | "createdir" => {
                let val = arg(0);
                let path_text = Self::file_path_text(&val).unwrap_or_else(|| val.to_1c_string());
                let path = std::path::Path::new(&path_text);
                match std::fs::create_dir_all(path) {
                    Ok(()) => Ok(Value::String(
                        if path_text.is_empty() {
                            String::new()
                        } else {
                            path.to_string_lossy().into_owned()
                        },
                    )),
                    Err(e) => Err(LangError::Runtime(format!(
                        "СоздатьКаталог: {}: {}",
                        path_text, e
                    ))),
                }
            }
            "найтифайлы" | "findfiles" => {
                let dir_val = arg(0);
                let dir_text = Self::file_path_text(&dir_val).unwrap_or_else(|| dir_val.to_1c_string());
                let mask = match args.get(1) {
                    Some(Value::Undefined) | Some(Value::Null) | None => "*.*".to_string(),
                    Some(v) => v.to_1c_string(),
                };
                let recursive = args.get(2).map(|v| v.truthy()).unwrap_or(false);
                find_files(&dir_text, &mask, recursive)
            }
            "побитовоеи" | "bitwiseand" => Ok(Value::Number(
                (arg(0).as_number().unwrap_or(0.0) as i64
                    & arg(1).as_number().unwrap_or(0.0) as i64) as f64,
            )),
            "побитовоеили" | "bitwiseor" => Ok(Value::Number(
                (arg(0).as_number().unwrap_or(0.0) as i64
                    | arg(1).as_number().unwrap_or(0.0) as i64) as f64,
            )),
            "побитовоеисключающееили" | "bitwisexor" => Ok(Value::Number(
                (arg(0).as_number().unwrap_or(0.0) as i64
                    ^ arg(1).as_number().unwrap_or(0.0) as i64) as f64,
            )),
            "булево" | "boolean" => Ok(Value::Bool(to_boolean(&arg(0)))),
            _ => Err(LangError::Runtime(format!("неизвестная функция: {}", name))),
        }
    }

    fn selection_field(&self, id: usize, name: &str) -> Result<Value, LangError> {
        let sel = self
            .selections
            .get(id)
            .ok_or_else(|| LangError::Runtime("выборка не найдена".into()))?;
        let res = self
            .query_results
            .get(sel.result_id)
            .ok_or_else(|| LangError::Runtime("результат запроса не найден".into()))?;
        if sel.pos < 0 || sel.pos as usize >= res.rows.len() {
            return Err(LangError::Runtime(
                "текущая запись выборки не установлена (вызовите Следующий())".into(),
            ));
        }
        let idx = if matches!(norm(name).as_str(), "текущаястрока" | "currentrow") {
            let mut s = BTreeMap::new();
            if let Some(row) = res.rows.get(sel.pos as usize) {
                for (i, col) in res.columns.iter().enumerate() {
                    s.insert(
                        col.clone(),
                        row.get(i).cloned().unwrap_or(Value::Undefined),
                    );
                }
            }
            return Ok(Value::Structure(s));
        } else {
            res.column_index(name)
                .ok_or_else(|| LangError::Runtime(format!("поле выборки не найдено: {}", name)))?
        };
        res.rows[sel.pos as usize]
            .get(idx)
            .cloned()
            .ok_or_else(|| LangError::Runtime(format!("поле выборки не найдено: {}", name)))
    }

    // ---- ТаблицаЗначений --------------------------------------------------

    fn vt_table(&self, id: usize) -> Result<&ValueTableState, LangError> {
        self.value_tables
            .get(id)
            .ok_or_else(|| LangError::Runtime("таблица значений не найдена".into()))
    }

    fn vt_table_mut(&mut self, id: usize) -> Result<&mut ValueTableState, LangError> {
        self.value_tables
            .get_mut(id)
            .ok_or_else(|| LangError::Runtime("таблица значений не найдена".into()))
    }

    /// Canonical column name (columns are matched case-insensitively).
    fn vt_column(&self, table_id: usize, name: &str) -> Result<String, LangError> {
        let table = self.vt_table(table_id)?;
        table
            .columns
            .iter()
            .find(|c| names_eq(c, name))
            .cloned()
            .ok_or_else(|| {
                LangError::Runtime(format!("колонка {} не найдена в таблице значений", name))
            })
    }

    fn vt_new_table(&mut self) -> Value {
        let id = self.value_tables.len();
        self.value_tables.push(ValueTableState::default());
        Value::ValueTable(id)
    }

    fn vt_columns_add(&mut self, table_id: usize, name: &str) -> Result<Value, LangError> {
        let table = self.vt_table_mut(table_id)?;
        if table.columns.iter().any(|c| names_eq(c, name)) {
            return Err(LangError::Runtime(format!(
                "колонка {} уже существует в таблице значений",
                name
            )));
        }
        table.columns.push(name.to_string());
        for row in &mut table.rows {
            row.insert(name.to_string(), Value::Undefined);
        }
        Ok(Value::Undefined)
    }

    fn vt_add_row(&mut self, table_id: usize) -> Result<Value, LangError> {
        let row_idx = {
            let table = self.vt_table_mut(table_id)?;
            let mut row = BTreeMap::new();
            for c in &table.columns {
                row.insert(c.clone(), Value::Undefined);
            }
            table.rows.push(row);
            table.rows.len() - 1
        };
        let handle = self.value_table_rows.len();
        self.value_table_rows.push(ValueTableRowState {
            table_id,
            row: row_idx,
        });
        Ok(Value::ValueTableRow(handle))
    }

    fn vt_row_handle(&mut self, table_id: usize, index: isize) -> Result<Value, LangError> {
        let len = self.vt_table(table_id)?.rows.len();
        if index < 0 || index as usize >= len {
            return Err(LangError::Runtime(format!(
                "индекс {} вне границ таблицы значений (размер {})",
                index, len
            )));
        }
        let handle = self.value_table_rows.len();
        self.value_table_rows.push(ValueTableRowState {
            table_id,
            row: index as usize,
        });
        Ok(Value::ValueTableRow(handle))
    }

    fn vt_row_parts(&self, handle: usize) -> Result<(usize, usize), LangError> {
        let h = self
            .value_table_rows
            .get(handle)
            .ok_or_else(|| LangError::Runtime("строка таблицы значений не найдена".into()))?;
        Ok((h.table_id, h.row))
    }

    fn vt_row_get(&self, handle: usize, name: &str) -> Result<Value, LangError> {
        let (table_id, row_idx) = self.vt_row_parts(handle)?;
        let column = self.vt_column(table_id, name)?;
        let table = self.vt_table(table_id)?;
        let row = table.rows.get(row_idx).ok_or_else(|| {
            LangError::Runtime("строка таблицы значений не найдена".into())
        })?;
        Ok(row.get(&column).cloned().unwrap_or(Value::Undefined))
    }

    fn vt_row_set(&mut self, handle: usize, name: &str, value: Value) -> Result<(), LangError> {
        let (table_id, row_idx) = self.vt_row_parts(handle)?;
        let column = self.vt_column(table_id, name)?;
        let table = self.vt_table_mut(table_id)?;
        let row = table.rows.get_mut(row_idx).ok_or_else(|| {
            LangError::Runtime("строка таблицы значений не найдена".into())
        })?;
        row.insert(column, value);
        Ok(())
    }

    fn vt_delete_row(&mut self, table_id: usize, index: isize) -> Result<Value, LangError> {
        let table = self.vt_table_mut(table_id)?;
        if index < 0 || index as usize >= table.rows.len() {
            return Err(LangError::Runtime(format!(
                "индекс {} вне границ таблицы значений (размер {})",
                index,
                table.rows.len()
            )));
        }
        table.rows.remove(index as usize);
        Ok(Value::Undefined)
    }

    fn vt_unload_column(&self, table_id: usize, name: &str) -> Result<Value, LangError> {
        let column = self.vt_column(table_id, name)?;
        let table = self.vt_table(table_id)?;
        Ok(Value::Array(
            table
                .rows
                .iter()
                .map(|r| r.get(&column).cloned().unwrap_or(Value::Undefined))
                .collect(),
        ))
    }

    /// Modeled: loads `min(array length, row count)` values; rows beyond the
    /// array keep their current value.
    fn vt_load_column(
        &mut self,
        array: &Value,
        table_id: usize,
        name: &str,
    ) -> Result<Value, LangError> {
        let values = match array {
            Value::Array(a) => a.clone(),
            other => {
                return Err(LangError::Runtime(format!(
                    "ЗагрузитьКолонку: ожидался массив, получено {}",
                    other
                )))
            }
        };
        let column = self.vt_column(table_id, name)?;
        let table = self.vt_table_mut(table_id)?;
        for (row, value) in table.rows.iter_mut().zip(values.into_iter()) {
            row.insert(column.clone(), value);
        }
        Ok(Value::Undefined)
    }

    fn vt_find(&mut self, table_id: usize, value: &Value, name: &str) -> Result<Value, LangError> {
        let column = self.vt_column(table_id, name)?;
        let index = {
            let table = self.vt_table(table_id)?;
            table
                .rows
                .iter()
                .position(|r| r.get(&column) == Some(value))
        };
        match index {
            Some(idx) => self.vt_row_handle(table_id, idx as isize),
            None => Ok(Value::Undefined),
        }
    }

    /// Sorts rows by one or more columns; a trailing `Возр`/`Убыв` (or
    /// `Asc`/`Desc`) selects the direction for each column. Stable.
    fn vt_sort(&mut self, table_id: usize, spec: &Value) -> Result<Value, LangError> {
        let specs = parse_sort_specs(spec);
        if specs.is_empty() {
            return Err(LangError::Runtime(
                "ТаблицаЗначений.Сортировать: не указана колонка сортировки".into(),
            ));
        }
        let mut resolved = Vec::new();
        for (name, desc) in specs {
            let column = self.vt_column(table_id, &name)?;
            resolved.push((column, desc));
        }
        let table = self.vt_table_mut(table_id)?;
        table.rows.sort_by(|a, b| {
            for (column, desc) in &resolved {
                let av = a.get(column).cloned().unwrap_or(Value::Undefined);
                let bv = b.get(column).cloned().unwrap_or(Value::Undefined);
                let mut ord = compare_vt_values(&av, &bv);
                if *desc {
                    ord = ord.reverse();
                }
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            std::cmp::Ordering::Equal
        });
        Ok(Value::Undefined)
    }

    /// `НайтиСтроки(Отбор)`: returns row handles matching every condition in
    /// the filter structure (column name -> value). An empty filter returns
    /// all rows.
    fn vt_find_rows(&mut self, table_id: usize, filter: &Value) -> Result<Value, LangError> {
        let conditions: Vec<(String, Value)> = match filter {
            Value::Structure(s) => s.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            Value::Map(m) => {
                let mut out = Vec::with_capacity(m.len());
                for (k, v) in m {
                    let key = match k {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => crate::core::value::format_number(*n),
                        other => {
                            return Err(LangError::Runtime(format!(
                                "НайтиСтроки: имя колонки должно быть строкой, получено {}",
                                other
                            )))
                        }
                    };
                    out.push((key, v.clone()));
                }
                out
            }
            Value::Undefined => Vec::new(),
            other => {
                return Err(LangError::Runtime(format!(
                    "НайтиСтроки: отбор должен быть структурой, получено {}",
                    other
                )))
            }
        };
        let mut canonical = Vec::with_capacity(conditions.len());
        for (name, value) in conditions {
            let col = self.vt_column(table_id, &name)?;
            canonical.push((col, value));
        }
        let matches: Vec<usize> = {
            let table = self.vt_table(table_id)?;
            table
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| {
                    canonical
                        .iter()
                        .all(|(col, value)| row.get(col) == Some(value))
                })
                .map(|(i, _)| i)
                .collect()
        };
        let mut result = Vec::with_capacity(matches.len());
        for idx in matches {
            result.push(self.vt_row_handle(table_id, idx as isize)?);
        }
        Ok(Value::Array(result))
    }

    /// `Вставить(Индекс)`: inserts an empty row and returns its handle.
    fn vt_insert_row(&mut self, table_id: usize, index: isize) -> Result<Value, LangError> {
        let row_idx = {
            let table = self.vt_table_mut(table_id)?;
            if index < 0 || index as usize > table.rows.len() {
                return Err(LangError::Runtime(format!(
                    "индекс вставки {} вне границ таблицы значений (размер {})",
                    index,
                    table.rows.len()
                )));
            }
            let mut row = BTreeMap::new();
            for c in &table.columns {
                row.insert(c.clone(), Value::Undefined);
            }
            table.rows.insert(index as usize, row);
            index as usize
        };
        let handle = self.value_table_rows.len();
        self.value_table_rows.push(ValueTableRowState {
            table_id,
            row: row_idx,
        });
        Ok(Value::ValueTableRow(handle))
    }

    fn vt_columns_find(&self, table_id: usize, name: &str) -> Result<Value, LangError> {
        let table = self.vt_table(table_id)?;
        Ok(table
            .columns
            .iter()
            .find(|c| names_eq(c, name))
            .map(|c| Value::String(c.clone()))
            .unwrap_or(Value::Undefined))
    }

    fn vt_columns_remove(&mut self, table_id: usize, name: &str) -> Result<Value, LangError> {
        let column = self.vt_column(table_id, name)?;
        let table = self.vt_table_mut(table_id)?;
        table.columns.retain(|c| *c != column);
        for row in &mut table.rows {
            row.remove(&column);
        }
        Ok(Value::Undefined)
    }

    fn vt_total(&self, table_id: usize, name: &str) -> Result<Value, LangError> {
        let column = self.vt_column(table_id, name)?;
        let table = self.vt_table(table_id)?;
        if table.rows.is_empty() {
            return Ok(Value::Number(0.0));
        }
        let mut sum = 0.0;
        let mut any = false;
        for row in &table.rows {
            if let Some(n) = row.get(&column).and_then(|v| v.as_number()) {
                sum += n;
                any = true;
            }
        }
        if any {
            Ok(Value::Number(sum))
        } else {
            Ok(Value::Undefined)
        }
    }

    fn column_list(table: &ValueTableState, spec: &Value) -> Vec<String> {
        let mut requested: Vec<String> = Vec::new();
        match spec {
            Value::String(text) => {
                for part in text.split(',') {
                    let p = part.trim();
                    if !p.is_empty() {
                        requested.push(p.to_string());
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    let p = item.to_1c_string();
                    if !p.trim().is_empty() {
                        requested.push(p.trim().to_string());
                    }
                }
            }
            Value::Undefined | Value::Null => return table.columns.clone(),
            other => {
                let p = other.to_1c_string();
                if !p.trim().is_empty() {
                    requested.push(p.trim().to_string());
                }
            }
        }
        table
            .columns
            .iter()
            .filter(|c| requested.iter().any(|r| names_eq(r, c)))
            .cloned()
            .collect()
    }

    fn vt_fill_values(
        &mut self,
        table_id: usize,
        value: &Value,
        columns: &Value,
    ) -> Result<Value, LangError> {
        let cols = {
            let table = self.vt_table(table_id)?;
            Self::column_list(table, columns)
        };
        let table = self.vt_table_mut(table_id)?;
        for row in &mut table.rows {
            for c in &cols {
                row.insert(c.clone(), value.clone());
            }
        }
        Ok(Value::Undefined)
    }

    fn vt_convolve(
        &mut self,
        table_id: usize,
        columns: &Value,
        sums: &Value,
    ) -> Result<Value, LangError> {
        let (group_cols, sum_cols) = {
            let table = self.vt_table(table_id)?;
            let group = Self::column_list(table, columns);
            let sum: Vec<String> = match sums {
                Value::Undefined | Value::Null => table
                    .columns
                    .iter()
                    .filter(|c| !group.contains(c))
                    .cloned()
                    .collect(),
                other => Self::column_list(table, other)
                    .into_iter()
                    .filter(|c| !group.contains(c))
                    .collect(),
            };
            (group, sum)
        };
        let source = self.vt_table(table_id)?.clone();
        let mut new_table = ValueTableState {
            columns: source.columns.clone(),
            rows: Vec::new(),
        };
        let mut groups: Vec<(Vec<Value>, usize)> = Vec::new();
        for row in &source.rows {
            let key: Vec<Value> = group_cols
                .iter()
                .map(|c| row.get(c).cloned().unwrap_or(Value::Undefined))
                .collect();
            if let Some((_, idx)) = groups.iter().find(|(k, _)| *k == key) {
                let target = &mut new_table.rows[*idx];
                for c in &sum_cols {
                    let incoming = row.get(c).cloned().unwrap_or(Value::Undefined);
                    let current = target.get(c).cloned().unwrap_or(Value::Undefined);
                    match (current.as_number(), incoming.as_number()) {
                        (Some(a), Some(b)) if !matches!(current, Value::Undefined) => {
                            target.insert(c.clone(), Value::Number(a + b));
                        }
                        _ => {}
                    }
                }
            } else {
                groups.push((key, new_table.rows.len()));
                new_table.rows.push(row.clone());
            }
        }
        let id = self.value_tables.len();
        self.value_tables.push(new_table);
        Ok(Value::ValueTable(id))
    }

    fn vt_choose_row(&mut self, table_id: usize) -> Result<Value, LangError> {
        if self.vt_table(table_id)?.rows.is_empty() {
            return Ok(Value::Undefined);
        }
        self.vt_row_handle(table_id, 0)
    }

    fn vt_choose_rows(&mut self, table_id: usize) -> Result<Value, LangError> {
        let len = self.vt_table(table_id)?.rows.len();
        let mut out = Vec::with_capacity(len);
        for idx in 0..len {
            out.push(self.vt_row_handle(table_id, idx as isize)?);
        }
        Ok(Value::Array(out))
    }

    fn vt_unload(&self, table_id: usize, columns: &Value) -> Result<Value, LangError> {
        let table = self.vt_table(table_id)?;
        let cols = match columns {
            Value::Undefined | Value::Null => table.columns.clone(),
            other => Self::column_list(table, other),
        };
        let mut rows = Vec::with_capacity(table.rows.len());
        for row in &table.rows {
            let mut s = BTreeMap::new();
            for c in &cols {
                s.insert(c.clone(), row.get(c).cloned().unwrap_or(Value::Undefined));
            }
            rows.push(Value::Structure(s));
        }
        Ok(Value::Array(rows))
    }

    /// All named properties of a value used as a source for
    /// `ЗаполнитьЗначенияСвойств` (structures, rows and object attributes).
    fn value_properties(&self, value: &Value) -> Result<Vec<(String, Value)>, LangError> {
        if let Some(kind) = marker_kind(value) {
            match norm(kind).as_str() {
                "элементсписказначений" => {
                    let props = [
                        "Значение",
                        "Представление",
                        "ПометкаУдаления",
                        "Картинка",
                        "Идентификатор",
                    ];
                    let mut out = Vec::new();
                    for p in props {
                        if let Ok(v) = self.list_element_property(value, p) {
                            out.push((p.to_string(), v));
                        }
                    }
                    return Ok(out);
                }
                "строкадеревазначений" => {
                    let tree_id = streaming_id(value).ok_or_else(|| {
                        LangError::Runtime("строка дерева значений не найдена".into())
                    })?;
                    let row_id = match value {
                        Value::Structure(s) => s
                            .get(ROW_KEY)
                            .and_then(|v| v.as_number())
                            .map(|n| n as usize),
                        _ => None,
                    }
                    .ok_or_else(|| {
                        LangError::Runtime("строка дерева значений не найдена".into())
                    })?;
                    let tree = self
                        .value_trees
                        .get(tree_id)
                        .ok_or_else(|| LangError::Runtime("дерево значений не найдено".into()))?;
                    let row = tree
                        .rows
                        .get(row_id)
                        .filter(|r| r.alive)
                        .ok_or_else(|| {
                            LangError::Runtime("строка дерева значений не найдена".into())
                        })?;
                    return Ok(tree
                        .columns
                        .iter()
                        .map(|c| {
                            (
                                c.clone(),
                                row.values.get(c).cloned().unwrap_or(Value::Undefined),
                            )
                        })
                        .collect());
                }
                "фиксированнаяструктура" | "fixedstructure" => {
                    if let Value::Structure(s) = value {
                        return Ok(s
                            .iter()
                            .filter(|(k, _)| !k.starts_with('\u{1}'))
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect());
                    }
                }
                _ => {}
            }
        }
        match value {
            Value::Structure(s) => {
                Ok(s.iter()
                    .filter(|(k, _)| !k.starts_with('\u{1}'))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect())
            }
            Value::Map(m) => {
                let mut out = Vec::new();
                for (k, v) in m {
                    let key = match k {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => crate::core::value::format_number(*n),
                        other => {
                            return Err(LangError::Runtime(format!(
                                "ЗаполнитьЗначенияСвойств: ключ источника должен быть строкой или числом, получено {}",
                                other
                            )))
                        }
                    };
                    out.push((key, v.clone()));
                }
                Ok(out)
            }
            Value::ValueTableRow(handle) => {
                let (table_id, row_idx) = self.vt_row_parts(*handle)?;
                let table = self.vt_table(table_id)?;
                let row = table.rows.get(row_idx).ok_or_else(|| {
                    LangError::Runtime("строка таблицы значений не найдена".into())
                })?;
                Ok(table
                    .columns
                    .iter()
                    .map(|c| {
                        (
                            c.clone(),
                            row.get(c).cloned().unwrap_or(Value::Undefined),
                        )
                    })
                    .collect())
            }
            Value::TabularRow(row_id) => {
                let rh = self.tab_rows.get(*row_id).ok_or_else(|| {
                    LangError::Runtime("строка табличной части не найдена".into())
                })?;
                let doc = self
                    .document_objects
                    .get(rh.doc_id)
                    .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
                let row = doc
                    .sections
                    .get(&rh.section)
                    .and_then(|rows| rows.get(rh.row))
                    .ok_or_else(|| {
                        LangError::Runtime("строка табличной части не найдена".into())
                    })?;
                let mut out = Vec::new();
                if let Some(ts) = doc
                    .meta
                    .tabular_sections
                    .iter()
                    .find(|t| t.name == rh.section)
                {
                    for a in &ts.attributes {
                        out.push((
                            a.name.clone(),
                            row.get(&a.name).cloned().unwrap_or(Value::Undefined),
                        ));
                    }
                }
                Ok(out)
            }
            Value::CatalogObject(id) => {
                let obj = self
                    .catalog_objects
                    .get(*id)
                    .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?;
                let mut out = vec![
                    ("Наименование".to_string(), Value::String(obj.description.clone())),
                    ("Код".to_string(), Value::String(obj.code.clone())),
                ];
                for (k, v) in &obj.attrs {
                    if !out.iter().any(|(n, _)| names_eq(n, k)) {
                        out.push((k.clone(), v.clone()));
                    }
                }
                Ok(out)
            }
            Value::DocumentObject(id) => {
                let doc = self
                    .document_objects
                    .get(*id)
                    .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
                let mut out = vec![
                    ("Номер".to_string(), Value::String(doc.number.clone())),
                    ("Дата".to_string(), Value::Date(doc.date.clone())),
                ];
                for (k, v) in &doc.attrs {
                    if !out.iter().any(|(n, _)| names_eq(n, k)) {
                        out.push((k.clone(), v.clone()));
                    }
                }
                Ok(out)
            }
            other => Err(LangError::Runtime(format!(
                "ЗаполнитьЗначенияСвойств: источник типа {} не поддерживается",
                other
            ))),
        }
    }

    /// Copies source properties with matching names into a receiver object,
    /// value-table row or tabular-section row; unknown receiver properties are
    /// ignored (modeled 1C `ЗаполнитьЗначенияСвойств` behavior).
    fn fill_properties_value(
        &mut self,
        receiver: &Value,
        props: &[(String, Value)],
    ) -> Result<(), LangError> {
        if let Some(kind) = marker_kind(receiver) {
            match norm(kind).as_str() {
                "элементсписказначений" => {
                    for (name, value) in props {
                        let p = norm(name);
                        if matches!(
                            p.as_str(),
                            "значение"
                                | "value"
                                | "представление"
                                | "presentation"
                                | "пометкаудаления"
                                | "marked"
                                | "пометка"
                                | "картинка"
                                | "picture"
                                | "идентификатор"
                                | "identifier"
                        ) {
                            self.list_element_set(receiver, name, value.clone())?;
                        }
                    }
                    return Ok(());
                }
                "строкадеревазначений" => {
                    for (name, value) in props {
                        let exists = {
                            let tree_id = streaming_id(receiver).ok_or_else(|| {
                                LangError::Runtime("строка дерева значений не найдена".into())
                            })?;
                            let tree = self.value_trees.get(tree_id).ok_or_else(|| {
                                LangError::Runtime("дерево значений не найдено".into())
                            })?;
                            tree.columns.iter().any(|c| names_eq(c, name))
                        };
                        if exists {
                            self.tree_row_set_by_marker(receiver, name, value.clone())?;
                        }
                    }
                    return Ok(());
                }
                "фиксированнаяструктура" | "fixedstructure" => {
                    return Err(LangError::Runtime(
                        "ФиксированнаяСтруктура: изменение свойств невозможно".into(),
                    ))
                }
                _ => {}
            }
        }
        match receiver {
            Value::CatalogObject(id) => {
                for (name, value) in props {
                    let prop = norm(name);
                    let attr_name = {
                        let obj = self.catalog_objects.get(*id).ok_or_else(|| {
                            LangError::Runtime("элемент справочника не найден".into())
                        })?;
                        obj.attrs
                            .keys()
                            .find(|k| names_eq(k, name))
                            .cloned()
                            .or_else(|| {
                                obj.meta
                                    .attributes
                                    .iter()
                                    .find(|a| names_eq(&a.name, name))
                                    .map(|a| a.name.clone())
                            })
                    };
                    match prop.as_str() {
                        "наименование" | "description" => {
                            if let Some(obj) = self.catalog_objects.get_mut(*id) {
                                obj.description = value.to_1c_string();
                            }
                        }
                        "пометкаудаления" | "marked" => {
                            if let Some(obj) = self.catalog_objects.get_mut(*id) {
                                obj.marked = value.truthy();
                            }
                        }
                        "код" | "code" | "ссылка" | "ref" => {}
                        _ => {
                            if let Some(key) = attr_name {
                                if let Some(obj) = self.catalog_objects.get_mut(*id) {
                                    obj.attrs.insert(key, value.clone());
                                }
                            }
                        }
                    }
                }
                Ok(())
            }
            Value::DocumentObject(id) => {
                for (name, value) in props {
                    let prop = norm(name);
                    let attr_name = {
                        let doc = self
                            .document_objects
                            .get(*id)
                            .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
                        doc.attrs
                            .keys()
                            .find(|k| names_eq(k, name))
                            .cloned()
                            .or_else(|| {
                                doc.meta
                                    .attributes
                                    .iter()
                                    .find(|a| names_eq(&a.name, name))
                                    .map(|a| a.name.clone())
                            })
                    };
                    match prop.as_str() {
                        "номер" | "number" => {
                            if let Some(doc) = self.document_objects.get_mut(*id) {
                                doc.number = value.to_1c_string();
                            }
                        }
                        "дата" | "date" => {
                            let normalized = normalize_date_assignment(value.clone(), name)?;
                            if let Some(doc) = self.document_objects.get_mut(*id) {
                                doc.date = normalized;
                            }
                        }
                        "проведен" | "posted" => {
                            if let Some(doc) = self.document_objects.get_mut(*id) {
                                doc.posted = value.truthy();
                            }
                        }
                        "пометкаудаления" | "marked" => {
                            if let Some(doc) = self.document_objects.get_mut(*id) {
                                doc.marked = value.truthy();
                            }
                        }
                        "ссылка" | "ref" => {}
                        _ => {
                            if let Some(key) = attr_name {
                                if let Some(doc) = self.document_objects.get_mut(*id) {
                                    doc.attrs.insert(key, value.clone());
                                }
                            }
                        }
                    }
                }
                Ok(())
            }
            Value::ValueTableRow(handle) => {
                let (table_id, row_idx) = self.vt_row_parts(*handle)?;
                for (name, value) in props {
                    let canonical = {
                        let table = self.vt_table(table_id)?;
                        table
                            .columns
                            .iter()
                            .find(|c| names_eq(c, name))
                            .cloned()
                    };
                    if let Some(col) = canonical {
                        if let Some(table) = self.value_tables.get_mut(table_id) {
                            if let Some(row) = table.rows.get_mut(row_idx) {
                                row.insert(col, value.clone());
                            }
                        }
                    }
                }
                Ok(())
            }
            Value::TabularRow(row_id) => {
                for (name, value) in props {
                    let canonical = {
                        let rh = self.tab_rows.get(*row_id).ok_or_else(|| {
                            LangError::Runtime("строка табличной части не найдена".into())
                        })?;
                        let doc = self.document_objects.get(rh.doc_id).ok_or_else(|| {
                            LangError::Runtime("документ не найден".into())
                        })?;
                        doc.meta
                            .tabular_sections
                            .iter()
                            .find(|t| t.name == rh.section)
                            .and_then(|ts| {
                                ts.attributes
                                    .iter()
                                    .find(|a| names_eq(&a.name, name))
                                    .map(|a| a.name.clone())
                            })
                    };
                    if let Some(col) = canonical {
                        self.set_row_property(*row_id, &col, value.clone())?;
                    }
                }
                Ok(())
            }
            Value::Structure(_) | Value::Map(_) => Err(LangError::Runtime(
                "ЗаполнитьЗначенияСвойств: приемник-структура должен быть переменной".into(),
            )),
            other => Err(LangError::Runtime(format!(
                "ЗаполнитьЗначенияСвойств: приемник типа {} не поддерживается",
                other
            ))),
        }
    }

    /// `ЗаполнитьЗначенияСвойств(Приемник, Источник, СписокСвойств,
    /// СписокИсключений)`: copies matching property values. Needs the AST of
    /// the receiver to mutate a structure variable in place.
    fn call_fill_properties(&mut self, args: &[Expr]) -> Result<Value, LangError> {
        if args.len() < 2 {
            return Err(LangError::Runtime(
                "ЗаполнитьЗначенияСвойств: ожидались приемник и источник".into(),
            ));
        }
        let source = self.eval(&args[1])?;
        let mut props = self.value_properties(&source)?;
        let parse_list = |v: Value| -> Option<Vec<String>> {
            match v {
                Value::Undefined | Value::Null => None,
                other => {
                    let text = other.to_1c_string();
                    let names: Vec<String> = text
                        .split(|c: char| c == ',' || c.is_whitespace())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .collect();
                    if names.is_empty() {
                        None
                    } else {
                        Some(names)
                    }
                }
            }
        };
        let include = match args.get(2) {
            Some(e) => {
                let v = self.eval(e)?;
                parse_list(v)
            }
            None => None,
        };
        let exclude = match args.get(3) {
            Some(e) => {
                let v = self.eval(e)?;
                parse_list(v)
            }
            None => None,
        };
        if let Some(inc) = &include {
            props.retain(|(name, _)| inc.iter().any(|n| names_eq(n, name)));
        }
        if let Some(exc) = &exclude {
            props.retain(|(name, _)| !exc.iter().any(|n| names_eq(n, name)));
        }
        if let Expr::Var(var) = &args[0] {
            let current = self.get_var(var);
            if let Some(Value::Structure(s)) = current.as_ref() {
                let kind = s
                    .get(MARKER_KEY)
                    .and_then(|x| x.as_str())
                    .map(|x| norm(x))
                    .unwrap_or_default();
                if kind == "фиксированнаяструктура" || kind == "fixedstructure" {
                    return Err(LangError::Runtime(
                        "ФиксированнаяСтруктура: изменение свойств невозможно".into(),
                    ));
                }
                if matches!(
                    kind.as_str(),
                    "элементсписказначений" | "строкадеревазначений"
                ) {
                    let receiver = Value::Structure(s.clone());
                    self.fill_properties_value(&receiver, &props)?;
                    return Ok(Value::Undefined);
                }
            }
            match current {
                Some(Value::Structure(_)) => {
                    if let Some(Value::Structure(s)) = self.var_mut(var) {
                        for (name, value) in props {
                            if let Some(key) =
                                s.keys().find(|k| names_eq(k, &name)).cloned()
                            {
                                s.insert(key, value);
                            }
                        }
                    }
                    return Ok(Value::Undefined);
                }
                Some(Value::Map(_)) => {
                    if let Some(Value::Map(m)) = self.var_mut(var) {
                        for (name, value) in props {
                            if let Some(pair) = m
                                .iter_mut()
                                .find(|(k, _)| matches!(k, Value::String(s) if names_eq(s, &name)))
                            {
                                pair.1 = value;
                            }
                        }
                    }
                    return Ok(Value::Undefined);
                }
                _ => {}
            }
        }
        let receiver = match &args[0] {
            Expr::Var(var) => self
                .get_var(var)
                .ok_or_else(|| LangError::Runtime(format!("переменная не найдена: {}", var)))?,
            other => self.eval(other)?,
        };
        self.fill_properties_value(&receiver, &props)?;
        Ok(Value::Undefined)
    }

    /// Display/canonical type name used by `Тип`/`ТипЗнч`.
    fn value_type_name(&self, v: &Value) -> String {
        match v {
            Value::Undefined => "Неопределено".into(),
            Value::Null => "Null".into(),
            Value::Bool(_) => "Булево".into(),
            Value::Number(_) => "Число".into(),
            Value::String(_) => "Строка".into(),
            Value::Date(_) => "Дата".into(),
            Value::Ref(r) => {
                if let Some(rest) = r.object.strip_prefix("Перечисление.") {
                    return format!("ПеречислениеСсылка.{}", rest);
                }
                if let Some(rest) = r.object.strip_prefix("ПеречислениеСсылка.") {
                    return format!("ПеречислениеСсылка.{}", rest);
                }
                if let Some(rest) = r.object.strip_prefix("Справочник.") {
                    return format!("СправочникСсылка.{}", rest);
                }
                if let Some(rest) = r.object.strip_prefix("Документ.") {
                    return format!("ДокументСсылка.{}", rest);
                }
                if let Some(db) = &self.db {
                    if let Some(o) = db
                        .config
                        .objects
                        .iter()
                        .find(|o| names_eq(&o.name, &r.object))
                    {
                        let prefix = match o.kind {
                            ObjectKind::Catalog => "СправочникСсылка",
                            ObjectKind::Document => "ДокументСсылка",
                            ObjectKind::Enumeration => "ПеречислениеСсылка",
                            ObjectKind::InformationRegister => "РегистрСведенийКлючЗаписи",
                            ObjectKind::AccumulationRegister => "РегистрНакопленияКлючЗаписи",
                            ObjectKind::Constant => "КонстантаМенеджерЗначения",
                            ObjectKind::DocumentJournal => "ЖурналДокументовСсылка",
                            ObjectKind::BusinessProcess => "БизнесПроцессСсылка",
                            ObjectKind::Task => "ЗадачаСсылка",
                            ObjectKind::Report => "ОтчетСсылка",
                            ObjectKind::DataProcessor => "ОбработкаСсылка",
                            ObjectKind::ChartOfAccounts => "ПланСчетовСсылка",
                            ObjectKind::ChartOfCharacteristicTypes => "ПланВидовХарактеристикСсылка",
                            ObjectKind::ChartOfCalculationTypes => "ПланВидовРасчетаСсылка",
                            ObjectKind::AccountingRegister => "РегистрБухгалтерииКлючЗаписи",
                            ObjectKind::CalculationRegister => "РегистрРасчетаКлючЗаписи",
                            ObjectKind::ExchangePlan => "ПланОбменаСсылка",
                            ObjectKind::FilterCriterion => "КритерийОтбораСсылка",
                            ObjectKind::Sequence => "Последовательность",
                            ObjectKind::ExternalDataSource => "ВнешнийИсточникДанных",
                        };
                        return format!("{}.{}", prefix, o.name);
                    }
                }
                "Ссылка".into()
            }
            Value::Array(_) => "Массив".into(),
            Value::Structure(s) => {
                if let Some(kind) = s.get(MARKER_KEY).and_then(|v| v.as_str()) {
                    match kind.to_lowercase().as_str() {
                        "описаниетипов" => "ОписаниеТипов".into(),
                        "списокзначений" => "СписокЗначений".into(),
                        "описаниеоповещения" => "ОписаниеОповещения".into(),
                        "наборзаписей" => "НаборЗаписей".into(),
                        "менеджерзаписи" => "МенеджерЗаписи".into(),
                        "менеджеррегистрасведений" => "МенеджерРегистраСведений".into(),
                        "менеджеррегистранакопления" => "МенеджерРегистраНакопления".into(),
                        "менеджеррегистрабухгалтерии" => "МенеджерРегистраБухгалтерии".into(),
                        "константа" => "КонстантаМенеджерЗначения".into(),
                        "метаданные" | "метаданныеколлекция" | "объектметаданных" => {
                            "ОбъектМетаданных".into()
                        }
                        "перечисление" => "ПеречислениеМенеджер".into(),
                        "элементформы" | "formitem" => s
                            .iter()
                            .find(|(k, _)| names_eq(k, "ТипЭлемента"))
                            .map(|(_, v)| v.to_1c_string())
                            .filter(|t| !t.trim().is_empty())
                            .unwrap_or_else(|| "ПолеВвода".into()),
                        "командаформы" | "formcommand" => "КомандаФормы".into(),
                        "реквизитформы" | "formattribute" => "РеквизитФормы".into(),
                        "панельформы" | "formpanel" => "Панель".into(),
                        "форма" | "form" => "Форма".into(),
                        "кнопкиформы" | "formbuttons" | "колонкиэлементаформы"
                        | "formitemcolumns" => "КоллекцияЭлементовФормы".into(),
                        other => canonical_type_name(other),
                    }
                } else {
                    "Структура".into()
                }
            }
            Value::Map(_) => "Соответствие".into(),
            Value::Query(_) => "Запрос".into(),
            Value::QueryResult(_) => "РезультатЗапроса".into(),
            Value::QuerySelection(_) => "ВыборкаИзРезультатаЗапроса".into(),
            Value::CatalogsRoot => "Справочники".into(),
            Value::DocumentsRoot => "Документы".into(),
            Value::CatalogManager(_) => "СправочникМенеджер".into(),
            Value::DocumentManager(_) => "ДокументМенеджер".into(),
            Value::CatalogObject(id) => match self.catalog_objects.get(*id) {
                Some(o) => format!("СправочникОбъект.{}", o.meta.name),
                None => "СправочникОбъект".into(),
            },
            Value::DocumentObject(id) => match self.document_objects.get(*id) {
                Some(d) => format!("ДокументОбъект.{}", d.meta.name),
                None => "ДокументОбъект".into(),
            },
            Value::TabularSection(_) => "ТаблицаЗначений".into(),
            Value::TabularRow(_) => "СтрокаТабличнойЧасти".into(),
            Value::ValueTable(_) => "ТаблицаЗначений".into(),
            Value::ValueTableColumns(_) => "КолонкиТаблицыЗначений".into(),
            Value::ValueTableRow(_) => "СтрокаТаблицыЗначений".into(),
        }
    }

    fn metadata_kind_for_collection(collection: &str) -> Option<ObjectKind> {
        match norm(collection).as_str() {
            "справочники" | "catalogs" | "справочник" | "catalog" => Some(ObjectKind::Catalog),
            "документы" | "documents" | "документ" | "document" => Some(ObjectKind::Document),
            "журналыдокументов" | "documentjournals" | "журналдокументов" => {
                Some(ObjectKind::DocumentJournal)
            }
            "перечисления" | "enumerations" | "перечисление" | "enumeration" => {
                Some(ObjectKind::Enumeration)
            }
            "регистрысведений" | "informationregisters" | "регистрсведений" => {
                Some(ObjectKind::InformationRegister)
            }
            "регистрынакопления" | "accumulationregisters" | "регистрнакопления" => {
                Some(ObjectKind::AccumulationRegister)
            }
            "регистрыбухгалтерии" | "accountingregisters" | "регистрбухгалтерии" => {
                Some(ObjectKind::AccountingRegister)
            }
            "регистрырасчета" | "calculationregisters" | "регистррасчета" => {
                Some(ObjectKind::CalculationRegister)
            }
            "планысчетов" | "chartsofaccounts" | "плансчетов" => Some(ObjectKind::ChartOfAccounts),
            "планывидовхарактеристик" | "chartsofcharacteristictypes"
            | "планвидовхарактеристик" => Some(ObjectKind::ChartOfCharacteristicTypes),
            "планывидоврасчета" | "chartsofcalculationtypes" | "планвидоврасчета" => {
                Some(ObjectKind::ChartOfCalculationTypes)
            }
            "планыобмена" | "exchangeplans" | "планобмена" => Some(ObjectKind::ExchangePlan),
            "критерииотбора" | "filtercriteria" | "критерийотбора" => {
                Some(ObjectKind::FilterCriterion)
            }
            "последовательности" | "sequences" | "последовательность" => {
                Some(ObjectKind::Sequence)
            }
            "внешниисточникиданных" | "externaldatasources" | "внешнийисточникданных" => {
                Some(ObjectKind::ExternalDataSource)
            }
            "константы" | "constants" | "константа" | "constant" => Some(ObjectKind::Constant),
            "отчеты" | "reports" | "отчет" => Some(ObjectKind::Report),
            "обработки" | "dataprocessors" | "обработка" => Some(ObjectKind::DataProcessor),
            "бизнеспроцессы" | "businessprocesses" => Some(ObjectKind::BusinessProcess),
            "задачи" | "tasks" | "задача" => Some(ObjectKind::Task),
            _ => None,
        }
    }

    fn metadata_pseudo_collection_name(name: &str) -> Option<&'static str> {
        match norm(name).as_str() {
            "регламентныезадания" | "scheduledjobs" => Some("РегламентныеЗадания"),
            "общиемакеты" | "commonlayouts" | "commontemplates" => Some("ОбщиеМакеты"),
            "общиеформы" | "commonforms" => Some("ОбщиеФормы"),
            "функциональныеопции" | "functionaloptions" => Some("ФункциональныеОпции"),
            "общиереквизиты" | "commonattributes" => Some("ОбщиеРеквизиты"),
            "вебсервисы" | "webservices" => Some("ВебСервисы"),
            "httpсервисы" | "httpservices" => Some("HTTPСервисы"),
            "хранилищанастроек" | "settingsstorages" => Some("ХранилищаНастроек"),
            "роли" | "roles" => Some("Роли"),
            "общиекоманды" | "commoncommands" => Some("ОбщиеКоманды"),
            "языки" | "languages" => Some("Языки"),
            "общиекартинки" | "commonpictures" => Some("ОбщиеКартинки"),
            "стили" | "styles" => Some("Стили"),
            "пакетыxdto" | "xdtopackages" => Some("ПакетыXDTO"),
            "планыобмена" | "exchangeplans" => Some("ПланыОбмена"),
            _ => None,
        }
    }

    fn metadata_collection_canonical(name: &str) -> &'static str {
        match Self::metadata_kind_for_collection(name) {
            Some(ObjectKind::Catalog) => "Справочники",
            Some(ObjectKind::Document) => "Документы",
            Some(ObjectKind::DocumentJournal) => "ЖурналыДокументов",
            Some(ObjectKind::Enumeration) => "Перечисления",
            Some(ObjectKind::InformationRegister) => "РегистрыСведений",
            Some(ObjectKind::AccumulationRegister) => "РегистрыНакопления",
            Some(ObjectKind::AccountingRegister) => "РегистрыБухгалтерии",
            Some(ObjectKind::CalculationRegister) => "РегистрыРасчета",
            Some(ObjectKind::ChartOfAccounts) => "ПланыСчетов",
            Some(ObjectKind::ChartOfCharacteristicTypes) => "ПланыВидовХарактеристик",
            Some(ObjectKind::ChartOfCalculationTypes) => "ПланыВидовРасчета",
            Some(ObjectKind::ExchangePlan) => "ПланыОбмена",
            Some(ObjectKind::FilterCriterion) => "КритерииОтбора",
            Some(ObjectKind::Sequence) => "Последовательности",
            Some(ObjectKind::ExternalDataSource) => "ВнешниеИсточникиДанных",
            Some(ObjectKind::Constant) => "Константы",
            Some(ObjectKind::Report) => "Отчеты",
            Some(ObjectKind::DataProcessor) => "Обработки",
            Some(ObjectKind::BusinessProcess) => "БизнесПроцессы",
            Some(ObjectKind::Task) => "Задачи",
            _ => "",
        }
    }

    fn collection_marker(kind: &str, name: &str, items: Vec<Value>) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String(kind.to_string()));
        s.insert(NAME_KEY.to_string(), Value::String(name.to_string()));
        s.insert("Имя".to_string(), Value::String(name.to_string()));
        s.insert(ITEMS_KEY.to_string(), Value::Array(items));
        Value::Structure(s)
    }

    fn subsystem_marker(&self, sub: &crate::meta::Subsystem, depth: usize) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("ОбъектМетаданных".into()));
        s.insert("Имя".to_string(), Value::String(sub.name.clone()));
        s.insert("Синоним".to_string(), Value::String(sub.synonym.clone()));
        s.insert(
            "ПолноеИмя".to_string(),
            Value::String(format!("Подсистема.{}", sub.name)),
        );
        s.insert(
            "ИмяКоллекции".to_string(),
            Value::String("Подсистемы".into()),
        );
        if depth < 32 {
            let mut children = Vec::new();
            if let Some(db) = &self.db {
                if !sub.child_guids.is_empty() {
                    for guid in &sub.child_guids {
                        if let Some(child) = db
                            .config
                            .subsystem_defs
                            .iter()
                            .find(|c| c.guid == *guid)
                        {
                            children.push(self.subsystem_marker(child, depth + 1));
                        }
                    }
                } else {
                    for name in &sub.children {
                        if let Some(child) = db.config.subsystem_defs.iter().find(|c| {
                            names_eq(&c.name, name)
                                && c.parent
                                    .as_deref()
                                    .map(|p| names_eq(p, &sub.name))
                                    .unwrap_or(false)
                        }) {
                            children.push(self.subsystem_marker(child, depth + 1));
                        }
                    }
                }
            }
            s.insert(
                "Подсистемы".to_string(),
                Self::collection_marker(
                    "МетаданныеПодсистемы",
                    &format!("{}.Подсистемы", sub.name),
                    children,
                ),
            );
        }
        Value::Structure(s)
    }

    fn subsystems_collection(&self) -> Value {
        let mut items = Vec::new();
        if let Some(db) = &self.db {
            if !db.config.subsystem_defs.is_empty() {
                for sub in db
                    .config
                    .subsystem_defs
                    .iter()
                    .filter(|s| s.parent.is_none())
                {
                    items.push(self.subsystem_marker(sub, 0));
                }
                if items.is_empty() {
                    for sub in &db.config.subsystem_defs {
                        items.push(self.subsystem_marker(sub, 0));
                    }
                }
            } else {
                for name in &db.config.subsystems {
                    let mut s = BTreeMap::new();
                    s.insert(MARKER_KEY.to_string(), Value::String("ОбъектМетаданных".into()));
                    s.insert("Имя".to_string(), Value::String(name.clone()));
                    s.insert("Синоним".to_string(), Value::String(String::new()));
                    s.insert(
                        "ПолноеИмя".to_string(),
                        Value::String(format!("Подсистема.{}", name)),
                    );
                    s.insert(
                        "ИмяКоллекции".to_string(),
                        Value::String("Подсистемы".into()),
                    );
                    items.push(Value::Structure(s));
                }
            }
        }
        Self::collection_marker("МетаданныеПодсистемы", "Подсистемы", items)
    }

    fn common_module_meta_marker(&self, module: &crate::meta::CommonModule) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("ОбъектМетаданных".into()));
        s.insert("Имя".to_string(), Value::String(module.name.clone()));
        s.insert("Синоним".to_string(), Value::String(module.synonym.clone()));
        s.insert(
            "ПолноеИмя".to_string(),
            Value::String(format!("ОбщийМодуль.{}", module.name)),
        );
        s.insert(
            "ИмяКоллекции".to_string(),
            Value::String("ОбщиеМодули".into()),
        );
        Value::Structure(s)
    }

    fn common_modules_collection(&self) -> Value {
        let items: Vec<Value> = self
            .db
            .as_ref()
            .map(|db| {
                db.config
                    .common_modules
                    .iter()
                    .map(|m| self.common_module_meta_marker(m))
                    .collect()
            })
            .unwrap_or_default();
        Self::collection_marker("МетаданныеОбщиеМодули", "ОбщиеМодули", items)
    }

    fn defined_types_collection(&self) -> Value {
        let items = Vec::new();
        if let Some(db) = &self.db {
            // Metadata references decoded from CONFIG carry kind codes; defined
            // types are not distinguished by the loader yet, so the collection
            // is intentionally empty for configurations without decoded
            // defined types (modeled).
            let _ = &db.config.metadata_refs;
        }
        Self::collection_marker("МетаданныеОпределяемыеТипы", "ОпределяемыеТипы", items)
    }

    /// Items of a metadata collection marker (either stored in its `ITEMS_KEY`
    /// or derived from `Configuration.objects` for object collections).
    fn marker_collection_items(&self, s: &BTreeMap<String, Value>) -> Vec<Value> {
        let marker_kind_text = s
            .get(MARKER_KEY)
            .and_then(|v| v.as_str())
            .map(|k| norm(k))
            .unwrap_or_default();
        if marker_kind_text == "коллекцияатрибутовdom" {
            let doc_id_opt = s
                .get(ID_KEY)
                .and_then(|v| v.as_number())
                .map(|n| n as usize);
            let node_id = s
                .get(NODE_KEY)
                .and_then(|v| v.as_number())
                .map(|n| n as usize)
                .unwrap_or(0);
            if let (Some(doc_id), Some(doc)) = (doc_id_opt, doc_id_opt.and_then(|id| self.dom_documents.get(id))) {
                if let Some(node) = doc.nodes.get(node_id) {
                    return node
                        .attrs
                        .iter()
                        .map(|aid| self.dom_node_marker(doc_id, *aid))
                        .collect();
                }
            }
            return Vec::new();
        }
        if marker_kind_text == "списокзначений" {
            if let Some(id) = s.get(ID_KEY).and_then(|v| v.as_number()).map(|n| n as usize) {
                if let Some(list) = self.value_lists.get(id) {
                    return list
                        .items
                        .iter()
                        .map(|el| self.list_element_handle(id, el))
                        .collect();
                }
            }
            return Vec::new();
        }
        if marker_kind_text == "строкидеревазначений" {
            let Some(id) = s.get(ID_KEY).and_then(|v| v.as_number()).map(|n| n as usize)
            else {
                return Vec::new();
            };
            let Some(tree) = self.value_trees.get(id) else {
                return Vec::new();
            };
            let parent = s
                .get(PARENT_KEY)
                .and_then(|v| v.as_number())
                .map(|n| n as usize);
            let siblings: Vec<usize> = match parent {
                Some(p) => tree
                    .rows
                    .get(p)
                    .map(|r| r.children.clone())
                    .unwrap_or_default(),
                None => tree.top.clone(),
            };
            return siblings
                .into_iter()
                .filter(|rid| tree.rows.get(*rid).map(|r| r.alive).unwrap_or(false))
                .map(|rid| self.tree_row_marker(id, rid))
                .collect();
        }
        if marker_kind_text == "колонкидеревазначений" {
            let Some(id) = s.get(ID_KEY).and_then(|v| v.as_number()).map(|n| n as usize)
            else {
                return Vec::new();
            };
            return self
                .value_trees
                .get(id)
                .map(|t| t.columns.iter().map(|c| Value::String(c.clone())).collect())
                .unwrap_or_default();
        }
        if let Some(Value::Array(items)) = s.get(ITEMS_KEY) {
            return items.clone();
        }
        let kind = s.get(MARKER_KEY).and_then(|v| v.as_str()).unwrap_or("");
        let own = s.get(NAME_KEY).and_then(|v| v.as_str()).unwrap_or("");
        if names_eq(kind, "МетаданныеКоллекция") {
            if let Some(obj_kind) = Self::metadata_kind_for_collection(own) {
                if let Some(db) = &self.db {
                    return db
                        .config
                        .objects
                        .iter()
                        .filter(|o| o.kind == obj_kind)
                        .map(|o| self.meta_marker_from_meta(o))
                        .collect();
                }
            }
        }
        Vec::new()
    }

    fn make_xml_type_marker(type_name: &str, namespace: &str) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("ТипДанныхXML".into()));
        s.insert("ИмяТипа".to_string(), Value::String(type_name.to_string()));
        s.insert(
            "ПространствоИмен".to_string(),
            Value::String(namespace.to_string()),
        );
        Value::Structure(s)
    }

    fn xml_type_of_value(&self, v: &Value) -> Value {
        let ns = "http://www.w3.org/2001/XMLSchema";
        let name = if uuid_text(v).is_some() {
            "xs:string"
        } else {
            match v {
                Value::Undefined | Value::Null => "xs:string",
                Value::Bool(_) => "xs:boolean",
                Value::Number(_) => "xs:decimal",
                Value::String(_) => "xs:string",
                Value::Date(_) => "xs:dateTime",
                _ => "xs:anyType",
            }
        };
        Self::make_xml_type_marker(name, ns)
    }

    fn make_file_marker(path: &std::path::Path) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("Файл".into()));
        s.insert(
            PATH_KEY.to_string(),
            Value::String(path.to_string_lossy().into_owned()),
        );
        Value::Structure(s)
    }

    fn file_path_text(v: &Value) -> Option<String> {
        match v {
            Value::Structure(s)
                if s.get(MARKER_KEY)
                    .and_then(|k| k.as_str())
                    .map(|k| names_eq(k, "Файл"))
                    .unwrap_or(false) =>
            {
                s.get(PATH_KEY)
                    .map(|p| p.to_1c_string())
                    .or_else(|| Some(String::new()))
            }
            Value::String(text) => Some(text.clone()),
            _ => None,
        }
    }

    fn grid_to_value(rows: &[Vec<String>]) -> Value {
        Value::Array(
            rows.iter()
                .map(|row| {
                    Value::Array(row.iter().map(|c| Value::String(c.clone())).collect())
                })
                .collect(),
        )
    }

    fn grid_from_value(v: Option<&Value>) -> Vec<Vec<String>> {
        let Some(Value::Array(rows)) = v else {
            return Vec::new();
        };
        rows.iter()
            .map(|row| match row {
                Value::Array(cells) => cells.iter().map(|c| c.to_1c_string()).collect(),
                other => vec![other.to_1c_string()],
            })
            .collect()
    }

    fn value_to_param_text(v: &Value) -> Option<String> {
        match v {
            Value::Undefined | Value::Null => None,
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => {
                if n.fract() == 0.0 && n.is_finite() {
                    Some(format!("{}", *n as i64))
                } else {
                    Some(format!("{}", n))
                }
            }
            Value::Bool(b) => Some(if *b { "Да" } else { "Нет" }.to_string()),
            Value::Date(d) => Some(d.clone()),
            other => Some(other.to_1c_string()),
        }
    }

    fn params_from_value(v: Option<&Value>) -> MxlParams {
        let mut params = MxlParams::new();
        if let Some(Value::Structure(fields)) = v {
            for (k, val) in fields {
                if let Some(text) = Self::value_to_param_text(val) {
                    params.insert(k.clone(), text);
                }
            }
        }
        params
    }

    fn make_layout_area_marker(name: &str, rows: &[Vec<String>], parameters: &[String]) -> Value {
        let mut a = BTreeMap::new();
        a.insert(MARKER_KEY.to_string(), Value::String("ОбластьМакета".into()));
        a.insert(NAME_KEY.to_string(), Value::String(name.to_string()));
        a.insert("Имя".to_string(), Value::String(name.to_string()));
        a.insert("Строки".to_string(), Self::grid_to_value(rows));
        let mut params = BTreeMap::new();
        for p in parameters {
            params.insert(p.clone(), Value::Undefined);
        }
        a.insert("Параметры".to_string(), Value::Structure(params));
        Value::Structure(a)
    }

    /// Builds a `Макет` marker. When the configuration has a decoded MXL
    /// template with this name (preferring one referenced by `object`), the
    /// marker carries all named areas and the whole rendered grid so that
    /// `ПолучитьОбласть`/`ПолучитьТекст` work; otherwise it stays an
    /// undecoded marker and methods raise «макет не декодирован».
    fn make_layout_marker(&self, object: Option<&str>, name: &str) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("Макет".into()));
        let resolved = self
            .db
            .as_ref()
            .and_then(|db| db.config.template_for_object(object, name));
        let display_name = resolved
            .map(|t| t.name.clone())
            .unwrap_or_else(|| name.to_string());
        s.insert(NAME_KEY.to_string(), Value::String(display_name.clone()));
        s.insert("Имя".to_string(), Value::String(display_name));
        if let Some(def) = resolved {
            if let Some(template) = &def.template {
                let empty = MxlParams::new();
                let mut areas = Vec::new();
                for area_name in template.area_names() {
                    let rows = template.render_rows(area_name, &empty).unwrap_or_default();
                    let params = template.parameters(area_name);
                    areas.push(Self::make_layout_area_marker(area_name, &rows, &params));
                }
                s.insert("ЕстьМакет".to_string(), Value::Bool(true));
                s.insert("Области".to_string(), Value::Array(areas));
                s.insert(
                    "СтрокиВсего".to_string(),
                    Self::grid_to_value(&template.render_all(&empty)),
                );
            }
        }
        Value::Structure(s)
    }

    fn make_spreadsheet_marker() -> Value {
        let mut s = BTreeMap::new();
        s.insert(
            MARKER_KEY.to_string(),
            Value::String("ТабличныйДокумент".into()),
        );
        s.insert("Области".to_string(), Value::Array(Vec::new()));
        Value::Structure(s)
    }

    /// Plain text/HTML rendering of the areas appended to a `ТабличныйДокумент`
    /// marker with each area's own parameter values substituted.
    fn spreadsheet_text(s: &BTreeMap<String, Value>) -> String {
        let mut blocks: Vec<String> = Vec::new();
        if let Some(Value::Array(areas)) = s.get("Области") {
            for area in areas {
                let text = match area {
                    Value::Structure(a) if a.contains_key("Строки") => {
                        let rows = Self::grid_from_value(a.get("Строки"));
                        let params = Self::params_from_value(a.get("Параметры"));
                        mxl::render_grid_text(&rows, &params)
                    }
                    Value::Structure(a) => a
                        .get("Текст")
                        .map(|v| v.to_1c_string())
                        .unwrap_or_default(),
                    other => other.to_1c_string(),
                };
                if !text.is_empty() {
                    blocks.push(text);
                }
            }
        }
        blocks.join("\r\n")
    }

    fn make_form_marker(name: &str) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("Форма".into()));
        s.insert(NAME_KEY.to_string(), Value::String(name.to_string()));
        s.insert("ИмяФормы".to_string(), Value::String(name.to_string()));
        s.insert("Имя".to_string(), Value::String(name.to_string()));
        s.insert("Объект".to_string(), Value::Undefined);
        s.insert("Заголовок".to_string(), Value::String(String::new()));
        s.insert("Открыта".to_string(), Value::Bool(false));
        s.insert("Параметры".to_string(), Value::Structure(BTreeMap::new()));
        Value::Structure(s)
    }

    fn make_user_info_marker(&self, name: &str) -> Value {
        let mut s = BTreeMap::new();
        s.insert(
            MARKER_KEY.to_string(),
            Value::String("ПользовательИнформационнойБазы".into()),
        );
        s.insert("Имя".to_string(), Value::String(name.to_string()));
        s.insert("ПолноеИмя".to_string(), Value::String(name.to_string()));
        s.insert(
            "УникальныйИдентификатор".to_string(),
            Value::String("00000000-0000-4000-8000-000000000002".into()),
        );
        s.insert("ЭтоАдминистратор".to_string(), Value::Bool(true));
        s.insert("Активен".to_string(), Value::Bool(true));
        s.insert("Роли".to_string(), Value::Array(Vec::new()));
        Value::Structure(s)
    }

    fn make_infobase_session_marker(&self) -> Value {
        let user = self
            .db
            .as_ref()
            .map(|db| db.session_user().to_string())
            .unwrap_or_default();
        let mut s = BTreeMap::new();
        s.insert(
            MARKER_KEY.to_string(),
            Value::String("СеансИнформационнойБазы".into()),
        );
        s.insert("НомерСеанса".to_string(), Value::Number(1.0));
        s.insert("ИмяПользователя".to_string(), Value::String(user));
        s.insert(
            "ИдентификаторСеанса".to_string(),
            Value::String("00000000-0000-4000-8000-000000000001".into()),
        );
        s.insert("ЭтоТекущийСеанс".to_string(), Value::Bool(true));
        Value::Structure(s)
    }

    fn make_user_message(text: &str) -> Value {
        let mut s = BTreeMap::new();
        s.insert(
            MARKER_KEY.to_string(),
            Value::String("СообщениеПользователю".into()),
        );
        s.insert("Текст".to_string(), Value::String(text.to_string()));
        Value::Structure(s)
    }

    fn streaming_object_marker(kind: &str, id: usize) -> Value {
        streaming_marker(kind, id)
    }

    fn make_data_block_handle(&self, id: usize) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("БлокировкаДанных".into()));
        s.insert(ID_KEY.to_string(), Value::Number(id as f64));
        Value::Structure(s)
    }

    fn make_block_element_handle(&self, id: usize, index: usize) -> Value {
        let mut s = BTreeMap::new();
        s.insert(
            MARKER_KEY.to_string(),
            Value::String("ЭлементБлокировкиДанных".into()),
        );
        s.insert(ID_KEY.to_string(), Value::Number(id as f64));
        s.insert(INDEX_KEY.to_string(), Value::Number(index as f64));
        Value::Structure(s)
    }

    fn block_id_of(s: &BTreeMap<String, Value>) -> Option<usize> {
        s.get(ID_KEY)
            .and_then(|v| v.as_number())
            .filter(|n| *n >= 0.0)
            .map(|n| n as usize)
    }

    fn block_element_key(&self, el: &DataBlockElement) -> LockKey {
        let object = el.object.trim().to_lowercase();
        if el.values.is_empty() {
            return LockKey::object(object);
        }
        if el.values.len() == 1 {
            if let Some((k, v)) = el.values.iter().next() {
                if names_eq(k, "ссылка") || names_eq(k, "ref") {
                    let key = match v {
                        Value::Ref(r) => r.key.clone(),
                        other => other.to_1c_string(),
                    };
                    return LockKey::record(object, key);
                }
            }
        }
        let parts: Vec<String> = el
            .values
            .iter()
            .map(|(k, v)| format!("{}={}", k.to_lowercase(), v.to_1c_string()))
            .collect();
        LockKey::record(object, parts.join(";"))
    }

    fn resolve_lock_key(&self, v: &Value) -> Result<LockKey, LangError> {
        let from_ref = |r: &Ref| -> Result<LockKey, LangError> {
            if r.key.trim().is_empty() {
                return Err(LangError::Runtime(
                    "блокировка данных: пустая ссылка".into(),
                ));
            }
            let object = r
                .object
                .rsplit('.')
                .next()
                .unwrap_or(&r.object)
                .trim()
                .to_lowercase();
            Ok(LockKey::record(object, r.key.clone()))
        };
        match v {
            Value::Ref(r) => from_ref(r),
            Value::CatalogObject(id) => {
                let obj = self
                    .catalog_objects
                    .get(*id)
                    .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?;
                from_ref(&Ref::new(&obj.meta.name, &obj.code))
            }
            Value::DocumentObject(id) => {
                let doc = self
                    .document_objects
                    .get(*id)
                    .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
                from_ref(&Ref::new(&doc.meta.name, &doc.number))
            }
            Value::Structure(s) => {
                if let Some(link) = s
                    .iter()
                    .find(|(k, _)| names_eq(k, "Ссылка") || names_eq(k, "Ref"))
                    .map(|(_, val)| val)
                {
                    let link = link.clone();
                    if !matches!(link, Value::Undefined | Value::Null) {
                        return self.resolve_lock_key(&link);
                    }
                }
                Err(LangError::Runtime(
                    "блокировка данных: не удалось определить объект по значению".into(),
                ))
            }
            other => Err(LangError::Runtime(format!(
                "блокировка данных: неподдерживаемый тип значения {}",
                other
            ))),
        }
    }

    fn settings_key(args: &[Value]) -> String {
        let part = |i: usize| -> String {
            match args.get(i) {
                Some(Value::Undefined) | Some(Value::Null) | None => String::new(),
                Some(v) => v.to_1c_string(),
            }
        };
        format!("{}\u{1}{}", part(0), part(1))
    }

    fn apply_settings_method(
        &mut self,
        storage: &str,
        name: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let m = norm(name);
        let is_common = storage == "common";
        match m.as_str() {
            "сохранить" | "save" | "записать" | "write" => {
                let key = Self::settings_key(args);
                let value = args.get(2).cloned().unwrap_or(Value::Undefined);
                if is_common {
                    self.common_settings.insert(key, value);
                } else {
                    self.system_settings.insert(key, value);
                }
                Ok(Value::Undefined)
            }
            "загрузить" | "load" | "получить" | "get" => {
                let key = Self::settings_key(args);
                let result = if is_common {
                    self.common_settings.get(&key).cloned()
                } else {
                    self.system_settings.get(&key).cloned()
                };
                Ok(result.unwrap_or(Value::Undefined))
            }
            "удалить" | "delete" => {
                let map = if is_common {
                    &mut self.common_settings
                } else {
                    &mut self.system_settings
                };
                if args.len() <= 1 && !args.is_empty() {
                    let prefix = format!(
                        "{}\u{1}",
                        match args.first() {
                            Some(Value::Undefined) | Some(Value::Null) | None => String::new(),
                            Some(v) => v.to_1c_string(),
                        }
                    );
                    map.retain(|k, _| !k.starts_with(&prefix));
                } else if !args.is_empty() {
                    let key = Self::settings_key(args);
                    map.remove(&key);
                } else {
                    map.clear();
                }
                Ok(Value::Undefined)
            }
            "параметры" | "parameters" => {
                let key = Self::settings_key(args);
                let stored = if is_common {
                    self.common_settings.get(&key).cloned()
                } else {
                    self.system_settings.get(&key).cloned()
                };
                match stored {
                    Some(value) => {
                        let mut s = BTreeMap::new();
                        s.insert("Настройки".to_string(), value.clone());
                        s.insert("Значение".to_string(), value);
                        s.insert(
                            "КлючОбъекта".to_string(),
                            args.first().cloned().unwrap_or(Value::Undefined),
                        );
                        s.insert(
                            "КлючНастроек".to_string(),
                            args.get(1).cloned().unwrap_or(Value::Undefined),
                        );
                        s.insert(
                            "ОписаниеНастроек".to_string(),
                            Value::String(String::new()),
                        );
                        Ok(Value::Structure(s))
                    }
                    None => Ok(Value::Undefined),
                }
            }
            _ => Err(LangError::Runtime(format!(
                "метод {} у {} не поддерживается",
                name, storage
            ))),
        }
    }

    /// Field access on modeled platform markers (enumerations, metadata,
    /// constants, registers). The marker's own structure entries are checked
    /// by the caller first.
    fn marker_property_of(&self, s: &BTreeMap<String, Value>, name: &str) -> Result<Value, LangError> {
        let kind = s
            .get(MARKER_KEY)
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let own_name = s.get(NAME_KEY).and_then(|v| v.as_str()).unwrap_or("");
        match norm(kind).as_str() {
            "элементформы" | "formitem" => match norm(name).as_str() {
                "колонки" | "columns" => {
                    Ok(named_marker("КолонкиЭлементаФормы", own_name))
                }
                "кнопки" | "buttons" => Ok(named_marker("КнопкиФормы", own_name)),
                "подчиненныеэлементы" | "childitems" | "элементы" | "items" => {
                    Ok(self.form_collection_marker("ЭлементыФормы"))
                }
                "контекстное меню" | "contextmenu" => Ok(Value::Undefined),
                _ => Ok(Value::Undefined),
            },
            "библиотекакартинок" | "picturelibrary" => {
                let mut s = BTreeMap::new();
                s.insert(MARKER_KEY.to_string(), Value::String("Картинка".into()));
                s.insert(NAME_KEY.to_string(), Value::String(name.to_string()));
                s.insert("Имя".to_string(), Value::String(name.to_string()));
                Ok(Value::Structure(s))
            }
            "картинка" | "picture" | "image" => match norm(name).as_str() {
                "имя" | "name" => Ok(Value::String(own_name.to_string())),
                "высота" | "height" | "ширина" | "width" => Ok(Value::Number(16.0)),
                "пусто" | "isempty" => Ok(Value::Bool(own_name.is_empty())),
                _ => Ok(Value::Undefined),
            },
            "панельформы" | "formpanel" => match norm(name).as_str() {
                "страницы" | "pages" => Ok(named_marker("СтраницыФормы", "")),
                "текущаястраница" | "currentpage" => Ok(Value::Undefined),
                _ => Ok(Value::Undefined),
            },
            "страницаформы" | "formpage" => {
                let idx = s
                    .get(INDEX_KEY)
                    .and_then(|v| v.as_number())
                    .map(|n| n.max(0.0) as usize)
                    .unwrap_or(0);
                match norm(name).as_str() {
                    "значение" | "value" => Ok(self
                        .form_pages
                        .get(&idx)
                        .cloned()
                        .unwrap_or(Value::Undefined)),
                    "заголовок" | "title" | "имя" | "name" => Ok(Value::String(String::new())),
                    "видимость" | "visible" => Ok(Value::Bool(true)),
                    _ => Ok(Value::Undefined),
                }
            }
            "свойстваобъектов" | "objectproperties" => match norm(name).as_str() {
                "режимиспользованиямодальности" | "usemodality" => {
                    Ok(named_marker("Перечисление", "РежимИспользованияМодальности"))
                }
                "режимсовместимости" | "compatibilitymode" => {
                    Ok(named_marker("Перечисление", "РежимСовместимости"))
                }
                _ => Ok(Value::Undefined),
            },
            "параметрыформы" => Ok(self
                .form_parameters
                .get(&norm(name))
                .cloned()
                .unwrap_or(Value::Undefined)),
            "перечисления" | "enumerations" => Ok(named_marker("Перечисление", name)),
            "перечисление" | "enumeration" => {
                if matches!(norm(name).as_str(), "метаданные" | "metadata") {
                    if let Some(db) = &self.db {
                        if let Some(meta) = db.config.objects.iter().find(|o| {
                            o.kind == ObjectKind::Enumeration && names_eq(&o.name, own_name)
                        }) {
                            return Ok(self.meta_marker_from_meta(meta));
                        }
                    }
                    return Ok(Value::Undefined);
                }
                Ok(Value::Ref(Ref::new(
                    &format!("Перечисление.{}", own_name),
                    name,
                )))
            }
            "константы" | "constants" => Ok(named_marker("Константа", name)),
            "константа" | "constant" => {
                if norm(name) == "значение" {
                    if let Some(db) = &self.db {
                        if let Some(v) = db
                            .constants
                            .iter()
                            .find(|(k, _)| names_eq(k, own_name))
                            .map(|(_, v)| v.clone())
                        {
                            return Ok(v);
                        }
                    }
                    Ok(Value::Undefined)
                } else if matches!(norm(name).as_str(), "метаданные" | "metadata") {
                    if let Some(db) = &self.db {
                        if let Some(meta) = db.config.objects.iter().find(|o| {
                            o.kind == ObjectKind::Constant && names_eq(&o.name, own_name)
                        }) {
                            return Ok(self.meta_marker_from_meta(meta));
                        }
                    }
                    Ok(Value::Undefined)
                } else {
                    Err(LangError::Runtime(format!(
                        "у константы {} нет свойства {}",
                        own_name, name
                    )))
                }
            }
            "менеджеррегистрасведений"
            | "менеджеррегистранакопления"
            | "менеджеррегистрабухгалтерии" => {
                let kind = match norm(kind).as_str() {
                    "менеджеррегистрасведений" => ObjectKind::InformationRegister,
                    "менеджеррегистранакопления" => ObjectKind::AccumulationRegister,
                    _ => ObjectKind::AccountingRegister,
                };
                if matches!(norm(name).as_str(), "метаданные" | "metadata") {
                    if let Some(db) = &self.db {
                        if let Some(meta) = db
                            .config
                            .objects
                            .iter()
                            .find(|o| o.kind == kind && names_eq(&o.name, own_name))
                        {
                            return Ok(self.meta_marker_from_meta(meta));
                        }
                    }
                    return Ok(Value::Undefined);
                }
                match norm(name).as_str() {
                    "имя" | "name" => Ok(Value::String(own_name.to_string())),
                    "полноеимя" | "fullname" => Ok(Value::String(format!(
                        "{}.{}",
                        match kind {
                            ObjectKind::InformationRegister => "РегистрСведений",
                            ObjectKind::AccumulationRegister => "РегистрНакопления",
                            _ => "РегистрБухгалтерии",
                        },
                        own_name
                    ))),
                    _ => Ok(Value::Undefined),
                }
            }
            "регистрысведений" | "informationregisters" => {
                Ok(named_marker("МенеджерРегистраСведений", name))
            }
            "регистрынакопления" | "accumulationregisters" => {
                Ok(named_marker("МенеджерРегистраНакопления", name))
            }
            "отчеты" | "reports" => Ok(Self::manager_marker(&ObjectKind::Report, name)),
            "обработки" | "dataprocessors" => {
                Ok(Self::manager_marker(&ObjectKind::DataProcessor, name))
            }
            "планысчетов" | "chartsofaccounts" => {
                Ok(Self::manager_marker(&ObjectKind::ChartOfAccounts, name))
            }
            "планывидовхарактеристик" | "chartsofcharacteristictypes" => Ok(
                Self::manager_marker(&ObjectKind::ChartOfCharacteristicTypes, name),
            ),
            "планывидоврасчета" | "chartsofcalculationtypes" => {
                Ok(Self::manager_marker(&ObjectKind::ChartOfCalculationTypes, name))
            }
            "планыобмена" | "exchangeplans" => {
                Ok(Self::manager_marker(&ObjectKind::ExchangePlan, name))
            }
            "регистрыбухгалтерии" | "accountingregisters" => {
                Ok(named_marker("МенеджерРегистраБухгалтерии", name))
            }
            "регистрырасчета" | "calculationregisters" => {
                Ok(Self::manager_marker(&ObjectKind::CalculationRegister, name))
            }
            "журналыдокументов" | "documentjournals" => {
                Ok(Self::manager_marker(&ObjectKind::DocumentJournal, name))
            }
            "бизнеспроцессы" | "businessprocesses" => {
                Ok(Self::manager_marker(&ObjectKind::BusinessProcess, name))
            }
            "задачи" | "tasks" => Ok(Self::manager_marker(&ObjectKind::Task, name)),
            "критерииотбора" | "filtercriteria" => {
                Ok(Self::manager_marker(&ObjectKind::FilterCriterion, name))
            }
            "последовательности" | "sequences" => {
                Ok(Self::manager_marker(&ObjectKind::Sequence, name))
            }
            "внешниисточникиданных" | "externaldatasources" => {
                Ok(Self::manager_marker(&ObjectKind::ExternalDataSource, name))
            }
            "менеджеробъекта" => {
                let collection = s
                    .get(OBJ_KIND_KEY)
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let kind = Self::metadata_kind_for_collection(collection);
                match norm(name).as_str() {
                    "метаданные" | "metadata" => {
                        if let (Some(kind), Some(db)) = (kind, &self.db) {
                            if let Some(meta) = db
                                .config
                                .objects
                                .iter()
                                .find(|o| o.kind == kind && names_eq(&o.name, own_name))
                            {
                                return Ok(self.meta_marker_from_meta(meta));
                            }
                        }
                        Ok(Value::Undefined)
                    }
                    "имя" | "name" => Ok(Value::String(own_name.to_string())),
                    "полноеимя" | "fullname" => Ok(Value::String(if kind.is_some() {
                        format!("{}.{}", collection.trim_end_matches('ы'), own_name)
                    } else {
                        own_name.to_string()
                    })),
                    _ => Ok(Value::Undefined),
                }
            }
            "типxdto" | "типхдто" => match norm(name).as_str() {
                "имятипа" | "typename" | "имя" | "name" => Ok(s
                    .get("ИмяТипа")
                    .cloned()
                    .unwrap_or(Value::Undefined)),
                "пространствоимен" | "namespace" | "uri" => Ok(s
                    .get("ПространствоИмен")
                    .cloned()
                    .unwrap_or(Value::Undefined)),
                _ => Ok(Value::Undefined),
            },
            "объектxdto" | "объектхдто" => {
                if let Some(v) = xdto_lookup_property(s, name) {
                    return Ok(v);
                }
                match norm(name).as_str() {
                    "тип" | "type" => {
                        if let Some(t) = s.get("Тип") {
                            return Ok(t.clone());
                        }
                        let uri = s
                            .get("ПространствоИмен")
                            .map(|v| v.to_1c_string())
                            .unwrap_or_default();
                        let type_name = s
                            .get("ИмяТипа")
                            .map(|v| v.to_1c_string())
                            .unwrap_or_default();
                        Ok(make_xdto_type(&uri, &type_name))
                    }
                    "лексическоезначение" | "lexicalvalue" => {
                        if let Some(v) = s.get("ЛексическоеЗначение") {
                            return Ok(v.clone());
                        }
                        Ok(s.get(XDTO_VALUE_KEY).cloned().unwrap_or(Value::Undefined))
                    }
                    "имятипа" | "typename" => Ok(s
                        .get("ИмяТипа")
                        .cloned()
                        .unwrap_or(Value::Undefined)),
                    "пространствоимен" | "namespace" => Ok(s
                        .get("ПространствоИмен")
                        .cloned()
                        .unwrap_or(Value::Undefined)),
                    _ => Ok(Value::Undefined),
                }
            }
            "пакетxdto" | "пакетхдто" => match norm(name).as_str() {
                "uri" | "пространствоимен" | "namespace" => Ok(s
                    .get("URI")
                    .cloned()
                    .unwrap_or(Value::Undefined)),
                "имя" | "name" => Ok(s
                    .get("Имя")
                    .cloned()
                    .unwrap_or(Value::Undefined)),
                _ => Ok(Value::Undefined),
            },
            "xmlэлемент" => Ok(s.get(name).cloned().unwrap_or(Value::Undefined)),
            "чтениеxml" | "xmlreader" => {
                let id = s
                    .get(ID_KEY)
                    .and_then(|v| v.as_number())
                    .map(|n| n as usize);
                let Some(state) = id.and_then(|id| self.xml_readers.get(id)) else {
                    return Ok(s.get(name).cloned().unwrap_or(Value::Undefined));
                };
                let current = if state.current >= 0 {
                    state.events.get(state.current as usize)
                } else {
                    None
                };
                match norm(name).as_str() {
                    "типузла" | "nodetype" => Ok(current
                        .map(|e| xml_node_type_ref(e.kind))
                        .unwrap_or(Value::Undefined)),
                    "имя" | "name" => Ok(Value::String(
                        current.map(|e| e.name.clone()).unwrap_or_default(),
                    )),
                    "значение" | "value" => Ok(Value::String(
                        current.map(|e| e.value.clone()).unwrap_or_default(),
                    )),
                    "локальноеимя" | "localname" => Ok(Value::String(
                        current
                            .map(|e| xml_local_name(&e.name))
                            .unwrap_or_default(),
                    )),
                    "префикс" | "prefix" => Ok(Value::String(
                        current.map(|e| xml_prefix(&e.name)).unwrap_or_default(),
                    )),
                    "пространствоимен" | "namespace" => {
                        Ok(Value::String(String::new()))
                    }
                    "количествоатрибутов" | "attributescount" => Ok(Value::Number(
                        current.map(|e| e.attrs.len() as f64).unwrap_or(0.0),
                    )),
                    "атрибуты" | "attributes" => {
                        let mut attrs = BTreeMap::new();
                        if let Some(e) = current {
                            for (k, v) in &e.attrs {
                                attrs.insert(k.clone(), Value::String(v.clone()));
                            }
                        }
                        Ok(Value::Structure(attrs))
                    }
                    "текст" | "text" => Ok(Value::String(state.source_text.clone())),
                    "открыт" | "isopen" => Ok(Value::Bool(state.open)),
                    _ => Ok(s.get(name).cloned().unwrap_or(Value::Undefined)),
                }
            }
            "записьxml" | "xmlwriter" => {
                let id = s
                    .get(ID_KEY)
                    .and_then(|v| v.as_number())
                    .map(|n| n as usize);
                let Some(state) = id.and_then(|id| self.xml_writers.get(id)) else {
                    return Ok(s.get(name).cloned().unwrap_or(Value::Undefined));
                };
                match norm(name).as_str() {
                    "текст" | "text" => Ok(Value::String(state.buffer.clone())),
                    "открыт" | "isopen" => Ok(Value::Bool(state.open)),
                    _ => Ok(s.get(name).cloned().unwrap_or(Value::Undefined)),
                }
            }
            "чтениеjson" | "jsonreader" => {
                let id = s
                    .get(ID_KEY)
                    .and_then(|v| v.as_number())
                    .map(|n| n as usize);
                let Some(state) = id.and_then(|id| self.json_readers.get(id)) else {
                    return Ok(s.get(name).cloned().unwrap_or(Value::Undefined));
                };
                match norm(name).as_str() {
                    "текст" | "text" => Ok(Value::String(state.text.clone())),
                    "открыт" | "isopen" => Ok(Value::Bool(state.open)),
                    _ => Ok(s.get(name).cloned().unwrap_or(Value::Undefined)),
                }
            }
            "записьjson" | "jsonwriter" => {
                let id = s
                    .get(ID_KEY)
                    .and_then(|v| v.as_number())
                    .map(|n| n as usize);
                let Some(state) = id.and_then(|id| self.json_writers.get(id)) else {
                    return Ok(s.get(name).cloned().unwrap_or(Value::Undefined));
                };
                match norm(name).as_str() {
                    "текст" | "text" => Ok(Value::String(state.buffer.clone())),
                    "открыт" | "isopen" => Ok(Value::Bool(state.open)),
                    _ => Ok(s.get(name).cloned().unwrap_or(Value::Undefined)),
                }
            }
            "форматированнаястрока" | "formattedstring" => match norm(name).as_str() {
                "текст" | "text" => Ok(Value::String(
                    formatted_text_of(&Value::Structure(s.clone())).unwrap_or_default(),
                )),
                "количество" | "count" => {
                    if let Some(Value::Array(parts)) = s.get("Части") {
                        Ok(Value::Number(parts.len() as f64))
                    } else {
                        Ok(Value::Number(1.0))
                    }
                }
                "части" | "parts" => Ok(s
                    .get("Части")
                    .cloned()
                    .unwrap_or(Value::Array(Vec::new()))),
                _ => Ok(s.get(name).cloned().unwrap_or(Value::Undefined)),
            },
            "хранилищезначения" | "valuestorage" => match norm(name).as_str() {
                "значение" | "value" => Ok(s
                    .get("Значение")
                    .cloned()
                    .unwrap_or(Value::Undefined)),
                _ => Ok(s.get(name).cloned().unwrap_or(Value::Undefined)),
            },
            "метаданные" | "metadata" => {
                match norm(name).as_str() {
                    "имя" | "name" => {
                        return Ok(Value::String(
                            self.db
                                .as_ref()
                                .map(|db| db.config.name.clone())
                                .unwrap_or_default(),
                        ))
                    }
                    "синоним" | "synonym" => {
                        return Ok(Value::String(
                            self.db
                                .as_ref()
                                .map(|db| db.config.synonym.clone())
                                .unwrap_or_default(),
                        ))
                    }
                    "версия" | "version" => {
                        return Ok(Value::String(
                            self.db
                                .as_ref()
                                .map(|db| db.config.version.clone())
                                .unwrap_or_default(),
                        ))
                    }
                    "полноеимя" | "fullname" => {
                        return Ok(Value::String(
                            self.db
                                .as_ref()
                                .map(|db| db.config.name.clone())
                                .unwrap_or_default(),
                        ))
                    }
                    "общиемодули" | "commonmodules" => {
                        return Ok(self.common_modules_collection())
                    }
                    "подсистемы" | "subsystems" => return Ok(self.subsystems_collection()),
                    "определяемыетипы" | "definedtypes" => {
                        return Ok(self.defined_types_collection())
                    }
                    "основнойязык" | "defaultlanguage" => {
                        let mut lang = BTreeMap::new();
                        lang.insert(
                            MARKER_KEY.to_string(),
                            Value::String("ОбъектМетаданных".into()),
                        );
                        lang.insert("Имя".to_string(), Value::String("Русский".into()));
                        lang.insert("Код".to_string(), Value::String("ru".into()));
                        lang.insert("Синоним".to_string(), Value::String("Русский".into()));
                        lang.insert(
                            "ПолноеИмя".to_string(),
                            Value::String("Язык.Русский".into()),
                        );
                        lang.insert(
                            "ИмяКоллекции".to_string(),
                            Value::String("Языки".into()),
                        );
                        return Ok(Value::Structure(lang));
                    }
                    "режимиспользованиямодальности" | "usemodality" => {
                        return Ok(Value::Ref(Ref::new(
                            "Перечисление.РежимИспользованияМодальности",
                            "Использовать",
                        )))
                    }
                    "свойстваобъектов" | "objectproperties" => {
                        return Ok(named_marker("СвойстваОбъектов", "СвойстваОбъектов"))
                    }
                    "основнойрежимзапуска" | "defaultrunmode" => {
                        return Ok(Value::Ref(Ref::new(
                            "Перечисление.РежимЗапускаКлиентскогоПриложения",
                            "УправляемоеПриложение",
                        )))
                    }
                    "использоватьуправляемыеформывобычномприложении"
                    | "usemanagedformsinordinaryapplication" => {
                        return Ok(Value::Bool(true))
                    }
                    _ => {}
                }
                let canonical = Self::metadata_collection_canonical(name);
                if canonical.is_empty() {
                    if let Some(pseudo) = Self::metadata_pseudo_collection_name(name) {
                        return Ok(Self::collection_marker(
                            "МетаданныеКоллекция",
                            pseudo,
                            Vec::new(),
                        ));
                    }
                    // Metadata collections not modeled by the clone (e.g.
                    // `ПодпискиНаСобытия`, `Роли`, `ПланыОбмена`) are exposed
                    // as empty collections so module code iterating them keeps
                    // running instead of failing the whole form open.
                    return Ok(Self::collection_marker(
                        "МетаданныеКоллекция",
                        name,
                        Vec::new(),
                    ));
                }
                Ok(named_marker("МетаданныеКоллекция", canonical))
            }
            "метаданныеобщиемодули" | "метаданныеобщихмодулей" => {
                let db = self
                    .db
                    .as_ref()
                    .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
                let module = db.config.common_module(name).ok_or_else(|| {
                    LangError::Runtime(format!("общий модуль не найден: {}", name))
                })?;
                Ok(self.common_module_meta_marker(module))
            }
            "параметрысеанса" | "sessionparameters" => {
                Ok(self.session_params.get(&norm(name)).cloned().unwrap_or(Value::Undefined))
            }
            "символы" | "symbols" => Ok(match norm(name).as_str() {
                "пс" | "lf" => Value::String("\n".into()),
                "вк" | "cr" => Value::String("\r".into()),
                "таб" | "tab" => Value::String("\t".into()),
                "пробел" | "space" => Value::String(" ".into()),
                "неразрывныйпробел" | "nbsp" => Value::String("\u{a0}".into()),
                _ => Value::Undefined,
            }),
            "файл" | "file" => {
                let path_text = s
                    .get(PATH_KEY)
                    .map(|p| p.to_1c_string())
                    .unwrap_or_default();
                let path = std::path::Path::new(&path_text);
                let prop = norm(name);
                let value = match prop.as_str() {
                    "полноеимя" | "fullname" => Value::String(path_text.clone()),
                    "имя" | "name" => Value::String(
                        path.file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    ),
                    "путь" | "path" => Value::String(
                        path.parent()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    ),
                    "расширение" | "extension" => Value::String(
                        path.extension()
                            .map(|e| format!(".{}", e.to_string_lossy()))
                            .unwrap_or_default(),
                    ),
                    "базовоеимя" | "basename" => Value::String(
                        path.file_stem()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    ),
                    "этокаталог" | "isdirectory" | "isdir" => {
                        Value::Bool(path.is_dir())
                    }
                    "существует" | "exists" => Value::Bool(path.exists()),
                    "размер" | "size" => Value::Number(
                        std::fs::metadata(path)
                            .map(|m| if m.is_file() { m.len() as f64 } else { 0.0 })
                            .unwrap_or(0.0),
                    ),
                    _ => Value::Undefined,
                };
                Ok(value)
            }
            "макет" | "layout" => match norm(name).as_str() {
                "имя" | "name" => Ok(Value::String(own_name.to_string())),
                "полноеимя" | "fullname" => {
                    Ok(Value::String(format!("Макет.{}", own_name)))
                }
                "естьмакет" => Ok(Value::Bool(
                    s.get("ЕстьМакет").map(|v| v.truthy()).unwrap_or(false),
                )),
                _ => {
                    if s.get("ЕстьМакет").map(|v| v.truthy()).unwrap_or(false) {
                        Ok(Value::Undefined)
                    } else {
                        Err(LangError::Runtime(format!(
                            "макет не декодирован: {}",
                            own_name
                        )))
                    }
                }
            },
            "форма" | "form" => match norm(name).as_str() {
                "элементы" | "elements" | "элементыформы" | "formitems" => {
                    Ok(self.form_collection_marker("ЭлементыФормы"))
                }
                "команды" | "commands" | "командыформы" | "formcommands" => {
                    Ok(self.form_collection_marker("КомандыФормы"))
                }
                "реквизиты" | "attributes" | "реквизитыформы" | "formattributes" => {
                    Ok(self.form_collection_marker("РеквизитыФормы"))
                }
                "параметры" | "parameters" => Ok(self.form_parameters_marker()),
                "панель" | "panel" => Ok(named_marker("ПанельФормы", "")),
                _ => Ok(Value::Undefined),
            },
            "типданныхxml" | "xmldatatype" => match norm(name).as_str() {
                "имятипа" | "typename" | "имя" | "name" => Ok(s
                    .get("ИмяТипа")
                    .cloned()
                    .unwrap_or(Value::Undefined)),
                "пространствоимен" | "namespace" => Ok(s
                    .get("ПространствоИмен")
                    .cloned()
                    .unwrap_or(Value::Undefined)),
                _ => Ok(Value::Undefined),
            },
            "элементблокировкиданных" => {
                let prop = norm(name);
                let id = Self::block_id_of(s);
                let index = s
                    .get(INDEX_KEY)
                    .and_then(|v| v.as_number())
                    .map(|n| n as usize);
                if let (Some(id), Some(index)) = (id, index) {
                    if let Some(el) = self
                        .data_blocks
                        .get(id)
                        .and_then(|b| b.elements.get(index))
                    {
                        return Ok(match prop.as_str() {
                            "источникданных" | "источник" | "source" => {
                                Value::String(el.source.clone())
                            }
                            "полноеимя" | "fullname" => Value::String(el.source.clone()),
                            "имя" | "name" => Value::String(el.object.clone()),
                            "методблокировки" | "режим" | "lockmode" | "mode" => {
                                Value::String(match el.mode {
                                    LockMode::Shared => "Разделяемая".into(),
                                    LockMode::Exclusive => "Исключительная".into(),
                                })
                            }
                            "значения" | "values" => {
                                Value::Structure(el.values.clone())
                            }
                            _ => Value::Undefined,
                        });
                    }
                }
                Ok(Value::Undefined)
            }
            "параметрыприложения" | "applicationsettings" => Ok(Value::Undefined),
            "пользователиинформационнойбазы" | "infobaseusers" => Ok(Value::Undefined),
            "пользовательинформационнойбазы" => Ok(s
                .iter()
                .find(|(k, _)| names_eq(k, name))
                .map(|(_, v)| v.clone())
                .unwrap_or(Value::Undefined)),
            "метаданныеколлекция" => self.metadata_object_marker(own_name, name),
            "объектметаданных" => match norm(name).as_str() {
                "имя" | "name" | "синоним" | "synonym" | "полноеимя" | "fullname"
                | "имяколлекции" | "подсистемы" => Ok(s
                    .get(name)
                    .cloned()
                    .or_else(|| {
                        s.iter()
                            .find(|(k, _)| names_eq(k, name))
                            .map(|(_, v)| v.clone())
                    })
                    .unwrap_or(Value::Undefined)),
                _ => Ok(Value::Undefined),
            },
            "уникальныйидентификатор" => match norm(name).as_str() {
                "строка" | "string" => Ok(Value::String(
                    s.get("Строка")
                        .map(|v| v.to_1c_string())
                        .unwrap_or_default(),
                )),
                _ => Err(LangError::Runtime(format!(
                    "у УникальногоИдентификатора нет свойства {}",
                    name
                ))),
            },
            "элементсписказначений" => {
                let marker = Value::Structure(s.clone());
                self.list_element_property(&marker, name)
            }
            "деревозначений" => match norm(name).as_str() {
                "колонки" | "columns" => {
                    let id = streaming_id(&Value::Structure(s.clone())).ok_or_else(|| {
                        LangError::Runtime("дерево значений не найдено".into())
                    })?;
                    if id >= self.value_trees.len() {
                        return Err(LangError::Runtime("дерево значений не найдено".into()));
                    }
                    Ok(self.tree_columns_marker(id))
                }
                "строки" | "rows" => {
                    let id = streaming_id(&Value::Structure(s.clone())).ok_or_else(|| {
                        LangError::Runtime("дерево значений не найдено".into())
                    })?;
                    if id >= self.value_trees.len() {
                        return Err(LangError::Runtime("дерево значений не найдено".into()));
                    }
                    Ok(self.tree_rows_marker(id, None))
                }
                _ => Err(LangError::Runtime(format!(
                    "у дерева значений нет свойства {}",
                    name
                ))),
            },
            "строкадеревазначений" => {
                let marker = Value::Structure(s.clone());
                let prop = norm(name);
                let tree_id = streaming_id(&marker)
                    .ok_or_else(|| LangError::Runtime("строка дерева значений не найдена".into()))?;
                let row_id = s
                    .get(ROW_KEY)
                    .and_then(|v| v.as_number())
                    .map(|n| n as usize)
                    .ok_or_else(|| LangError::Runtime("строка дерева значений не найдена".into()))?;
                let (parent, alive) = {
                    let tree = self
                        .value_trees
                        .get(tree_id)
                        .ok_or_else(|| LangError::Runtime("дерево значений не найдено".into()))?;
                    let row = tree
                        .rows
                        .get(row_id)
                        .ok_or_else(|| LangError::Runtime("строка дерева значений не найдена".into()))?;
                    (row.parent, row.alive)
                };
                if !alive {
                    return Err(LangError::Runtime("строка дерева значений не найдена".into()));
                }
                match prop.as_str() {
                    "родитель" | "parent" => Ok(match parent {
                        Some(pid) => self.tree_row_marker(tree_id, pid),
                        None => Value::Undefined,
                    }),
                    "строки" | "rows" => Ok(self.tree_rows_marker(tree_id, Some(row_id))),
                    "уровень" | "level" => Ok(Value::Number(self.tree_row_depth(tree_id, row_id) as f64)),
                    "владелец" | "owner" => Ok(self.tree_marker(tree_id)),
                    "индекс" | "index" => Ok(Value::Number(
                        self.tree_row_index(tree_id, row_id) as f64,
                    )),
                    _ => self.tree_row_get_by_marker(&marker, name),
                }
            }
            "фиксированнаяструктура" | "fixedstructure" => {
                if let Some(v) = s
                    .iter()
                    .find(|(k, _)| !k.starts_with('\u{1}') && names_eq(k, name))
                    .map(|(_, v)| v.clone())
                {
                    Ok(v)
                } else {
                    Err(LangError::Runtime(format!("поле не найдено: {}", name)))
                }
            }
            "чтениетекста" | "textreader" => match norm(name).as_str() {
                "открыт" | "isopen" => {
                    let id = streaming_id(&Value::Structure(s.clone())).unwrap_or(usize::MAX);
                    Ok(Value::Bool(
                        self.text_readers.get(id).map(|r| r.open).unwrap_or(false),
                    ))
                }
                _ => Ok(s.get(name).cloned().unwrap_or(Value::Undefined)),
            },
            "записьтекста" | "textwriter" => match norm(name).as_str() {
                "открыт" | "isopen" => {
                    let id = streaming_id(&Value::Structure(s.clone())).unwrap_or(usize::MAX);
                    Ok(Value::Bool(
                        self.text_writers.get(id).map(|w| w.open).unwrap_or(false),
                    ))
                }
                "текст" | "text" => {
                    let id = streaming_id(&Value::Structure(s.clone())).unwrap_or(usize::MAX);
                    Ok(Value::String(
                        self.text_writers
                            .get(id)
                            .map(|w| w.buffer.clone())
                            .unwrap_or_default(),
                    ))
                }
                _ => Ok(s.get(name).cloned().unwrap_or(Value::Undefined)),
            },
            "потоквпамяти" | "memorystream" => {
                let id = streaming_id(&Value::Structure(s.clone()))
                    .filter(|id| *id < self.memory_streams.len())
                    .ok_or_else(|| {
                        LangError::Runtime("объект ПотокВПамяти не найден".into())
                    })?;
                let st = &self.memory_streams[id];
                match norm(name).as_str() {
                    "размер" | "size" => Ok(Value::Number(st.data.len() as f64)),
                    "текущаяпозиция" | "currentposition" | "position" => {
                        Ok(Value::Number(st.pos as f64))
                    }
                    "открыт" | "isopen" => Ok(Value::Bool(st.open)),
                    _ => Err(LangError::Runtime(format!(
                        "у ПотокВПамяти нет свойства {}",
                        name
                    ))),
                }
            }
            "буфердвоичныхданных" | "binarybuffer" | "binarydatabuffer" => {
                let id = streaming_id(&Value::Structure(s.clone()))
                    .filter(|id| *id < self.binary_buffers.len())
                    .ok_or_else(|| {
                        LangError::Runtime("объект БуферДвоичныхДанных не найден".into())
                    })?;
                let st = &self.binary_buffers[id];
                match norm(name).as_str() {
                    "размер" | "size" => Ok(Value::Number(st.data.len() as f64)),
                    "порядокбайтов" | "byteorder" => Ok(Value::String(if st.big_endian {
                        "BigEndian".into()
                    } else {
                        "LittleEndian".into()
                    })),
                    _ => Err(LangError::Runtime(format!(
                        "у БуфераДвоичныхДанных нет свойства {}",
                        name
                    ))),
                }
            }
            "чтениеданных" | "datareader" => {
                let id = streaming_id(&Value::Structure(s.clone()))
                    .filter(|id| *id < self.data_readers.len())
                    .ok_or_else(|| {
                        LangError::Runtime("объект ЧтениеДанных не найден".into())
                    })?;
                let st = &self.data_readers[id];
                match norm(name).as_str() {
                    "чтениезавершено" | "eof" | "readingcompleted" => {
                        Ok(Value::Bool(st.pos >= st.data.len()))
                    }
                    "разделительстрок" | "lineseparator" => {
                        Ok(Value::String(if st.line_sep.is_empty() {
                            "\n".into()
                        } else {
                            st.line_sep.clone()
                        }))
                    }
                    "открыт" | "isopen" => Ok(Value::Bool(st.open)),
                    "кодировка" | "encoding" => Ok(Value::String(st.encoding.clone())),
                    _ => Err(LangError::Runtime(format!(
                        "у ЧтениеДанных нет свойства {}",
                        name
                    ))),
                }
            }
            "записьданных" | "datawriter" => {
                let id = streaming_id(&Value::Structure(s.clone()))
                    .filter(|id| *id < self.data_writers.len())
                    .ok_or_else(|| {
                        LangError::Runtime("объект ЗаписьДанных не найден".into())
                    })?;
                match norm(name).as_str() {
                    "открыт" | "isopen" => Ok(Value::Bool(self.data_writers[id].open)),
                    _ => Err(LangError::Runtime(format!(
                        "у ЗаписьДанных нет свойства {}",
                        name
                    ))),
                }
            }
            "результатчтенияданных" | "datareadresult" => {
                let id = streaming_id(&Value::Structure(s.clone()))
                    .filter(|id| *id < self.data_read_results.len())
                    .ok_or_else(|| {
                        LangError::Runtime("результат чтения данных не найден".into())
                    })?;
                match norm(name).as_str() {
                    "маркернайден" | "markerfound" => {
                        Ok(Value::Bool(self.data_read_results[id].marker_found))
                    }
                    "размер" | "size" => {
                        Ok(Value::Number(self.data_read_results[id].data.len() as f64))
                    }
                    _ => Err(LangError::Runtime(format!(
                        "у РезультатЧтенияДанных нет свойства {}",
                        name
                    ))),
                }
            }
            "результатdomxpath" | "domxpathresult" => {
                let id = streaming_id(&Value::Structure(s.clone()))
                    .filter(|id| *id < self.xpath_results.len())
                    .ok_or_else(|| {
                        LangError::Runtime("результат XPath не найден".into())
                    })?;
                match norm(name).as_str() {
                    "строковоезначение" | "stringvalue" | "строка" | "string" => {
                        Ok(Value::String(self.xpath_results[id].string_value.clone()))
                    }
                    "количество" | "count" => {
                        Ok(Value::Number(self.xpath_results[id].nodes.len() as f64))
                    }
                    _ => Err(LangError::Runtime(format!(
                        "у РезультатDOMXPath нет свойства {}",
                        name
                    ))),
                }
            }
            "двоичныеданные" | "binarydata" => match norm(name).as_str() {
                "размер" | "size" => Ok(Value::Number(
                    self.value_bytes(&Value::Structure(s.clone()))
                        .map(|b| b.len())
                        .unwrap_or(0) as f64,
                )),
                _ => Err(LangError::Runtime(format!(
                    "у ДвоичныхДанных нет свойства {}",
                    name
                ))),
            },
            "построительdom" | "dombuilder" => match norm(name).as_str() {
                "документ" | "document" => {
                    let id = streaming_id(&Value::Structure(s.clone())).unwrap_or(usize::MAX);
                    Ok(self
                        .dom_builders
                        .get(id)
                        .copied()
                        .flatten()
                        .map(|doc_id| self.dom_node_marker(doc_id, 0))
                        .unwrap_or(Value::Undefined))
                }
                _ => Err(LangError::Runtime(format!(
                    "у ПостроителяDOM нет свойства {}",
                    name
                ))),
            },
            "полекомпоновкиданных"
            | "datacompositionfield"
            | "параметркомпоновкиданных"
            | "datacompositionparameter"
            | "параметрвыбора"
            | "choiceparameter"
            | "описаниеоповещения"
            | "notificationdescription" => {
                if let Some((_, v)) = s
                    .iter()
                    .find(|(k, _)| !k.starts_with('\u{1}') && names_eq(k, name))
                {
                    Ok(v.clone())
                } else {
                    Err(LangError::Runtime(format!(
                        "у {} нет свойства {}",
                        canonical_type_name(kind),
                        name
                    )))
                }
            }
            "документdom"
            | "domdocument"
            | "элементdom"
            | "domelement"
            | "атрибутdom"
            | "domattribute"
            | "текстdom"
            | "domtext"
            | "комментарийdom"
            | "domcomment"
            | "узелdom"
            | "domnode"
            | "инструкцияобработкиdom" => self.dom_property_of(s, kind, name),
            "списокузловdom" | "domnodelist" | "коллекцияатрибутовdom"
            | "domattributecollection" => {
                if norm(name) == "количество" || norm(name) == "count" {
                    let items = self.marker_collection_items(s);
                    Ok(Value::Number(items.len() as f64))
                } else {
                    Err(LangError::Runtime(format!(
                        "у {} нет свойства {}",
                        canonical_type_name(kind),
                        name
                    )))
                }
            }
            "объектформы" | "formobject" => {
                let key = norm(name);
                if let Some(value) = self.form_object_props.get(&key).cloned() {
                    return Ok(value);
                }
                if !self.form_object_module_key.is_empty() {
                    if let Some(value) = self
                        .common_module_vars
                        .get(&self.form_object_module_key)
                        .and_then(|vars| vars.get(&key))
                        .cloned()
                    {
                        return Ok(value);
                    }
                }
                match key.as_str() {
                    "метаданные" | "metadata" => Ok(marker_object("Метаданные")),
                    _ => Ok(Value::Undefined),
                }
            },
            "регламентноезадание" | "scheduledjob" => match norm(name).as_str() {
                "имя" | "name" | "наименование" | "представление" => {
                    Ok(Value::String(String::new()))
                }
                "использование" | "enabled" | "расписание" | "schedule" => {
                    Ok(Value::Undefined)
                }
                _ => Ok(Value::Undefined),
            },
            k if k.starts_with("обработкаобъект") || k.starts_with("отчетобъект") => {
                let key = norm(name);
                if let Some(value) = self.form_object_props.get(&key).cloned() {
                    return Ok(value);
                }
                if !self.form_object_module_key.is_empty() {
                    if let Some(value) = self
                        .common_module_vars
                        .get(&self.form_object_module_key)
                        .and_then(|vars| vars.get(&key))
                        .cloned()
                    {
                        return Ok(value);
                    }
                }
                match key.as_str() {
                    "версияплатформы" | "platformversion" => Ok(Value::Number(803020.0)),
                    "идверсииплатформы" | "platformversionid" => {
                        Ok(Value::String("83".into()))
                    }
                    "мвопросотключенияпроверкимодальностизадавался"
                    | "mquestionmodalcheck" => Ok(Value::Bool(false)),
                    "метаданные" | "metadata" => Ok(marker_object("Метаданные")),
                    _ => Ok(Value::Undefined),
                }
            }
            _ => Ok(Value::Undefined),
        }
    }

    fn synthetic_metadata_marker(&self, collection: &str, object_name: &str) -> Value {
        let canonical = Self::metadata_collection_canonical(collection);
        let canonical = if canonical.is_empty() {
            Self::metadata_pseudo_collection_name(collection).unwrap_or(collection)
        } else {
            canonical
        };
        let singular = match canonical {
            "РегламентныеЗадания" => "РегламентноеЗадание",
            "ОбщиеМакеты" => "ОбщийМакет",
            "ОбщиеФормы" => "ОбщаяФорма",
            "ФункциональныеОпции" => "ФункциональнаяОпция",
            "ОбщиеРеквизиты" => "ОбщийРеквизит",
            "ВебСервисы" => "ВебСервис",
            "HTTPСервисы" => "HTTPСервис",
            "ХранилищаНастроек" => "ХранилищеНастроек",
            _ => canonical,
        };
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("ОбъектМетаданных".into()));
        s.insert("Имя".to_string(), Value::String(object_name.to_string()));
        s.insert("Синоним".to_string(), Value::String(object_name.to_string()));
        s.insert(
            "ПолноеИмя".to_string(),
            Value::String(format!("{}.{}", singular, object_name)),
        );
        s.insert(
            "ИмяКоллекции".to_string(),
            Value::String(canonical.to_string()),
        );
        Value::Structure(s)
    }

    fn metadata_object_marker(&self, collection: &str, object_name: &str) -> Result<Value, LangError> {
        let Some(kind) = Self::metadata_kind_for_collection(collection) else {
            if Self::metadata_pseudo_collection_name(collection).is_some() {
                return Ok(self.synthetic_metadata_marker(collection, object_name));
            }
            return Err(LangError::Runtime(format!(
                "Метаданные: коллекция {} не найдена",
                collection
            )));
        };
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
        let obj = db
            .config
            .objects
            .iter()
            .find(|o| o.kind == kind && names_eq(&o.name, object_name))
            .ok_or_else(|| {
                LangError::Runtime(format!(
                    "объект метаданных {}.{} не найден",
                    collection, object_name
                ))
            })?;
        let singular = match kind {
            ObjectKind::Catalog => "Справочник",
            ObjectKind::Document => "Документ",
            ObjectKind::DocumentJournal => "ЖурналДокументов",
            ObjectKind::Enumeration => "Перечисление",
            ObjectKind::InformationRegister => "РегистрСведений",
            ObjectKind::AccumulationRegister => "РегистрНакопления",
            ObjectKind::Constant => "Константа",
            ObjectKind::Report => "Отчет",
            ObjectKind::DataProcessor => "Обработка",
            ObjectKind::BusinessProcess => "БизнесПроцесс",
            ObjectKind::Task => "Задача",
            ObjectKind::ChartOfAccounts => "ПланСчетов",
            ObjectKind::ChartOfCharacteristicTypes => "ПланВидовХарактеристик",
            ObjectKind::ChartOfCalculationTypes => "ПланВидовРасчета",
            ObjectKind::AccountingRegister => "РегистрБухгалтерии",
            ObjectKind::CalculationRegister => "РегистрРасчета",
            ObjectKind::ExchangePlan => "ПланОбмена",
            ObjectKind::FilterCriterion => "КритерийОтбора",
            ObjectKind::Sequence => "Последовательность",
            ObjectKind::ExternalDataSource => "ВнешнийИсточникДанных",
        };
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("ОбъектМетаданных".into()));
        s.insert("Имя".to_string(), Value::String(obj.name.clone()));
        s.insert("Синоним".to_string(), Value::String(obj.synonym.clone()));
        s.insert(
            "ПолноеИмя".to_string(),
            Value::String(format!("{}.{}", singular, obj.name)),
        );
        s.insert(
            "ИмяКоллекции".to_string(),
            Value::String(Self::metadata_collection_canonical(collection).into()),
        );
        Ok(Value::Structure(s))
    }

    fn metadata_find_full(&self, full_name: &str) -> Result<Value, LangError> {
        let trimmed = full_name.trim();
        let Some((kind_part, rest)) = trimmed.split_once('.') else {
            return Ok(Value::Undefined);
        };
        let Some(kind) = Self::metadata_kind_for_collection(kind_part) else {
            return Ok(Value::Undefined);
        };
        let collection = Self::metadata_collection_canonical(kind_part);
        if let Some(db) = &self.db {
            if let Some(obj) = db
                .config
                .objects
                .iter()
                .find(|o| o.kind == kind && names_eq(&o.name, rest))
            {
                return Ok(self.meta_marker_from_meta(obj));
            }
        }
        if rest.contains('.') {
            // Nested metadata paths (forms, templates, attributes) are not
            // modeled as separate objects; return a synthetic descriptor
            // carrying the requested full name instead of failing the module.
            let last = rest.rsplit('.').next().unwrap_or(rest);
            let mut s = BTreeMap::new();
            s.insert(
                MARKER_KEY.to_string(),
                Value::String("ОбъектМетаданных".into()),
            );
            s.insert("Имя".to_string(), Value::String(last.to_string()));
            s.insert("Синоним".to_string(), Value::String(last.to_string()));
            s.insert("ПолноеИмя".to_string(), Value::String(trimmed.to_string()));
            s.insert(
                "ИмяКоллекции".to_string(),
                Value::String(collection.to_string()),
            );
            return Ok(Value::Structure(s));
        }
        Ok(Value::Undefined)
    }

    fn register_fields_for(&self, register: &str) -> (Vec<String>, Vec<String>) {
        let mut dims = Vec::new();
        let mut resources = Vec::new();
        if let Some(db) = &self.db {
            if let Some(obj) = db
                .config
                .objects
                .iter()
                .find(|o| names_eq(&o.name, register))
            {
                for a in &obj.attributes {
                    match a.role {
                        crate::meta::AttributeRole::Dimension => dims.push(a.name.clone()),
                        crate::meta::AttributeRole::Resource => resources.push(a.name.clone()),
                        _ => {
                            if matches!(a.ty, crate::meta::TypeDef::Number { .. }) {
                                resources.push(a.name.clone());
                            } else {
                                dims.push(a.name.clone());
                            }
                        }
                    }
                }
            }
        }
        (dims, resources)
    }

    // ---- Platform markers: constructors / methods -------------------------

    fn description_of_types(&mut self, args: &[Value]) -> Value {
        let mut types: Vec<Value> = Vec::new();
        let mut add_from = |v: &Value| match v {
            Value::String(text) => {
                for part in text.split(',') {
                    let p = part.trim();
                    if !p.is_empty() {
                        types.push(Value::String(canonical_type_name(p)));
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    let t = item.to_1c_string();
                    if !t.trim().is_empty() {
                        types.push(Value::String(canonical_type_name(&t)));
                    }
                }
            }
            other => {
                let t = other.to_1c_string();
                if !t.trim().is_empty() {
                    types.push(Value::String(canonical_type_name(&t)));
                }
            }
        };
        // 1C allows `Новый ОписаниеТипов` (any type), `ОписаниеТипов("Строка")`,
        // `ОписаниеТипов("Строка, Число")` or `ОписаниеТипов(МассивТипов)`.
        if let Some(first) = args.first() {
            if !matches!(first, Value::Undefined) {
                add_from(first);
            }
        }
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("ОписаниеТипов".into()));
        s.insert(MARKER_KEY_TYPES.to_string(), Value::Array(types));
        Value::Structure(s)
    }

    fn type_description_types(v: &Value) -> Vec<String> {
        match v {
            Value::Structure(s) => match s.get(MARKER_KEY_TYPES) {
                Some(Value::Array(a)) => a.iter().map(|x| x.to_1c_string()).collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    fn coerce_to_type(&self, value: Value, type_name: &str) -> Value {
        let key = norm(type_name);
        match key.as_str() {
            "число" | "number" => match value {
                Value::Number(n) => Value::Number(n),
                Value::Bool(b) => Value::Number(if b { 1.0 } else { 0.0 }),
                Value::String(s) => {
                    let t = s.trim().replace(' ', "").replace(',', ".");
                    Value::Number(t.parse::<f64>().unwrap_or(0.0))
                }
                Value::Undefined | Value::Null => Value::Number(0.0),
                _ => Value::Number(0.0),
            },
            "строка" | "string" => Value::String(value.to_1c_string()),
            "булево" | "boolean" => Value::Bool(value.truthy()),
            "дата" | "date" => match value {
                Value::Date(s) => Value::Date(s),
                Value::String(s) => parse_date_literal(&s),
                Value::Undefined | Value::Null => Value::Date(String::new()),
                other => Value::Date(other.to_1c_string()),
            },
            _ => value,
        }
    }

    fn new_platform_object(&mut self, type_key: &str, vals: Vec<Value>) -> Result<Value, LangError> {
        match type_key {
            "описаниетипов" | "typedescription" => Ok(self.description_of_types(&vals)),
            "списокзначений" | "valuelist" => {
                let id = self.value_lists.len();
                self.value_lists.push(ValueListState::default());
                Ok(self.value_list_marker(id))
            }
            "описаниеоповещения" | "notificationdescription" => {
                let mut s = BTreeMap::new();
                s.insert(
                    MARKER_KEY.to_string(),
                    Value::String("ОписаниеОповещения".into()),
                );
                s.insert("ИмяПроцедуры".to_string(), vals.first().cloned().unwrap_or(Value::Undefined));
                s.insert("Модуль".to_string(), vals.get(1).cloned().unwrap_or(Value::Undefined));
                s.insert("ДополнительныеПараметры".to_string(), vals.get(2).cloned().unwrap_or(Value::Undefined));
                if let Some(extra) = vals.get(3) {
                    s.insert("ПараметрыОповещения".to_string(), extra.clone());
                }
                Ok(Value::Structure(s))
            }
            "полекомпоновкиданных" | "datacompositionfield" => {
                let path = vals
                    .first()
                    .map(|v| v.to_1c_string())
                    .unwrap_or_default();
                let name = path.rsplit('.').next().unwrap_or(&path).to_string();
                let mut s = BTreeMap::new();
                s.insert(
                    MARKER_KEY.to_string(),
                    Value::String("ПолеКомпоновкиДанных".into()),
                );
                s.insert("ПутьКДанным".to_string(), Value::String(path.clone()));
                s.insert("ПолноеИмя".to_string(), Value::String(path));
                s.insert("Имя".to_string(), Value::String(name));
                Ok(Value::Structure(s))
            }
            "параметркомпоновкиданных" | "datacompositionparameter" => {
                let name = vals
                    .first()
                    .map(|v| v.to_1c_string())
                    .unwrap_or_default();
                let mut s = BTreeMap::new();
                s.insert(
                    MARKER_KEY.to_string(),
                    Value::String("ПараметрКомпоновкиДанных".into()),
                );
                s.insert("Имя".to_string(), Value::String(name.clone()));
                s.insert("ПутьКДанным".to_string(), Value::String(name));
                Ok(Value::Structure(s))
            }
            "параметрвыбора" | "choiceparameter" => {
                let mut s = BTreeMap::new();
                s.insert(
                    MARKER_KEY.to_string(),
                    Value::String("ПараметрВыбора".into()),
                );
                s.insert(
                    "Имя".to_string(),
                    vals.first().cloned().unwrap_or(Value::String(String::new())),
                );
                s.insert(
                    "Значение".to_string(),
                    vals.get(1).cloned().unwrap_or(Value::Undefined),
                );
                Ok(Value::Structure(s))
            }
            "потоквпамяти" | "memorystream" => {
                let mut data = Vec::new();
                match vals.first() {
                    None | Some(Value::Undefined) | Some(Value::Null) => {}
                    Some(Value::Number(n)) => {
                        if !n.is_finite() || *n < 0.0 {
                            return Err(LangError::Runtime(
                                "ПотокВПамяти: недопустимый размер".into(),
                            ));
                        }
                        // A numeric constructor argument is a capacity hint.
                    }
                    Some(first) => {
                        data = self.value_bytes(first).ok_or_else(|| {
                            LangError::Runtime(
                                "ПотокВПамяти: неподдерживаемый источник данных".into(),
                            )
                        })?;
                    }
                }
                Ok(self.make_memory_stream_marker(data, 0))
            }
            "буфердвоичныхданных" | "binarybuffer" | "binarydatabuffer" => {
                let big_endian = vals
                    .get(1)
                    .and_then(byte_order_big_endian)
                    .unwrap_or(false);
                let data = match vals.first() {
                    None | Some(Value::Undefined) | Some(Value::Null) => Vec::new(),
                    Some(Value::Number(n)) => {
                        if !n.is_finite() || *n < 0.0 || *n > 100_000_000.0 {
                            return Err(LangError::Runtime(
                                "БуферДвоичныхДанных: недопустимый размер".into(),
                            ));
                        }
                        vec![0u8; *n as usize]
                    }
                    Some(first) => self.value_bytes(first).ok_or_else(|| {
                        LangError::Runtime(
                            "БуферДвоичныхДанных: неподдерживаемый источник данных".into(),
                        )
                    })?,
                };
                Ok(self.make_binary_buffer_marker(data, big_endian))
            }
            "чтениеданных" | "datareader" => {
                let source = vals.first().cloned().unwrap_or(Value::Undefined);
                let big_endian = vals
                    .get(2)
                    .and_then(byte_order_big_endian)
                    .unwrap_or(false);
                let encoding = match vals.get(1) {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        encoding_key_from_value(v, big_endian)
                            .map_err(LangError::Runtime)?
                            .unwrap_or_else(|| "utf-8".into())
                    }
                    _ => "utf-8".to_string(),
                };
                let kind = marker_kind(&source).unwrap_or("");
                let (data, source_stream) = if names_eq(kind, "ПотокВПамяти") {
                    let sid = self.stream_id_of(&source)?;
                    let (stream_data, pos, open) = {
                        let st = self.memory_streams.get(sid).ok_or_else(|| {
                            LangError::Runtime("объект ПотокВПамяти не найден".into())
                        })?;
                        (st.data.clone(), st.pos, st.open)
                    };
                    if !open {
                        return Err(LangError::Runtime("ПотокВПамяти закрыт".into()));
                    }
                    let data = if pos < stream_data.len() {
                        stream_data[pos..].to_vec()
                    } else {
                        Vec::new()
                    };
                    if let Some(st) = self.memory_streams.get_mut(sid) {
                        st.pos = st.data.len();
                    }
                    (data, Some(source.clone()))
                } else {
                    let data = self.value_bytes(&source).ok_or_else(|| {
                        LangError::Runtime(
                            "ЧтениеДанных: неподдерживаемый источник данных".into(),
                        )
                    })?;
                    (data, None)
                };
                Ok(self.make_data_reader_marker(DataReaderState {
                    data,
                    pos: 0,
                    encoding,
                    big_endian,
                    open: true,
                    line_sep: "\n".to_string(),
                    source_stream,
                }))
            }
            "записьданных" | "datawriter" => {
                let big_endian = vals
                    .get(2)
                    .and_then(byte_order_big_endian)
                    .unwrap_or(false);
                let encoding = match vals.get(1) {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        encoding_key_from_value(v, big_endian)
                            .map_err(LangError::Runtime)?
                            .unwrap_or_else(|| "utf-8".into())
                    }
                    _ => "utf-8".to_string(),
                };
                let mut target_stream = None;
                if let Some(first) = vals.first() {
                    if !matches!(first, Value::Undefined | Value::Null) {
                        let kind = marker_kind(first).unwrap_or("");
                        if names_eq(kind, "ПотокВПамяти") {
                            target_stream = Some(self.stream_id_of(first)?);
                        } else {
                            return Err(LangError::Runtime(
                                "ЗаписьДанных: ожидался ПотокВПамяти".into(),
                            ));
                        }
                    }
                }
                Ok(self.make_data_writer_marker(DataWriterState {
                    target_stream,
                    buffer: Vec::new(),
                    encoding,
                    big_endian,
                    open: true,
                }))
            }
            "построительdom" | "dombuilder" => {
                let id = self.dom_builders.len();
                self.dom_builders.push(None);
                Ok(streaming_marker("ПостроительDOM", id))
            }
            "записьdom" | "domwriter" => Ok(marker_object("ЗаписьDOM")),
            "чтениеhtml" | "htmlreader" => {
                let id = self.html_readers.len();
                self.html_readers.push(String::new());
                Ok(streaming_marker("ЧтениеHTML", id))
            }
            "записьhtml" | "htmlwriter" => {
                let id = self.html_writers.len();
                self.html_writers.push(String::new());
                Ok(streaming_marker("ЗаписьHTML", id))
            }
            "уникальныйидентификатор" | "uuid" => {
                let uuid = match vals.first() {
                    None | Some(Value::Undefined) | Some(Value::Null) => {
                        self.temp_counter += 1;
                        new_uuid_like(self.temp_counter)
                    }
                    Some(Value::Structure(_)) if uuid_text(&vals[0]).is_some() => {
                        uuid_text(&vals[0]).unwrap_or_default()
                    }
                    Some(Value::String(text)) => normalize_uuid_text(text).ok_or_else(|| {
                        LangError::Runtime(format!(
                            "УникальныйИдентификатор: неверный формат '{}'",
                            text
                        ))
                    })?,
                    Some(Value::Array(items)) => {
                        if items.len() != 16 {
                            return Err(LangError::Runtime(format!(
                                "УникальныйИдентификатор: ожидалось 16 байт, получено {}",
                                items.len()
                            )));
                        }
                        let mut hex = String::with_capacity(32);
                        for item in items {
                            let n = item.as_number().ok_or_else(|| {
                                LangError::Runtime(
                                    "УникальныйИдентификатор: байт должен быть числом".into(),
                                )
                            })?;
                            if !n.is_finite() || n.fract() != 0.0 || n < 0.0 || n > 255.0 {
                                return Err(LangError::Runtime(format!(
                                    "УникальныйИдентификатор: недопустимый байт {}",
                                    n
                                )));
                            }
                            hex.push_str(&format!("{:02x}", n as u8));
                        }
                        normalize_uuid_text(&hex).unwrap_or_default()
                    }
                    Some(other) => {
                        return Err(LangError::Runtime(format!(
                            "УникальныйИдентификатор: неподдерживаемый аргумент {}",
                            other
                        )))
                    }
                };
                Ok(make_uuid_marker(&uuid))
            }
            "записьjson" | "jsonwriter" => {
                let id = self.json_writers.len();
                self.json_writers.push(JsonWriterState::default());
                Ok(Self::streaming_object_marker("ЗаписьJSON", id))
            }
            "чтениеjson" | "jsonreader" => {
                let id = self.json_readers.len();
                self.json_readers.push(JsonReaderState::default());
                Ok(Self::streaming_object_marker("ЧтениеJSON", id))
            }
            "записьxml" | "xmlwriter" => {
                let id = self.xml_writers.len();
                self.xml_writers.push(XmlWriterState::default());
                Ok(Self::streaming_object_marker("ЗаписьXML", id))
            }
            "чтениеxml" | "xmlreader" => {
                let id = self.xml_readers.len();
                self.xml_readers.push(XmlReaderState::default());
                Ok(Self::streaming_object_marker("ЧтениеXML", id))
            }
            "форматированнаястрока" | "formattedstring" => {
                let mut parts: Vec<Value> = Vec::new();
                if vals.len() == 1 {
                    if let Value::Array(items) = &vals[0] {
                        for item in items {
                            parts.push(Value::Structure(formatted_part_fields(item)));
                        }
                    } else if let Some(existing) = formatted_string_parts(&vals[0]) {
                        parts = existing;
                    } else {
                        parts.push(Value::Structure(make_formatted_part(&vals)));
                    }
                } else if let Some(existing) = vals.first().and_then(formatted_string_parts) {
                    parts = existing;
                    if vals.len() > 1 {
                        parts.push(Value::Structure(make_formatted_part(&vals[1..])));
                    }
                } else if !vals.is_empty() {
                    parts.push(Value::Structure(make_formatted_part(&vals)));
                }
                Ok(build_formatted_string_marker(parts))
            }
            "конструкторформатнойстроки" => {
                let mut s = BTreeMap::new();
                s.insert(
                    MARKER_KEY.to_string(),
                    Value::String("КонструкторФорматнойСтроки".into()),
                );
                if let Some(first) = vals.first() {
                    s.insert("Текст".to_string(), first.clone());
                    s.insert("Формат".to_string(), first.clone());
                } else {
                    s.insert("Текст".to_string(), Value::String(String::new()));
                }
                Ok(Value::Structure(s))
            }
            "генераторслучайныхчисел" => {
                let seed = vals
                    .first()
                    .and_then(|v| v.as_number())
                    .map(|n| n as i64 as u64)
                    .unwrap_or_else(|| current_universal_ms() as u64 ^ (self.temp_counter << 17));
                // xorshift64 must never stay at zero.
                let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
                if state == 0 {
                    state = 0x2545_F491_4F6C_DD1D;
                }
                let id = self.rng_states.len();
                self.rng_states.push(state);
                let mut s = BTreeMap::new();
                s.insert(
                    MARKER_KEY.to_string(),
                    Value::String("ГенераторСлучайныхЧисел".into()),
                );
                s.insert(ID_KEY.to_string(), Value::Number(id as f64));
                Ok(Value::Structure(s))
            }
            "хранилищезначения" | "valuestorage" => {
                let mut s = BTreeMap::new();
                s.insert(
                    MARKER_KEY.to_string(),
                    Value::String("ХранилищеЗначения".into()),
                );
                s.insert(
                    "Значение".to_string(),
                    vals.first().cloned().unwrap_or(Value::Undefined),
                );
                Ok(Value::Structure(s))
            }
            "двоичныеданные" | "binarydata" => {
                let bytes = match vals.first() {
                    None | Some(Value::Undefined) | Some(Value::Null) => Vec::new(),
                    Some(first) => self.value_bytes(first).ok_or_else(|| {
                        LangError::Runtime(
                            "ДвоичныеДанные: неподдерживаемый источник данных".into(),
                        )
                    })?,
                };
                Ok(self.make_binary_data(&bytes))
            }
            "фиксированныймассив" | "fixedarray" => Ok(Value::Array(vals)),
            "фиксированнаяструктура" | "fixedstructure" => {
                let mut fields: BTreeMap<String, Value> = BTreeMap::new();
                match vals.first() {
                    None => {}
                    Some(Value::Structure(src)) => {
                        for (k, v) in src {
                            if !k.starts_with('\u{1}') {
                                fields.insert(k.clone(), v.clone());
                            }
                        }
                    }
                    Some(Value::Map(m)) => {
                        for (k, v) in m {
                            match k {
                                Value::String(key) => {
                                    fields.insert(key.clone(), v.clone());
                                }
                                other => {
                                    return Err(LangError::Runtime(format!(
                                        "ФиксированнаяСтруктура: ключ соответствия должен быть строкой, получено {}",
                                        other
                                    )))
                                }
                            }
                        }
                    }
                    Some(Value::String(keys)) => {
                        let names: Vec<&str> = keys
                            .split(|c: char| c == ',' || c.is_whitespace())
                            .filter(|k| !k.is_empty())
                            .collect();
                        for (i, key) in names.iter().enumerate() {
                            let value = vals.get(i + 1).cloned().unwrap_or(Value::Undefined);
                            fields.insert((*key).to_string(), value);
                        }
                    }
                    Some(other) => {
                        return Err(LangError::Runtime(format!(
                            "ФиксированнаяСтруктура: неподдерживаемый источник типа {}",
                            other
                        )))
                    }
                }
                fields.insert(
                    MARKER_KEY.to_string(),
                    Value::String("ФиксированнаяСтруктура".into()),
                );
                Ok(Value::Structure(fields))
            }
            "структура" | "structure" => {
                let mut s = BTreeMap::new();
                if let Some(first) = vals.first() {
                    let keys = first.to_1c_string();
                    let names: Vec<&str> = keys
                        .split(|c: char| c == ',' || c.is_whitespace())
                        .filter(|k| !k.is_empty())
                        .collect();
                    for (i, key) in names.iter().enumerate() {
                        let value = vals.get(i + 1).cloned().unwrap_or(Value::Undefined);
                        s.insert((*key).to_string(), value);
                    }
                }
                Ok(Value::Structure(s))
            }
            "фиксированноесоответствие" | "fixedmap" => Ok(Value::Map(Vec::new())),
            "цвет" | "color" => {
                let mut s = BTreeMap::new();
                s.insert("Красный".into(), vals.first().cloned().unwrap_or(Value::Number(0.0)));
                s.insert("Зеленый".into(), vals.get(1).cloned().unwrap_or(Value::Number(0.0)));
                s.insert("Синий".into(), vals.get(2).cloned().unwrap_or(Value::Number(0.0)));
                Ok(Value::Structure(s))
            }
            "шрифт" | "font" => Ok(marker_with_args("Шрифт", &vals)),
            "граница" | "border" => Ok(marker_with_args("Граница", &vals)),
            "файл" | "file" => {
                let path = vals
                    .first()
                    .and_then(Self::file_path_text)
                    .unwrap_or_default();
                Ok(Self::make_file_marker(std::path::Path::new(&path)))
            }
            "блокировкаданных" | "datablock" => {
                let id = self.data_blocks.len();
                self.data_blocks.push(DataBlockState::default());
                Ok(self.make_data_block_handle(id))
            }
            "форма" | "form" => {
                let name = vals.first().map(|v| v.to_1c_string()).unwrap_or_default();
                Ok(Self::make_form_marker(&name))
            }
            "сообщениепользователю" | "usermessage" => {
                let mut s = BTreeMap::new();
                s.insert(MARKER_KEY.to_string(), Value::String("СообщениеПользователю".into()));
                if let Some(first) = vals.first() {
                    match first {
                        Value::Structure(fields) => {
                            for (k, v) in fields {
                                s.insert(k.clone(), v.clone());
                            }
                        }
                        other => {
                            s.insert("Текст".into(), Value::String(other.to_1c_string()));
                        }
                    }
                }
                Ok(Value::Structure(s))
            }
            "табличныйдокумент" | "spreadsheetdocument" => Ok(Self::make_spreadsheet_marker()),
            "деревозначений" | "valuetree" => {
                let id = self.value_trees.len();
                self.value_trees.push(ValueTreeState::default());
                Ok(self.tree_marker(id))
            }
            "менеджервременныхтаблиц" | "temptablesmanager" => {
                let id = self.temp_table_managers.len();
                self.temp_table_managers
                    .push(TempTableManagerState::default());
                Ok(self.temp_manager_marker(id))
            }
            "чтениетекста" | "textreader" => {
                let id = self.text_readers.len();
                self.text_readers.push(TextReaderState::default());
                if let Some(first) = vals.first() {
                    let has_source = !matches!(first, Value::Undefined | Value::Null)
                        && !(matches!(first, Value::String(s) if s.trim().is_empty()));
                    if has_source {
                        let text = self.text_reader_source_text(first)?;
                        if let Some(state) = self.text_readers.get_mut(id) {
                            state.text = text;
                            state.pos = 0;
                            state.open = true;
                        }
                    }
                }
                Ok(self.text_reader_marker(id))
            }
            "записьтекста" | "textwriter" => {
                let id = self.text_writers.len();
                let mut state = TextWriterState {
                    line_sep: default_line_separator(),
                    ..Default::default()
                };
                if let Some(sep) = vals.get(2) {
                    if !matches!(sep, Value::Undefined | Value::Null) {
                        let text = sep.to_1c_string();
                        if !text.is_empty() {
                            state.line_sep = text;
                        }
                    }
                }
                let append = vals.get(3).map(|v| v.truthy()).unwrap_or(false);
                if let Some(first) = vals.first() {
                    let kind = marker_kind(first).unwrap_or("");
                    if names_eq(kind, "ПотокВПамяти") {
                        let sid = self.stream_id_of(first)?;
                        state.target_stream = Some(sid);
                        state.open = true;
                    } else {
                        let path = Self::file_path_text(first).unwrap_or_default();
                        if !path.trim().is_empty() {
                            state.file_path = Some(path.clone());
                            state.append = append;
                            state.open = true;
                            if !append {
                                std::fs::write(&path, "").map_err(|e| {
                                    LangError::Runtime(format!(
                                        "ЗаписьТекста.Открыть {}: {}",
                                        path, e
                                    ))
                                })?;
                            } else {
                                std::fs::OpenOptions::new()
                                    .create(true)
                                    .append(true)
                                    .open(&path)
                                    .map_err(|e| {
                                        LangError::Runtime(format!(
                                            "ЗаписьТекста.Открыть {}: {}",
                                            path, e
                                        ))
                                    })?;
                            }
                        }
                    }
                }
                self.text_writers.push(state);
                Ok(self.text_writer_marker(id))
            }
            // UI / reporting / serialization objects that are not executed by
            // the language core: modeled as property bags so scripts that only
            // create them and set fields keep running.
            "tempfilemanager"
            | "квалификаторыстроки" | "stringqualifiers" | "квалификаторычисла"
            | "numberqualifiers" | "квалификаторыдаты" | "datequalifiers" | "текстовыйдокумент"
            | "textdocument"
            | "связьпараметравыбора" | "choiceparameterlink" | "сжатиеданных"
            | "datacompression"
            | "картинка" | "picture" | "диалогвыборафайла" | "filedialog"
            | "линия" | "line" | "стандартныйпериод" | "standardperiod" | "хешированиеданных"
            | "datahashing" | "схемазапроса" | "queryschema"
            | "сочетаниеклавиш"
            | "keycombination" | "моментвремени" | "pointintime" | "расписаниерегламентногозадания"
            | "процессоркомпоновкиданных"
            | "выражениесхемызапроса"
            | "значениетодерева" | "диапазон" | "range" | "настройкикомпоновкиданных"
            | "рамка" | "frame" | "wsопределения" | "wsdefinition" | "отборкомпоновкиданных"
            | "пользовательскиенастройкикомпоновкиданных" | "построительзапроса"
            | "querybuilder" | "форматированныйдокумент"
            | "интернетпочтовыйпрофиль"
            | "построительотчета" | "квалификаторыдаты2"
            | "описаниеисточникаданных" | "параметрызаписиjson" | "параметрызаписиxml"
            | "параметрычтенияxml" | "табличныйдокументтаблицы" => {
                let display = canonical_type_name(type_key);
                Ok(marker_with_args(&display, &vals))
            }
            _ => {
                // Unknown type names are kept as generic objects with a clear
                // type marker; unsupported method calls still raise a clear
                // runtime error instead of panicking.
                let display = canonical_type_name(type_key);
                Ok(marker_with_args(&display, &vals))
            }
        }
    }

    /// Resolves a `ЧтениеXML` marker to its source text so XDTO readers can
    /// parse the current stream contents.
    fn xml_source_value(&self, v: &Value) -> Value {
        if let Some(Value::Structure(s)) = Some(v) {
            if s.get(MARKER_KEY)
                .and_then(|k| k.as_str())
                .map(|k| names_eq(k, "ЧтениеXML"))
                .unwrap_or(false)
            {
                if let Some(id) = streaming_id(v) {
                    if let Some(state) = self.xml_readers.get(id) {
                        return Value::String(state.source_text.clone());
                    }
                }
            }
        }
        v.clone()
    }

    fn json_reader_text_of(&self, v: &Value) -> Option<String> {
        if is_marker(v, "ЧтениеJSON") {
            if let Some(id) = streaming_id(v) {
                if let Some(state) = self.json_readers.get(id) {
                    if state.open {
                        return Some(state.text.clone());
                    }
                }
            }
            // Backward-compatible marker produced as a plain structure with
            // a `Текст` field.
            if let Value::Structure(s) = v {
                if let Some(Value::String(text)) = s.get("Текст") {
                    return Some(text.clone());
                }
            }
            return None;
        }
        xml_source_text(v)
    }

    // ---- Binary data / memory streams / binary buffers ---------------------

    fn value_bytes(&self, v: &Value) -> Option<Vec<u8>> {
        if let Some(kind) = marker_kind(v) {
            match norm(kind).as_str() {
                "буфердвоичныхданных" => {
                    if let Some(id) = streaming_id(v) {
                        if let Some(b) = self.binary_buffers.get(id) {
                            return Some(b.data.clone());
                        }
                    }
                }
                "потоквпамяти" => {
                    if let Some(id) = streaming_id(v) {
                        if let Some(s) = self.memory_streams.get(id) {
                            return Some(s.data.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        bytes_from_value_simple(v)
    }

    fn binary_text_of(&self, v: &Value) -> Option<String> {
        self.value_bytes(v)
            .map(|b| decode_text_bytes(&b, "utf-8"))
    }

    fn make_binary_data(&self, bytes: &[u8]) -> Value {
        let mut s = BTreeMap::new();
        s.insert(
            MARKER_KEY.to_string(),
            Value::String("ДвоичныеДанные".into()),
        );
        s.insert(
            "Байты".to_string(),
            Value::Array(bytes.iter().map(|b| Value::Number(*b as f64)).collect()),
        );
        s.insert(
            "Данные".to_string(),
            Value::String(String::from_utf8_lossy(bytes).into_owned()),
        );
        Value::Structure(s)
    }

    fn make_binary_buffer_marker(&mut self, data: Vec<u8>, big_endian: bool) -> Value {
        let id = self.binary_buffers.len();
        self.binary_buffers.push(BinaryBufferState { data, big_endian });
        streaming_marker("БуферДвоичныхДанных", id)
    }

    fn make_memory_stream_marker(&mut self, data: Vec<u8>, pos: usize) -> Value {
        let id = self.memory_streams.len();
        self.memory_streams.push(MemoryStreamState {
            data,
            pos,
            open: true,
        });
        streaming_marker("ПотокВПамяти", id)
    }

    fn make_data_reader_marker(&mut self, state: DataReaderState) -> Value {
        let id = self.data_readers.len();
        self.data_readers.push(state);
        streaming_marker("ЧтениеДанных", id)
    }

    fn make_data_writer_marker(&mut self, state: DataWriterState) -> Value {
        let id = self.data_writers.len();
        self.data_writers.push(state);
        streaming_marker("ЗаписьДанных", id)
    }

    fn make_data_read_result_marker(&mut self, data: Vec<u8>, marker_found: bool) -> Value {
        let id = self.data_read_results.len();
        self.data_read_results.push(DataReadResultState {
            data,
            marker_found,
        });
        streaming_marker("РезультатЧтенияДанных", id)
    }

    fn buffer_id_of(&self, v: &Value) -> Result<usize, LangError> {
        if let Some(kind) = marker_kind(v) {
            if names_eq(kind, "БуферДвоичныхДанных") {
                if let Some(id) = streaming_id(v) {
                    if id < self.binary_buffers.len() {
                        return Ok(id);
                    }
                }
            }
        }
        Err(LangError::Runtime(
            "объект БуферДвоичныхДанных не найден".into(),
        ))
    }

    fn stream_id_of(&self, v: &Value) -> Result<usize, LangError> {
        if let Some(kind) = marker_kind(v) {
            if names_eq(kind, "ПотокВПамяти") {
                if let Some(id) = streaming_id(v) {
                    if id < self.memory_streams.len() {
                        return Ok(id);
                    }
                }
            }
        }
        Err(LangError::Runtime("объект ПотокВПамяти не найден".into()))
    }

    /// Writes `bytes` to the stream at its current position, extending the
    /// stream if needed, and advances the position.
    fn stream_write_bytes(&mut self, id: usize, bytes: &[u8]) -> Result<(), LangError> {
        let state = self
            .memory_streams
            .get_mut(id)
            .ok_or_else(|| LangError::Runtime("объект ПотокВПамяти не найден".into()))?;
        if !state.open {
            return Err(LangError::Runtime("ПотокВПамяти закрыт".into()));
        }
        if state.pos > state.data.len() {
            state.data.resize(state.pos, 0);
        }
        let end = state.pos + bytes.len();
        if end > state.data.len() {
            state.data.resize(end, 0);
        }
        state.data[state.pos..end].copy_from_slice(bytes);
        state.pos = end;
        Ok(())
    }

    fn stream_read_into_buffer(
        &mut self,
        stream_id: usize,
        buffer_id: usize,
        offset: usize,
        count: usize,
    ) -> Result<usize, LangError> {
        let (available, pos) = {
            let stream = self
                .memory_streams
                .get(stream_id)
                .ok_or_else(|| LangError::Runtime("объект ПотокВПамяти не найден".into()))?;
            if !stream.open {
                return Err(LangError::Runtime("ПотокВПамяти закрыт".into()));
            }
            (stream.data.len(), stream.pos)
        };
        let max_buf = self
            .binary_buffers
            .get(buffer_id)
            .map(|b| b.data.len())
            .ok_or_else(|| LangError::Runtime("объект БуферДвоичныхДанных не найден".into()))?;
        if offset > max_buf {
            return Err(LangError::Runtime(
                "ПотокВПамяти.Прочитать: смещение вне буфера".into(),
            ));
        }
        let remaining_stream = available.saturating_sub(pos);
        let room = max_buf - offset;
        let n = count.min(remaining_stream).min(room);
        let chunk: Vec<u8> = {
            let stream = self.memory_streams.get(stream_id).unwrap();
            stream.data[pos..pos + n].to_vec()
        };
        {
            let buf = self.binary_buffers.get_mut(buffer_id).unwrap();
            buf.data[offset..offset + n].copy_from_slice(&chunk);
        }
        if let Some(stream) = self.memory_streams.get_mut(stream_id) {
            stream.pos += n;
        }
        Ok(n)
    }

    fn data_writer_write_bytes(
        &mut self,
        writer_id: usize,
        bytes: &[u8],
    ) -> Result<(), LangError> {
        let (target, open) = {
            let w = self
                .data_writers
                .get(writer_id)
                .ok_or_else(|| LangError::Runtime("объект ЗаписьДанных не найден".into()))?;
            (w.target_stream, w.open)
        };
        if !open {
            return Err(LangError::Runtime("ЗаписьДанных закрыт".into()));
        }
        match target {
            Some(stream_id) => self.stream_write_bytes(stream_id, bytes)?,
            None => {
                if let Some(w) = self.data_writers.get_mut(writer_id) {
                    w.buffer.extend_from_slice(bytes);
                }
            }
        }
        Ok(())
    }

    fn require_db(&self) -> Result<(), LangError> {
        if self.db.is_none() {
            Err(LangError::Runtime("нет контекста базы данных".into()))
        } else {
            Ok(())
        }
    }

    fn require_db_mut(&mut self) -> Result<&mut Db, LangError> {
        if self.db.is_none() {
            return Err(LangError::Runtime("нет контекста базы данных".into()));
        }
        if !self.db_writable {
            return Err(LangError::Runtime(
                "контекст базы данных доступен только для чтения".into(),
            ));
        }
        Ok(self.db.as_mut().unwrap())
    }

    fn find_meta(&self, name: &str, kind: ObjectKind) -> Result<MetadataObject, LangError> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
        db.config
            .objects
            .iter()
            .find(|o| o.kind == kind && names_eq(&o.name, name))
            .cloned()
            .ok_or_else(|| {
                LangError::Runtime(match &kind {
                    ObjectKind::Catalog => format!("справочник не найден: {}", name),
                    ObjectKind::Document => format!("документ не найден: {}", name),
                    _ => format!("объект метаданных не найден: {}", name),
                })
            })
    }

    fn catalogs_root_property(&mut self, name: &str) -> Result<Value, LangError> {
        let meta = self.find_meta(name, ObjectKind::Catalog)?;
        Ok(Value::CatalogManager(meta.name))
    }

    fn documents_root_property(&mut self, name: &str) -> Result<Value, LangError> {
        let meta = self.find_meta(name, ObjectKind::Document)?;
        Ok(Value::DocumentManager(meta.name))
    }

    /// Collection name (глобальный корень метаданных) for a metadata object
    /// kind, e.g. `ObjectKind::Report` -> `"Отчеты"`.
    fn collection_for_kind(kind: &ObjectKind) -> &'static str {
        match kind {
            ObjectKind::Catalog => "Справочники",
            ObjectKind::Document => "Документы",
            ObjectKind::DocumentJournal => "ЖурналыДокументов",
            ObjectKind::BusinessProcess => "БизнесПроцессы",
            ObjectKind::Task => "Задачи",
            ObjectKind::Enumeration => "Перечисления",
            ObjectKind::AccumulationRegister => "РегистрыНакопления",
            ObjectKind::InformationRegister => "РегистрыСведений",
            ObjectKind::Report => "Отчеты",
            ObjectKind::DataProcessor => "Обработки",
            ObjectKind::Constant => "Константы",
            ObjectKind::ChartOfAccounts => "ПланыСчетов",
            ObjectKind::ChartOfCharacteristicTypes => "ПланыВидовХарактеристик",
            ObjectKind::ChartOfCalculationTypes => "ПланыВидовРасчета",
            ObjectKind::AccountingRegister => "РегистрыБухгалтерии",
            ObjectKind::CalculationRegister => "РегистрыРасчета",
            ObjectKind::ExchangePlan => "ПланыОбмена",
            ObjectKind::FilterCriterion => "КритерииОтбора",
            ObjectKind::Sequence => "Последовательности",
            ObjectKind::ExternalDataSource => "ВнешниеИсточникиДанных",
        }
    }

    fn manager_marker(kind: &ObjectKind, name: &str) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("МенеджерОбъекта".into()));
        s.insert(NAME_KEY.to_string(), Value::String(name.to_string()));
        s.insert(
            OBJ_KIND_KEY.to_string(),
            Value::String(Self::collection_for_kind(kind).to_string()),
        );
        Value::Structure(s)
    }

    fn meta_marker_from_meta(&self, meta: &MetadataObject) -> Value {
        let singular = match meta.kind {
            ObjectKind::Catalog => "Справочник",
            ObjectKind::Document => "Документ",
            ObjectKind::DocumentJournal => "ЖурналДокументов",
            ObjectKind::Enumeration => "Перечисление",
            ObjectKind::InformationRegister => "РегистрСведений",
            ObjectKind::AccumulationRegister => "РегистрНакопления",
            ObjectKind::Constant => "Константа",
            ObjectKind::Report => "Отчет",
            ObjectKind::DataProcessor => "Обработка",
            ObjectKind::BusinessProcess => "БизнесПроцесс",
            ObjectKind::Task => "Задача",
            ObjectKind::ChartOfAccounts => "ПланСчетов",
            ObjectKind::ChartOfCharacteristicTypes => "ПланВидовХарактеристик",
            ObjectKind::ChartOfCalculationTypes => "ПланВидовРасчета",
            ObjectKind::AccountingRegister => "РегистрБухгалтерии",
            ObjectKind::CalculationRegister => "РегистрРасчета",
            ObjectKind::ExchangePlan => "ПланОбмена",
            ObjectKind::FilterCriterion => "КритерийОтбора",
            ObjectKind::Sequence => "Последовательность",
            ObjectKind::ExternalDataSource => "ВнешнийИсточникДанных",
        };
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("ОбъектМетаданных".into()));
        s.insert("Имя".to_string(), Value::String(meta.name.clone()));
        s.insert("Синоним".to_string(), Value::String(meta.synonym.clone()));
        s.insert(
            "ПолноеИмя".to_string(),
            Value::String(format!("{}.{}", singular, meta.name)),
        );
        Value::Structure(s)
    }

    fn ref_property(&self, r: &Ref, name: &str) -> Result<Value, LangError> {
        let prop = norm(name);
        if r.object.starts_with("Перечисление.") {
            return match prop.as_str() {
                "ссылка" | "ref" => Ok(Value::Ref(r.clone())),
                _ => Ok(Value::Undefined),
            };
        }
        if let Some(db) = &self.db {
            if let Some(item) = db.catalog_item(&r.object, &r.key) {
                return Ok(match prop.as_str() {
                    "наименование" | "description" => Value::String(item.description.clone()),
                    "код" | "code" => Value::String(item.code.clone()),
                    "пометкаудаления" | "marked" => Value::Bool(item.marked),
                    "ссылка" | "ref" => Value::Ref(r.clone()),
                    "этогруппа" | "isgroup" => Value::Bool(false),
                    "этоновый" | "isnew" => Value::Bool(false),
                    "обменданными" | "datachange" => {
                        let mut s = BTreeMap::new();
                        s.insert("Загрузка".into(), Value::Bool(false));
                        s.insert("Отказ".into(), Value::Bool(false));
                        Value::Structure(s)
                    }
                    _ => lookup_attr(&item.attrs, name)
                        .cloned()
                        .unwrap_or(Value::Undefined),
                });
            }
            if let Some(doc) = db.document(&r.object, &r.key) {
                return Ok(match prop.as_str() {
                    "номер" | "number" => Value::String(doc.number.clone()),
                    "дата" | "date" => Value::Date(doc.date.clone()),
                    "проведен" | "posted" => Value::Bool(doc.posted),
                    "пометкаудаления" | "marked" => Value::Bool(doc.marked),
                    "ссылка" | "ref" => Value::Ref(r.clone()),
                    "этоновый" | "isnew" => Value::Bool(false),
                    "обменданными" | "datachange" => {
                        let mut s = BTreeMap::new();
                        s.insert("Загрузка".into(), Value::Bool(false));
                        s.insert("Отказ".into(), Value::Bool(false));
                        Value::Structure(s)
                    }
                    _ => lookup_attr(&doc.attrs, name)
                        .cloned()
                        .unwrap_or(Value::Undefined),
                });
            }
            if let Some(rest) = r.object.strip_prefix("Справочник.") {
                let _ = rest;
            }
        }
        Ok(Value::Undefined)
    }

    fn ref_get_object(&mut self, r: &Ref) -> Result<Value, LangError> {
        if r.object.starts_with("Перечисление.") {
            return Ok(Value::Ref(r.clone()));
        }
        let catalog = {
            let db = self
                .db
                .as_ref()
                .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
            db.catalog_item(&r.object, &r.key).cloned()
        };
        if let Some(item) = catalog {
            let meta = self.find_meta(&r.object, ObjectKind::Catalog)?;
            let id = self.register_catalog_state(&meta, &item);
            return Ok(Value::CatalogObject(id));
        }
        let document = {
            let db = self
                .db
                .as_ref()
                .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
            db.document(&r.object, &r.key).cloned()
        };
        if let Some(doc) = document {
            let meta = self.find_meta(&r.object, ObjectKind::Document)?;
            let id = self.register_document_state(&meta, &doc);
            return Ok(Value::DocumentObject(id));
        }
        if r.key.is_empty() {
            return Ok(Value::Undefined);
        }
        Err(LangError::Runtime(format!(
            "объект {} не найден",
            r
        )))
    }

    fn find_catalog_by_attribute(
        &self,
        catalog: &str,
        attribute: &str,
        value: &Value,
    ) -> Result<Value, LangError> {
        let meta = self.find_meta(catalog, ObjectKind::Catalog)?;
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
        let text = value.to_1c_string();
        let found = db.catalog_items(&meta.name).iter().find(|item| {
            let candidate = match norm(attribute).as_str() {
                "наименование" | "description" => Some(Value::String(item.description.clone())),
                "код" | "code" => Some(Value::String(item.code.clone())),
                _ => lookup_attr(&item.attrs, attribute).cloned(),
            };
            match candidate {
                Some(c) => c == *value || c.to_1c_string() == text,
                None => false,
            }
        });
        Ok(match found {
            Some(item) => Value::Ref(Ref::new(&meta.name, &item.code)),
            None => Value::Undefined,
        })
    }

    fn empty_manager_ref(&self, name: &str) -> Value {
        Value::Ref(Ref::new(name, ""))
    }

    fn catalog_choose(&self, catalog: &str) -> Result<Value, LangError> {
        let meta = self.find_meta(catalog, ObjectKind::Catalog)?;
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
        Ok(Value::Array(
            db.catalog_items(&meta.name)
                .iter()
                .map(|item| Value::Ref(Ref::new(&meta.name, &item.code)))
                .collect(),
        ))
    }

    fn find_document_by_number(&self, doc_type: &str, number: &str) -> Result<Value, LangError> {
        let meta = self.find_meta(doc_type, ObjectKind::Document)?;
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
        Ok(match db.documents(&meta.name).iter().find(|d| d.number == number) {
            Some(doc) => Value::Ref(Ref::new(&meta.name, &doc.number)),
            None => Value::Undefined,
        })
    }

    fn document_choose(&self, doc_type: &str) -> Result<Value, LangError> {
        let meta = self.find_meta(doc_type, ObjectKind::Document)?;
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
        Ok(Value::Array(
            db.documents(&meta.name)
                .iter()
                .map(|d| Value::Ref(Ref::new(&meta.name, &d.number)))
                .collect(),
        ))
    }

    fn register_choose(&self, register: &str, accumulation: bool) -> Result<Value, LangError> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
        let mut rows = Vec::new();
        if accumulation {
            if let Some(list) = db
                .registers
                .iter()
                .find(|(k, _)| names_eq(k, register))
                .map(|(_, v)| v)
            {
                for m in list {
                    let mut s = BTreeMap::new();
                    s.insert("Регистратор".into(), Value::Ref(m.registrar.clone()));
                    for (k, v) in &m.dims {
                        s.insert(k.clone(), v.clone());
                    }
                    for (k, v) in &m.resources {
                        s.insert(k.clone(), Value::Number(*v));
                    }
                    rows.push(Value::Structure(s));
                }
            }
        } else if let Some(list) = db
            .information_registers
            .iter()
            .find(|(k, _)| names_eq(k, register))
            .map(|(_, v)| v)
        {
            for r in list {
                let mut s = BTreeMap::new();
                if let Some(period) = &r.period {
                    s.insert("Период".into(), Value::Date(period.clone()));
                }
                for (k, v) in &r.dims {
                    s.insert(k.clone(), v.clone());
                }
                for (k, v) in &r.resources {
                    s.insert(k.clone(), v.clone());
                }
                rows.push(Value::Structure(s));
            }
        }
        Ok(Value::Array(rows))
    }

    fn register_get(&self, register: &str, accumulation: bool) -> Result<Value, LangError> {
        let rows = self.register_choose(register, accumulation)?;
        if let Value::Array(items) = rows {
            Ok(items.into_iter().next().unwrap_or(Value::Undefined))
        } else {
            Ok(Value::Undefined)
        }
    }

    /// Rows of an accounting register as structures with the standard fields
    /// (`Период`, `Регистратор`, `НомерСтроки`, `СчетДт`, `СчетКт`,
    /// `СубконтоДт`, `СубконтоКт`) plus metadata dimensions and resources.
    fn accounting_register_choose(&self, register: &str) -> Result<Value, LangError> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
        let mut rows = Vec::new();
        if let Some(list) = db
            .accounting_registers
            .iter()
            .find(|(k, _)| names_eq(k, register))
            .map(|(_, v)| v)
        {
            for entry in list {
                let mut s = BTreeMap::new();
                s.insert(
                    "Период".to_string(),
                    entry
                        .period
                        .as_ref()
                        .map(|p| Value::Date(p.clone()))
                        .unwrap_or(Value::Null),
                );
                s.insert(
                    "Регистратор".to_string(),
                    entry
                        .recorder
                        .as_ref()
                        .map(|r| Value::Ref(r.clone()))
                        .unwrap_or(Value::Null),
                );
                s.insert(
                    "НомерСтроки".to_string(),
                    Value::Number(entry.line_no as f64),
                );
                s.insert("СчетДт".to_string(), entry.debit_account.clone());
                s.insert("СчетКт".to_string(), entry.credit_account.clone());
                s.insert(
                    "СубконтоДт".to_string(),
                    Value::Array(entry.debit_subconto.clone()),
                );
                s.insert(
                    "СубконтоКт".to_string(),
                    Value::Array(entry.credit_subconto.clone()),
                );
                for (k, v) in &entry.dims {
                    s.entry(k.clone()).or_insert_with(|| v.clone());
                }
                for (k, v) in &entry.resources {
                    s.entry(k.clone()).or_insert_with(|| v.clone());
                }
                rows.push(Value::Structure(s));
            }
        }
        Ok(Value::Array(rows))
    }

    fn new_record_manager_marker(&self, register: &str, kind: ObjectKind) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("МенеджерЗаписи".into()));
        s.insert(NAME_KEY.to_string(), Value::String(register.to_string()));
        s.insert(
            NAME_KEY.to_string() + "_kind",
            Value::String(match kind {
                ObjectKind::AccumulationRegister => "accumulation".into(),
                ObjectKind::AccountingRegister => "accounting".into(),
                _ => "information".into(),
            }),
        );
        if let Some(db) = &self.db {
            if let Some(obj) = db
                .config
                .objects
                .iter()
                .find(|o| names_eq(&o.name, register))
            {
                for a in &obj.attributes {
                    s.entry(a.name.clone())
                        .or_insert_with(|| a.ty.default_value());
                }
            }
        }
        if kind == ObjectKind::InformationRegister {
            s.entry("Период".to_string()).or_insert(Value::Undefined);
        }
        if kind == ObjectKind::AccountingRegister {
            for field in [
                "Период",
                "Регистратор",
                "НомерСтроки",
                "СчетДт",
                "СчетКт",
                "СубконтоДт",
                "СубконтоКт",
            ] {
                s.entry(field.to_string()).or_insert(Value::Undefined);
            }
        }
        Value::Structure(s)
    }

    fn write_register_manager_marker(&mut self, s: &BTreeMap<String, Value>) -> Result<Value, LangError> {
        let register = s
            .get(NAME_KEY)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let kind_text = s
            .get(&(NAME_KEY.to_string() + "_kind"))
            .and_then(|v| v.as_str())
            .unwrap_or("information")
            .to_string();
        if kind_text == "accounting" {
            return self.write_accounting_entry_marker(s, &register);
        }
        if kind_text == "accumulation" {
            // Minimal accumulation register record: modeled as no-op write
            // unless movements are supplied; keeps object modules running.
            return Ok(Value::Undefined);
        }
        let attrs: Vec<(String, crate::meta::AttributeRole)> = self
            .db
            .as_ref()
            .and_then(|db| db.config.objects.iter().find(|o| names_eq(&o.name, &register)))
            .map(|o| {
                o.attributes
                    .iter()
                    .map(|a| (a.name.clone(), a.role))
                    .collect()
            })
            .unwrap_or_default();
        let mut period: Option<String> = None;
        let mut dims = BTreeMap::new();
        let mut resources = BTreeMap::new();
        for (key, value) in s {
            if key == MARKER_KEY
                || key == NAME_KEY
                || key.starts_with('\u{1}')
            {
                continue;
            }
            let k = norm(key);
            if k == "период" || k == "period" {
                if !matches!(value, Value::Undefined | Value::Null) {
                    let text = normalize_date_assignment(value.clone(), "Период")?;
                    if !text.is_empty() {
                        period = Some(text);
                    }
                }
                continue;
            }
            if k == "регистратор" || k == "recorder" {
                continue;
            }
            if let Some((canonical, role)) = attrs
                .iter()
                .find(|(name, _)| names_eq(name, key))
                .map(|(n, r)| (n.clone(), *r))
            {
                match role {
                    crate::meta::AttributeRole::Resource => {
                        resources.insert(canonical, value.clone());
                    }
                    crate::meta::AttributeRole::Dimension => {
                        dims.insert(canonical, value.clone());
                    }
                    crate::meta::AttributeRole::Attribute => {
                        dims.insert(canonical, value.clone());
                    }
                }
            } else {
                dims.insert(key.clone(), value.clone());
            }
        }
        let record = crate::core::InformationRecord {
            period,
            dims,
            resources,
        };
        let db = self.require_db_mut()?;
        db.write_information_record(&register, record)
            .map_err(|e| LangError::Runtime(e.to_string()))?;
        Ok(Value::Undefined)
    }

    /// Writes one `МенеджерЗаписи` record of an accounting register.
    fn write_accounting_entry_marker(
        &mut self,
        s: &BTreeMap<String, Value>,
        register: &str,
    ) -> Result<Value, LangError> {
        let attrs: Vec<(String, crate::meta::AttributeRole)> = self
            .db
            .as_ref()
            .and_then(|db| db.config.objects.iter().find(|o| names_eq(&o.name, register)))
            .map(|o| {
                o.attributes
                    .iter()
                    .map(|a| (a.name.clone(), a.role))
                    .collect()
            })
            .unwrap_or_default();
        let mut entry = crate::core::AccountingEntry::default();
        for (key, value) in s {
            if key == MARKER_KEY || key == NAME_KEY || key.starts_with('\u{1}') {
                continue;
            }
            match norm(key).as_str() {
                "период" | "period" => {
                    if !matches!(value, Value::Undefined | Value::Null) {
                        let text = normalize_date_assignment(value.clone(), "Период")?;
                        if !text.is_empty() {
                            entry.period = Some(text);
                        }
                    }
                    continue;
                }
                "регистратор" | "recorder" => {
                    if let Value::Ref(r) = value {
                        if !r.key.is_empty() {
                            entry.recorder = Some(r.clone());
                        }
                    }
                    continue;
                }
                "номерстроки" | "lineno" | "linenumber" => {
                    if let Some(n) = value.as_number() {
                        if n > 0.0 {
                            entry.line_no = n as u32;
                        }
                    }
                    continue;
                }
                "счетдт" | "debitaccount" | "accountdt" => {
                    if !matches!(value, Value::Undefined) {
                        entry.debit_account = value.clone();
                    }
                    continue;
                }
                "счеткт" | "creditaccount" | "accountct" => {
                    if !matches!(value, Value::Undefined) {
                        entry.credit_account = value.clone();
                    }
                    continue;
                }
                "субконтодт" | "debitsubconto" => {
                    entry.debit_subconto = subconto_values(value);
                    continue;
                }
                "субконтокт" | "creditsubconto" => {
                    entry.credit_subconto = subconto_values(value);
                    continue;
                }
                _ => {}
            }
            if let Some((canonical, role)) = attrs
                .iter()
                .find(|(name, _)| names_eq(name, key))
                .map(|(n, r)| (n.clone(), *r))
            {
                match role {
                    crate::meta::AttributeRole::Resource => {
                        entry.resources.insert(canonical, value.clone());
                    }
                    crate::meta::AttributeRole::Dimension => {
                        entry.dims.insert(canonical, value.clone());
                    }
                    crate::meta::AttributeRole::Attribute => {
                        entry.dims.insert(canonical, value.clone());
                    }
                }
            } else {
                entry.dims.insert(key.clone(), value.clone());
            }
        }
        let db = self.require_db_mut()?;
        db.write_accounting_entry(register, entry)
            .map_err(|e| LangError::Runtime(e.to_string()))?;
        Ok(Value::Undefined)
    }

    fn write_record_set_marker(&mut self, s: &BTreeMap<String, Value>) -> Result<Value, LangError> {
        let register = s
            .get(NAME_KEY)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let kind_text = s
            .get(&(NAME_KEY.to_string() + "_kind"))
            .and_then(|v| v.as_str())
            .unwrap_or("information");
        let Some(Value::Array(records)) = s.get(ITEMS_KEY).cloned() else {
            return Ok(Value::Undefined);
        };
        for record in records {
            if let Value::Structure(mut fields) = record {
                fields.insert(MARKER_KEY.to_string(), Value::String("МенеджерЗаписи".into()));
                fields.insert(NAME_KEY.to_string(), Value::String(register.clone()));
                fields.insert(
                    NAME_KEY.to_string() + "_kind",
                    Value::String(kind_text.to_string()),
                );
                self.write_register_manager_marker(&fields)?;
            }
        }
        Ok(Value::Undefined)
    }

    fn read_catalog_object(&mut self, id: usize) -> Result<Value, LangError> {
        let (catalog, code) = {
            let obj = self
                .catalog_objects
                .get(id)
                .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?;
            (obj.meta.name.clone(), obj.code.clone())
        };
        if code.is_empty() {
            return Ok(Value::Undefined);
        }
        let item = {
            let db = self
                .db
                .as_ref()
                .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
            db.catalog_item(&catalog, &code).cloned()
        };
        if let Some(item) = item {
            if let Some(obj) = self.catalog_objects.get_mut(id) {
                obj.code = item.code.clone();
                obj.description = item.description;
                obj.marked = item.marked;
                obj.attrs = item.attrs;
                obj.written = true;
            }
        }
        Ok(Value::Undefined)
    }

    fn read_document_object(&mut self, id: usize) -> Result<Value, LangError> {
        let (doc_type, number) = {
            let doc = self
                .document_objects
                .get(id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
            (doc.meta.name.clone(), doc.number.clone())
        };
        if number.is_empty() {
            return Ok(Value::Undefined);
        }
        let found = {
            let db = self
                .db
                .as_ref()
                .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
            db.document(&doc_type, &number).cloned()
        };
        if let Some(core) = found {
            if let Some(doc) = self.document_objects.get_mut(id) {
                doc.number = core.number;
                doc.date = core.date;
                doc.posted = core.posted;
                doc.marked = core.marked;
                doc.attrs = core.attrs;
                doc.sections = core.tabular;
                doc.written = true;
            }
        }
        Ok(Value::Undefined)
    }

    fn delete_catalog_object(&mut self, id: usize) -> Result<Value, LangError> {
        let (catalog, code) = {
            let obj = self
                .catalog_objects
                .get(id)
                .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?;
            (obj.meta.name.clone(), obj.code.clone())
        };
        if !code.is_empty() {
            let db = self.require_db_mut()?;
            db.delete_catalog_item(&catalog, &code)
                .map_err(|e| LangError::Runtime(e.to_string()))?;
        }
        if let Some(obj) = self.catalog_objects.get_mut(id) {
            obj.written = false;
            obj.code.clear();
        }
        Ok(Value::Undefined)
    }

    fn delete_document_object(&mut self, id: usize) -> Result<Value, LangError> {
        let (doc_type, number) = {
            let doc = self
                .document_objects
                .get(id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
            (doc.meta.name.clone(), doc.number.clone())
        };
        if !number.is_empty() {
            let db = self.require_db_mut()?;
            if let Some(list) = db.documents.get_mut(&doc_type) {
                list.retain(|d| d.number != number);
            }
        }
        if let Some(doc) = self.document_objects.get_mut(id) {
            doc.written = false;
            doc.number.clear();
        }
        Ok(Value::Undefined)
    }

    fn create_catalog_object(&mut self, catalog: &str) -> Result<Value, LangError> {
        let meta = self.find_meta(catalog, ObjectKind::Catalog)?;
        let mut attrs = BTreeMap::new();
        for a in &meta.attributes {
            if names_eq(&a.name, "Наименование") {
                continue;
            }
            attrs.insert(a.name.clone(), a.ty.default_value());
        }
        let id = self.catalog_objects.len();
        self.catalog_objects.push(CatalogObjectState {
            meta,
            code: String::new(),
            description: String::new(),
            marked: false,
            attrs,
            extra: BTreeMap::new(),
            written: false,
        });
        Ok(Value::CatalogObject(id))
    }

    fn create_document_object(&mut self, doc_type: &str) -> Result<Value, LangError> {
        let meta = self.find_meta(doc_type, ObjectKind::Document)?;
        let date = {
            let db = self
                .db
                .as_ref()
                .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
            db.new_document(&meta.name)
                .map_err(|e| LangError::Runtime(e.to_string()))?
                .date
        };
        let mut attrs = BTreeMap::new();
        for a in &meta.attributes {
            attrs.insert(a.name.clone(), a.ty.default_value());
        }
        let mut sections = BTreeMap::new();
        for ts in &meta.tabular_sections {
            sections.insert(ts.name.clone(), Vec::new());
        }
        let id = self.document_objects.len();
        self.document_objects.push(DocumentObjectState {
            meta,
            number: String::new(),
            date,
            posted: false,
            marked: false,
            attrs,
            extra: BTreeMap::new(),
            sections,
            written: false,
        });
        Ok(Value::DocumentObject(id))
    }

    /// Seed the interpreter's document object registry from a core document,
    /// filling metadata attribute / tabular column defaults for missing keys.
    fn register_document_state(&mut self, meta: &MetadataObject, doc: &DocumentObject) -> usize {
        let mut attrs = doc.attrs.clone();
        for a in &meta.attributes {
            attrs
                .entry(a.name.clone())
                .or_insert_with(|| a.ty.default_value());
        }
        let mut sections = doc.tabular.clone();
        for ts in &meta.tabular_sections {
            let rows = sections.entry(ts.name.clone()).or_default();
            for row in rows.iter_mut() {
                for a in &ts.attributes {
                    row.entry(a.name.clone())
                        .or_insert_with(|| a.ty.default_value());
                }
            }
        }
        let id = self.document_objects.len();
        self.document_objects.push(DocumentObjectState {
            meta: meta.clone(),
            number: doc.number.clone(),
            date: doc.date.clone(),
            posted: doc.posted,
            marked: doc.marked,
            attrs,
            extra: BTreeMap::new(),
            sections,
            written: doc.written,
        });
        id
    }

    /// Read a document object registry entry back as a core document.
    fn document_state_to_object(&self, id: usize) -> Result<DocumentObject, LangError> {
        let doc = self
            .document_objects
            .get(id)
            .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
        Ok(DocumentObject {
            number: doc.number.clone(),
            date: doc.date.clone(),
            posted: doc.posted,
            written: doc.written,
            marked: doc.marked,
            attrs: doc.attrs.clone(),
            tabular: doc.sections.clone(),
        })
    }

    /// Seed the interpreter's catalog object registry from a core catalog item.
    fn register_catalog_state(&mut self, meta: &MetadataObject, item: &CatalogItem) -> usize {
        let mut attrs = item.attrs.clone();
        for a in &meta.attributes {
            if names_eq(&a.name, "Наименование") {
                continue;
            }
            attrs
                .entry(a.name.clone())
                .or_insert_with(|| a.ty.default_value());
        }
        let id = self.catalog_objects.len();
        self.catalog_objects.push(CatalogObjectState {
            meta: meta.clone(),
            code: item.code.clone(),
            description: item.description.clone(),
            marked: item.marked,
            attrs,
            extra: BTreeMap::new(),
            written: !item.code.is_empty(),
        });
        id
    }

    /// Read a catalog object registry entry back as a core catalog item.
    fn catalog_state_to_item(&self, id: usize) -> Result<CatalogItem, LangError> {
        let obj = self
            .catalog_objects
            .get(id)
            .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?;
        Ok(CatalogItem {
            code: obj.code.clone(),
            description: obj.description.clone(),
            attrs: obj.attrs.clone(),
            marked: obj.marked,
            tabular: Default::default(),
        })
    }

    fn find_catalog_by_code(&self, catalog: &str, code: &str) -> Result<Value, LangError> {
        let meta = self.find_meta(catalog, ObjectKind::Catalog)?;
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
        match db.catalog_item(&meta.name, code) {
            Some(item) => Ok(Value::Ref(Ref::new(&meta.name, &item.code))),
            None => Ok(Value::Undefined),
        }
    }

    fn find_catalog_by_description(
        &self,
        catalog: &str,
        description: &str,
    ) -> Result<Value, LangError> {
        let meta = self.find_meta(catalog, ObjectKind::Catalog)?;
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| LangError::Runtime("нет контекста базы данных".into()))?;
        match db
            .catalog_items(&meta.name)
            .iter()
            .find(|item| item.description == description)
        {
            Some(item) => Ok(Value::Ref(Ref::new(&meta.name, &item.code))),
            None => Ok(Value::Undefined),
        }
    }

    fn get_catalog_property(&mut self, id: usize, name: &str) -> Result<Value, LangError> {
        let prop = norm(name);
        if prop == "метаданные" || prop == "metadata" {
            let meta = self
                .catalog_objects
                .get(id)
                .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?
                .meta
                .clone();
            return Ok(self.meta_marker_from_meta(&meta));
        }
        if prop == "обменданными" || prop == "datachange" {
            let mut s = BTreeMap::new();
            s.insert("Загрузка".to_string(), Value::Bool(false));
            s.insert("Отказ".to_string(), Value::Bool(false));
            s.insert("РежимЗаписи".to_string(), Value::String("Запись".into()));
            return Ok(Value::Structure(s));
        }
        if prop == "дополнительныесвойства" || prop == "additionalproperties" {
            let extra = self
                .catalog_objects
                .get(id)
                .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?
                .extra
                .clone();
            return Ok(Value::Structure(extra));
        }
        let obj = self
            .catalog_objects
            .get(id)
            .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?;
        match prop.as_str() {
            "наименование" | "description" => Ok(Value::String(obj.description.clone())),
            "код" | "code" => Ok(Value::String(obj.code.clone())),
            "ссылка" | "ref" => {
                if obj.written && !obj.code.is_empty() {
                    Ok(Value::Ref(Ref::new(&obj.meta.name, &obj.code)))
                } else {
                    Ok(Value::Undefined)
                }
            }
            "пометкаудаления" | "marked" => Ok(Value::Bool(obj.marked)),
            _ => lookup_attr(&obj.attrs, name).cloned().ok_or_else(|| {
                LangError::Runtime(format!(
                    "у элемента справочника {} нет свойства {}",
                    obj.meta.name, name
                ))
            }),
        }
    }

    fn set_catalog_property(
        &mut self,
        id: usize,
        name: &str,
        value: Value,
    ) -> Result<(), LangError> {
        let obj = self
            .catalog_objects
            .get_mut(id)
            .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?;
        match norm(name).as_str() {
            "наименование" | "description" => {
                obj.description = value.to_1c_string();
                Ok(())
            }
            "код" | "code" => Err(LangError::Runtime(
                "свойство Код только для чтения".into(),
            )),
            "ссылка" | "ref" => Err(LangError::Runtime(
                "свойство Ссылка только для чтения".into(),
            )),
            "пометкаудаления" | "marked" => {
                obj.marked = match value {
                    Value::Bool(b) => b,
                    other => other.truthy(),
                };
                Ok(())
            }
            _ => {
                let canonical = obj
                    .attrs
                    .keys()
                    .find(|k| names_eq(k, name))
                    .cloned()
                    .or_else(|| {
                        obj.meta
                            .attributes
                            .iter()
                            .find(|a| names_eq(&a.name, name))
                            .map(|a| a.name.clone())
                    });
                if let Some(key) = canonical {
                    obj.attrs.insert(key, value);
                    Ok(())
                } else {
                    Err(LangError::Runtime(format!(
                        "у элемента справочника {} нет свойства {}",
                        obj.meta.name, name
                    )))
                }
            }
        }
    }

    fn get_document_property(&mut self, id: usize, name: &str) -> Result<Value, LangError> {
        let prop = norm(name);
        if prop == "метаданные" || prop == "metadata" {
            let meta = self
                .document_objects
                .get(id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?
                .meta
                .clone();
            return Ok(self.meta_marker_from_meta(&meta));
        }
        if prop == "обменданными" || prop == "datachange" {
            let mut s = BTreeMap::new();
            s.insert("Загрузка".to_string(), Value::Bool(false));
            s.insert("Отказ".to_string(), Value::Bool(false));
            s.insert("РежимЗаписи".to_string(), Value::String("Запись".into()));
            return Ok(Value::Structure(s));
        }
        if prop == "дополнительныесвойства" || prop == "additionalproperties" {
            let extra = self
                .document_objects
                .get(id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?
                .extra
                .clone();
            return Ok(Value::Structure(extra));
        }
        let (section_opt, value_opt, doc_name) = {
            let doc = self
                .document_objects
                .get(id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
            match prop.as_str() {
                "номер" | "number" => return Ok(Value::String(doc.number.clone())),
                "дата" | "date" => return Ok(Value::Date(doc.date.clone())),
                "проведен" | "posted" => return Ok(Value::Bool(doc.posted)),
                "пометкаудаления" | "marked" => return Ok(Value::Bool(doc.marked)),
                "ссылка" | "ref" => {
                    return if doc.written && !doc.number.is_empty() {
                        Ok(Value::Ref(Ref::new(&doc.meta.name, &doc.number)))
                    } else {
                        Ok(Value::Undefined)
                    };
                }
                _ => {}
            }
            if let Some(ts) = doc
                .meta
                .tabular_sections
                .iter()
                .find(|t| names_eq(&t.name, name))
            {
                (Some(ts.name.clone()), None, doc.meta.name.clone())
            } else if let Some(v) = lookup_attr(&doc.attrs, name) {
                (None, Some(v.clone()), doc.meta.name.clone())
            } else {
                (None, None, doc.meta.name.clone())
            }
        };
        if let Some(section) = section_opt {
            let sid = self.tab_sections.len();
            self.tab_sections.push(TabularSectionState {
                doc_id: id,
                section,
            });
            return Ok(Value::TabularSection(sid));
        }
        if let Some(v) = value_opt {
            return Ok(v);
        }
        Err(LangError::Runtime(format!(
            "у документа {} нет свойства {}",
            doc_name, name
        )))
    }

    fn set_document_property(
        &mut self,
        id: usize,
        name: &str,
        value: Value,
    ) -> Result<(), LangError> {
        let doc = self
            .document_objects
            .get_mut(id)
            .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
        match norm(name).as_str() {
            "номер" | "number" => {
                doc.number = value.to_1c_string();
                Ok(())
            }
            "дата" | "date" => {
                doc.date = normalize_date_assignment(value, name)?;
                Ok(())
            }
            "проведен" | "posted" => {
                doc.posted = match value {
                    Value::Bool(b) => b,
                    other => other.truthy(),
                };
                Ok(())
            }
            "пометкаудаления" | "marked" => {
                doc.marked = match value {
                    Value::Bool(b) => b,
                    other => other.truthy(),
                };
                Ok(())
            }
            "ссылка" | "ref" => Err(LangError::Runtime(
                "свойство Ссылка только для чтения".into(),
            )),
            _ => {
                if doc
                    .meta
                    .tabular_sections
                    .iter()
                    .any(|t| names_eq(&t.name, name))
                {
                    return Err(LangError::Runtime(format!(
                        "табличная часть {} не является полем документа",
                        name
                    )));
                }
                let canonical = doc
                    .attrs
                    .keys()
                    .find(|k| names_eq(k, name))
                    .cloned()
                    .or_else(|| {
                        doc.meta
                            .attributes
                            .iter()
                            .find(|a| names_eq(&a.name, name))
                            .map(|a| a.name.clone())
                    });
                if let Some(key) = canonical {
                    doc.attrs.insert(key, value);
                    Ok(())
                } else {
                    Err(LangError::Runtime(format!(
                        "у документа {} нет свойства {}",
                        doc.meta.name, name
                    )))
                }
            }
        }
    }

    fn section_parts(&self, sec_id: usize) -> Result<(usize, String), LangError> {
        let s = self
            .tab_sections
            .get(sec_id)
            .ok_or_else(|| LangError::Runtime("табличная часть не найдена".into()))?;
        Ok((s.doc_id, s.section.clone()))
    }

    fn tabular_section_count(&self, sec_id: usize) -> Result<Value, LangError> {
        let (doc_id, section) = self.section_parts(sec_id)?;
        let doc = self
            .document_objects
            .get(doc_id)
            .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
        let rows = doc
            .sections
            .get(&section)
            .ok_or_else(|| LangError::Runtime("табличная часть не найдена".into()))?;
        Ok(Value::Number(rows.len() as f64))
    }

    fn add_tabular_row(&mut self, sec_id: usize) -> Result<Value, LangError> {
        let (doc_id, section) = self.section_parts(sec_id)?;
        let defaults = {
            let doc = self
                .document_objects
                .get(doc_id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
            let ts = doc
                .meta
                .tabular_sections
                .iter()
                .find(|t| t.name == section)
                .ok_or_else(|| LangError::Runtime("табличная часть не найдена".into()))?;
            let mut map = BTreeMap::new();
            for a in &ts.attributes {
                map.insert(a.name.clone(), a.ty.default_value());
            }
            map
        };
        let row_idx = {
            let doc = self
                .document_objects
                .get_mut(doc_id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
            let rows = doc
                .sections
                .get_mut(&section)
                .ok_or_else(|| LangError::Runtime("табличная часть не найдена".into()))?;
            rows.push(defaults);
            rows.len() - 1
        };
        let id = self.tab_rows.len();
        self.tab_rows.push(TabularRowState {
            doc_id,
            section,
            row: row_idx,
        });
        Ok(Value::TabularRow(id))
    }

    fn section_row_handle(&mut self, sec_id: usize, index: isize) -> Result<Value, LangError> {
        let (doc_id, section) = self.section_parts(sec_id)?;
        let len = {
            let doc = self
                .document_objects
                .get(doc_id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
            doc.sections
                .get(&section)
                .map(|r| r.len())
                .unwrap_or(0)
        };
        if index < 0 || index as usize >= len {
            return Err(LangError::Runtime(format!(
                "индекс строки табличной части {} вне диапазона (размер {})",
                section, len
            )));
        }
        let id = self.tab_rows.len();
        self.tab_rows.push(TabularRowState {
            doc_id,
            section,
            row: index as usize,
        });
        Ok(Value::TabularRow(id))
    }

    fn clear_tabular_section(&mut self, sec_id: usize) -> Result<Value, LangError> {
        let (doc_id, section) = self.section_parts(sec_id)?;
        let doc = self
            .document_objects
            .get_mut(doc_id)
            .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
        let rows = doc
            .sections
            .get_mut(&section)
            .ok_or_else(|| LangError::Runtime("табличная часть не найдена".into()))?;
        rows.clear();
        Ok(Value::Undefined)
    }

    fn get_row_property(&self, row_id: usize, name: &str) -> Result<Value, LangError> {
        let rh = self
            .tab_rows
            .get(row_id)
            .ok_or_else(|| LangError::Runtime("строка табличной части не найдена".into()))?;
        let doc = self
            .document_objects
            .get(rh.doc_id)
            .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
        let row = doc
            .sections
            .get(&rh.section)
            .and_then(|rows| rows.get(rh.row))
            .ok_or_else(|| LangError::Runtime("строка табличной части не найдена".into()))?;
        if let Some(ts) = doc
            .meta
            .tabular_sections
            .iter()
            .find(|t| t.name == rh.section)
        {
            if let Some(attr) = ts.attributes.iter().find(|a| names_eq(&a.name, name)) {
                return Ok(row.get(&attr.name).cloned().unwrap_or(Value::Undefined));
            }
        }
        lookup_attr(row, name).cloned().ok_or_else(|| {
            LangError::Runtime(format!(
                "у табличной части {} нет колонки {}",
                rh.section, name
            ))
        })
    }

    fn set_row_property(
        &mut self,
        row_id: usize,
        name: &str,
        value: Value,
    ) -> Result<(), LangError> {
        let (doc_id, section, row_idx) = {
            let rh = self
                .tab_rows
                .get(row_id)
                .ok_or_else(|| LangError::Runtime("строка табличной части не найдена".into()))?;
            (rh.doc_id, rh.section.clone(), rh.row)
        };
        let (col_name, is_number) = {
            let doc = self
                .document_objects
                .get(doc_id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
            let ts = doc
                .meta
                .tabular_sections
                .iter()
                .find(|t| t.name == section)
                .ok_or_else(|| LangError::Runtime("табличная часть не найдена".into()))?;
            let attr = ts
                .attributes
                .iter()
                .find(|a| names_eq(&a.name, name))
                .ok_or_else(|| {
                    LangError::Runtime(format!(
                        "у табличной части {} нет колонки {}",
                        section, name
                    ))
                })?;
            (attr.name.clone(), matches!(attr.ty, TypeDef::Number { .. }))
        };
        let stored = if is_number {
            coerce_number_cell(value, &col_name)?
        } else {
            value
        };
        let doc = self
            .document_objects
            .get_mut(doc_id)
            .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
        let rows = doc
            .sections
            .get_mut(&section)
            .ok_or_else(|| LangError::Runtime("табличная часть не найдена".into()))?;
        let row = rows
            .get_mut(row_idx)
            .ok_or_else(|| LangError::Runtime("строка табличной части не найдена".into()))?;
        row.insert(col_name, stored);
        Ok(())
    }

    fn write_catalog_object(&mut self, id: usize) -> Result<Value, LangError> {
        let (catalog_name, code, description, marked, attrs) = {
            let obj = self
                .catalog_objects
                .get(id)
                .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?;
            (
                obj.meta.name.clone(),
                obj.code.clone(),
                obj.description.clone(),
                obj.marked,
                obj.attrs.clone(),
            )
        };
        let ref_value = {
            let db = self.require_db_mut()?;
            if code.is_empty() {
                let r = db
                    .create_catalog_item(&catalog_name, "", &description)
                    .map_err(|e| LangError::Runtime(e.to_string()))?;
                if let Some(item) = db.catalog_item_mut(&catalog_name, &r.key) {
                    item.attrs = attrs;
                    item.marked = marked;
                }
                r
            } else if let Some(item) = db.catalog_item_mut(&catalog_name, &code) {
                item.description = description;
                item.attrs = attrs;
                item.marked = marked;
                Ref::new(&catalog_name, &code)
            } else {
                let r = db
                    .create_catalog_item(&catalog_name, &code, &description)
                    .map_err(|e| LangError::Runtime(e.to_string()))?;
                if let Some(item) = db.catalog_item_mut(&catalog_name, &r.key) {
                    item.attrs = attrs;
                    item.marked = marked;
                }
                r
            }
        };
        if let Some(obj) = self.catalog_objects.get_mut(id) {
            obj.code = ref_value.key.clone();
            obj.written = true;
        }
        Ok(Value::Ref(ref_value))
    }

    fn write_document_object(&mut self, id: usize, post: bool) -> Result<Value, LangError> {
        let (doc_type, number, date, posted, marked, attrs, sections) = {
            let doc = self
                .document_objects
                .get(id)
                .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
            (
                doc.meta.name.clone(),
                doc.number.clone(),
                doc.date.clone(),
                doc.posted,
                doc.marked,
                doc.attrs.clone(),
                doc.sections.clone(),
            )
        };
        let assigned = {
            let db = self.require_db_mut()?;
            let object = DocumentObject {
                number,
                date,
                posted,
                written: true,
                marked,
                attrs,
                tabular: sections,
            };
            let assigned = db
                .save_document(&doc_type, object)
                .map_err(|e| LangError::Runtime(e.to_string()))?;
            if post {
                db.post_document(&doc_type, &assigned)
                    .map_err(|e| LangError::Runtime(e.to_string()))?;
            }
            assigned
        };
        if let Some(doc) = self.document_objects.get_mut(id) {
            doc.number = assigned.clone();
            doc.written = true;
            if post {
                doc.posted = true;
            }
        }
        Ok(Value::Ref(Ref::new(&doc_type, &assigned)))
    }

    fn assign_property(
        &mut self,
        target: &Value,
        name: &str,
        value: Value,
    ) -> Result<(), LangError> {
        match target {
            Value::Query(id) => {
                let prop = norm(name);
                if prop == "текст" || prop == "text" {
                    let text = value.to_1c_string();
                    let q = self.queries.get_mut(*id).ok_or_else(|| {
                        LangError::Runtime("объект Запрос не найден".into())
                    })?;
                    q.text = text;
                    Ok(())
                } else if matches!(
                    prop.as_str(),
                    "менеджервременныхтаблиц" | "temptablesmanager" | "tempfilemanager"
                ) {
                    let manager = match &value {
                        Value::Undefined | Value::Null => None,
                        Value::Structure(_) => {
                            let kind = marker_kind(&value).unwrap_or("");
                            if !names_eq(kind, "МенеджерВременныхТаблиц") {
                                return Err(LangError::Runtime(
                                    "Запрос.МенеджерВременныхТаблиц: ожидался менеджер временных таблиц"
                                        .into(),
                                ));
                            }
                            let mid = streaming_id(&value)
                                .filter(|id| *id < self.temp_table_managers.len())
                                .ok_or_else(|| {
                                    LangError::Runtime(
                                        "менеджер временных таблиц не найден".into(),
                                    )
                                })?;
                            Some(mid)
                        }
                        other => {
                            return Err(LangError::Runtime(format!(
                                "Запрос.МенеджерВременныхТаблиц: ожидался менеджер временных таблиц (получено {})",
                                other
                            )))
                        }
                    };
                    let q = self.queries.get_mut(*id).ok_or_else(|| {
                        LangError::Runtime("объект Запрос не найден".into())
                    })?;
                    q.temp_manager = manager;
                    Ok(())
                } else {
                    Err(LangError::Runtime(format!(
                        "у объекта Запрос нет свойства {}",
                        name
                    )))
                }
            }
            Value::CatalogObject(id) => self.set_catalog_property(*id, name, value),
            Value::DocumentObject(id) => self.set_document_property(*id, name, value),
            Value::TabularRow(id) => self.set_row_property(*id, name, value),
            Value::ValueTableRow(id) => self.vt_row_set(*id, name, value),
            Value::Structure(s) => {
                let kind = s
                    .get(MARKER_KEY)
                    .and_then(|v| v.as_str())
                    .map(|k| norm(k))
                    .unwrap_or_default();
                match kind.as_str() {
                    "параметрысеанса" | "sessionparameters" => {
                        // 1C session parameters are normally read-only in
                        // application code; the clone allows writes so scripts
                        // and tests can model a session setup.
                        self.session_params.insert(norm(name), value);
                        Ok(())
                    }
                    "форма" | "form" => {
                        let prop = norm(name);
                        match prop.as_str() {
                            "заголовок" | "title" => {
                                self.form_title = value.to_1c_string();
                            }
                            "объект" | "object" => {
                                self.form_object = value;
                            }
                            "параметры" | "parameters" => {
                                self.form_parameters.clear();
                                self.form_parameter_cases.clear();
                                if let Value::Structure(vs) = &value {
                                    let vkind = marker_kind(&value).unwrap_or("");
                                    if !names_eq(vkind, "ПараметрыФормы") {
                                        for (k, v) in vs {
                                            if !k.starts_with('\u{1}') {
                                                self.set_form_parameter(k, v.clone());
                                            }
                                        }
                                    }
                                }
                            }
                            "имя" | "имяформы" | "name" | "formname" => {
                                self.form_name = value.to_1c_string();
                            }
                            "элементы" | "команды" | "реквизиты" | "elements"
                            | "commands" | "attributes" => {
                                // Read-only collections in 1C: ignore assignments
                                // instead of failing a whole form event.
                            }
                            _ => {
                                if self.form_attributes.contains_key(&prop)
                                    || self.form_attribute_cases.contains_key(&prop)
                                {
                                    let name = self
                                        .form_attributes
                                        .get(&prop)
                                        .map(|st| st.name.clone())
                                        .or_else(|| self.form_attribute_cases.get(&prop).cloned())
                                        .unwrap_or_else(|| name.to_string());
                                    self.set_form_attribute(&name, value);
                                } else {
                                    self.form_props.insert(prop, value);
                                }
                            }
                        }
                        Ok(())
                    }
                    "элементформы" | "formitem" | "командаформы" | "formcommand"
                    | "реквизитформы" | "formattribute" => {
                        let canonical = match kind.as_str() {
                            "командаформы" | "formcommand" => "КомандаФормы",
                            "реквизитформы" | "formattribute" => "РеквизитФормы",
                            _ => "ЭлементФормы",
                        };
                        let item = s
                            .get(NAME_KEY)
                            .and_then(|v| v.as_str())
                            .or_else(|| s.get("Имя").and_then(|v| v.as_str()))
                            .unwrap_or("")
                            .to_string();
                        self.form_item_set(canonical, &item, name, value)
                    }
                    "параметрыформы" | "formparameters" => {
                        let key = norm(name);
                        self.form_parameter_cases
                            .entry(key.clone())
                            .or_insert_with(|| name.to_string());
                        self.form_parameters.insert(key, value);
                        Ok(())
                    }
                    "страницаформы" | "formpage" => {
                        let idx = s
                            .get(INDEX_KEY)
                            .and_then(|v| v.as_number())
                            .map(|n| n.max(0.0) as usize)
                            .unwrap_or(0);
                        self.form_pages.insert(idx, value);
                        Ok(())
                    }
                    "элементсписказначений" => {
                        let target = Value::Structure(s.clone());
                        self.list_element_set(&target, name, value)
                    }
                    "строкадеревазначений" => {
                        let target = Value::Structure(s.clone());
                        self.tree_row_set_by_marker(&target, name, value)
                    }
                    "фиксированнаяструктура" | "fixedstructure" => Err(LangError::Runtime(
                        "ФиксированнаяСтруктура: изменение свойств невозможно".into(),
                    )),
                    "уникальныйидентификатор" => Err(LangError::Runtime(
                        "УникальныйИдентификатор: изменение свойств невозможно".into(),
                    )),
                    "документdom" | "domdocument" | "элементdom" | "domelement"
                    | "атрибутdom" | "domattribute" | "текстdom" | "domtext"
                    | "комментарийdom" | "domcomment" | "узелdom" | "domnode" => {
                        let target = Value::Structure(s.clone());
                        let _ = target;
                        self.dom_set_property(s, name, value)
                    }
                    "объектформы" | "formobject" => {
                        self.assign_object_property(name, value);
                        Ok(())
                    }
                    k if k.starts_with("обработкаобъект") || k.starts_with("отчетобъект") => {
                        self.assign_object_property(name, value);
                        Ok(())
                    }
                    _ => Err(LangError::Runtime(
                        "присваивание полю структуры возможно только через переменную".into(),
                    )),
                }
            }
            other => Err(LangError::Runtime(format!(
                "присваивание поля {} у значения типа {} не поддерживается",
                name, other
            ))),
        }
    }

    fn assign_index(&mut self, target: &Value, index: Value, value: Value) -> Result<(), LangError> {
        if let Value::Structure(s) = target {
            let kind = s
                .get(MARKER_KEY)
                .and_then(|v| v.as_str())
                .map(|k| norm(k))
                .unwrap_or_default();
            if matches!(kind.as_str(), "параметрысеанса" | "sessionparameters") {
                let key = index.to_1c_string();
                self.session_params.insert(norm(&key), value);
                return Ok(());
            }
            match kind.as_str() {
                "элементсписказначений" => {
                    let key = index.to_1c_string();
                    return self.list_element_set(target, &key, value);
                }
                "строкадеревазначений" => {
                    let key = index.to_1c_string();
                    return self.tree_row_set_by_marker(target, &key, value);
                }
                "фиксированнаяструктура" | "fixedstructure" => {
                    return Err(LangError::Runtime(
                        "ФиксированнаяСтруктура: изменение элементов невозможно".into(),
                    ))
                }
                "уникальныйидентификатор" => {
                    return Err(LangError::Runtime(
                        "УникальныйИдентификатор: изменение невозможно".into(),
                    ))
                }
                "параметрыформы" | "formparameters" => {
                    let key = index.to_1c_string();
                    self.set_form_parameter(&key, value);
                    return Ok(());
                }
                _ => {}
            }
        }
        match (target, index) {
            (Value::Structure(s), Value::Number(n)) => {
                let kind = s
                    .get(MARKER_KEY)
                    .and_then(|v| v.as_str())
                    .map(|k| norm(k))
                    .unwrap_or_default();
                if kind == "буфердвоичныхданных" {
                    let id = streaming_id(&Value::Structure(s.clone()))
                        .filter(|id| *id < self.binary_buffers.len())
                        .ok_or_else(|| {
                            LangError::Runtime("объект БуферДвоичныхДанных не найден".into())
                        })?;
                    let idx = n as isize;
                    let byte_val = value.as_number().ok_or_else(|| {
                        LangError::Runtime(
                            "БуферДвоичныхДанных: значение байта должно быть числом".into(),
                        )
                    })?;
                    let data = &mut self.binary_buffers[id].data;
                    if idx < 0 || idx as usize >= data.len() {
                        return Err(LangError::Runtime(format!(
                            "индекс {} вне границ буфера двоичных данных (размер {})",
                            idx,
                            data.len()
                        )));
                    }
                    data[idx as usize] = (byte_val.trunc() as i64 & 0xFF) as u8;
                    return Ok(());
                }
                Err(LangError::Runtime(
                    "присваивание вложенному индексу не поддерживается".into(),
                ))
            }
            (Value::TabularRow(id), Value::String(k)) => self.set_row_property(*id, &k, value),
            (Value::ValueTableRow(id), Value::String(k)) => self.vt_row_set(*id, &k, value),
            (Value::Structure(s), Value::String(_)) => {
                let kind = s
                    .get(MARKER_KEY)
                    .and_then(|v| v.as_str())
                    .map(|x| norm(x))
                    .unwrap_or_default();
                if kind == "фиксированнаяструктура" || kind == "fixedstructure" {
                    return Err(LangError::Runtime(
                        "ФиксированнаяСтруктура: изменение элементов невозможно".into(),
                    ));
                }
                Err(LangError::Runtime(
                    "присваивание вложенному индексу не поддерживается".into(),
                ))
            }
            _ => Err(LangError::Runtime(
                "присваивание вложенному индексу не поддерживается".into(),
            )),
        }
    }

    /// Mutating methods of collection-valued properties on objects and
    /// markers: `Объект.ДополнительныеСвойства.Вставить(...)`,
    /// `Набор.Записи.Добавить(...)`.
    fn try_mutating_field_method(
        &mut self,
        base: &Expr,
        member: &str,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, LangError> {
        let m = norm(name);
        if !matches!(
            m.as_str(),
            "добавить" | "add" | "вставить" | "insert" | "удалить" | "delete" | "очистить" | "clear"
        ) {
            return Ok(None);
        }
        let Expr::Var(var) = base else {
            return Ok(None);
        };
        let mem = norm(member);
        let current = match self.get_var(var) {
            Some(v) => v,
            None => return Ok(None),
        };
        match current {
            Value::CatalogObject(id) => {
                if !matches!(mem.as_str(), "дополнительныесвойства" | "additionalproperties") {
                    return Ok(None);
                }
                let obj = self
                    .catalog_objects
                    .get_mut(id)
                    .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?;
                match m.as_str() {
                    "вставить" | "insert" => {
                        let key = args.first().cloned().unwrap_or(Value::Undefined).to_1c_string();
                        let val = args.get(1).cloned().unwrap_or(Value::Undefined);
                        obj.extra.insert(key, val);
                    }
                    "удалить" | "delete" => {
                        let key = args.first().cloned().unwrap_or(Value::Undefined).to_1c_string();
                        obj.extra.remove(&key);
                    }
                    "очистить" | "clear" => obj.extra.clear(),
                    _ => return Ok(None),
                }
                Ok(Some(Value::Undefined))
            }
            Value::DocumentObject(id) => {
                if !matches!(mem.as_str(), "дополнительныесвойства" | "additionalproperties") {
                    return Ok(None);
                }
                let doc = self
                    .document_objects
                    .get_mut(id)
                    .ok_or_else(|| LangError::Runtime("документ не найден".into()))?;
                match m.as_str() {
                    "вставить" | "insert" => {
                        let key = args.first().cloned().unwrap_or(Value::Undefined).to_1c_string();
                        let val = args.get(1).cloned().unwrap_or(Value::Undefined);
                        doc.extra.insert(key, val);
                    }
                    "удалить" | "delete" => {
                        let key = args.first().cloned().unwrap_or(Value::Undefined).to_1c_string();
                        doc.extra.remove(&key);
                    }
                    "очистить" | "clear" => doc.extra.clear(),
                    _ => return Ok(None),
                }
                Ok(Some(Value::Undefined))
            }
            Value::Structure(current_s) => {
                let kind = current_s
                    .get(MARKER_KEY)
                    .and_then(|v| v.as_str())
                    .map(|k| k.to_string())
                    .unwrap_or_default();
                let Some(Value::Structure(s)) = self.var_mut(var) else {
                    return Ok(None);
                };
                if names_eq(&kind, "НаборЗаписей") && (mem == "записи" || mem == "records") {
                    match m.as_str() {
                        "добавить" | "add" => {
                            let val = args.first().cloned().unwrap_or(Value::Undefined);
                            match s
                                .entry(ITEMS_KEY.to_string())
                                .or_insert_with(|| Value::Array(Vec::new()))
                            {
                                Value::Array(items) => items.push(val),
                                other => *other = Value::Array(vec![val]),
                            }
                            Ok(Some(Value::Undefined))
                        }
                        "очистить" | "clear" => {
                            s.insert(ITEMS_KEY.to_string(), Value::Array(Vec::new()));
                            Ok(Some(Value::Undefined))
                        }
                        "удалить" | "delete" => {
                            let idx = args.first().and_then(|v| v.as_number()).unwrap_or(-1.0) as isize;
                            if let Some(Value::Array(items)) = s.get_mut(ITEMS_KEY) {
                                if idx >= 0 && (idx as usize) < items.len() {
                                    items.remove(idx as usize);
                                }
                            }
                            Ok(Some(Value::Undefined))
                        }
                        _ => Ok(None),
                    }
                } else {
                    // Plain structure variable field holding a structure:
                    // mutate the nested structure entry in place.
                    let key = s
                        .keys()
                        .find(|k| names_eq(k, member))
                        .cloned()
                        .unwrap_or_else(|| member.to_string());
                    let Some(Value::Structure(nested)) = s.get_mut(&key) else {
                        return Ok(None);
                    };
                    if !nested.contains_key(MARKER_KEY) {
                        match m.as_str() {
                            "вставить" | "insert" => {
                                let key = args.first().cloned().unwrap_or(Value::Undefined).to_1c_string();
                                let val = args.get(1).cloned().unwrap_or(Value::Undefined);
                                nested.insert(key, val);
                                return Ok(Some(Value::Undefined));
                            }
                            "удалить" | "delete" => {
                                let key = args.first().cloned().unwrap_or(Value::Undefined).to_1c_string();
                                nested.remove(&key);
                                return Ok(Some(Value::Undefined));
                            }
                            "очистить" | "clear" => {
                                nested.clear();
                                return Ok(Some(Value::Undefined));
                            }
                            _ => {}
                        }
                    }
                    Ok(None)
                }
            }
            _ => Ok(None),
        }
    }

    /// Mutating methods of arrays/structures called on a variable.
    fn try_mutating_method(
        &mut self,
        var: &str,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, LangError> {
        let m = norm(name);
        let is_mut = matches!(
            m.as_str(),
            "добавить"
                | "add"
                | "очистить"
                | "clear"
                | "вставить"
                | "insert"
                | "удалить"
                | "delete"
                | "установить"
                | "set"
                | "заполнить"
                | "fill"
                | "установитьсвойство"
                | "setproperty"
                | "открытьфайл"
                | "openfile"
                | "открытьстроку"
                | "openstring"
                | "вывести"
                | "append"
                | "показать"
                | "show"
                | "записать"
                | "write"
        );
        if !is_mut {
            return Ok(None);
        }
        let slot = match self.var_mut(var) {
            Some(s) => s,
            None => return Ok(None),
        };
        match slot {
            Value::Array(a) => match m.as_str() {
                "добавить" | "add" => {
                    a.push(args.first().cloned().unwrap_or(Value::Undefined));
                    Ok(Some(Value::Undefined))
                }
                "очистить" | "clear" => {
                    a.clear();
                    Ok(Some(Value::Undefined))
                }
                "вставить" | "insert" => {
                    let idx = args.first().and_then(|v| v.as_number()).unwrap_or(0.0) as isize;
                    let v = args.get(1).cloned().unwrap_or(Value::Undefined);
                    if idx < 0 || idx as usize > a.len() {
                        return Err(LangError::Runtime(
                            "индекс вставки вне диапазона массива".into(),
                        ));
                    }
                    a.insert(idx as usize, v);
                    Ok(Some(Value::Undefined))
                }
                "удалить" | "delete" => {
                    let idx = args.first().and_then(|v| v.as_number()).unwrap_or(0.0) as isize;
                    if idx < 0 || idx as usize >= a.len() {
                        return Err(LangError::Runtime(
                            "индекс удаления вне диапазона массива".into(),
                        ));
                    }
                    a.remove(idx as usize);
                    Ok(Some(Value::Undefined))
                }
                "установить" | "set" => {
                    let idx = args.first().and_then(|v| v.as_number()).unwrap_or(-1.0) as isize;
                    if idx < 0 || idx as usize >= a.len() {
                        return Err(LangError::Runtime(format!(
                            "индекс {} вне границ массива (размер {})",
                            idx,
                            a.len()
                        )));
                    }
                    let v = args.get(1).cloned().unwrap_or(Value::Undefined);
                    a[idx as usize] = v;
                    Ok(Some(Value::Undefined))
                }
                "заполнить" | "fill" => {
                    let v = args.first().cloned().unwrap_or(Value::Undefined);
                    for item in a.iter_mut() {
                        *item = v.clone();
                    }
                    Ok(Some(Value::Undefined))
                }
                _ => unreachable!(),
            },
            Value::Structure(s) => {
                let is_value_list = s
                    .get(MARKER_KEY)
                    .and_then(|v| v.as_str())
                    .map(|k| names_eq(k, "СписокЗначений"))
                    .unwrap_or(false);
                if is_value_list {
                    // `СписокЗначений` keeps its state in `value_lists`;
                    // method dispatch happens in `call_method`.
                    return Ok(None);
                }
                if s.contains_key(MARKER_KEY) {
                    let kind = s
                        .get(MARKER_KEY)
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if names_eq(&kind, "ФорматированнаяСтрока") {
                        let mut parts = match s.get("Части") {
                            Some(Value::Array(items)) => items.clone(),
                            _ => Vec::new(),
                        };
                        match m.as_str() {
                            "добавить" | "add" => {
                                parts.push(Value::Structure(make_formatted_part(&args)));
                                s.insert("Части".to_string(), Value::Array(parts));
                                recompute_formatted_string(s);
                                return Ok(Some(Value::Undefined));
                            }
                            "вставить" | "insert" => {
                                let idx = args
                                    .first()
                                    .and_then(|v| v.as_number())
                                    .unwrap_or(0.0) as isize;
                                if idx < 0 || idx as usize > parts.len() {
                                    return Err(LangError::Runtime(
                                        "индекс вставки вне диапазона форматированной строки"
                                            .into(),
                                    ));
                                }
                                let part = make_formatted_part(
                                    if args.len() > 1 { &args[1..] } else { &[] },
                                );
                                parts.insert(idx as usize, Value::Structure(part));
                                s.insert("Части".to_string(), Value::Array(parts));
                                recompute_formatted_string(s);
                                return Ok(Some(Value::Undefined));
                            }
                            "удалить" | "delete" => {
                                let idx = args
                                    .first()
                                    .and_then(|v| v.as_number())
                                    .unwrap_or(-1.0) as isize;
                                if idx < 0 || idx as usize >= parts.len() {
                                    return Err(LangError::Runtime(
                                        "индекс удаления вне диапазона форматированной строки"
                                            .into(),
                                    ));
                                }
                                parts.remove(idx as usize);
                                s.insert("Части".to_string(), Value::Array(parts));
                                recompute_formatted_string(s);
                                return Ok(Some(Value::Undefined));
                            }
                            "очистить" | "clear" => {
                                s.insert("Части".to_string(), Value::Array(Vec::new()));
                                recompute_formatted_string(s);
                                return Ok(Some(Value::Undefined));
                            }
                            _ => {}
                        }
                    }
                    if names_eq(&kind, "ТабличныйДокумент")
                        || names_eq(&kind, "SpreadsheetDocument")
                    {
                        match m.as_str() {
                            "вывести" | "append" => {
                                let area = args.first().cloned().unwrap_or(Value::Undefined);
                                match s
                                    .entry("Области".to_string())
                                    .or_insert_with(|| Value::Array(Vec::new()))
                                {
                                    Value::Array(items) => items.push(area),
                                    other => *other = Value::Array(vec![area]),
                                }
                                return Ok(Some(Value::Undefined));
                            }
                            "очистить" | "clear" => {
                                s.insert("Области".to_string(), Value::Array(Vec::new()));
                                return Ok(Some(Value::Undefined));
                            }
                            "показать" | "show" => {
                                let text = Self::spreadsheet_text(s);
                                self.output.push(text);
                                return Ok(Some(Value::Undefined));
                            }
                            "записать" | "write" => {
                                let text = Self::spreadsheet_text(s);
                                let Some(path) = args.first().and_then(Self::file_path_text)
                                else {
                                    return Err(LangError::Runtime(
                                        "ТабличныйДокумент.Записать: не указан путь".into(),
                                    ));
                                };
                                let lower = path.to_lowercase();
                                let result = if lower.ends_with(".html")
                                    || lower.ends_with(".htm")
                                {
                                    let html = format!(
                                        "<!DOCTYPE html>\n<html lang=\"ru\"><head><meta charset=\"utf-8\"></head><body><pre>{}</pre></body></html>\n",
                                        crate::report::escape_html(&text)
                                    );
                                    std::fs::write(&path, html)
                                } else {
                                    std::fs::write(&path, text)
                                };
                                match result {
                                    Ok(()) => return Ok(Some(Value::Undefined)),
                                    Err(e) => {
                                        return Err(LangError::Runtime(format!(
                                            "ТабличныйДокумент.Записать: {}: {}",
                                            path, e
                                        )))
                                    }
                                }
                            }
                            "получитьтекст" | "gettext" => {
                                let text = Self::spreadsheet_text(s);
                                return Ok(Some(Value::String(text)));
                            }
                            _ => {}
                        }
                    }
                    if names_eq(&kind, "ОбъектXDTO") {
                        match m.as_str() {
                            "установитьсвойство" | "setproperty" => {
                                let prop = args
                                    .first()
                                    .cloned()
                                    .unwrap_or(Value::Undefined)
                                    .to_1c_string();
                                let val = args.get(1).cloned().unwrap_or(Value::Undefined);
                                if !prop.is_empty() {
                                    if let Some(Value::Structure(inner)) = s.get_mut(XDTO_VALUE_KEY) {
                                        if !inner.contains_key(MARKER_KEY) {
                                            inner.insert(prop, val);
                                            return Ok(Some(Value::Undefined));
                                        }
                                    }
                                    s.insert(prop, val);
                                }
                                return Ok(Some(Value::Undefined));
                            }
                            _ => {}
                        }
                    } else if names_eq(&kind, "ЧтениеXML") || names_eq(&kind, "ЧтениеJSON") {
                        // Streaming JSON/XML readers keep their state in the
                        // interpreter maps and are handled in `call_method`.
                        return Ok(None);
                    }
                    // Platform markers have their own method dispatch in
                    // `call_method`; do not treat them as plain structures.
                    return Ok(None);
                }
                match m.as_str() {
                    "вставить" | "insert" => {
                        let key = args.first().cloned().unwrap_or(Value::Undefined).to_1c_string();
                        let v = args.get(1).cloned().unwrap_or(Value::Undefined);
                        let existing = s.keys().find(|k| names_eq(k, &key)).cloned();
                        s.insert(existing.unwrap_or(key), v);
                        Ok(Some(Value::Undefined))
                    }
                    "удалить" | "delete" => {
                        let key = args.first().cloned().unwrap_or(Value::Undefined).to_1c_string();
                        let existing = s.keys().find(|k| names_eq(k, &key)).cloned();
                        if let Some(k) = existing {
                            s.remove(&k);
                        }
                        Ok(Some(Value::Undefined))
                    }
                    "очистить" | "clear" => {
                        s.clear();
                        Ok(Some(Value::Undefined))
                    }
                    _ => Ok(None),
                }
            },
            Value::Map(map) => match m.as_str() {
                "вставить" | "insert" => {
                    let key = args.first().cloned().unwrap_or(Value::Undefined);
                    if !is_map_key(&key) {
                        return Err(LangError::Runtime(format!(
                            "ключ Соответствия должен быть строкой или числом, получено {}",
                            key
                        )));
                    }
                    let v = args.get(1).cloned().unwrap_or(Value::Undefined);
                    map_insert(map, key, v);
                    Ok(Some(Value::Undefined))
                }
                "удалить" | "delete" => {
                    let key = args.first().cloned().unwrap_or(Value::Undefined);
                    if let Some(pos) = map.iter().position(|(k, _)| *k == key) {
                        map.remove(pos);
                    }
                    Ok(Some(Value::Undefined))
                }
                "очистить" | "clear" => {
                    map.clear();
                    Ok(Some(Value::Undefined))
                }
                _ => Ok(None),
            },
            _ => Ok(None),
        }
    }

    // ---- СписокЗначений ----------------------------------------------------

    fn value_list_marker(&self, id: usize) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("СписокЗначений".into()));
        s.insert(ID_KEY.to_string(), Value::Number(id as f64));
        Value::Structure(s)
    }

    fn list_id_of(&self, v: &Value) -> Result<usize, LangError> {
        let Value::Structure(s) = v else {
            return Err(LangError::Runtime("объект СписокЗначений не найден".into()));
        };
        let kind = s.get(MARKER_KEY).and_then(|x| x.as_str()).unwrap_or("");
        if !names_eq(kind, "СписокЗначений") {
            return Err(LangError::Runtime("объект СписокЗначений не найден".into()));
        }
        let id = s
            .get(ID_KEY)
            .and_then(|x| x.as_number())
            .map(|n| n as usize)
            .filter(|id| *id < self.value_lists.len())
            .ok_or_else(|| LangError::Runtime("объект СписокЗначений не найден".into()))?;
        Ok(id)
    }

    fn list_element_handle(&self, list_id: usize, el: &ValueListElement) -> Value {
        let display = el
            .presentation
            .clone()
            .unwrap_or_else(|| value_text_plain(&el.value));
        self.list_element_handle_parts(list_id, el.id, &display)
    }

    fn list_element_handle_parts(&self, list_id: usize, elem_id: usize, display: &str) -> Value {
        let mut s = BTreeMap::new();
        s.insert(
            MARKER_KEY.to_string(),
            Value::String("ЭлементСпискаЗначений".into()),
        );
        s.insert(ID_KEY.to_string(), Value::Number(list_id as f64));
        s.insert(ELEM_KEY.to_string(), Value::Number(elem_id as f64));
        s.insert(DISPLAY_KEY.to_string(), Value::String(display.to_string()));
        Value::Structure(s)
    }

    fn list_element_ids(&self, marker: &Value) -> Result<(usize, usize), LangError> {
        let Value::Structure(s) = marker else {
            return Err(LangError::Runtime(
                "элемент списка значений не найден".into(),
            ));
        };
        let kind = s.get(MARKER_KEY).and_then(|x| x.as_str()).unwrap_or("");
        if !names_eq(kind, "ЭлементСпискаЗначений") {
            return Err(LangError::Runtime(
                "элемент списка значений не найден".into(),
            ));
        }
        let list_id = s
            .get(ID_KEY)
            .and_then(|x| x.as_number())
            .map(|n| n as usize)
            .ok_or_else(|| LangError::Runtime("элемент списка значений не найден".into()))?;
        let elem_id = s
            .get(ELEM_KEY)
            .and_then(|x| x.as_number())
            .map(|n| n as usize)
            .ok_or_else(|| LangError::Runtime("элемент списка значений не найден".into()))?;
        Ok((list_id, elem_id))
    }

    fn list_element_index(&self, list_id: usize, elem_id: usize) -> Result<usize, LangError> {
        let list = self
            .value_lists
            .get(list_id)
            .ok_or_else(|| LangError::Runtime("объект СписокЗначений не найден".into()))?;
        list.items
            .iter()
            .position(|el| el.id == elem_id)
            .ok_or_else(|| LangError::Runtime("элемент списка значений не найден".into()))
    }

    fn list_element_property(&self, marker: &Value, name: &str) -> Result<Value, LangError> {
        let (list_id, elem_id) = self.list_element_ids(marker)?;
        let list = self
            .value_lists
            .get(list_id)
            .ok_or_else(|| LangError::Runtime("объект СписокЗначений не найден".into()))?;
        let el = list
            .items
            .iter()
            .find(|el| el.id == elem_id)
            .ok_or_else(|| LangError::Runtime("элемент списка значений не найден".into()))?;
        match norm(name).as_str() {
            "значение" | "value" => Ok(el.value.clone()),
            "представление" | "presentation" => Ok(Value::String(
                el.presentation
                    .clone()
                    .unwrap_or_else(|| value_text_plain(&el.value)),
            )),
            "пометкаудаления" | "marked" | "пометка" | "mark" => Ok(Value::Bool(el.marked)),
            "картинка" | "picture" => Ok(el.picture.clone()),
            "идентификатор" | "identifier" | "id" => Ok(Value::String(el.identifier.clone())),
            "индекс" | "index" => {
                let pos = list.items.iter().position(|x| x.id == elem_id).unwrap_or(0);
                Ok(Value::Number(pos as f64))
            }
            _ => Err(LangError::Runtime(format!(
                "у элемента списка значений нет свойства {}",
                name
            ))),
        }
    }

    fn list_element_set(
        &mut self,
        marker: &Value,
        name: &str,
        value: Value,
    ) -> Result<(), LangError> {
        let (list_id, elem_id) = self.list_element_ids(marker)?;
        let list = self
            .value_lists
            .get_mut(list_id)
            .ok_or_else(|| LangError::Runtime("объект СписокЗначений не найден".into()))?;
        let el = list
            .items
            .iter_mut()
            .find(|el| el.id == elem_id)
            .ok_or_else(|| LangError::Runtime("элемент списка значений не найден".into()))?;
        match norm(name).as_str() {
            "значение" | "value" => el.value = value,
            "представление" | "presentation" => {
                if matches!(value, Value::Undefined | Value::Null) {
                    el.presentation = None;
                } else {
                    el.presentation = Some(value.to_1c_string());
                }
            }
            "пометкаудаления" | "marked" | "пометка" | "mark" => {
                el.marked = value.truthy()
            }
            "картинка" | "picture" => el.picture = value,
            "идентификатор" | "identifier" | "id" => {
                el.identifier = value.to_1c_string()
            }
            _ => {
                return Err(LangError::Runtime(format!(
                    "у элемента списка значений нет свойства {}",
                    name
                )))
            }
        }
        Ok(())
    }

    fn list_push_element(
        &mut self,
        list_id: usize,
        index: Option<usize>,
        value: Value,
        presentation: Option<String>,
        marked: bool,
        picture: Value,
    ) -> Result<Value, LangError> {
        self.temp_counter += 1;
        let identifier = new_uuid_like(self.temp_counter);
        let display = presentation
            .clone()
            .unwrap_or_else(|| value_text_plain(&value));
        let elem_id = {
            let list = self
                .value_lists
                .get_mut(list_id)
                .ok_or_else(|| LangError::Runtime("объект СписокЗначений не найден".into()))?;
            let id = list.next_id;
            list.next_id += 1;
            let el = ValueListElement {
                id,
                value,
                presentation,
                marked,
                picture,
                identifier,
            };
            match index {
                Some(idx) => list.items.insert(idx, el),
                None => list.items.push(el),
            }
            id
        };
        Ok(self.list_element_handle_parts(list_id, elem_id, &display))
    }

    fn list_push_from_args(
        &mut self,
        list_id: usize,
        index: Option<usize>,
        value: Value,
        args: &[Value],
        offset: usize,
    ) -> Result<Value, LangError> {
        let presentation = match args.get(offset) {
            None | Some(Value::Undefined) | Some(Value::Null) => None,
            Some(v) => Some(v.to_1c_string()),
        };
        let marked = args.get(offset + 1).map(|v| v.truthy()).unwrap_or(false);
        let picture = args.get(offset + 2).cloned().unwrap_or(Value::Undefined);
        self.list_push_element(list_id, index, value, presentation, marked, picture)
    }

    fn list_value_matches(v: &Value, needle: &Value) -> bool {
        *v == *needle || value_text_plain(v) == value_text_plain(needle)
    }

    fn list_element_index_for_value(&self, list_id: usize, needle: &Value) -> Option<usize> {
        let list = self.value_lists.get(list_id)?;
        list.items
            .iter()
            .position(|el| Self::list_value_matches(&el.value, needle))
    }

    fn call_list_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        let list_id = self.list_id_of(target)?;
        match m {
            "количество" | "count" => {
                let len = self
                    .value_lists
                    .get(list_id)
                    .map(|l| l.items.len())
                    .unwrap_or(0);
                Ok(Value::Number(len as f64))
            }
            "получить" | "get" => {
                let idx = arg(0).as_number().unwrap_or(-1.0) as isize;
                if idx < 0 {
                    return Ok(Value::Undefined);
                }
                let list = self
                    .value_lists
                    .get(list_id)
                    .ok_or_else(|| LangError::Runtime("объект СписокЗначений не найден".into()))?;
                match list.items.get(idx as usize) {
                    Some(el) => Ok(self.list_element_handle(list_id, el)),
                    None => Ok(Value::Undefined),
                }
            }
            "добавить" | "add" => {
                let value = arg(0);
                self.list_push_from_args(list_id, None, value, args, 1)
            }
            "вставить" | "insert" => {
                let idx = arg(0).as_number().ok_or_else(|| {
                    LangError::Runtime("СписокЗначений.Вставить: индекс должен быть числом".into())
                })? as isize;
                let len = self
                    .value_lists
                    .get(list_id)
                    .map(|l| l.items.len())
                    .unwrap_or(0) as isize;
                if idx < 0 || idx > len {
                    return Err(LangError::Runtime(format!(
                        "СписокЗначений.Вставить: индекс {} вне диапазона (размер {})",
                        idx, len
                    )));
                }
                let value = arg(1);
                self.list_push_from_args(list_id, Some(idx as usize), value, args, 2)
            }
            "удалить" | "delete" => {
                let victim = arg(0);
                let pos = if let Some(n) = victim.as_number() {
                    let idx = n as isize;
                    let len = self
                        .value_lists
                        .get(list_id)
                        .map(|l| l.items.len())
                        .unwrap_or(0) as isize;
                    if idx < 0 || idx >= len {
                        return Err(LangError::Runtime(format!(
                            "СписокЗначений.Удалить: индекс {} вне диапазона (размер {})",
                            idx, len
                        )));
                    }
                    idx as usize
                } else if marker_kind(&victim)
                    .map(|k| names_eq(k, "ЭлементСпискаЗначений"))
                    .unwrap_or(false)
                {
                    let (lid, eid) = self.list_element_ids(&victim)?;
                    if lid != list_id {
                        return Err(LangError::Runtime(
                            "СписокЗначений.Удалить: элемент принадлежит другому списку".into(),
                        ));
                    }
                    self.list_element_index(lid, eid)?
                } else {
                    return Err(LangError::Runtime(
                        "СписокЗначений.Удалить: ожидался индекс или элемент списка".into(),
                    ));
                };
                if let Some(list) = self.value_lists.get_mut(list_id) {
                    list.items.remove(pos);
                }
                Ok(Value::Undefined)
            }
            "очистить" | "clear" => {
                if let Some(list) = self.value_lists.get_mut(list_id) {
                    list.items.clear();
                }
                Ok(Value::Undefined)
            }
            "индекс" | "index" => {
                let needle = arg(0);
                let pos = self
                    .list_element_index_for_value(list_id, &needle)
                    .map(|i| i as f64)
                    .unwrap_or(-1.0);
                Ok(Value::Number(pos))
            }
            "найтипозначению" | "findbyvalue" | "найти" | "find" => {
                let needle = arg(0);
                match self.list_element_index_for_value(list_id, &needle) {
                    Some(pos) => {
                        let list = self.value_lists.get(list_id).unwrap();
                        let el = &list.items[pos];
                        Ok(self.list_element_handle(list_id, el))
                    }
                    None => Ok(Value::Undefined),
                }
            }
            "найтипоидентификатору" | "findbyid" => {
                let wanted = arg(0).to_1c_string();
                let found = self
                    .value_lists
                    .get(list_id)
                    .and_then(|l| l.items.iter().find(|el| el.identifier == wanted))
                    .cloned();
                match found {
                    Some(el) => Ok(self.list_element_handle(list_id, &el)),
                    None => Ok(Value::Undefined),
                }
            }
            "пустой" | "isempty" | "пустая" => {
                let empty = self
                    .value_lists
                    .get(list_id)
                    .map(|l| l.items.is_empty())
                    .unwrap_or(true);
                Ok(Value::Bool(empty))
            }
            "выбрать" | "select" => {
                let items = self.marker_collection_items(
                    match target {
                        Value::Structure(s) => s,
                        _ => return Ok(Value::Array(Vec::new())),
                    },
                );
                Ok(Value::Array(items))
            }
            "скопировать" | "copy" => {
                let state = self
                    .value_lists
                    .get(list_id)
                    .cloned()
                    .ok_or_else(|| LangError::Runtime("объект СписокЗначений не найден".into()))?;
                let new_id = self.value_lists.len();
                self.value_lists.push(state);
                Ok(self.value_list_marker(new_id))
            }
            "выгрузить" | "unload" | "выгрузитьзначения" | "unloadvalues" => {
                let list = self
                    .value_lists
                    .get(list_id)
                    .ok_or_else(|| LangError::Runtime("объект СписокЗначений не найден".into()))?;
                Ok(Value::Array(
                    list.items.iter().map(|el| el.value.clone()).collect(),
                ))
            }
            "загрузить" | "load" | "загрузитьзначения" | "loadvalues" => {
                let items = match arg(0) {
                    Value::Array(items) => items,
                    other => {
                        return Err(LangError::Runtime(format!(
                            "СписокЗначений.Загрузить: ожидался массив, получено {}",
                            other
                        )))
                    }
                };
                if let Some(list) = self.value_lists.get_mut(list_id) {
                    list.items.clear();
                }
                for item in items {
                    let is_element = marker_kind(&item)
                        .map(|k| names_eq(k, "ЭлементСпискаЗначений"))
                        .unwrap_or(false);
                    if is_element {
                        let (src_list, src_elem) = self.list_element_ids(&item)?;
                        let src = self
                            .value_lists
                            .get(src_list)
                            .and_then(|l| l.items.iter().find(|el| el.id == src_elem))
                            .cloned();
                        if let Some(src) = src {
                            let presentation = src.presentation.clone();
                            let marked = src.marked;
                            let picture = src.picture.clone();
                            let value = src.value.clone();
                            self.list_push_element(
                                list_id,
                                None,
                                value,
                                presentation,
                                marked,
                                picture,
                            )?;
                        }
                    } else {
                        self.list_push_element(
                            list_id,
                            None,
                            item,
                            None,
                            false,
                            Value::Undefined,
                        )?;
                    }
                }
                Ok(Value::Undefined)
            }
            "сортироватьпозначению" | "sortbyvalue" => {
                let desc = args.first().map(sort_direction_desc).unwrap_or(false);
                if let Some(list) = self.value_lists.get_mut(list_id) {
                    list.items.sort_by(|a, b| {
                        let ord = compare_vt_values(&a.value, &b.value);
                        if desc {
                            ord.reverse()
                        } else {
                            ord
                        }
                    });
                }
                Ok(Value::Undefined)
            }
            "сортироватьпопредставлению" | "sortbypresentation" => {
                let desc = args.first().map(sort_direction_desc).unwrap_or(false);
                let key = |el: &ValueListElement| {
                    el.presentation
                        .clone()
                        .unwrap_or_else(|| value_text_plain(&el.value))
                };
                if let Some(list) = self.value_lists.get_mut(list_id) {
                    list.items.sort_by(|a, b| {
                        let ord = key(a).cmp(&key(b));
                        if desc {
                            ord.reverse()
                        } else {
                            ord
                        }
                    });
                }
                Ok(Value::Undefined)
            }
            "заполнитьпометки" | "fillmarks" => {
                let flag = arg(0).truthy();
                if let Some(list) = self.value_lists.get_mut(list_id) {
                    for el in &mut list.items {
                        el.marked = flag;
                    }
                }
                Ok(Value::Undefined)
            }
            "сортировать" | "sort" => {
                let desc = args.first().map(sort_direction_desc).unwrap_or(false);
                let key = |el: &ValueListElement| {
                    el.presentation
                        .clone()
                        .unwrap_or_else(|| value_text_plain(&el.value))
                };
                if let Some(list) = self.value_lists.get_mut(list_id) {
                    list.items.sort_by(|a, b| {
                        let ord = key(a).cmp(&key(b));
                        if desc {
                            ord.reverse()
                        } else {
                            ord
                        }
                    });
                }
                Ok(Value::Undefined)
            }
            "выбратьэлемент" | "selectitem" | "выбратьэлементы" | "selectitems" => {
                // Interactive list selection is not available headless.
                Ok(Value::Undefined)
            }
            _ => Err(LangError::Runtime(format!(
                "метод СписокЗначений.{} не поддерживается",
                m
            ))),
        }
    }

    // ---- ДеревоЗначений ----------------------------------------------------

    fn tree_marker(&self, id: usize) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("ДеревоЗначений".into()));
        s.insert(ID_KEY.to_string(), Value::Number(id as f64));
        Value::Structure(s)
    }

    fn tree_row_marker(&self, tree_id: usize, row_id: usize) -> Value {
        let mut s = BTreeMap::new();
        s.insert(
            MARKER_KEY.to_string(),
            Value::String("СтрокаДереваЗначений".into()),
        );
        s.insert(ID_KEY.to_string(), Value::Number(tree_id as f64));
        s.insert(ROW_KEY.to_string(), Value::Number(row_id as f64));
        Value::Structure(s)
    }

    fn tree_rows_marker(&self, tree_id: usize, parent: Option<usize>) -> Value {
        let mut s = BTreeMap::new();
        s.insert(
            MARKER_KEY.to_string(),
            Value::String("СтрокиДереваЗначений".into()),
        );
        s.insert(ID_KEY.to_string(), Value::Number(tree_id as f64));
        if let Some(p) = parent {
            s.insert(PARENT_KEY.to_string(), Value::Number(p as f64));
        }
        Value::Structure(s)
    }

    fn tree_columns_marker(&self, tree_id: usize) -> Value {
        let mut s = BTreeMap::new();
        s.insert(
            MARKER_KEY.to_string(),
            Value::String("КолонкиДереваЗначений".into()),
        );
        s.insert(ID_KEY.to_string(), Value::Number(tree_id as f64));
        Value::Structure(s)
    }

    fn tree_id_of(&self, v: &Value) -> Result<usize, LangError> {
        let Value::Structure(s) = v else {
            return Err(LangError::Runtime("дерево значений не найдено".into()));
        };
        let kind = s.get(MARKER_KEY).and_then(|x| x.as_str()).unwrap_or("");
        if !names_eq(kind, "ДеревоЗначений") {
            return Err(LangError::Runtime("дерево значений не найдено".into()));
        }
        let id = s
            .get(ID_KEY)
            .and_then(|x| x.as_number())
            .map(|n| n as usize)
            .filter(|id| *id < self.value_trees.len())
            .ok_or_else(|| LangError::Runtime("дерево значений не найдено".into()))?;
        Ok(id)
    }

    fn tree_state(&self, tree_id: usize) -> Result<&ValueTreeState, LangError> {
        self.value_trees
            .get(tree_id)
            .ok_or_else(|| LangError::Runtime("дерево значений не найдено".into()))
    }

    fn tree_state_mut(&mut self, tree_id: usize) -> Result<&mut ValueTreeState, LangError> {
        self.value_trees
            .get_mut(tree_id)
            .ok_or_else(|| LangError::Runtime("дерево значений не найдено".into()))
    }

    fn tree_column(&self, tree_id: usize, name: &str) -> Result<String, LangError> {
        let tree = self.tree_state(tree_id)?;
        tree.columns
            .iter()
            .find(|c| names_eq(c, name))
            .cloned()
            .ok_or_else(|| {
                LangError::Runtime(format!("колонка {} не найдена в дереве значений", name))
            })
    }

    fn tree_siblings(&self, tree_id: usize, parent: Option<usize>) -> Vec<usize> {
        let Some(tree) = self.value_trees.get(tree_id) else {
            return Vec::new();
        };
        let raw = match parent {
            Some(p) => tree
                .rows
                .get(p)
                .map(|r| r.children.clone())
                .unwrap_or_default(),
            None => tree.top.clone(),
        };
        raw.into_iter()
            .filter(|rid| tree.rows.get(*rid).map(|r| r.alive).unwrap_or(false))
            .collect()
    }

    fn tree_row_ids(&self, marker: &Value) -> Result<(usize, Vec<usize>), LangError> {
        let Some(Value::Structure(s)) = Some(marker) else {
            return Err(LangError::Runtime(
                "коллекция строк дерева значений не найдена".into(),
            ));
        };
        let kind = s.get(MARKER_KEY).and_then(|x| x.as_str()).unwrap_or("");
        if !names_eq(kind, "СтрокиДереваЗначений") {
            return Err(LangError::Runtime(
                "коллекция строк дерева значений не найдена".into(),
            ));
        }
        let tree_id = s
            .get(ID_KEY)
            .and_then(|x| x.as_number())
            .map(|n| n as usize)
            .filter(|id| *id < self.value_trees.len())
            .ok_or_else(|| LangError::Runtime("дерево значений не найдено".into()))?;
        let parent = s
            .get(PARENT_KEY)
            .and_then(|x| x.as_number())
            .map(|n| n as usize);
        let ids = self.tree_siblings(tree_id, parent);
        Ok((tree_id, ids))
    }

    fn tree_row_ids_by_marker(&self, marker: &Value) -> Result<(usize, usize), LangError> {
        let Value::Structure(s) = marker else {
            return Err(LangError::Runtime("строка дерева значений не найдена".into()));
        };
        let kind = s.get(MARKER_KEY).and_then(|x| x.as_str()).unwrap_or("");
        if !names_eq(kind, "СтрокаДереваЗначений") {
            return Err(LangError::Runtime("строка дерева значений не найдена".into()));
        }
        let tree_id = s
            .get(ID_KEY)
            .and_then(|x| x.as_number())
            .map(|n| n as usize)
            .filter(|id| *id < self.value_trees.len())
            .ok_or_else(|| LangError::Runtime("дерево значений не найдено".into()))?;
        let row_id = s
            .get(ROW_KEY)
            .and_then(|x| x.as_number())
            .map(|n| n as usize)
            .ok_or_else(|| LangError::Runtime("строка дерева значений не найдена".into()))?;
        let alive = self
            .value_trees
            .get(tree_id)
            .and_then(|t| t.rows.get(row_id))
            .map(|r| r.alive)
            .unwrap_or(false);
        if !alive {
            return Err(LangError::Runtime("строка дерева значений не найдена".into()));
        }
        Ok((tree_id, row_id))
    }

    fn tree_row_depth(&self, tree_id: usize, row_id: usize) -> usize {
        let mut depth = 1usize;
        let Some(tree) = self.value_trees.get(tree_id) else {
            return depth;
        };
        let mut current = tree.rows.get(row_id).and_then(|r| r.parent);
        while let Some(pid) = current {
            depth += 1;
            current = tree.rows.get(pid).and_then(|r| r.parent);
            if depth > 10_000 {
                break;
            }
        }
        depth
    }

    fn tree_row_index(&self, tree_id: usize, row_id: usize) -> usize {
        let Some(tree) = self.value_trees.get(tree_id) else {
            return 0;
        };
        let Some(row) = tree.rows.get(row_id) else {
            return 0;
        };
        let siblings = match row.parent {
            Some(p) => tree
                .rows
                .get(p)
                .map(|r| r.children.clone())
                .unwrap_or_default(),
            None => tree.top.clone(),
        };
        siblings.iter().position(|id| *id == row_id).unwrap_or(0)
    }

    fn tree_row_get_by_marker(&self, marker: &Value, name: &str) -> Result<Value, LangError> {
        let (tree_id, row_id) = self.tree_row_ids_by_marker(marker)?;
        let column = self.tree_column(tree_id, name)?;
        let tree = self.tree_state(tree_id)?;
        let row = tree
            .rows
            .get(row_id)
            .filter(|r| r.alive)
            .ok_or_else(|| LangError::Runtime("строка дерева значений не найдена".into()))?;
        Ok(row.values.get(&column).cloned().unwrap_or(Value::Undefined))
    }

    fn tree_row_set_by_marker(
        &mut self,
        marker: &Value,
        name: &str,
        value: Value,
    ) -> Result<(), LangError> {
        let (tree_id, row_id) = self.tree_row_ids_by_marker(marker)?;
        let column = self.tree_column(tree_id, name)?;
        let tree = self.tree_state_mut(tree_id)?;
        let row = tree
            .rows
            .get_mut(row_id)
            .filter(|r| r.alive)
            .ok_or_else(|| LangError::Runtime("строка дерева значений не найдена".into()))?;
        row.values.insert(column, value);
        Ok(())
    }

    fn tree_mark_dead(&mut self, tree_id: usize, row_id: usize) {
        let mut stack = vec![row_id];
        let mut guard = 0usize;
        while let Some(id) = stack.pop() {
            guard += 1;
            if guard > 1_000_000 {
                break;
            }
            if let Some(tree) = self.value_trees.get_mut(tree_id) {
                if let Some(row) = tree.rows.get_mut(id) {
                    row.alive = false;
                    let children = std::mem::take(&mut row.children);
                    stack.extend(children);
                }
            }
        }
    }

    fn tree_add_row(
        &mut self,
        tree_id: usize,
        parent: Option<usize>,
        index: Option<usize>,
    ) -> Result<Value, LangError> {
        if let Some(pid) = parent {
            let alive = self
                .tree_state(tree_id)?
                .rows
                .get(pid)
                .map(|r| r.alive)
                .unwrap_or(false);
            if !alive {
                return Err(LangError::Runtime(
                    "родительская строка дерева значений не найдена".into(),
                ));
            }
        }
        let row_id = {
            let tree = self.tree_state_mut(tree_id)?;
            let mut values = BTreeMap::new();
            for c in &tree.columns {
                values.insert(c.clone(), Value::Undefined);
            }
            let row_id = tree.rows.len();
            tree.rows.push(TreeRowState {
                parent,
                children: Vec::new(),
                values,
                alive: true,
            });
            match parent {
                Some(pid) => {
                    let children = &mut tree.rows[pid].children;
                    let pos = index.unwrap_or(children.len());
                    if pos > children.len() {
                        return Err(LangError::Runtime(format!(
                            "индекс вставки {} вне границ строк дерева значений (размер {})",
                            pos,
                            children.len()
                        )));
                    }
                    children.insert(pos, row_id);
                }
                None => {
                    let pos = index.unwrap_or(tree.top.len());
                    if pos > tree.top.len() {
                        return Err(LangError::Runtime(format!(
                            "индекс вставки {} вне границ строк дерева значений (размер {})",
                            pos,
                            tree.top.len()
                        )));
                    }
                    tree.top.insert(pos, row_id);
                }
            }
            row_id
        };
        Ok(self.tree_row_marker(tree_id, row_id))
    }

    fn tree_delete_row(
        &mut self,
        tree_id: usize,
        parent: Option<usize>,
        target: &Value,
    ) -> Result<(), LangError> {
        let siblings = self.tree_siblings(tree_id, parent);
        let row_id = if let Some(n) = target.as_number() {
            let idx = n as isize;
            if idx < 0 || idx as usize >= siblings.len() {
                return Err(LangError::Runtime(format!(
                    "индекс {} вне границ строк дерева значений (размер {})",
                    idx,
                    siblings.len()
                )));
            }
            siblings[idx as usize]
        } else if marker_kind(target)
            .map(|k| names_eq(k, "СтрокаДереваЗначений"))
            .unwrap_or(false)
        {
            let (tid, rid) = self.tree_row_ids_by_marker(target)?;
            if tid != tree_id {
                return Err(LangError::Runtime(
                    "строка дерева значений принадлежит другому дереву".into(),
                ));
            }
            if !siblings.contains(&rid) {
                return Err(LangError::Runtime(
                    "строка дерева значений не принадлежит коллекции".into(),
                ));
            }
            rid
        } else {
            return Err(LangError::Runtime(
                "СтрокиДереваЗначений.Удалить: ожидался индекс или строка дерева".into(),
            ));
        };
        {
            let tree = self.tree_state_mut(tree_id)?;
            match parent {
                Some(pid) => {
                    if let Some(prow) = tree.rows.get_mut(pid) {
                        prow.children.retain(|id| *id != row_id);
                    }
                }
                None => tree.top.retain(|id| *id != row_id),
            }
        }
        self.tree_mark_dead(tree_id, row_id);
        Ok(())
    }

    fn tree_clear_rows(
        &mut self,
        tree_id: usize,
        parent: Option<usize>,
    ) -> Result<(), LangError> {
        let ids = self.tree_siblings(tree_id, parent);
        {
            let tree = self.tree_state_mut(tree_id)?;
            match parent {
                Some(pid) => {
                    if let Some(prow) = tree.rows.get_mut(pid) {
                        prow.children.clear();
                    }
                }
                None => tree.top.clear(),
            }
        }
        for id in ids {
            self.tree_mark_dead(tree_id, id);
        }
        Ok(())
    }

    fn tree_filter_conditions(
        &self,
        tree_id: usize,
        filter: &Value,
    ) -> Result<Vec<(String, Value)>, LangError> {
        let raw: Vec<(String, Value)> = match filter {
            Value::Structure(s) => s
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            Value::Map(m) => {
                let mut out = Vec::new();
                for (k, v) in m {
                    let key = match k {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => crate::core::value::format_number(*n),
                        other => {
                            return Err(LangError::Runtime(format!(
                                "НайтиСтроки: имя колонки должно быть строкой, получено {}",
                                other
                            )))
                        }
                    };
                    out.push((key, v.clone()));
                }
                out
            }
            Value::Undefined | Value::Null => Vec::new(),
            other => {
                return Err(LangError::Runtime(format!(
                    "НайтиСтроки: отбор должен быть структурой, получено {}",
                    other
                )))
            }
        };
        let mut canonical = Vec::new();
        for (name, value) in raw {
            let col = self.tree_column(tree_id, &name)?;
            canonical.push((col, value));
        }
        Ok(canonical)
    }

    fn tree_find_rows(
        &self,
        tree_id: usize,
        parent: Option<usize>,
        filter: &Value,
    ) -> Result<Vec<Value>, LangError> {
        let conditions = self.tree_filter_conditions(tree_id, filter)?;
        let tree = self.tree_state(tree_id)?;
        let mut out = Vec::new();
        let roots = match parent {
            Some(pid) => tree
                .rows
                .get(pid)
                .map(|r| r.children.clone())
                .unwrap_or_default(),
            None => tree.top.clone(),
        };
        let mut stack: Vec<usize> = roots.into_iter().rev().collect();
        while let Some(rid) = stack.pop() {
            let Some(row) = tree.rows.get(rid) else {
                continue;
            };
            if !row.alive {
                continue;
            }
            let matches = conditions
                .iter()
                .all(|(col, value)| row.values.get(col) == Some(value));
            if matches {
                out.push(self.tree_row_marker(tree_id, rid));
            }
            for child in row.children.iter().rev() {
                stack.push(*child);
            }
        }
        Ok(out)
    }

    fn tree_sort_children(
        &mut self,
        tree_id: usize,
        parent: Option<usize>,
        specs: &[(String, bool)],
        recursive: bool,
    ) -> Result<(), LangError> {
        let mut ids = self.tree_siblings(tree_id, parent);
        {
            let tree = self.tree_state(tree_id)?;
            ids.sort_by(|a, b| {
                for (col, desc) in specs {
                    let av = tree
                        .rows
                        .get(*a)
                        .and_then(|r| r.values.get(col))
                        .cloned()
                        .unwrap_or(Value::Undefined);
                    let bv = tree
                        .rows
                        .get(*b)
                        .and_then(|r| r.values.get(col))
                        .cloned()
                        .unwrap_or(Value::Undefined);
                    let mut ord = compare_vt_values(&av, &bv);
                    if *desc {
                        ord = ord.reverse();
                    }
                    if ord != std::cmp::Ordering::Equal {
                        return ord;
                    }
                }
                std::cmp::Ordering::Equal
            });
        }
        {
            let tree = self.tree_state_mut(tree_id)?;
            match parent {
                Some(pid) => {
                    if let Some(row) = tree.rows.get_mut(pid) {
                        row.children = ids.clone();
                    }
                }
                None => tree.top = ids.clone(),
            }
        }
        if recursive {
            for id in ids {
                self.tree_sort_children(tree_id, Some(id), specs, true)?;
            }
        }
        Ok(())
    }

    fn call_tree_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let tree_id = self.tree_id_of(target)?;
        match m {
            "найтистроки" | "findrows" => {
                let filter = args.first().cloned().unwrap_or(Value::Undefined);
                let rows = self.tree_find_rows(tree_id, None, &filter)?;
                Ok(Value::Array(rows))
            }
            "скопировать" | "copy" => {
                let state = self.tree_state(tree_id)?.clone();
                let new_id = self.value_trees.len();
                self.value_trees.push(state);
                Ok(self.tree_marker(new_id))
            }
            "сортировать" | "sort" => {
                let spec = args.first().cloned().unwrap_or(Value::Undefined);
                let parsed = parse_sort_specs(&spec);
                if parsed.is_empty() {
                    return Err(LangError::Runtime(
                        "ДеревоЗначений.Сортировать: не указана колонка сортировки".into(),
                    ));
                }
                let mut resolved = Vec::new();
                for (name, desc) in parsed {
                    resolved.push((self.tree_column(tree_id, &name)?, desc));
                }
                self.tree_sort_children(tree_id, None, &resolved, true)?;
                Ok(Value::Undefined)
            }
            "выгрузитьколонку" | "unloadcolumn" => {
                let col_name = args
                    .first()
                    .cloned()
                    .unwrap_or(Value::Undefined)
                    .to_1c_string();
                let col = self.tree_column(tree_id, &col_name)?;
                let tree = self.tree_state(tree_id)?;
                let mut out = Vec::new();
                let mut stack: Vec<usize> = tree.top.iter().rev().cloned().collect();
                while let Some(rid) = stack.pop() {
                    let Some(row) = tree.rows.get(rid) else {
                        continue;
                    };
                    if !row.alive {
                        continue;
                    }
                    out.push(row.values.get(&col).cloned().unwrap_or(Value::Undefined));
                    for child in row.children.iter().rev() {
                        stack.push(*child);
                    }
                }
                Ok(Value::Array(out))
            }
            _ => Err(LangError::Runtime(format!(
                "метод ДеревоЗначений.{} не поддерживается",
                m
            ))),
        }
    }

    fn call_tree_rows_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        let (tree_id, ids) = self.tree_row_ids(target)?;
        let parent = match target {
            Value::Structure(s) => s
                .get(PARENT_KEY)
                .and_then(|v| v.as_number())
                .map(|n| n as usize),
            _ => None,
        };
        match m {
            "добавить" | "add" => self.tree_add_row(tree_id, parent, None),
            "вставить" | "insert" => {
                let idx = arg(0).as_number().ok_or_else(|| {
                    LangError::Runtime(
                        "СтрокиДереваЗначений.Вставить: индекс должен быть числом".into(),
                    )
                })? as isize;
                if idx < 0 || idx as usize > ids.len() {
                    return Err(LangError::Runtime(format!(
                        "индекс вставки {} вне границ строк дерева значений (размер {})",
                        idx,
                        ids.len()
                    )));
                }
                self.tree_add_row(tree_id, parent, Some(idx as usize))
            }
            "удалить" | "delete" => {
                let victim = arg(0);
                self.tree_delete_row(tree_id, parent, &victim)?;
                Ok(Value::Undefined)
            }
            "очистить" | "clear" => {
                self.tree_clear_rows(tree_id, parent)?;
                Ok(Value::Undefined)
            }
            "количество" | "count" => Ok(Value::Number(ids.len() as f64)),
            "получить" | "get" => {
                let idx = arg(0).as_number().unwrap_or(-1.0) as isize;
                if idx < 0 || idx as usize >= ids.len() {
                    return Err(LangError::Runtime(format!(
                        "индекс {} вне границ строк дерева значений (размер {})",
                        idx,
                        ids.len()
                    )));
                }
                Ok(self.tree_row_marker(tree_id, ids[idx as usize]))
            }
            "найтистроки" | "findrows" => {
                let filter = arg(0);
                let rows = self.tree_find_rows(tree_id, parent, &filter)?;
                Ok(Value::Array(rows))
            }
            "сортировать" | "sort" => {
                let spec = arg(0);
                let recursive = args.get(1).map(|v| v.truthy()).unwrap_or(false);
                let parsed = parse_sort_specs(&spec);
                if parsed.is_empty() {
                    return Err(LangError::Runtime(
                        "СтрокиДереваЗначений.Сортировать: не указана колонка сортировки"
                            .into(),
                    ));
                }
                let mut resolved = Vec::new();
                for (name, desc) in parsed {
                    resolved.push((self.tree_column(tree_id, &name)?, desc));
                }
                self.tree_sort_children(tree_id, parent, &resolved, recursive)?;
                Ok(Value::Undefined)
            }
            "индекс" | "index" => {
                let victim = arg(0);
                if marker_kind(&victim)
                    .map(|k| names_eq(k, "СтрокаДереваЗначений"))
                    .unwrap_or(false)
                {
                    let (tid, rid) = self.tree_row_ids_by_marker(&victim)?;
                    if tid == tree_id {
                        if let Some(pos) = ids.iter().position(|id| *id == rid) {
                            return Ok(Value::Number(pos as f64));
                        }
                    }
                }
                Ok(Value::Number(-1.0))
            }
            _ => Err(LangError::Runtime(format!(
                "метод СтрокиДереваЗначений.{} не поддерживается",
                m
            ))),
        }
    }

    fn call_tree_row_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let (tree_id, row_id) = self.tree_row_ids_by_marker(target)?;
        let _ = args;
        match m {
            "владелец" | "owner" => Ok(self.tree_marker(tree_id)),
            "индекс" | "index" => {
                Ok(Value::Number(self.tree_row_index(tree_id, row_id) as f64))
            }
            "уровень" | "level" => {
                Ok(Value::Number(self.tree_row_depth(tree_id, row_id) as f64))
            }
            "родитель" | "parent" => {
                let parent = self
                    .tree_state(tree_id)?
                    .rows
                    .get(row_id)
                    .and_then(|r| r.parent);
                Ok(match parent {
                    Some(pid) => self.tree_row_marker(tree_id, pid),
                    None => Value::Undefined,
                })
            }
            "строки" | "rows" => Ok(self.tree_rows_marker(tree_id, Some(row_id))),
            "скопировать" | "copy" => {
                let tree = self.tree_state(tree_id)?;
                let row = tree
                    .rows
                    .get(row_id)
                    .filter(|r| r.alive)
                    .ok_or_else(|| {
                        LangError::Runtime("строка дерева значений не найдена".into())
                    })?;
                let mut out = BTreeMap::new();
                for c in &tree.columns {
                    out.insert(
                        c.clone(),
                        row.values.get(c).cloned().unwrap_or(Value::Undefined),
                    );
                }
                Ok(Value::Structure(out))
            }
            _ => Err(LangError::Runtime(format!(
                "метод СтрокиДереваЗначений.{} не поддерживается",
                m
            ))),
        }
    }

    fn call_tree_columns_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        let Value::Structure(s) = target else {
            return Err(LangError::Runtime(
                "колонки дерева значений не найдены".into(),
            ));
        };
        let kind = s.get(MARKER_KEY).and_then(|x| x.as_str()).unwrap_or("");
        if !names_eq(kind, "КолонкиДереваЗначений") {
            return Err(LangError::Runtime(
                "колонки дерева значений не найдены".into(),
            ));
        }
        let tree_id = s
            .get(ID_KEY)
            .and_then(|x| x.as_number())
            .map(|n| n as usize)
            .filter(|id| *id < self.value_trees.len())
            .ok_or_else(|| LangError::Runtime("дерево значений не найдено".into()))?;
        match m {
            "добавить" | "add" => {
                let name = arg(0).to_1c_string();
                if name.trim().is_empty() {
                    return Err(LangError::Runtime(
                        "КолонкиДереваЗначений.Добавить: не указано имя колонки".into(),
                    ));
                }
                let tree = self.tree_state_mut(tree_id)?;
                if tree.columns.iter().any(|c| names_eq(c, &name)) {
                    return Err(LangError::Runtime(format!(
                        "колонка {} уже существует в дереве значений",
                        name
                    )));
                }
                tree.columns.push(name.clone());
                for row in &mut tree.rows {
                    row.values.insert(name.clone(), Value::Undefined);
                }
                Ok(Value::Undefined)
            }
            "количество" | "count" => Ok(Value::Number(
                self.tree_state(tree_id)?.columns.len() as f64,
            )),
            "найти" | "find" => {
                let name = arg(0).to_1c_string();
                let tree = self.tree_state(tree_id)?;
                Ok(tree
                    .columns
                    .iter()
                    .find(|c| names_eq(c, &name))
                    .map(|c| Value::String(c.clone()))
                    .unwrap_or(Value::Undefined))
            }
            "удалить" | "delete" => {
                let tree = self.tree_state_mut(tree_id)?;
                let victim = arg(0);
                let column = if let Some(n) = victim.as_number() {
                    tree.columns
                        .get(n as usize)
                        .cloned()
                        .ok_or_else(|| {
                            LangError::Runtime(
                                "КолонкиДереваЗначений.Удалить: индекс вне границ".into(),
                            )
                        })?
                } else {
                    let name = victim.to_1c_string();
                    tree.columns
                        .iter()
                        .find(|c| names_eq(c, &name))
                        .cloned()
                        .ok_or_else(|| {
                            LangError::Runtime(format!(
                                "колонка {} не найдена в дереве значений",
                                name
                            ))
                        })?
                };
                tree.columns.retain(|c| *c != column);
                for row in &mut tree.rows {
                    row.values.remove(&column);
                }
                Ok(Value::Undefined)
            }
            "получить" | "get" => {
                let idx = arg(0).as_number().unwrap_or(-1.0) as isize;
                let tree = self.tree_state(tree_id)?;
                if idx >= 0 && (idx as usize) < tree.columns.len() {
                    Ok(Value::String(tree.columns[idx as usize].clone()))
                } else {
                    Ok(Value::Undefined)
                }
            }
            "индекс" | "index" => {
                let name = arg(0).to_1c_string();
                let tree = self.tree_state(tree_id)?;
                let pos = tree
                    .columns
                    .iter()
                    .position(|c| names_eq(c, &name))
                    .map(|i| i as f64)
                    .unwrap_or(-1.0);
                Ok(Value::Number(pos))
            }
            "очистить" | "clear" => {
                let tree = self.tree_state_mut(tree_id)?;
                tree.columns.clear();
                for row in &mut tree.rows {
                    row.values.clear();
                }
                Ok(Value::Undefined)
            }
            _ => Err(LangError::Runtime(format!(
                "метод КолонкиДереваЗначений.{} не поддерживается",
                m
            ))),
        }
    }

    // ---- МенеджерВременныхТаблиц ------------------------------------------

    fn temp_manager_marker(&self, id: usize) -> Value {
        let mut s = BTreeMap::new();
        s.insert(
            MARKER_KEY.to_string(),
            Value::String("МенеджерВременныхТаблиц".into()),
        );
        s.insert(ID_KEY.to_string(), Value::Number(id as f64));
        Value::Structure(s)
    }

    fn exec_query_object(&mut self, id: usize, package: bool) -> Result<Value, LangError> {
        let (text, params, manager) = {
            let q = self
                .queries
                .get(id)
                .ok_or_else(|| LangError::Runtime("объект Запрос не найден".into()))?;
            (q.text.clone(), q.params.clone(), q.temp_manager)
        };
        let exec_params = effective_query_params(&text, &params);
        let combined = match manager {
            Some(mid) => {
                let state = self.temp_table_managers.get(mid).ok_or_else(|| {
                    LangError::Runtime("менеджер временных таблиц не найден".into())
                })?;
                if state.history.is_empty() {
                    text.clone()
                } else {
                    format!("{};\n{}", state.history.join(";\n"), text)
                }
            }
            None => text.clone(),
        };
        let result = {
            let db = self.db.as_ref().ok_or_else(|| {
                LangError::Runtime("выполнение запроса без контекста базы данных".into())
            })?;
            crate::query::execute(db, &combined, &exec_params)
                .map_err(|e| LangError::Runtime(format!("ошибка выполнения запроса: {}", e)))?
        };
        if let Some(mid) = manager {
            let new_stmts: Vec<String> = split_query_statements(&text)
                .into_iter()
                .filter(|st| query_temp_effect(st).is_some())
                .collect();
            if let Some(state) = self.temp_table_managers.get_mut(mid) {
                state.history.extend(new_stmts);
            }
        }
        let result_id = self.query_results.len();
        self.query_results.push(result);
        if package {
            Ok(Value::Array(vec![Value::QueryResult(result_id)]))
        } else {
            Ok(Value::QueryResult(result_id))
        }
    }

    // ---- ЧтениеТекста / ЗаписьТекста ---------------------------------------

    fn text_reader_marker(&self, id: usize) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("ЧтениеТекста".into()));
        s.insert(ID_KEY.to_string(), Value::Number(id as f64));
        Value::Structure(s)
    }

    fn text_writer_marker(&self, id: usize) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String("ЗаписьТекста".into()));
        s.insert(ID_KEY.to_string(), Value::Number(id as f64));
        Value::Structure(s)
    }

    fn text_reader_source_text(&self, v: &Value) -> Result<String, LangError> {
        if let Some(kind) = marker_kind(v) {
            match norm(kind).as_str() {
                "файл" | "file" => {
                    let path = Self::file_path_text(v).unwrap_or_default();
                    return std::fs::read_to_string(&path).map_err(|e| {
                        LangError::Runtime(format!("ЧтениеТекста.Открыть {}: {}", path, e))
                    });
                }
                "двоичныеданные" | "потоквпамяти" | "хранилищезначения" => {
                    return self.binary_text_of(v).ok_or_else(|| {
                        LangError::Runtime(
                            "ЧтениеТекста: неподдерживаемый источник данных".into(),
                        )
                    });
                }
                _ => {
                    if let Some(text) = self.binary_text_of(v) {
                        return Ok(text);
                    }
                    return Err(LangError::Runtime(format!(
                        "ЧтениеТекста: неподдерживаемый источник типа {}",
                        canonical_type_name(kind)
                    )));
                }
            }
        }
        let path = v.to_1c_string();
        std::fs::read_to_string(&path)
            .map_err(|e| LangError::Runtime(format!("ЧтениеТекста.Открыть {}: {}", path, e)))
    }

    fn call_text_reader_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        let id = streaming_id(target)
            .filter(|id| *id < self.text_readers.len())
            .ok_or_else(|| LangError::Runtime("объект ЧтениеТекста не найден".into()))?;
        match m {
            "открыть" | "open" => {
                let source = arg(0);
                let text = self.text_reader_source_text(&source)?;
                let state = self
                    .text_readers
                    .get_mut(id)
                    .ok_or_else(|| LangError::Runtime("объект ЧтениеТекста не найден".into()))?;
                state.text = text;
                state.pos = 0;
                state.open = true;
                Ok(Value::Undefined)
            }
            "установитьстроку" | "setstring" => {
                let text = arg(0).to_1c_string();
                let state = self
                    .text_readers
                    .get_mut(id)
                    .ok_or_else(|| LangError::Runtime("объект ЧтениеТекста не найден".into()))?;
                state.text = text;
                state.pos = 0;
                state.open = true;
                Ok(Value::Undefined)
            }
            "прочитать" | "read" => {
                let state = self
                    .text_readers
                    .get_mut(id)
                    .ok_or_else(|| LangError::Runtime("объект ЧтениеТекста не найден".into()))?;
                if !state.open {
                    return Err(LangError::Runtime("ЧтениеТекста не открыт".into()));
                }
                let chars: Vec<char> = state.text.chars().collect();
                if state.pos >= chars.len() {
                    return Ok(Value::Undefined);
                }
                let limit = match args.first() {
                    None | Some(Value::Undefined) | Some(Value::Null) => None,
                    Some(v) => {
                        let n = v.as_number().ok_or_else(|| {
                            LangError::Runtime(
                                "ЧтениеТекста.Прочитать: размер должен быть числом".into(),
                            )
                        })?;
                        if n < 0.0 || !n.is_finite() {
                            return Err(LangError::Runtime(
                                "ЧтениеТекста.Прочитать: недопустимый размер".into(),
                            ));
                        }
                        Some(n as usize)
                    }
                };
                let end = match limit {
                    Some(n) => (state.pos + n).min(chars.len()),
                    None => chars.len(),
                };
                let out: String = chars[state.pos..end].iter().collect();
                state.pos = end;
                Ok(Value::String(out))
            }
            "прочитатьстроку" | "readline" => {
                let state = self
                    .text_readers
                    .get_mut(id)
                    .ok_or_else(|| LangError::Runtime("объект ЧтениеТекста не найден".into()))?;
                if !state.open {
                    return Err(LangError::Runtime("ЧтениеТекста не открыт".into()));
                }
                let chars: Vec<char> = state.text.chars().collect();
                if state.pos >= chars.len() {
                    return Ok(Value::Undefined);
                }
                let start = state.pos;
                let mut nl = chars.len();
                for (i, ch) in chars.iter().enumerate().skip(start) {
                    if *ch == '\n' {
                        nl = i;
                        break;
                    }
                }
                let mut line: String = chars[start..nl].iter().collect();
                if line.ends_with('\r') {
                    line.pop();
                }
                state.pos = if nl < chars.len() { nl + 1 } else { nl };
                Ok(Value::String(line))
            }
            "закрыть" | "close" => {
                if let Some(state) = self.text_readers.get_mut(id) {
                    state.open = false;
                }
                Ok(Value::Undefined)
            }
            "скопировать" | "copy" => Ok(target.clone()),
            _ => Err(LangError::Runtime(format!(
                "метод ЧтениеТекста.{} не поддерживается",
                m
            ))),
        }
    }

    fn call_text_writer_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        use std::io::Write as _;
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        let id = streaming_id(target)
            .filter(|id| *id < self.text_writers.len())
            .ok_or_else(|| LangError::Runtime("объект ЗаписьТекста не найден".into()))?;
        match m {
            "открыть" | "open" => {
                if let Some(first) = args.first() {
                    if marker_kind(first)
                        .map(|k| names_eq(k, "ПотокВПамяти"))
                        .unwrap_or(false)
                    {
                        let sid = self.stream_id_of(first)?;
                        let sep = match args.get(2) {
                            Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                                let text = v.to_1c_string();
                                if text.is_empty() {
                                    default_line_separator()
                                } else {
                                    text
                                }
                            }
                            _ => default_line_separator(),
                        };
                        let state = self.text_writers.get_mut(id).ok_or_else(|| {
                            LangError::Runtime("объект ЗаписьТекста не найден".into())
                        })?;
                        state.buffer.clear();
                        state.file_path = None;
                        state.append = false;
                        state.line_sep = sep;
                        state.open = true;
                        state.target_stream = Some(sid);
                        return Ok(Value::Undefined);
                    }
                }
                let path = Self::file_path_text(&arg(0))
                    .unwrap_or_else(|| arg(0).to_1c_string());
                if path.trim().is_empty() {
                    return Err(LangError::Runtime(
                        "ЗаписьТекста.Открыть: не указан путь".into(),
                    ));
                }
                let sep_arg = args.get(2);
                let sep = match sep_arg {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        let text = v.to_1c_string();
                        if text.is_empty() {
                            default_line_separator()
                        } else {
                            text
                        }
                    }
                    _ => default_line_separator(),
                };
                let append = args.get(3).map(|v| v.truthy()).unwrap_or(false);
                if append {
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&path)
                        .map_err(|e| {
                            LangError::Runtime(format!(
                                "ЗаписьТекста.Открыть {}: {}",
                                path, e
                            ))
                        })?;
                } else {
                    std::fs::write(&path, "").map_err(|e| {
                        LangError::Runtime(format!("ЗаписьТекста.Открыть {}: {}", path, e))
                    })?;
                }
                let state = self
                    .text_writers
                    .get_mut(id)
                    .ok_or_else(|| LangError::Runtime("объект ЗаписьТекста не найден".into()))?;
                state.buffer.clear();
                state.file_path = Some(path);
                state.append = append;
                state.line_sep = sep;
                state.open = true;
                Ok(Value::Undefined)
            }
            "установитьстроку" | "setstring" => {
                let state = self
                    .text_writers
                    .get_mut(id)
                    .ok_or_else(|| LangError::Runtime("объект ЗаписьТекста не найден".into()))?;
                state.buffer.clear();
                state.file_path = None;
                state.append = false;
                state.open = true;
                state.target_stream = None;
                Ok(Value::Undefined)
            }
            "записать" | "write" => {
                let text = value_text_plain(&arg(0));
                let (open, target) = {
                    let state = self.text_writers.get(id).ok_or_else(|| {
                        LangError::Runtime("объект ЗаписьТекста не найден".into())
                    })?;
                    (state.open, state.target_stream)
                };
                if !open {
                    return Err(LangError::Runtime("ЗаписьТекста не открыт".into()));
                }
                match target {
                    Some(sid) => {
                        self.stream_write_bytes(sid, text.as_bytes())?;
                    }
                    None => {
                        if let Some(state) = self.text_writers.get_mut(id) {
                            state.buffer.push_str(&text);
                        }
                    }
                }
                Ok(Value::Undefined)
            }
            "записатьстроку" | "writeline" => {
                let text = value_text_plain(&arg(0));
                let (open, target, sep) = {
                    let state = self.text_writers.get(id).ok_or_else(|| {
                        LangError::Runtime("объект ЗаписьТекста не найден".into())
                    })?;
                    (state.open, state.target_stream, state.line_sep.clone())
                };
                if !open {
                    return Err(LangError::Runtime("ЗаписьТекста не открыт".into()));
                }
                match target {
                    Some(sid) => {
                        let mut bytes = text.into_bytes();
                        bytes.extend_from_slice(sep.as_bytes());
                        self.stream_write_bytes(sid, &bytes)?;
                    }
                    None => {
                        if let Some(state) = self.text_writers.get_mut(id) {
                            state.buffer.push_str(&text);
                            state.buffer.push_str(&sep);
                        }
                    }
                }
                Ok(Value::Undefined)
            }
            "закрыть" | "close" => {
                let (open, path, append, buffer) = {
                    let state = self.text_writers.get(id).ok_or_else(|| {
                        LangError::Runtime("объект ЗаписьТекста не найден".into())
                    })?;
                    (
                        state.open,
                        state.file_path.clone(),
                        state.append,
                        state.buffer.clone(),
                    )
                };
                if open {
                    if let Some(path) = path {
                        let write_result = if append {
                            std::fs::OpenOptions::new()
                                .create(true)
                                .append(true)
                                .open(&path)
                                .and_then(|mut f| f.write_all(buffer.as_bytes()))
                        } else {
                            std::fs::write(&path, buffer.as_bytes())
                        };
                        write_result.map_err(|e| {
                            LangError::Runtime(format!(
                                "ЗаписьТекста.Закрыть {}: {}",
                                path, e
                            ))
                        })?;
                    }
                    if let Some(state) = self.text_writers.get_mut(id) {
                        state.open = false;
                    }
                }
                Ok(Value::Undefined)
            }
            "скопировать" | "copy" => Ok(target.clone()),
            _ => Err(LangError::Runtime(format!(
                "метод ЗаписьТекста.{} не поддерживается",
                m
            ))),
        }
    }

    // ---- DOM / ПостроительDOM / ЗаписьDOM -----------------------------------

    fn dom_collection_marker(&self, kind: &str, items: Vec<Value>) -> Value {
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String(kind.to_string()));
        s.insert(ITEMS_KEY.to_string(), Value::Array(items));
        Value::Structure(s)
    }

    fn dom_node_marker(&self, doc_id: usize, node_id: usize) -> Value {
        let kind = self
            .dom_documents
            .get(doc_id)
            .and_then(|d| d.nodes.get(node_id))
            .map(|n| n.kind.type_name())
            .unwrap_or("УзелDOM");
        let mut s = BTreeMap::new();
        s.insert(MARKER_KEY.to_string(), Value::String(kind.to_string()));
        s.insert(ID_KEY.to_string(), Value::Number(doc_id as f64));
        s.insert(NODE_KEY.to_string(), Value::Number(node_id as f64));
        Value::Structure(s)
    }

    fn dom_ids_of_structure(
        &self,
        s: &BTreeMap<String, Value>,
    ) -> Result<(usize, usize), LangError> {
        let kind = s.get(MARKER_KEY).and_then(|v| v.as_str()).unwrap_or("");
        if !matches!(
            norm(kind).as_str(),
            "документdom"
                | "domdocument"
                | "элементdom"
                | "domelement"
                | "атрибутdom"
                | "domattribute"
                | "текстdom"
                | "domtext"
                | "комментарийdom"
                | "domcomment"
                | "узелdom"
                | "domnode"
                | "инструкцияобработкиdom"
                | "коллекцияатрибутовdom"
                | "domattributecollection"
        ) {
            return Err(LangError::Runtime("ожидался узел DOM".into()));
        }
        let doc_id = s
            .get(ID_KEY)
            .and_then(|v| v.as_number())
            .map(|n| n as usize)
            .filter(|id| *id < self.dom_documents.len())
            .ok_or_else(|| LangError::Runtime("документ DOM не найден".into()))?;
        let node_id = s
            .get(NODE_KEY)
            .and_then(|v| v.as_number())
            .map(|n| n as usize)
            .unwrap_or(0);
        if node_id >= self.dom_documents[doc_id].nodes.len() {
            return Err(LangError::Runtime("узел DOM не найден".into()));
        }
        Ok((doc_id, node_id))
    }

    fn dom_node_ids(&self, v: &Value) -> Result<(usize, usize), LangError> {
        match v {
            Value::Structure(s) => self.dom_ids_of_structure(s),
            _ => Err(LangError::Runtime("ожидался узел DOM".into())),
        }
    }

    fn dom_source_text(&self, source: &Value) -> Result<(String, bool), LangError> {
        if let Some(kind) = marker_kind(source) {
            if names_eq(kind, "ЧтениеXML") {
                let id = streaming_id(source)
                    .filter(|id| *id < self.xml_readers.len())
                    .ok_or_else(|| {
                        LangError::Runtime("объект ЧтениеXML не найден".into())
                    })?;
                return Ok((self.xml_readers[id].source_text.clone(), false));
            }
            if names_eq(kind, "ЧтениеHTML") {
                let id = streaming_id(source)
                    .filter(|id| *id < self.html_readers.len())
                    .ok_or_else(|| {
                        LangError::Runtime("объект ЧтениеHTML не найден".into())
                    })?;
                return Ok((self.html_readers[id].clone(), true));
            }
            if names_eq(kind, "Файл") {
                let path = Self::file_path_text(source).unwrap_or_default();
                let text = std::fs::read_to_string(&path).map_err(|e| {
                    LangError::Runtime(format!("ПостроительDOM.Прочитать {}: {}", path, e))
                })?;
                let lower = text.to_lowercase();
                let html = lower.contains("<html") || lower.contains("<!doctype html");
                return Ok((text, html));
            }
            if let Value::Structure(s) = source {
                if let Some(Value::String(text)) = s.get("Текст") {
                    let lower = text.to_lowercase();
                    let html = lower.contains("<html") || lower.contains("<!doctype html");
                    return Ok((text.clone(), html));
                }
            }
        }
        if let Value::String(text) = source {
            let lower = text.to_lowercase();
            let html = lower.contains("<html") || lower.contains("<!doctype html");
            return Ok((text.clone(), html));
        }
        Err(LangError::Runtime(
            "ПостроительDOM.Прочитать: ожидался ЧтениеXML, ЧтениеHTML или строка XML/HTML"
                .into(),
        ))
    }

    fn parse_dom_text(&mut self, text: &str, html: bool) -> Result<usize, LangError> {
        let events = parse_xml_events(text)
            .map_err(|e| LangError::Runtime(format!("ПостроительDOM.Прочитать: {}", e)))?;
        let mut doc = DomDocumentState::new(html);
        let mut stack: Vec<usize> = vec![0];
        for ev in events {
            match ev.kind {
                "НачалоЭлемента" => {
                    let parent = *stack.last().unwrap_or(&0);
                    let id = doc.add_node(parent, DomNodeKind::Element, &ev.name, "");
                    for (an, av) in &ev.attrs {
                        let aid = doc.add_node(id, DomNodeKind::Attribute, an, av);
                        doc.nodes[id].attrs.push(aid);
                    }
                    if !(html && is_html_void_tag(&ev.name)) {
                        stack.push(id);
                    }
                }
                "КонецЭлемента" => {
                    if let Some(pos) = stack
                        .iter()
                        .rposition(|id| *id != 0 && names_eq(&doc.nodes[*id].name, &ev.name))
                    {
                        stack.truncate(pos);
                    } else if !html && stack.len() > 1 {
                        stack.pop();
                    }
                }
                "Текст" => {
                    if !ev.value.is_empty() {
                        let parent = *stack.last().unwrap_or(&0);
                        doc.add_node(parent, DomNodeKind::Text, "", &ev.value);
                    }
                }
                "Комментарий" => {
                    let parent = *stack.last().unwrap_or(&0);
                    doc.add_node(parent, DomNodeKind::Comment, "", &ev.value);
                }
                "СекцияCDATA" => {
                    let parent = *stack.last().unwrap_or(&0);
                    doc.add_node(parent, DomNodeKind::CData, "", &ev.value);
                }
                "ИнструкцияОбработки" => {
                    let parent = *stack.last().unwrap_or(&0);
                    doc.add_node(
                        parent,
                        DomNodeKind::ProcessingInstruction,
                        &ev.name,
                        &ev.value,
                    );
                }
                _ => {}
            }
        }
        let id = self.dom_documents.len();
        self.dom_documents.push(doc);
        Ok(id)
    }

    fn call_dom_builder_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let id = streaming_id(target)
            .filter(|id| *id < self.dom_builders.len())
            .ok_or_else(|| LangError::Runtime("объект ПостроительDOM не найден".into()))?;
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        match m {
            "прочитать" | "read" => {
                let (text, html) = self.dom_source_text(&arg(0))?;
                let doc_id = self.parse_dom_text(&text, html)?;
                self.dom_builders[id] = Some(doc_id);
                Ok(self.dom_node_marker(doc_id, 0))
            }
            "записать" | "write" => self.call_dom_writer_method(target, "записать", args),
            "скопировать" | "copy" => Ok(target.clone()),
            _ => Err(LangError::Runtime(format!(
                "метод ПостроительDOM.{} не поддерживается",
                m
            ))),
        }
    }

    fn call_dom_writer_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        match m {
            "записать" | "write" => {
                let (doc_id, node_id) = self.dom_node_ids(&arg(0))?;
                let writer = arg(1);
                let writer_kind = marker_kind(&writer).unwrap_or("").to_string();
                let doc_is_html = self.dom_documents[doc_id].html;
                if names_eq(&writer_kind, "ЗаписьHTML") {
                    let wid = streaming_id(&writer)
                        .filter(|id| *id < self.html_writers.len())
                        .ok_or_else(|| {
                            LangError::Runtime("объект ЗаписьHTML не найден".into())
                        })?;
                    let mut out = String::new();
                    self.dom_documents[doc_id].serialize_node(node_id, &mut out, true);
                    self.html_writers[wid] = out;
                    return Ok(Value::Undefined);
                }
                if names_eq(&writer_kind, "ЗаписьXML") {
                    let wid = streaming_id(&writer)
                        .filter(|id| *id < self.xml_writers.len())
                        .ok_or_else(|| {
                            LangError::Runtime("объект ЗаписьXML не найден".into())
                        })?;
                    let doc = &self.dom_documents[doc_id];
                    let mut out = String::new();
                    if doc
                        .nodes
                        .get(node_id)
                        .map(|n| n.kind == DomNodeKind::Document)
                        .unwrap_or(false)
                    {
                        out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
                    }
                    doc.serialize_node(node_id, &mut out, false);
                    let st = &mut self.xml_writers[wid];
                    st.buffer = out;
                    st.stack.clear();
                    st.tag_open = false;
                    st.open = true;
                    st.file_path = st.file_path.take();
                    return Ok(Value::Undefined);
                }
                if names_eq(&writer_kind, "ЗаписьТекста") {
                    let wid = streaming_id(&writer)
                        .filter(|id| *id < self.text_writers.len())
                        .ok_or_else(|| {
                            LangError::Runtime("объект ЗаписьТекста не найден".into())
                        })?;
                    let mut out = String::new();
                    self.dom_documents[doc_id].serialize_node(node_id, &mut out, doc_is_html);
                    self.text_writers[wid].buffer.push_str(&out);
                    return Ok(Value::Undefined);
                }
                Err(LangError::Runtime(
                    "ЗаписьDOM.Записать: ожидался объект ЗаписьXML или ЗаписьHTML".into(),
                ))
            }
            "скопировать" | "copy" => Ok(target.clone()),
            _ => Err(LangError::Runtime(format!(
                "метод ЗаписьDOM.{} не поддерживается",
                m
            ))),
        }
    }

    fn dom_property_of(
        &self,
        s: &BTreeMap<String, Value>,
        _kind: &str,
        name: &str,
    ) -> Result<Value, LangError> {
        let (doc_id, node_id) = self.dom_ids_of_structure(s)?;
        let doc = &self.dom_documents[doc_id];
        let node = doc
            .nodes
            .get(node_id)
            .ok_or_else(|| LangError::Runtime("узел DOM не найден".into()))?;
        let prop = norm(name);
        match prop.as_str() {
            "типузла" | "nodetype" => Ok(Value::Ref(Ref::new(
                "Перечисление.ТипУзлаDOM",
                node.kind.node_type_enum(),
            ))),
            "имя" | "name" | "имяузла" | "nodename" => Ok(Value::String(if node.name.is_empty()
                && !matches!(node.kind, DomNodeKind::ProcessingInstruction)
            {
                node.kind.node_name().to_string()
            } else if node.kind == DomNodeKind::Element
                || node.kind == DomNodeKind::Attribute
                || node.kind == DomNodeKind::ProcessingInstruction
            {
                node.name.clone()
            } else {
                node.kind.node_name().to_string()
            })),
            "имяэлемента" | "elementname" | "имятега" | "tagname" => Ok(Value::String(
                if matches!(node.kind, DomNodeKind::Element | DomNodeKind::Attribute) {
                    node.name.clone()
                } else {
                    node.kind.node_name().to_string()
                },
            )),
            "локальноеимя" | "localname" => Ok(Value::String(if node.name.is_empty() {
                node.kind.node_name().to_string()
            } else {
                xml_local_name(&node.name)
            })),
            "префикс" | "prefix" => Ok(Value::String(xml_prefix(&node.name))),
            "пространствоимен" | "namespace" | "namespaceuri" => {
                Ok(Value::String(String::new()))
            }
            "текстовоесодержимое" | "textcontent" | "текст" | "text" => {
                Ok(Value::String(doc.text_content(node_id)))
            }
            "значение" | "value" => Ok(Value::String(match node.kind {
                DomNodeKind::Attribute
                | DomNodeKind::Text
                | DomNodeKind::Comment
                | DomNodeKind::CData
                | DomNodeKind::ProcessingInstruction => node.value.clone(),
                _ => doc.text_content(node_id),
            })),
            "имякласса" | "classname" => Ok(match doc.find_attr(node_id, "class") {
                Some(aid) => Value::String(
                    doc.nodes
                        .get(aid)
                        .map(|a| a.value.clone())
                        .unwrap_or_default(),
                ),
                None => Value::Undefined,
            }),
            "родительскийузел" | "parentnode" => Ok(match node.parent {
                Some(pid) => self.dom_node_marker(doc_id, pid),
                None => Value::Undefined,
            }),
            "первыйдочерний" | "firstchild" => Ok(node
                .children
                .first()
                .map(|id| self.dom_node_marker(doc_id, *id))
                .unwrap_or(Value::Undefined)),
            "последнийдочерний" | "lastchild" => Ok(node
                .children
                .last()
                .map(|id| self.dom_node_marker(doc_id, *id))
                .unwrap_or(Value::Undefined)),
            "следующийузел" | "nextsibling" | "предыдущийузел" | "previoussibling" => {
                let parent = match node.parent {
                    Some(pid) => Some(pid),
                    None => None,
                };
                let Some(pid) = parent else {
                    return Ok(Value::Undefined);
                };
                let siblings = &doc.nodes[pid].children;
                let Some(pos) = siblings.iter().position(|id| *id == node_id) else {
                    return Ok(Value::Undefined);
                };
                let next = if matches!(prop.as_str(), "следующийузел" | "nextsibling") {
                    siblings.get(pos + 1)
                } else {
                    pos.checked_sub(1).and_then(|p| siblings.get(p))
                };
                Ok(next
                    .map(|id| self.dom_node_marker(doc_id, *id))
                    .unwrap_or(Value::Undefined))
            }
            "дочерниеузлы" | "childnodes" => {
                let items = node
                    .children
                    .iter()
                    .map(|id| self.dom_node_marker(doc_id, *id))
                    .collect();
                Ok(self.dom_collection_marker("СписокУзловDOM", items))
            }
            "атрибуты" | "attributes" => {
                let mut attrs = BTreeMap::new();
                attrs.insert(
                    MARKER_KEY.to_string(),
                    Value::String("КоллекцияАтрибутовDOM".into()),
                );
                attrs.insert(ID_KEY.to_string(), Value::Number(doc_id as f64));
                attrs.insert(NODE_KEY.to_string(), Value::Number(node_id as f64));
                Ok(Value::Structure(attrs))
            }
            "элементдокумента" | "documentelement" | "корневойэлемент" | "root" => {
                let root_id = if node.kind == DomNodeKind::Document {
                    node.children
                        .iter()
                        .copied()
                        .find(|id| {
                            doc.nodes
                                .get(*id)
                                .map(|n| n.kind == DomNodeKind::Element)
                                .unwrap_or(false)
                        })
                } else if node.kind == DomNodeKind::Element {
                    Some(node_id)
                } else {
                    None
                };
                Ok(root_id
                    .map(|id| self.dom_node_marker(doc_id, id))
                    .unwrap_or(Value::Undefined))
            }
            "владелецдокумента" | "ownerdocument" => Ok(self.dom_node_marker(doc_id, 0)),
            _ => Err(LangError::Runtime(format!(
                "у {} нет свойства {}",
                node.kind.type_name(),
                name
            ))),
        }
    }

    fn dom_set_property(
        &mut self,
        s: &BTreeMap<String, Value>,
        name: &str,
        value: Value,
    ) -> Result<(), LangError> {
        let (doc_id, node_id) = self.dom_ids_of_structure(s)?;
        let text = value_text_plain(&value);
        let prop = norm(name);
        let doc = &mut self.dom_documents[doc_id];
        match prop.as_str() {
            "текстовоесодержимое" | "textcontent" | "текст" | "text" => {
                doc.set_text_content(node_id, &text);
                Ok(())
            }
            "значение" | "value" => {
                let node = doc
                    .nodes
                    .get_mut(node_id)
                    .ok_or_else(|| LangError::Runtime("узел DOM не найден".into()))?;
                match node.kind {
                    DomNodeKind::Attribute
                    | DomNodeKind::Text
                    | DomNodeKind::Comment
                    | DomNodeKind::CData
                    | DomNodeKind::ProcessingInstruction => {
                        node.value = text;
                        Ok(())
                    }
                    _ => {
                        doc.set_text_content(node_id, &text);
                        Ok(())
                    }
                }
            }
            "имякласса" | "classname" => {
                doc.set_attr(node_id, "class", &text);
                Ok(())
            }
            _ => Err(LangError::Runtime(format!(
                "присваивание свойства {} узла DOM не поддерживается",
                name
            ))),
        }
    }

    fn call_dom_node_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let (doc_id, node_id) = self.dom_node_ids(target)?;
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        match m {
            "получитьэлементыпоимени" | "getelementsbytagname" | "getelementsbyname" => {
                if args.is_empty() {
                    return Err(LangError::Runtime(
                        "ПолучитьЭлементыПоИмени: не указано имя элемента".into(),
                    ));
                }
                let mut wanted = arg(0).to_1c_string();
                if wanted.trim() == "*" && args.len() >= 2 {
                    let second = arg(1).to_1c_string();
                    if !second.trim().is_empty() {
                        wanted = second;
                    }
                }
                if wanted.trim().is_empty() {
                    return Err(LangError::Runtime(
                        "ПолучитьЭлементыПоИмени: пустое имя элемента".into(),
                    ));
                }
                let mut out = Vec::new();
                self.dom_documents[doc_id].collect_descendant_elements(
                    node_id,
                    wanted.trim(),
                    &mut out,
                );
                let markers = out
                    .into_iter()
                    .map(|id| self.dom_node_marker(doc_id, id))
                    .collect();
                Ok(self.dom_collection_marker("СписокУзловDOM", markers))
            }
            "получитьэлементпоимени" | "getelementbyname" => {
                let wanted = arg(0).to_1c_string();
                let mut out = Vec::new();
                self.dom_documents[doc_id].collect_descendant_elements(
                    node_id,
                    wanted.trim(),
                    &mut out,
                );
                Ok(out
                    .first()
                    .map(|id| self.dom_node_marker(doc_id, *id))
                    .unwrap_or(Value::Undefined))
            }
            "получитьатрибут" | "getattribute" => {
                let name = arg(0).to_1c_string();
                let doc = &self.dom_documents[doc_id];
                Ok(doc
                    .find_attr(node_id, &name)
                    .and_then(|aid| doc.nodes.get(aid))
                    .map(|a| Value::String(a.value.clone()))
                    .unwrap_or(Value::Undefined))
            }
            "установитьатрибут" | "setattribute" => {
                let name = arg(0).to_1c_string();
                if name.trim().is_empty() {
                    return Err(LangError::Runtime(
                        "УстановитьАтрибут: не указано имя атрибута".into(),
                    ));
                }
                let value = value_text_plain(&arg(1));
                self.dom_documents[doc_id].set_attr(node_id, name.trim(), &value);
                Ok(Value::Undefined)
            }
            "удалитьатрибут" | "removeattribute" => {
                let name = arg(0).to_1c_string();
                self.dom_documents[doc_id].remove_attr(node_id, &name);
                Ok(Value::Undefined)
            }
            "нормализовать" | "normalize" => {
                self.dom_documents[doc_id].normalize(node_id);
                Ok(Value::Undefined)
            }
            "естьдочерниеузлы" | "haschildnodes" => Ok(Value::Bool(
                !self.dom_documents[doc_id].nodes[node_id]
                    .children
                    .is_empty(),
            )),
            "добавитьдочерний" | "appendchild" => {
                let child_val = arg(0);
                let (cdoc, cnode) = self.dom_node_ids(&child_val)?;
                if cdoc != doc_id {
                    return Err(LangError::Runtime(
                        "ДобавитьДочерний: узлы принадлежат разным документам".into(),
                    ));
                }
                if cnode == 0 || cnode == node_id {
                    return Err(LangError::Runtime(
                        "ДобавитьДочерний: недопустимый дочерний узел".into(),
                    ));
                }
                let bad = {
                    let doc = &self.dom_documents[doc_id];
                    if doc.nodes[cnode].kind == DomNodeKind::Attribute {
                        true
                    } else {
                        let mut cur = Some(node_id);
                        let mut cycle = false;
                        while let Some(id) = cur {
                            if id == cnode {
                                cycle = true;
                                break;
                            }
                            cur = doc.nodes.get(id).and_then(|n| n.parent);
                        }
                        cycle
                    }
                };
                if bad {
                    return Err(LangError::Runtime(
                        "ДобавитьДочерний: недопустимый дочерний узел".into(),
                    ));
                }
                let doc = &mut self.dom_documents[doc_id];
                doc.detach_for_insert(cnode);
                doc.nodes[node_id].children.push(cnode);
                doc.nodes[cnode].parent = Some(node_id);
                Ok(self.dom_node_marker(doc_id, cnode))
            }
            "удалитьдочерний" | "removechild" => {
                let child_val = arg(0);
                let (cdoc, cnode) = self.dom_node_ids(&child_val)?;
                if cdoc != doc_id {
                    return Err(LangError::Runtime(
                        "УдалитьДочерний: узлы принадлежат разным документам".into(),
                    ));
                }
                let found = self
                    .dom_documents
                    .get(doc_id)
                    .and_then(|d| d.nodes.get(node_id))
                    .map(|n| n.children.contains(&cnode))
                    .unwrap_or(false);
                if found {
                    let doc = &mut self.dom_documents[doc_id];
                    doc.nodes[node_id].children.retain(|c| *c != cnode);
                    if let Some(c) = doc.nodes.get_mut(cnode) {
                        c.parent = None;
                    }
                    Ok(Value::Undefined)
                } else {
                    Err(LangError::Runtime(
                        "УдалитьДочерний: узел не является дочерним".into(),
                    ))
                }
            }
            "создатьэлемент" | "createelement" => {
                let name = arg(0).to_1c_string();
                if name.trim().is_empty() {
                    return Err(LangError::Runtime(
                        "СоздатьЭлемент: не указано имя элемента".into(),
                    ));
                }
                let doc = &mut self.dom_documents[doc_id];
                let id = doc.nodes.len();
                doc.nodes.push(DomNode {
                    kind: DomNodeKind::Element,
                    name: name.trim().to_string(),
                    value: String::new(),
                    attrs: Vec::new(),
                    children: Vec::new(),
                    parent: None,
                });
                Ok(self.dom_node_marker(doc_id, id))
            }
            "создатьтекстовыйузел" | "createtextnode" => {
                let text = arg(0).to_1c_string();
                let doc = &mut self.dom_documents[doc_id];
                let id = doc.nodes.len();
                doc.nodes.push(DomNode {
                    kind: DomNodeKind::Text,
                    name: String::new(),
                    value: text,
                    attrs: Vec::new(),
                    children: Vec::new(),
                    parent: None,
                });
                Ok(self.dom_node_marker(doc_id, id))
            }
            "создатькомментарий" | "createcomment" => {
                let text = arg(0).to_1c_string();
                let doc = &mut self.dom_documents[doc_id];
                let id = doc.nodes.len();
                doc.nodes.push(DomNode {
                    kind: DomNodeKind::Comment,
                    name: String::new(),
                    value: text,
                    attrs: Vec::new(),
                    children: Vec::new(),
                    parent: None,
                });
                Ok(self.dom_node_marker(doc_id, id))
            }
            "создатьатрибут" | "createattribute" => {
                let name = arg(0).to_1c_string();
                if name.trim().is_empty() {
                    return Err(LangError::Runtime(
                        "СоздатьАтрибут: не указано имя атрибута".into(),
                    ));
                }
                let value = value_text_plain(&arg(1));
                let doc = &mut self.dom_documents[doc_id];
                let id = doc.nodes.len();
                doc.nodes.push(DomNode {
                    kind: DomNodeKind::Attribute,
                    name: name.trim().to_string(),
                    value,
                    attrs: Vec::new(),
                    children: Vec::new(),
                    parent: None,
                });
                Ok(self.dom_node_marker(doc_id, id))
            }
            "вычислитьвыражениеxpath" | "evaluatexpath" => {
                let expr = arg(0).to_1c_string();
                let context_node = match args.get(1) {
                    Some(v) if matches!(v, Value::Structure(_)) => match self.dom_node_ids(v) {
                        Ok((did, nid)) if did == doc_id => nid,
                        _ => node_id,
                    },
                    _ => node_id,
                };
                let result_type = match args.get(3) {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        enum_choice_key(v).unwrap_or_default()
                    }
                    _ => String::new(),
                };
                self.dom_evaluate_xpath(doc_id, context_node, &expr, &result_type)
            }
            "создатьразыменовательпи" | "createnamespaceresolver" | "createnamespacecontext"
            | "создатьразыменовательпространствимени" => {
                Ok(marker_object("РазыменовательПространствИменDOM"))
            }
            "скопировать" | "copy" => Ok(target.clone()),
            _ => Err(LangError::Runtime(format!(
                "метод DOM-узла {} не поддерживается",
                m
            ))),
        }
    }

    fn call_xpath_result_method(
        &mut self,
        target: &Value,
        m: &str,
        _args: &[Value],
    ) -> Result<Value, LangError> {
        let id = streaming_id(target)
            .filter(|id| *id < self.xpath_results.len())
            .ok_or_else(|| LangError::Runtime("результат XPath не найден".into()))?;
        match m {
            "получитьследующий" | "getnext" => {
                let res = &mut self.xpath_results[id];
                if res.pos < res.nodes.len() {
                    let (doc_id, node_id) = res.nodes[res.pos];
                    res.pos += 1;
                    Ok(self.dom_node_marker(doc_id, node_id))
                } else {
                    Ok(Value::Undefined)
                }
            }
            "сбросить" | "reset" => {
                self.xpath_results[id].pos = 0;
                Ok(Value::Undefined)
            }
            "скопировать" | "copy" => {
                let state = self.xpath_results[id].clone();
                let new_id = self.xpath_results.len();
                self.xpath_results.push(state);
                Ok(streaming_marker("РезультатDOMXPath", new_id))
            }
            _ => Err(LangError::Runtime(format!(
                "метод РезультатDOMXPath.{} не поддерживается",
                m
            ))),
        }
    }

    fn dom_evaluate_xpath(
        &mut self,
        doc_id: usize,
        context_node: usize,
        expr: &str,
        result_type: &str,
    ) -> Result<Value, LangError> {
        let expr = expr.trim();
        if expr.is_empty() {
            return Err(LangError::Runtime(
                "ВычислитьВыражениеXPath: пустое выражение".into(),
            ));
        }
        let chars: Vec<char> = expr.chars().collect();
        let mut i = 0usize;
        let absolute = chars.first() == Some(&'/');
        let mut descendant = false;
        if absolute {
            i = 1;
            if chars.get(1) == Some(&'/') {
                descendant = true;
                i = 2;
            }
        } else if chars.get(0) == Some(&'.') && chars.get(1) == Some(&'/') {
            i = 2;
        }
        let mut steps: Vec<(bool, String)> = Vec::new();
        while i < chars.len() {
            let start = i;
            let mut bracket = 0i32;
            while i < chars.len() {
                let c = chars[i];
                if c == '[' {
                    bracket += 1;
                } else if c == ']' {
                    bracket -= 1;
                } else if c == '/' && bracket == 0 {
                    break;
                }
                i += 1;
            }
            let step: String = chars[start..i].iter().collect();
            let step = step.trim().to_string();
            if !step.is_empty() {
                steps.push((descendant, step));
            }
            if i < chars.len() {
                i += 1;
                if i < chars.len() && chars[i] == '/' {
                    descendant = true;
                    i += 1;
                } else {
                    descendant = false;
                }
            }
        }
        if steps.is_empty() {
            return Err(LangError::Runtime(format!(
                "ВычислитьВыражениеXPath: некорректное выражение '{}'",
                expr
            )));
        }
        let mut current: Vec<usize> = if absolute {
            vec![0]
        } else {
            vec![context_node]
        };
        for (desc_axis, raw_step) in steps {
            let (name_part, predicate) = match raw_step.find('[') {
                Some(pos) if raw_step.ends_with(']') && pos > 0 => (
                    raw_step[..pos].trim().to_string(),
                    Some(raw_step[pos + 1..raw_step.len() - 1].trim().to_string()),
                ),
                _ => (raw_step.clone(), None),
            };
            let pred_index = predicate.and_then(|p| p.trim().parse::<usize>().ok());
            let name = name_part.trim().to_string();
            let name_lower = name.to_lowercase();
            let mut next: Vec<usize> = Vec::new();
            for &src in &current {
                let mut matches: Vec<usize> = Vec::new();
                if name_lower == "." {
                    matches.push(src);
                } else if name_lower == ".." {
                    if let Some(pid) = self
                        .dom_documents
                        .get(doc_id)
                        .and_then(|d| d.nodes.get(src))
                        .and_then(|n| n.parent)
                    {
                        matches.push(pid);
                    }
                } else if name_lower == "text()" || name_lower == "@text" {
                    if desc_axis {
                        collect_dom_text_descendants(
                            &self.dom_documents[doc_id],
                            src,
                            &mut matches,
                        );
                    } else if let Some(doc) = self.dom_documents.get(doc_id) {
                        if let Some(n) = doc.nodes.get(src) {
                            for &c in &n.children {
                                if let Some(cn) = doc.nodes.get(c) {
                                    if matches!(
                                        cn.kind,
                                        DomNodeKind::Text | DomNodeKind::CData
                                    ) {
                                        matches.push(c);
                                    }
                                }
                            }
                        }
                    }
                } else if let Some(attr_name) = name_lower.strip_prefix('@') {
                    if let Some(doc) = self.dom_documents.get(doc_id) {
                        if let Some(aid) = doc.find_attr(src, attr_name) {
                            matches.push(aid);
                        }
                    }
                } else {
                    let wildcard = name_lower == "*";
                    let wanted_local = name_lower
                        .rsplit(':')
                        .next()
                        .unwrap_or(&name_lower)
                        .to_string();
                    if desc_axis {
                        let mut out = Vec::new();
                        self.dom_documents[doc_id].collect_descendant_elements(
                            src,
                            if wildcard { "*" } else { wanted_local.as_str() },
                            &mut out,
                        );
                        matches = out;
                    } else if let Some(doc) = self.dom_documents.get(doc_id) {
                        if let Some(n) = doc.nodes.get(src) {
                            for &c in &n.children {
                                if let Some(cn) = doc.nodes.get(c) {
                                    if cn.kind == DomNodeKind::Element
                                        && (wildcard
                                            || names_eq(&cn.name, &name)
                                            || names_eq(&cn.name, &wanted_local)
                                            || names_eq(
                                                &xml_local_name(&cn.name),
                                                &wanted_local,
                                            ))
                                    {
                                        matches.push(c);
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(k) = pred_index {
                    if k >= 1 && k <= matches.len() {
                        next.push(matches[k - 1]);
                    }
                } else {
                    next.extend(matches);
                }
            }
            let mut deduped: Vec<usize> = Vec::new();
            for id in next {
                if !deduped.contains(&id) {
                    deduped.push(id);
                }
            }
            current = deduped;
            if current.is_empty() {
                break;
            }
        }
        let type_key = result_type.to_lowercase();
        let want_string = matches!(
            type_key.as_str(),
            "строка" | "string" | "stringvalue" | "строковоезначение"
        );
        if want_string {
            let mut out = String::new();
            {
                let doc = &self.dom_documents[doc_id];
                for &nid in &current {
                    if let Some(n) = doc.nodes.get(nid) {
                        match n.kind {
                            DomNodeKind::Text
                            | DomNodeKind::CData
                            | DomNodeKind::Attribute => out.push_str(&n.value),
                            _ => out.push_str(&doc.text_content(nid)),
                        }
                    }
                }
            }
            let id = self.xpath_results.len();
            self.xpath_results.push(XPathResultState {
                nodes: Vec::new(),
                pos: 0,
                string_value: out,
            });
            Ok(streaming_marker("РезультатDOMXPath", id))
        } else {
            let nodes = current
                .into_iter()
                .map(|node_id| (doc_id, node_id))
                .collect();
            let id = self.xpath_results.len();
            self.xpath_results.push(XPathResultState {
                nodes,
                pos: 0,
                string_value: String::new(),
            });
            Ok(streaming_marker("РезультатDOMXPath", id))
        }
    }

    fn call_dom_collection_method(
        &mut self,
        target: &Value,
        kind: &str,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let Value::Structure(s) = target else {
            return Err(LangError::Runtime("коллекция DOM не найдена".into()));
        };
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        let is_attr_collection = names_eq(kind, "КоллекцияАтрибутовDOM")
            || names_eq(kind, "domattributecollection");
        match m {
            "количество" | "count" => {
                let items = self.marker_collection_items(s);
                Ok(Value::Number(items.len() as f64))
            }
            "получить" | "get" | "элемент" | "item" => {
                let idx = arg(0).as_number().unwrap_or(-1.0) as isize;
                if idx < 0 {
                    return Ok(Value::Undefined);
                }
                let items = self.marker_collection_items(s);
                Ok(items.get(idx as usize).cloned().unwrap_or(Value::Undefined))
            }
            "получитьименованныйэлемент" | "getnameditem" => {
                if !is_attr_collection {
                    return Err(LangError::Runtime(
                        "метод ПолучитьИменованныйЭлемент поддерживается только для коллекции атрибутов DOM"
                            .into(),
                    ));
                }
                let name = arg(0).to_1c_string();
                let (doc_id, node_id) = self.dom_ids_of_structure(s)?;
                let doc = &self.dom_documents[doc_id];
                Ok(doc
                    .find_attr(node_id, &name)
                    .map(|aid| self.dom_node_marker(doc_id, aid))
                    .unwrap_or(Value::Undefined))
            }
            "установитьименованныйэлемент" | "setnameditem" => {
                if !is_attr_collection {
                    return Err(LangError::Runtime(
                        "метод УстановитьИменованныйЭлемент поддерживается только для коллекции атрибутов DOM"
                            .into(),
                    ));
                }
                let (doc_id, node_id) = self.dom_ids_of_structure(s)?;
                let attr_val = arg(0);
                let (adoc, anode) = self.dom_node_ids(&attr_val)?;
                if adoc != doc_id {
                    return Err(LangError::Runtime(
                        "УстановитьИменованныйЭлемент: атрибут из другого документа DOM"
                            .into(),
                    ));
                }
                let (name, value) = {
                    let doc = &self.dom_documents[doc_id];
                    let a = doc.nodes.get(anode).ok_or_else(|| {
                        LangError::Runtime("атрибут DOM не найден".into())
                    })?;
                    if a.kind != DomNodeKind::Attribute {
                        return Err(LangError::Runtime(
                            "УстановитьИменованныйЭлемент: ожидался атрибут DOM".into(),
                        ));
                    }
                    (a.name.clone(), a.value.clone())
                };
                let attr_id = self.dom_documents[doc_id].set_attr(node_id, &name, &value);
                Ok(self.dom_node_marker(doc_id, attr_id))
            }
            "удалитьименованныйэлемент" | "removenameditem" => {
                if !is_attr_collection {
                    return Err(LangError::Runtime(
                        "метод УдалитьИменованныйЭлемент поддерживается только для коллекции атрибутов DOM"
                            .into(),
                    ));
                }
                let name = arg(0).to_1c_string();
                let (doc_id, node_id) = self.dom_ids_of_structure(s)?;
                let removed = self.dom_documents[doc_id].remove_attr(node_id, &name);
                Ok(removed
                    .map(|aid| self.dom_node_marker(doc_id, aid))
                    .unwrap_or(Value::Undefined))
            }
            "скопировать" | "copy" => Ok(target.clone()),
            _ => Err(LangError::Runtime(format!(
                "метод коллекции DOM {} не поддерживается",
                m
            ))),
        }
    }

    // ---- ПотокВПамяти / БуферДвоичныхДанных --------------------------------

    fn call_memory_stream_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let id = self.stream_id_of(target)?;
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        match m {
            "размер" | "size" => Ok(Value::Number(
                self.memory_streams[id].data.len() as f64,
            )),
            "текущаяпозиция" | "currentposition" | "position" => {
                Ok(Value::Number(self.memory_streams[id].pos as f64))
            }
            "открыт" | "isopen" => Ok(Value::Bool(self.memory_streams[id].open)),
            "закрыть" | "close" => {
                self.memory_streams[id].open = false;
                Ok(Value::Undefined)
            }
            "закрытьиполучитьдвоичныеданные" | "closeandgetbinarydata" => {
                self.memory_streams[id].open = false;
                let data = self.memory_streams[id].data.clone();
                Ok(self.make_binary_data(&data))
            }
            "получитьдвоичныеданные" | "getbinarydata" => {
                let data = self.memory_streams[id].data.clone();
                Ok(self.make_binary_data(&data))
            }
            "скопировать" | "copy" => {
                let state = self.memory_streams[id].clone();
                let new_id = self.memory_streams.len();
                self.memory_streams.push(state);
                Ok(streaming_marker("ПотокВПамяти", new_id))
            }
            "перейти" | "seek" => {
                let offset = arg(0).as_number().ok_or_else(|| {
                    LangError::Runtime("ПотокВПамяти.Перейти: позиция должна быть числом".into())
                })?;
                if !offset.is_finite() {
                    return Err(LangError::Runtime(
                        "ПотокВПамяти.Перейти: недопустимая позиция".into(),
                    ));
                }
                let mode = match args.get(1) {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        enum_choice_key(v).unwrap_or_else(|| "начало".into())
                    }
                    _ => "начало".to_string(),
                };
                let len = self.memory_streams[id].data.len() as i64;
                let base = match mode.as_str() {
                    "начало" | "start" | "begin" | "beginning" => 0i64,
                    "текущая" | "current" | "currentposition" => {
                        self.memory_streams[id].pos as i64
                    }
                    "конец" | "end" => len,
                    other => {
                        return Err(LangError::Runtime(format!(
                            "ПотокВПамяти.Перейти: неизвестная позиция отсчёта '{}'",
                            other
                        )))
                    }
                };
                let new_pos = base + offset.trunc() as i64;
                if new_pos < 0 || new_pos > len {
                    return Err(LangError::Runtime(format!(
                        "ПотокВПамяти.Перейти: позиция {} вне потока (размер {})",
                        new_pos, len
                    )));
                }
                self.memory_streams[id].pos = new_pos as usize;
                Ok(Value::Undefined)
            }
            "прочитать" | "read" => {
                let buf = arg(0);
                if matches!(buf, Value::Undefined | Value::Null) {
                    // Прочитать() without target returns remaining data as BinaryData.
                    let st = &self.memory_streams[id];
                    if !st.open {
                        return Err(LangError::Runtime("ПотокВПамяти закрыт".into()));
                    }
                    let chunk = if st.pos < st.data.len() {
                        st.data[st.pos..].to_vec()
                    } else {
                        Vec::new()
                    };
                    return Ok(self.make_binary_data(&chunk));
                }
                let buf_id = self.buffer_id_of(&buf)?;
                let offset = args
                    .get(1)
                    .and_then(|v| v.as_number())
                    .unwrap_or(0.0);
                if offset < 0.0 || !offset.is_finite() {
                    return Err(LangError::Runtime(
                        "ПотокВПамяти.Прочитать: некорректное смещение в буфере".into(),
                    ));
                }
                let offset = offset as usize;
                let count = match args.get(2) {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        let n = v.as_number().ok_or_else(|| {
                            LangError::Runtime(
                                "ПотокВПамяти.Прочитать: размер должен быть числом".into(),
                            )
                        })?;
                        if n < 0.0 || !n.is_finite() {
                            return Err(LangError::Runtime(
                                "ПотокВПамяти.Прочитать: недопустимый размер".into(),
                            ));
                        }
                        n as usize
                    }
                    _ => {
                        let st = &self.memory_streams[id];
                        let remaining = st.data.len().saturating_sub(st.pos);
                        let room = self
                            .binary_buffers
                            .get(buf_id)
                            .map(|b| b.data.len().saturating_sub(offset))
                            .unwrap_or(0);
                        remaining.min(room)
                    }
                };
                let n = self.stream_read_into_buffer(id, buf_id, offset, count)?;
                Ok(Value::Number(n as f64))
            }
            "записать" | "write" => {
                let source = arg(0);
                let bytes = self.value_bytes(&source).ok_or_else(|| {
                    LangError::Runtime(
                        "ПотокВПамяти.Записать: неподдерживаемый источник данных".into(),
                    )
                })?;
                let src_off = args
                    .get(1)
                    .and_then(|v| v.as_number())
                    .unwrap_or(0.0);
                if src_off < 0.0 || !src_off.is_finite() {
                    return Err(LangError::Runtime(
                        "ПотокВПамяти.Записать: некорректное смещение".into(),
                    ));
                }
                let src_off = src_off as usize;
                if src_off > bytes.len() {
                    return Err(LangError::Runtime(
                        "ПотокВПамяти.Записать: смещение вне данных".into(),
                    ));
                }
                let count = match args.get(2) {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        let n = v.as_number().ok_or_else(|| {
                            LangError::Runtime(
                                "ПотокВПамяти.Записать: размер должен быть числом".into(),
                            )
                        })?;
                        if n < 0.0 || !n.is_finite() {
                            return Err(LangError::Runtime(
                                "ПотокВПамяти.Записать: недопустимый размер".into(),
                            ));
                        }
                        (n as usize).min(bytes.len() - src_off)
                    }
                    _ => bytes.len() - src_off,
                };
                let chunk = bytes[src_off..src_off + count].to_vec();
                self.stream_write_bytes(id, &chunk)?;
                Ok(Value::Undefined)
            }
            _ => Err(LangError::Runtime(format!(
                "метод ПотокВПамяти.{} не поддерживается",
                m
            ))),
        }
    }

    fn call_binary_buffer_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let id = self.buffer_id_of(target)?;
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        let arg_num = |i: usize, label: &str| -> Result<f64, LangError> {
            let v = arg(i);
            let n = v.as_number().ok_or_else(|| {
                LangError::Runtime(format!(
                    "БуферДвоичныхДанных.{}: {} должно быть числом",
                    m, label
                ))
            })?;
            if !n.is_finite() {
                return Err(LangError::Runtime(format!(
                    "БуферДвоичныхДанных.{}: недопустимое число",
                    m
                )));
            }
            Ok(n)
        };
        match m {
            "размер" | "size" => Ok(Value::Number(self.binary_buffers[id].data.len() as f64)),
            "скопировать" | "copy" => {
                let state = self.binary_buffers[id].clone();
                let new_id = self.binary_buffers.len();
                self.binary_buffers.push(state);
                Ok(streaming_marker("БуферДвоичныхДанных", new_id))
            }
            "получить" | "get" => {
                let idx = arg_num(0, "индекс")? as isize;
                let data = &self.binary_buffers[id].data;
                if idx < 0 || idx as usize >= data.len() {
                    return Err(LangError::Runtime(format!(
                        "БуферДвоичныхДанных.Получить: индекс {} вне диапазона (размер {})",
                        idx,
                        data.len()
                    )));
                }
                Ok(Value::Number(data[idx as usize] as f64))
            }
            "установить" | "set" => {
                let idx = arg_num(0, "индекс")? as isize;
                let value = arg_num(1, "значение")?;
                let data = &mut self.binary_buffers[id].data;
                if idx < 0 || idx as usize >= data.len() {
                    return Err(LangError::Runtime(format!(
                        "БуферДвоичныхДанных.Установить: индекс {} вне диапазона (размер {})",
                        idx,
                        data.len()
                    )));
                }
                data[idx as usize] = (value as i64 & 0xFF) as u8;
                Ok(Value::Undefined)
            }
            "вставить" | "insert" => {
                let idx = arg_num(0, "индекс")? as isize;
                let value = arg_num(1, "значение")?;
                let data = &mut self.binary_buffers[id].data;
                if idx < 0 || idx as usize > data.len() {
                    return Err(LangError::Runtime(format!(
                        "БуферДвоичныхДанных.Вставить: индекс {} вне диапазона (размер {})",
                        idx,
                        data.len()
                    )));
                }
                data.insert(idx as usize, (value as i64 & 0xFF) as u8);
                Ok(Value::Undefined)
            }
            "удалить" | "delete" => {
                let idx = arg_num(0, "индекс")? as isize;
                let data = &mut self.binary_buffers[id].data;
                if idx < 0 || idx as usize >= data.len() {
                    return Err(LangError::Runtime(format!(
                        "БуферДвоичныхДанных.Удалить: индекс {} вне диапазона (размер {})",
                        idx,
                        data.len()
                    )));
                }
                data.remove(idx as usize);
                Ok(Value::Undefined)
            }
            "очистить" | "clear" => {
                self.binary_buffers[id].data.clear();
                Ok(Value::Undefined)
            }
            "установитьразмер" | "resize" => {
                let size = arg_num(0, "размер")?;
                if size < 0.0 || size > 100_000_000.0 {
                    return Err(LangError::Runtime(
                        "БуферДвоичныхДанных.УстановитьРазмер: недопустимый размер".into(),
                    ));
                }
                self.binary_buffers[id].data.resize(size as usize, 0);
                Ok(Value::Undefined)
            }
            "прочитать" | "read" => {
                let offset = arg_num(0, "смещение")?;
                if offset < 0.0 {
                    return Err(LangError::Runtime(
                        "БуферДвоичныхДанных.Прочитать: отрицательное смещение".into(),
                    ));
                }
                let offset = offset as usize;
                let data_len = self.binary_buffers[id].data.len();
                if offset > data_len {
                    return Err(LangError::Runtime(
                        "БуферДвоичныхДанных.Прочитать: смещение вне буфера".into(),
                    ));
                }
                let count = match args.get(1) {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        let n = arg_num(1, "количество")?;
                        if n < 0.0 {
                            return Err(LangError::Runtime(
                                "БуферДвоичныхДанных.Прочитать: недопустимое количество"
                                    .into(),
                            ));
                        }
                        (n as usize).min(data_len - offset)
                    }
                    _ => data_len - offset,
                };
                let chunk = self.binary_buffers[id].data[offset..offset + count].to_vec();
                let big = self.binary_buffers[id].big_endian;
                Ok(self.make_binary_buffer_marker(chunk, big))
            }
            "записать" | "write" => {
                let offset = arg_num(0, "смещение")?;
                if offset < 0.0 || offset > 100_000_000.0 {
                    return Err(LangError::Runtime(
                        "БуферДвоичныхДанных.Записать: недопустимое смещение".into(),
                    ));
                }
                let offset = offset as usize;
                let source = arg(1);
                let bytes = self.value_bytes(&source).ok_or_else(|| {
                    LangError::Runtime(
                        "БуферДвоичныхДанных.Записать: неподдерживаемый источник данных"
                            .into(),
                    )
                })?;
                let src_off = args
                    .get(2)
                    .and_then(|v| v.as_number())
                    .unwrap_or(0.0)
                    .max(0.0) as usize;
                if src_off > bytes.len() {
                    return Err(LangError::Runtime(
                        "БуферДвоичныхДанных.Записать: смещение источника вне данных".into(),
                    ));
                }
                let count = match args.get(3) {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        let n = v.as_number().unwrap_or(0.0);
                        if n < 0.0 || !n.is_finite() {
                            return Err(LangError::Runtime(
                                "БуферДвоичныхДанных.Записать: недопустимый размер".into(),
                            ));
                        }
                        (n as usize).min(bytes.len() - src_off)
                    }
                    _ => bytes.len() - src_off,
                };
                let chunk = bytes[src_off..src_off + count].to_vec();
                let data = &mut self.binary_buffers[id].data;
                let end = offset + chunk.len();
                if end > data.len() {
                    data.resize(end, 0);
                }
                data[offset..end].copy_from_slice(&chunk);
                Ok(Value::Undefined)
            }
            "получитьдвоичныеданные" | "getbinarydata" => {
                let data = self.binary_buffers[id].data.clone();
                if args.is_empty()
                    || matches!(args.first(), Some(Value::Undefined) | Some(Value::Null))
                {
                    return Ok(self.make_binary_data(&data));
                }
                let offset = arg_num(0, "смещение")?.max(0.0) as usize;
                if offset > data.len() {
                    return Err(LangError::Runtime(
                        "БуферДвоичныхДанных.ПолучитьДвоичныеДанные: смещение вне буфера"
                            .into(),
                    ));
                }
                let count = match args.get(1) {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        (arg_num(1, "количество")?.max(0.0) as usize)
                            .min(data.len() - offset)
                    }
                    _ => data.len() - offset,
                };
                let chunk = data[offset..offset + count].to_vec();
                Ok(self.make_binary_data(&chunk))
            }
            "прочитатьцелое16" | "прочитатьцелое16беззнака" | "readint16" => {
                let offset = arg_num(0, "смещение")?;
                if offset < 0.0 {
                    return Err(LangError::Runtime("БуферДвоичныхДанных: отрицательное смещение".into()));
                }
                let st = &self.binary_buffers[id];
                let v = read_uint_bytes(&st.data, offset as usize, 2, st.big_endian)
                    .ok_or_else(|| LangError::Runtime(
                        "БуферДвоичныхДанных.ПрочитатьЦелое16: выход за границы буфера".into(),
                    ))?;
                Ok(Value::Number(v as f64))
            }
            "прочитатьцелое32" | "прочитатьцелое32беззнака" | "readint32" => {
                let offset = arg_num(0, "смещение")?;
                if offset < 0.0 {
                    return Err(LangError::Runtime("БуферДвоичныхДанных: отрицательное смещение".into()));
                }
                let st = &self.binary_buffers[id];
                let v = read_uint_bytes(&st.data, offset as usize, 4, st.big_endian)
                    .ok_or_else(|| LangError::Runtime(
                        "БуферДвоичныхДанных.ПрочитатьЦелое32: выход за границы буфера".into(),
                    ))?;
                Ok(Value::Number(v as f64))
            }
            "прочитатьцелое64" | "прочитатьцелое64беззнака" | "readint64" => {
                let offset = arg_num(0, "смещение")?;
                if offset < 0.0 {
                    return Err(LangError::Runtime("БуферДвоичныхДанных: отрицательное смещение".into()));
                }
                let st = &self.binary_buffers[id];
                let v = read_uint_bytes(&st.data, offset as usize, 8, st.big_endian)
                    .ok_or_else(|| LangError::Runtime(
                        "БуферДвоичныхДанных.ПрочитатьЦелое64: выход за границы буфера".into(),
                    ))?;
                Ok(Value::Number(v as f64))
            }
            "прочитатьбайт" | "readbyte" => {
                let offset = arg_num(0, "смещение")?;
                if offset < 0.0 {
                    return Err(LangError::Runtime("БуферДвоичныхДанных: отрицательное смещение".into()));
                }
                let st = &self.binary_buffers[id];
                let b = st
                    .data
                    .get(offset as usize)
                    .copied()
                    .ok_or_else(|| LangError::Runtime(
                        "БуферДвоичныхДанных.ПрочитатьБайт: выход за границы буфера".into(),
                    ))?;
                Ok(Value::Number(b as f64))
            }
            "записатьцелое16" | "writeint16" => {
                let offset = arg_num(0, "смещение")?;
                let value = arg_num(1, "значение")?;
                self.buffer_write_int(id, offset, value, 2, m)
            }
            "записатьцелое32" | "writeint32" => {
                let offset = arg_num(0, "смещение")?;
                let value = arg_num(1, "значение")?;
                self.buffer_write_int(id, offset, value, 4, m)
            }
            "записатьцелое64" | "writeint64" => {
                let offset = arg_num(0, "смещение")?;
                let value = arg_num(1, "значение")?;
                self.buffer_write_int(id, offset, value, 8, m)
            }
            "записатьбайт" | "writebyte" => {
                let offset = arg_num(0, "смещение")?;
                let value = arg_num(1, "значение")?;
                self.buffer_write_int(id, offset, value, 1, m)
            }
            _ => Err(LangError::Runtime(format!(
                "метод БуферДвоичныхДанных.{} не поддерживается",
                m
            ))),
        }
    }

    fn buffer_write_int(
        &mut self,
        id: usize,
        offset: f64,
        value: f64,
        len: usize,
        m: &str,
    ) -> Result<Value, LangError> {
        if offset < 0.0 || !offset.is_finite() || offset > 100_000_000.0 {
            return Err(LangError::Runtime(format!(
                "БуферДвоичныхДанных.{}: недопустимое смещение",
                m
            )));
        }
        let offset = offset as usize;
        let st = &mut self.binary_buffers[id];
        let end = offset + len;
        if end > st.data.len() {
            st.data.resize(end, 0);
        }
        let v = value.trunc() as i64 as u64;
        write_uint_bytes(&mut st.data, offset, v, len, st.big_endian);
        Ok(Value::Undefined)
    }

    // ---- ЧтениеДанных / ЗаписьДанных ---------------------------------------

    fn data_reader_find_marker(
        &self,
        state: &DataReaderState,
        markers: &[String],
    ) -> Option<(usize, usize)> {
        let hay = &state.data[state.pos.min(state.data.len())..];
        let mut best: Option<(usize, usize)> = None;
        for marker in markers {
            if marker.is_empty() {
                continue;
            }
            let needle = encode_text_bytes(marker, &state.encoding)
                .unwrap_or_else(|_| marker.as_bytes().to_vec());
            if needle.is_empty() {
                continue;
            }
            if let Some(pos) = find_subslice(hay, &needle) {
                match best {
                    None => best = Some((pos, needle.len())),
                    Some((bp, bl)) => {
                        if pos < bp || (pos == bp && needle.len() > bl) {
                            best = Some((pos, needle.len()));
                        }
                    }
                }
            }
        }
        best
    }

    fn data_reader_markers_from_value(v: &Value) -> Result<Vec<String>, LangError> {
        match v {
            Value::String(s) => Ok(vec![s.clone()]),
            Value::Array(items) => Ok(items
                .iter()
                .filter_map(|x| match x {
                    Value::String(s) => Some(s.clone()),
                    other => Some(other.to_1c_string()),
                })
                .collect()),
            Value::Undefined | Value::Null => Ok(Vec::new()),
            other => Ok(vec![other.to_1c_string()]),
        }
    }

    fn call_data_reader_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let id = streaming_id(target)
            .filter(|id| *id < self.data_readers.len())
            .ok_or_else(|| LangError::Runtime("объект ЧтениеДанных не найден".into()))?;
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        let ensure_open = |state: &DataReaderState| -> Result<(), LangError> {
            if state.open {
                Ok(())
            } else {
                Err(LangError::Runtime("ЧтениеДанных закрыт".into()))
            }
        };
        match m {
            "закрыть" | "close" => {
                self.data_readers[id].open = false;
                Ok(Value::Undefined)
            }
            "установитькодировку" | "setencoding" => {
                let big = self.data_readers[id].big_endian;
                let enc = encoding_key_from_value(&arg(0), big)
                    .map_err(LangError::Runtime)?
                    .ok_or_else(|| {
                        LangError::Runtime("ЧтениеДанных: не указана кодировка".into())
                    })?;
                self.data_readers[id].encoding = enc;
                Ok(Value::Undefined)
            }
            "установитьпорядокбайтов" | "setbyteorder" => {
                let big = byte_order_big_endian(&arg(0)).ok_or_else(|| {
                    LangError::Runtime("ЧтениеДанных: неверный порядок байтов".into())
                })?;
                self.data_readers[id].big_endian = big;
                Ok(Value::Undefined)
            }
            "пропустить" | "skip" => {
                let n = arg(0).as_number().ok_or_else(|| {
                    LangError::Runtime("ЧтениеДанных.Пропустить: размер должен быть числом".into())
                })?;
                if n < 0.0 || !n.is_finite() {
                    return Err(LangError::Runtime(
                        "ЧтениеДанных.Пропустить: недопустимый размер".into(),
                    ));
                }
                ensure_open(&self.data_readers[id])?;
                let st = &mut self.data_readers[id];
                st.pos = (st.pos + n as usize).min(st.data.len());
                Ok(Value::Undefined)
            }
            "прочитатьбайт" | "readbyte" => {
                ensure_open(&self.data_readers[id])?;
                let st = &mut self.data_readers[id];
                if st.pos >= st.data.len() {
                    return Ok(Value::Undefined);
                }
                let b = st.data[st.pos];
                st.pos += 1;
                Ok(Value::Number(b as f64))
            }
            "прочитатьцелое16" | "прочитатьцелое16беззнака" | "readint16" => {
                self.data_reader_read_int(id, 2)
            }
            "прочитатьцелое32" | "прочитатьцелое32беззнака" | "readint32" => {
                self.data_reader_read_int(id, 4)
            }
            "прочитатьцелое64" | "прочитатьцелое64беззнака" | "readint64" => {
                self.data_reader_read_int(id, 8)
            }
            "прочитатьстроку" | "readline" => {
                ensure_open(&self.data_readers[id])?;
                let encoding = self.data_readers[id].encoding.clone();
                let big = self.data_readers[id].big_endian;
                let unit = if encoding.starts_with("utf-16") { 2 } else { 1 };
                let (line_bytes, sep) = {
                    let st = &self.data_readers[id];
                    let data = &st.data;
                    let len = data.len();
                    let start = st.pos.min(len);
                    let mut i = start;
                    let mut found = false;
                    while i + unit <= len {
                        let is_cr = if unit == 2 {
                            let u = if big {
                                ((data[i] as u16) << 8) | data[i + 1] as u16
                            } else {
                                (data[i] as u16) | ((data[i + 1] as u16) << 8)
                            };
                            u == 13
                        } else {
                            data[i] == b'\r'
                        };
                        let is_lf = if unit == 2 {
                            let u = if big {
                                ((data[i] as u16) << 8) | data[i + 1] as u16
                            } else {
                                (data[i] as u16) | ((data[i + 1] as u16) << 8)
                            };
                            u == 10
                        } else {
                            data[i] == b'\n'
                        };
                        if is_cr || is_lf {
                            found = true;
                            break;
                        }
                        i += unit;
                    }
                    let line_end = if found { i } else { len };
                    let mut sep = String::new();
                    let mut next_pos = line_end;
                    if found {
                        let next_cr_lf = if line_end + unit * 2 <= len {
                            let read_unit = |p: usize| -> u16 {
                                if unit == 2 {
                                    if big {
                                        ((data[p] as u16) << 8) | data[p + 1] as u16
                                    } else {
                                        (data[p] as u16) | ((data[p + 1] as u16) << 8)
                                    }
                                } else {
                                    data[p] as u16
                                }
                            };
                            read_unit(line_end) == 13 && read_unit(line_end + unit) == 10
                        } else {
                            false
                        };
                        if next_cr_lf {
                            sep = "\r\n".to_string();
                            next_pos = line_end + unit * 2;
                        } else {
                            let read_unit = if unit == 2 {
                                if big {
                                    ((data[line_end] as u16) << 8) | data[line_end + 1] as u16
                                } else {
                                    (data[line_end] as u16) | ((data[line_end + 1] as u16) << 8)
                                }
                            } else {
                                data[line_end] as u16
                            };
                            sep = if read_unit == 13 { "\r".into() } else { "\n".into() };
                            next_pos = line_end + unit;
                        }
                    }
                    (data[start..line_end].to_vec(), (sep, next_pos))
                };
                let st = &mut self.data_readers[id];
                let (sep, next_pos) = sep;
                if !sep.is_empty() {
                    st.line_sep = sep;
                }
                st.pos = next_pos;
                Ok(Value::String(decode_text_bytes(&line_bytes, &encoding)))
            }
            "прочитатьвбуфердвоичныхданных" | "readtobinarybuffer" => {
                ensure_open(&self.data_readers[id])?;
                let size = match args.first() {
                    None | Some(Value::Undefined) | Some(Value::Null) => None,
                    Some(v) => {
                        let n = v.as_number().ok_or_else(|| {
                            LangError::Runtime(
                                "ЧтениеДанных.ПрочитатьВБуферДвоичныхДанных: размер должен быть числом"
                                    .into(),
                            )
                        })?;
                        if n < 0.0 || !n.is_finite() {
                            return Err(LangError::Runtime(
                                "ЧтениеДанных.ПрочитатьВБуферДвоичныхДанных: недопустимый размер"
                                    .into(),
                            ));
                        }
                        Some(n as usize)
                    }
                };
                let (chunk, big) = {
                    let st = &mut self.data_readers[id];
                    let remaining = st.data.len().saturating_sub(st.pos);
                    let n = size.unwrap_or(remaining).min(remaining);
                    let chunk = st.data[st.pos..st.pos + n].to_vec();
                    st.pos += n;
                    (chunk, st.big_endian)
                };
                Ok(self.make_binary_buffer_marker(chunk, big))
            }
            "прочитать" | "read" => {
                ensure_open(&self.data_readers[id])?;
                let size = match args.first() {
                    None | Some(Value::Undefined) | Some(Value::Null) => None,
                    Some(v) => {
                        let n = v.as_number().ok_or_else(|| {
                            LangError::Runtime(
                                "ЧтениеДанных.Прочитать: размер должен быть числом".into(),
                            )
                        })?;
                        if n < 0.0 || !n.is_finite() {
                            return Err(LangError::Runtime(
                                "ЧтениеДанных.Прочитать: недопустимый размер".into(),
                            ));
                        }
                        Some(n as usize)
                    }
                };
                let (chunk, found) = {
                    let st = &mut self.data_readers[id];
                    let remaining = st.data.len().saturating_sub(st.pos);
                    let n = size.unwrap_or(remaining).min(remaining);
                    let chunk = st.data[st.pos..st.pos + n].to_vec();
                    let found = st.pos + n < st.data.len();
                    st.pos += n;
                    (chunk, found)
                };
                Ok(self.make_data_read_result_marker(chunk, found))
            }
            "прочитатьдо" | "readuntil" => {
                ensure_open(&self.data_readers[id])?;
                let markers = Self::data_reader_markers_from_value(&arg(0))?;
                let (chunk, found) = {
                    let st = &self.data_readers[id];
                    if let Some((rel_pos, mlen)) = self.data_reader_find_marker(st, &markers) {
                        let start = st.pos;
                        let end = st.pos + rel_pos;
                        (st.data[start..end].to_vec(), Some(end + mlen))
                    } else {
                        let start = st.pos;
                        let end = st.data.len();
                        (st.data[start..end].to_vec(), None)
                    }
                };
                let marker_found = found.is_some();
                let st = &mut self.data_readers[id];
                st.pos = found.unwrap_or(st.data.len());
                Ok(self.make_data_read_result_marker(chunk, marker_found))
            }
            "пропуститьдо" | "skipuntil" => {
                ensure_open(&self.data_readers[id])?;
                let markers = Self::data_reader_markers_from_value(&arg(0))?;
                let new_pos = {
                    let st = &self.data_readers[id];
                    match self.data_reader_find_marker(st, &markers) {
                        Some((rel_pos, mlen)) => Some(st.pos + rel_pos + mlen),
                        None => None,
                    }
                };
                let st = &mut self.data_readers[id];
                st.pos = new_pos.unwrap_or(st.data.len());
                Ok(Value::Undefined)
            }
            "прочитатьсимволы" | "readchars" => {
                ensure_open(&self.data_readers[id])?;
                let count = arg(0).as_number().unwrap_or(0.0);
                if count < 0.0 || !count.is_finite() {
                    return Err(LangError::Runtime(
                        "ЧтениеДанных.ПрочитатьСимволы: недопустимое количество".into(),
                    ));
                }
                let count = count as usize;
                let st = &self.data_readers[id];
                let remaining = if st.pos < st.data.len() {
                    decode_text_bytes(&st.data[st.pos..], &st.encoding)
                } else {
                    String::new()
                };
                let out: String = remaining.chars().take(count).collect();
                let consumed = encode_text_bytes(&out, &st.encoding)
                    .map(|b| b.len())
                    .unwrap_or(0);
                let st = &mut self.data_readers[id];
                st.pos = (st.pos + consumed).min(st.data.len());
                Ok(Value::String(out))
            }
            "исходныйпоток" | "sourcestream" => Ok(self.data_readers[id]
                .source_stream
                .clone()
                .unwrap_or(Value::Undefined)),
            "копироватьв" | "copyto" => {
                ensure_open(&self.data_readers[id])?;
                let destination = arg(0);
                let kind = marker_kind(&destination).unwrap_or("");
                if !names_eq(kind, "ЗаписьДанных") {
                    return Err(LangError::Runtime(
                        "ЧтениеДанных.КопироватьВ: ожидался объект ЗаписьДанных".into(),
                    ));
                }
                let writer_id = streaming_id(&destination)
                    .filter(|x| *x < self.data_writers.len())
                    .ok_or_else(|| {
                        LangError::Runtime("объект ЗаписьДанных не найден".into())
                    })?;
                let remaining = self.data_readers[id].data.len().saturating_sub(self.data_readers[id].pos);
                let count = match args.get(1) {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        let n = v.as_number().ok_or_else(|| {
                            LangError::Runtime(
                                "ЧтениеДанных.КопироватьВ: размер должен быть числом".into(),
                            )
                        })?;
                        if n < 0.0 || !n.is_finite() {
                            return Err(LangError::Runtime(
                                "ЧтениеДанных.КопироватьВ: недопустимый размер".into(),
                            ));
                        }
                        (n as usize).min(remaining)
                    }
                    _ => remaining,
                };
                let chunk = {
                    let st = &mut self.data_readers[id];
                    let chunk = st.data[st.pos..st.pos + count].to_vec();
                    st.pos += count;
                    chunk
                };
                self.data_writer_write_bytes(writer_id, &chunk)?;
                Ok(Value::Undefined)
            }
            "скопировать" | "copy" => {
                let state = self.data_readers[id].clone();
                let new_id = self.data_readers.len();
                self.data_readers.push(state);
                Ok(streaming_marker("ЧтениеДанных", new_id))
            }
            _ => Err(LangError::Runtime(format!(
                "метод ЧтениеДанных.{} не поддерживается",
                m
            ))),
        }
    }

    fn data_reader_read_int(&mut self, id: usize, len: usize) -> Result<Value, LangError> {
        let st = &mut self.data_readers[id];
        if !st.open {
            return Err(LangError::Runtime("ЧтениеДанных закрыт".into()));
        }
        let v = read_uint_bytes(&st.data, st.pos, len, st.big_endian).ok_or_else(|| {
            LangError::Runtime(format!(
                "ЧтениеДанных: недостаточно данных для чтения {} байт",
                len
            ))
        })?;
        st.pos += len;
        Ok(Value::Number(v as f64))
    }

    fn call_data_read_result_method(
        &mut self,
        target: &Value,
        m: &str,
        _args: &[Value],
    ) -> Result<Value, LangError> {
        let id = streaming_id(target)
            .filter(|id| *id < self.data_read_results.len())
            .ok_or_else(|| {
                LangError::Runtime("результат чтения данных не найден".into())
            })?;
        match m {
            "получитьдвоичныеданные" | "getbinarydata" => {
                let data = self.data_read_results[id].data.clone();
                Ok(self.make_binary_data(&data))
            }
            "открытьпотокдлячтения" | "openreadstream" => {
                let data = self.data_read_results[id].data.clone();
                Ok(self.make_memory_stream_marker(data, 0))
            }
            "получитьбуфердвоичныхданных" | "getbinarybuffer" => {
                let data = self.data_read_results[id].data.clone();
                Ok(self.make_binary_buffer_marker(data, false))
            }
            "скопировать" | "copy" => {
                let state = self.data_read_results[id].clone();
                let new_id = self.data_read_results.len();
                self.data_read_results.push(state);
                Ok(streaming_marker("РезультатЧтенияДанных", new_id))
            }
            _ => Err(LangError::Runtime(format!(
                "метод РезультатЧтенияДанных.{} не поддерживается",
                m
            ))),
        }
    }

    fn call_data_writer_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let id = streaming_id(target)
            .filter(|id| *id < self.data_writers.len())
            .ok_or_else(|| LangError::Runtime("объект ЗаписьДанных не найден".into()))?;
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        let big = self.data_writers[id].big_endian;
        let default_encoding = self.data_writers[id].encoding.clone();
        match m {
            "закрыть" | "close" => {
                self.data_writers[id].open = false;
                Ok(Value::Undefined)
            }
            "записать" | "write" => {
                let bytes = self.value_bytes(&arg(0)).ok_or_else(|| {
                    LangError::Runtime(
                        "ЗаписьДанных.Записать: неподдерживаемый источник данных".into(),
                    )
                })?;
                self.data_writer_write_bytes(id, &bytes)?;
                Ok(Value::Undefined)
            }
            "записатьбуфердвоичныхданных" | "writebinarybuffer" => {
                let bid = self.buffer_id_of(&arg(0))?;
                let bytes = self.binary_buffers[bid].data.clone();
                self.data_writer_write_bytes(id, &bytes)?;
                Ok(Value::Undefined)
            }
            "записатьстроку" | "writestring" | "записатьсимволы" | "writechars" => {
                let text = arg(0).to_1c_string();
                let enc = match args.get(1) {
                    Some(v) if !matches!(v, Value::Undefined | Value::Null) => {
                        encoding_key_from_value(v, big)
                            .map_err(LangError::Runtime)?
                            .unwrap_or_else(|| default_encoding.clone())
                    }
                    _ => default_encoding.clone(),
                };
                let bytes = encode_text_bytes(&text, &enc).map_err(|e| {
                    LangError::Runtime(format!("ЗаписьДанных.ЗаписатьСтроку: {}", e))
                })?;
                self.data_writer_write_bytes(id, &bytes)?;
                Ok(Value::Undefined)
            }
            "записатьбайт" | "writebyte" => {
                let n = arg(0).as_number().ok_or_else(|| {
                    LangError::Runtime("ЗаписьДанных.ЗаписатьБайт: значение должно быть числом".into())
                })?;
                let b = [(n.trunc() as i64 & 0xFF) as u8];
                self.data_writer_write_bytes(id, &b)?;
                Ok(Value::Undefined)
            }
            "записатьцелое16" | "writeint16" => {
                let v = self.data_writer_number(&arg(0), "ЗаписатьЦелое16")?;
                let mut buf = [0u8; 2];
                write_uint_bytes(&mut buf, 0, v, 2, big);
                self.data_writer_write_bytes(id, &buf)?;
                Ok(Value::Undefined)
            }
            "записатьцелое32" | "writeint32" => {
                let v = self.data_writer_number(&arg(0), "ЗаписатьЦелое32")?;
                let mut buf = [0u8; 4];
                write_uint_bytes(&mut buf, 0, v, 4, big);
                self.data_writer_write_bytes(id, &buf)?;
                Ok(Value::Undefined)
            }
            "записатьцелое64" | "writeint64" => {
                let v = self.data_writer_number(&arg(0), "ЗаписатьЦелое64")?;
                let mut buf = [0u8; 8];
                write_uint_bytes(&mut buf, 0, v, 8, big);
                self.data_writer_write_bytes(id, &buf)?;
                Ok(Value::Undefined)
            }
            "скопировать" | "copy" => {
                let state = self.data_writers[id].clone();
                let new_id = self.data_writers.len();
                self.data_writers.push(state);
                Ok(streaming_marker("ЗаписьДанных", new_id))
            }
            _ => Err(LangError::Runtime(format!(
                "метод ЗаписьДанных.{} не поддерживается",
                m
            ))),
        }
    }

    fn data_writer_number(&self, v: &Value, label: &str) -> Result<u64, LangError> {
        let n = v.as_number().ok_or_else(|| {
            LangError::Runtime(format!(
                "ЗаписьДанных.{}: значение должно быть числом",
                label
            ))
        })?;
        if !n.is_finite() {
            return Err(LangError::Runtime(format!(
                "ЗаписьДанных.{}: недопустимое число",
                label
            )));
        }
        Ok(n.trunc() as i64 as u64)
    }

    // ---- ЧтениеHTML / ЗаписьHTML -------------------------------------------

    fn call_html_reader_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let id = streaming_id(target)
            .filter(|id| *id < self.html_readers.len())
            .ok_or_else(|| LangError::Runtime("объект ЧтениеHTML не найден".into()))?;
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        match m {
            "установитьстроку" | "setstring" => {
                self.html_readers[id] = arg(0).to_1c_string();
                Ok(Value::Undefined)
            }
            "открытьфайл" | "openfile" => {
                let path = Self::file_path_text(&arg(0))
                    .unwrap_or_else(|| arg(0).to_1c_string());
                let text = std::fs::read_to_string(&path).map_err(|e| {
                    LangError::Runtime(format!("ЧтениеHTML.ОткрытьФайл {}: {}", path, e))
                })?;
                self.html_readers[id] = text;
                Ok(Value::Undefined)
            }
            "закрыть" | "close" => Ok(Value::Undefined),
            "скопировать" | "copy" => Ok(target.clone()),
            _ => Err(LangError::Runtime(format!(
                "метод ЧтениеHTML.{} не поддерживается",
                m
            ))),
        }
    }

    fn call_html_writer_method(
        &mut self,
        target: &Value,
        m: &str,
        args: &[Value],
    ) -> Result<Value, LangError> {
        let id = streaming_id(target)
            .filter(|id| *id < self.html_writers.len())
            .ok_or_else(|| LangError::Runtime("объект ЗаписьHTML не найден".into()))?;
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        match m {
            "установитьстроку" | "setstring" => {
                self.html_writers[id].clear();
                Ok(Value::Undefined)
            }
            "закрыть" | "close" => Ok(Value::String(self.html_writers[id].clone())),
            "записать" | "write" => {
                self.html_writers[id].push_str(&value_text_plain(&arg(0)));
                Ok(Value::Undefined)
            }
            "скопировать" | "copy" => Ok(target.clone()),
            _ => Err(LangError::Runtime(format!(
                "метод ЗаписьHTML.{} не поддерживается",
                m
            ))),
        }
    }

    fn call_method(&mut self, target: &Value, name: &str, args: &[Value]) -> Result<Value, LangError> {
        let m = norm(name);
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Undefined);
        match target {
            Value::String(s) => match m.as_str() {
                "врег" | "upper" => Ok(Value::String(s.to_uppercase())),
                "нрег" | "lower" => Ok(Value::String(s.to_lowercase())),
                "сокрлп" | "trim" => Ok(Value::String(s.trim().to_string())),
                "сокрл" | "triml" => Ok(Value::String(s.trim_start().to_string())),
                "сокрп" | "trimr" => Ok(Value::String(s.trim_end().to_string())),
                "пустаястрока" | "isblankstring" => Ok(Value::Bool(s.trim().is_empty())),
                "стрдлина" | "длина" | "len" | "length" => {
                    Ok(Value::Number(s.chars().count() as f64))
                }
                "сравнить" | "compare" => {
                    let other = arg(0).to_1c_string();
                    let ord = match s.cmp(&other) {
                        std::cmp::Ordering::Less => -1.0,
                        std::cmp::Ordering::Equal => 0.0,
                        std::cmp::Ordering::Greater => 1.0,
                    };
                    Ok(Value::Number(ord))
                }
                "разделить" | "split" => {
                    let sep = arg(0).to_1c_string();
                    let include_empty = args
                        .get(1)
                        .map(|v| match v {
                            Value::Undefined => true,
                            other => other.truthy(),
                        })
                        .unwrap_or(true);
                    Ok(str_split(s, &sep, include_empty))
                }
                "лев" | "left" => {
                    let n = arg(0).as_number().unwrap_or(0.0).max(0.0) as usize;
                    Ok(Value::String(s.chars().take(n).collect()))
                }
                "прав" | "right" => {
                    let n = arg(0).as_number().unwrap_or(0.0).max(0.0) as usize;
                    let count = s.chars().count();
                    Ok(Value::String(s.chars().skip(count.saturating_sub(n)).collect()))
                }
                "сред" | "mid" => {
                    let start = arg(0).as_number().unwrap_or(1.0) as isize;
                    let len = arg(1).as_number().unwrap_or(0.0).max(0.0) as usize;
                    let chars: Vec<char> = s.chars().collect();
                    let from = (start - 1).max(0) as usize;
                    Ok(Value::String(chars.into_iter().skip(from).take(len).collect()))
                }
                "найти" | "find" => {
                    let needle = arg(0).to_1c_string();
                    let from = arg(1).as_number().map(|n| (n.max(1.0) as usize) - 1).unwrap_or(0);
                    let chars: Vec<char> = s.chars().collect();
                    if from > chars.len() {
                        return Ok(Value::Number(0.0));
                    }
                    let tail: String = chars[from..].iter().collect();
                    match tail.find(&needle) {
                        Some(byte_pos) => {
                            let char_pos = tail[..byte_pos].chars().count();
                            Ok(Value::Number((from + char_pos + 1) as f64))
                        }
                        None => Ok(Value::Number(0.0)),
                    }
                }
                "заменить" | "replace" => {
                    let what = arg(0).to_1c_string();
                    let with = arg(1).to_1c_string();
                    Ok(Value::String(s.replace(&what, &with)))
                }
                _ => Err(LangError::Runtime(format!("метод строки {} не поддерживается", name))),
            },
            Value::Array(a) => match m.as_str() {
                "количество" | "count" => Ok(Value::Number(a.len() as f64)),
                "получить" | "get" | "элемент" | "item" => {
                    let i = arg(0).as_number().unwrap_or(-1.0) as isize;
                    if i < 0 || i as usize >= a.len() {
                        return Err(LangError::Runtime("индекс вне границ массива".into()));
                    }
                    Ok(a[i as usize].clone())
                }
                "найти" | "find" => {
                    let value = arg(0);
                    let pos = a
                        .iter()
                        .position(|x| *x == value)
                        .map(|i| i as f64)
                        .unwrap_or(-1.0);
                    Ok(Value::Number(pos))
                }
                "вграница" | "upperbound" | "граница" => Ok(Value::Number(a.len() as f64 - 1.0)),
                "скопировать" | "copy" => Ok(target.clone()),
                _ => Err(LangError::Runtime(format!("метод массива {} не поддерживается", name))),
            },
            Value::Structure(s) => {
                if let Some(kind) = s.get(MARKER_KEY).and_then(|v| v.as_str()) {
                    let own = s.get(NAME_KEY).and_then(|v| v.as_str()).unwrap_or("").to_string();
                    return match norm(kind).as_str() {
                        "описаниетипов" => match m.as_str() {
                            "типы" | "types" => Ok(Value::Array(
                                Self::type_description_types(target)
                                    .into_iter()
                                    .map(Value::String)
                                    .collect(),
                            )),
                            "привестизначение" | "cast" => {
                                let value = arg(0);
                                let types = Self::type_description_types(target);
                                if types.is_empty() {
                                    Ok(value)
                                } else if types
                                    .iter()
                                    .any(|t| names_eq(t, &self.value_type_name(&value)))
                                {
                                    Ok(value)
                                } else {
                                    Ok(self.coerce_to_type(value, &types[0]))
                                }
                            }
                            "содержиттип" | "containstype" => {
                                let wanted = canonical_type_name(&arg(0).to_1c_string());
                                let types = Self::type_description_types(target);
                                Ok(Value::Bool(types.iter().any(|t| names_eq(t, &wanted))))
                            }
                            "квалификаторыстроки" | "квалификаторычисла"
                            | "квалификаторыдаты" => Ok(marker_object("Квалификаторы")),
                            _ => Err(LangError::Runtime(format!(
                                "метод ОписаниеТипов.{} не поддерживается",
                                name
                            ))),
                        },
                        "списокзначений" | "valuelist" => {
                            self.call_list_method(target, m.as_str(), args)
                        }
                        "элементсписказначений" | "valuelistelement" => match m.as_str() {
                            "скопировать" | "copy" => Ok(target.clone()),
                            _ => Err(LangError::Runtime(format!(
                                "метод ЭлементСпискаЗначений.{} не поддерживается",
                                name
                            ))),
                        },
                        "деревозначений" | "valuetree" => {
                            self.call_tree_method(target, m.as_str(), args)
                        }
                        "строкадеревазначений" | "valuetreerow" => {
                            self.call_tree_row_method(target, m.as_str(), args)
                        }
                        "строкидеревазначений" | "valuetreerows" => {
                            self.call_tree_rows_method(target, m.as_str(), args)
                        }
                        "колонкидеревазначений" | "valuetreecolumns" => {
                            self.call_tree_columns_method(target, m.as_str(), args)
                        }
                        "уникальныйидентификатор" => match m.as_str() {
                            "сравнить" | "compare" => {
                                let own = uuid_text(target).unwrap_or_default();
                                let other = match &arg(0) {
                                    Value::Structure(_) if uuid_text(&arg(0)).is_some() => {
                                        uuid_text(&arg(0)).unwrap_or_default()
                                    }
                                    other => normalize_uuid_text(&other.to_1c_string())
                                        .unwrap_or_else(|| other.to_1c_string().to_lowercase()),
                                };
                                let ord = match own.cmp(&other) {
                                    std::cmp::Ordering::Less => -1.0,
                                    std::cmp::Ordering::Equal => 0.0,
                                    std::cmp::Ordering::Greater => 1.0,
                                };
                                Ok(Value::Number(ord))
                            }
                            "получитьбайты" | "getbytes" => {
                                let own = uuid_text(target).unwrap_or_default();
                                let hex: String = own.chars().filter(|c| *c != '-').collect();
                                let mut bytes = Vec::new();
                                let chars: Vec<char> = hex.chars().collect();
                                let mut i = 0;
                                while i + 1 < chars.len() {
                                    let pair: String = chars[i..i + 2].iter().collect();
                                    if let Ok(b) = u8::from_str_radix(&pair, 16) {
                                        bytes.push(Value::Number(b as f64));
                                    }
                                    i += 2;
                                }
                                Ok(Value::Array(bytes))
                            }
                            "скопировать" | "copy" => Ok(target.clone()),
                            "освободить" | "release" => Ok(Value::Undefined),
                            _ => Err(LangError::Runtime(format!(
                                "метод УникальныйИдентификатор.{} не поддерживается",
                                name
                            ))),
                        },
                        "фиксированнаяструктура" | "fixedstructure" => match m.as_str() {
                            "количество" | "count" => Ok(Value::Number(
                                s.keys().filter(|k| !k.starts_with('\u{1}')).count() as f64,
                            )),
                            "свойство" | "property" => {
                                let key = arg(0).to_1c_string();
                                Ok(Value::Bool(
                                    s.keys()
                                        .any(|k| !k.starts_with('\u{1}') && names_eq(k, &key)),
                                ))
                            }
                            "получить" | "get" => {
                                let key = arg(0).to_1c_string();
                                Ok(s
                                    .iter()
                                    .find(|(k, _)| {
                                        !k.starts_with('\u{1}') && names_eq(k, &key)
                                    })
                                    .map(|(_, v)| v.clone())
                                    .unwrap_or(Value::Undefined))
                            }
                            "скопировать" | "copy" => Ok(target.clone()),
                            "вставить" | "insert" | "удалить" | "delete" | "очистить"
                            | "clear" | "заполнить" | "fill" => Err(LangError::Runtime(
                                "ФиксированнаяСтруктура: изменение невозможно".into(),
                            )),
                            _ => Err(LangError::Runtime(format!(
                                "метод ФиксированнойСтруктуры.{} не поддерживается",
                                name
                            ))),
                        },
                        "менеджервременныхтаблиц" | "temptablesmanager" => match m.as_str() {
                            "закрыть" | "close" => {
                                let id = streaming_id(target).ok_or_else(|| {
                                    LangError::Runtime(
                                        "менеджер временных таблиц не найден".into(),
                                    )
                                })?;
                                if let Some(state) = self.temp_table_managers.get_mut(id) {
                                    state.history.clear();
                                }
                                Ok(Value::Undefined)
                            }
                            "скопировать" | "copy" => {
                                let id = streaming_id(target).ok_or_else(|| {
                                    LangError::Runtime(
                                        "менеджер временных таблиц не найден".into(),
                                    )
                                })?;
                                let state = self
                                    .temp_table_managers
                                    .get(id)
                                    .cloned()
                                    .unwrap_or_default();
                                let new_id = self.temp_table_managers.len();
                                self.temp_table_managers.push(state);
                                Ok(self.temp_manager_marker(new_id))
                            }
                            _ => Err(LangError::Runtime(format!(
                                "метод МенеджерВременныхТаблиц.{} не поддерживается",
                                name
                            ))),
                        },
                        "чтениетекста" | "textreader" => {
                            self.call_text_reader_method(target, m.as_str(), args)
                        }
                        "записьтекста" | "textwriter" => {
                            self.call_text_writer_method(target, m.as_str(), args)
                        }
                        "перечисление" => match m.as_str() {
                            "значения" | "values" => {
                                let mut vals = Vec::new();
                                if let Some(db) = &self.db {
                                    if let Some(list) = db
                                        .enumerations
                                        .iter()
                                        .find(|(k, _)| names_eq(k, &own))
                                        .map(|(_, v)| v)
                                    {
                                        if !list.is_empty() {
                                            vals.extend(list.iter().cloned());
                                        }
                                    }
                                }
                                Ok(Value::Array(vals))
                            }
                            _ => self.call_manager_with_builtins(
                                ObjectKind::Enumeration,
                                &own,
                                name,
                                args,
                            ),
                        },
                        "константа" | "константаменеджерзначения" => match m.as_str() {
                            "получить" | "get" => self.marker_property_of(s, "Значение"),
                            "установить" | "set" => {
                                let value = arg(0);
                                let db = self.require_db_mut()?;
                                let key = db
                                    .constants
                                    .keys()
                                    .find(|k| names_eq(k, &own))
                                    .cloned()
                                    .unwrap_or_else(|| own.clone());
                                db.constants.insert(key, value);
                                Ok(Value::Undefined)
                            }
                            _ => self.call_manager_module_exported(
                                ObjectKind::Constant,
                                &own,
                                name,
                                args,
                            ),
                        },
                        "менеджеррегистрасведений" => match m.as_str() {
                            "создатьнаборзаписей" | "createrecordset" => {
                                let mut set = BTreeMap::new();
                                set.insert(MARKER_KEY.to_string(), Value::String("НаборЗаписей".into()));
                                set.insert(NAME_KEY.to_string(), Value::String(own.clone()));
                                set.insert(ITEMS_KEY.to_string(), Value::Array(Vec::new()));
                                set.insert("Отбор".to_string(), Value::Structure(BTreeMap::new()));
                                Ok(Value::Structure(set))
                            }
                            "создатьменеджерзаписи" | "createrecordmanager" => {
                                Ok(self.new_record_manager_marker(&own, ObjectKind::InformationRegister))
                            }
                            "выбрать" | "select" => self.register_choose(&own, false),
                            "получить" | "get" => self.register_get(&own, false),
                            _ => self.call_manager_with_builtins(
                                ObjectKind::InformationRegister,
                                &own,
                                name,
                                args,
                            ),
                        },
                        "менеджеррегистранакопления" => match m.as_str() {
                            "создатьнаборзаписей" | "createrecordset" => {
                                let mut set = BTreeMap::new();
                                set.insert(MARKER_KEY.to_string(), Value::String("НаборЗаписей".into()));
                                set.insert(NAME_KEY.to_string(), Value::String(own.clone()));
                                set.insert(
                                    NAME_KEY.to_string() + "_kind",
                                    Value::String("accumulation".into()),
                                );
                                set.insert(ITEMS_KEY.to_string(), Value::Array(Vec::new()));
                                set.insert("Отбор".to_string(), Value::Structure(BTreeMap::new()));
                                Ok(Value::Structure(set))
                            }
                            "создатьменеджерзаписи" | "createrecordmanager" => {
                                Ok(self.new_record_manager_marker(&own, ObjectKind::AccumulationRegister))
                            }
                            "выбрать" | "select" => self.register_choose(&own, true),
                            "получить" | "get" => self.register_get(&own, true),
                            _ => self.call_manager_with_builtins(
                                ObjectKind::AccumulationRegister,
                                &own,
                                name,
                                args,
                            ),
                        },
                        "менеджеррегистрабухгалтерии" => match m.as_str() {
                            "создатьнаборзаписей" | "createrecordset" => {
                                let mut set = BTreeMap::new();
                                set.insert(MARKER_KEY.to_string(), Value::String("НаборЗаписей".into()));
                                set.insert(NAME_KEY.to_string(), Value::String(own.clone()));
                                set.insert(
                                    NAME_KEY.to_string() + "_kind",
                                    Value::String("accounting".into()),
                                );
                                set.insert(ITEMS_KEY.to_string(), Value::Array(Vec::new()));
                                set.insert("Отбор".to_string(), Value::Structure(BTreeMap::new()));
                                Ok(Value::Structure(set))
                            }
                            "создатьменеджерзаписи" | "createrecordmanager" => {
                                Ok(self.new_record_manager_marker(&own, ObjectKind::AccountingRegister))
                            }
                            "выбрать" | "select" => self.accounting_register_choose(&own),
                            "получить" | "get" => {
                                let rows = self.accounting_register_choose(&own)?;
                                if let Value::Array(items) = rows {
                                    Ok(items.into_iter().next().unwrap_or(Value::Undefined))
                                } else {
                                    Ok(Value::Undefined)
                                }
                            }
                            _ => self.call_manager_with_builtins(
                                ObjectKind::AccountingRegister,
                                &own,
                                name,
                                args,
                            ),
                        },
                        "менеджеробъекта" => {
                            let collection = s
                                .get(OBJ_KIND_KEY)
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let Some(kind) = Self::metadata_kind_for_collection(collection)
                            else {
                                return Err(LangError::Runtime(format!(
                                    "менеджер объекта {} не поддерживается: {}",
                                    own, name
                                )));
                            };
                            self.call_manager_with_builtins(kind, &own, name, args)
                        }
                        "планыобмена" | "exchangeplans" => match m.as_str() {
                            "главныйузел" | "mainnode" => Ok(Value::Undefined),
                            "этотузел" | "thisnode" => Ok(Value::Undefined),
                            _ => Err(LangError::Runtime(format!(
                                "метод ПланыОбмена.{} не поддерживается",
                                name
                            ))),
                        },
                        "фабрикаxdto" | "фабрикахдто" | "xdtofactory" => match m.as_str() {
                            "тип" | "type" => {
                                let uri = match arg(0) {
                                    Value::Structure(p)
                                        if is_marker(
                                            &Value::Structure(p.clone()),
                                            "ПакетXDTO",
                                        ) =>
                                    {
                                        p.get("URI")
                                            .or_else(|| p.get("ПространствоИмен"))
                                            .map(|v| v.to_1c_string())
                                            .unwrap_or_default()
                                    }
                                    other => other.to_1c_string(),
                                };
                                let type_name = arg(1).to_1c_string();
                                Ok(make_xdto_type(&uri, &type_name))
                            }
                            "пакет" | "package" => {
                                let uri = arg(0).to_1c_string();
                                Ok(make_xdto_package(&uri))
                            }
                            "создать" | "create" => {
                                let (uri, type_name) = match arg(0) {
                                    Value::Structure(t)
                                        if t.get(MARKER_KEY)
                                            .and_then(|v| v.as_str())
                                            .map(|k| names_eq(k, "ТипXDTO"))
                                            .unwrap_or(false) =>
                                    {
                                        (
                                            t.get("ПространствоИмен")
                                                .or_else(|| t.get("URI"))
                                                .map(|v| v.to_1c_string())
                                                .unwrap_or_default(),
                                            t.get("ИмяТипа")
                                                .or_else(|| t.get("Имя"))
                                                .map(|v| v.to_1c_string())
                                                .unwrap_or_default(),
                                        )
                                    }
                                    other => (String::new(), other.to_1c_string()),
                                };
                                Ok(make_xdto_object(&uri, &type_name, args.get(1).cloned()))
                            }
                            "объектпоименитипа" | "объектпопоименитипа"
                            | "objectbytypename" => {
                                let uri = arg(0).to_1c_string();
                                let type_name = arg(1).to_1c_string();
                                Ok(make_xdto_object(&uri, &type_name, args.get(2).cloned()))
                            }
                            "прочитатьxml" | "readxml" => {
                                xdto_read_xml(&self.xml_source_value(&arg(0)))
                            }
                            "записатьxml" | "writexml" => {
                                let value = arg(1);
                                let root = args.get(2).map(|v| v.to_1c_string());
                                Ok(Value::String(xdto_write_xml(
                                    &value,
                                    root.as_deref().unwrap_or("Объект"),
                                )))
                            }
                            _ => Err(LangError::Runtime(format!(
                                "метод ФабрикаXDTO.{} не поддерживается",
                                name
                            ))),
                        },
                        "сериализаторxdto" | "сериализаторхдто" | "xdtoserializer" => {
                            match m.as_str() {
                                "записатьxdto" | "writexdto" => {
                                    let value = arg(0);
                                    if let Value::Structure(ref obj) = value {
                                        if obj
                                            .get(MARKER_KEY)
                                            .and_then(|v| v.as_str())
                                            .map(|k| names_eq(k, "ОбъектXDTO"))
                                            .unwrap_or(false)
                                        {
                                            return Ok(value);
                                        }
                                    }
                                    let (uri, type_name) = match &value {
                                        Value::Structure(inner) => (
                                            inner
                                                .get("ПространствоИмен")
                                                .map(|v| v.to_1c_string())
                                                .unwrap_or_default(),
                                            inner
                                                .get("ИмяТипа")
                                                .map(|v| v.to_1c_string())
                                                .unwrap_or_else(|| "Структура".into()),
                                        ),
                                        _ => (String::new(), "Значение".into()),
                                    };
                                    Ok(make_xdto_object(&uri, &type_name, Some(value)))
                                }
                                "прочитатьxdto" | "readxdto" => {
                                    let value = arg(0);
                                    if let Value::Structure(obj) = &value {
                                        if obj
                                            .get(MARKER_KEY)
                                            .and_then(|v| v.as_str())
                                            .map(|k| names_eq(k, "ОбъектXDTO"))
                                            .unwrap_or(false)
                                        {
                                            if let Some(inner) = obj.get(XDTO_VALUE_KEY) {
                                                if !matches!(inner, Value::Undefined) {
                                                    return Ok(inner.clone());
                                                }
                                            }
                                            let mut result = BTreeMap::new();
                                            for (k, v) in obj {
                                                if !k.starts_with('\u{1}') {
                                                    result.insert(k.clone(), v.clone());
                                                }
                                            }
                                            return Ok(Value::Structure(result));
                                        }
                                    }
                                    Ok(value)
                                }
                                "прочитатьxml" | "readxml" => {
                                xdto_read_xml(&self.xml_source_value(&arg(0)))
                            }
                                "записатьxml" | "writexml" => {
                                    let value = arg(1);
                                    let root = args.get(2).map(|v| v.to_1c_string());
                                    Ok(Value::String(xdto_write_xml(
                                        &value,
                                        root.as_deref().unwrap_or("Объект"),
                                    )))
                                }
                                "xmlтипзнч" | "xmltypeof" => {
                                    Ok(self.xml_type_of_value(&arg(0)))
                                }
                                "записатьjson" | "writejson" => {
                                    let value = if args.len() >= 2 { arg(1) } else { arg(0) };
                                    Ok(Value::String(json_write(&value)))
                                }
                                "прочитатьjson" | "readjson" => {
                                    let text = self
                                        .json_reader_text_of(&arg(0))
                                        .unwrap_or_else(|| arg(0).to_1c_string());
                                    match json_parse(text.trim()) {
                                        Some(value) => Ok(value),
                                        None => Err(LangError::Runtime(
                                            "СериализаторXDTO.ПрочитатьJSON: некорректный JSON"
                                                .into(),
                                        )),
                                    }
                                }
                                "записатьдатуjson" | "writedatejson" => {
                                    let date = if args.len() >= 2 { arg(1) } else { arg(0) };
                                    Ok(Value::String(xml_string(&date)))
                                }
                                _ => Err(LangError::Runtime(format!(
                                    "метод СериализаторXDTO.{} не поддерживается",
                                    name
                                ))),
                            }
                        }
                        "объектxdto" | "объектхдто" => match m.as_str() {
                            "получитьсвойство" | "getproperty" => {
                                let prop_name = arg(0).to_1c_string();
                                Ok(xdto_lookup_property(s, &prop_name)
                                    .unwrap_or(Value::Undefined))
                            }
                            "тип" | "type" => {
                                if let Some(t) = s.get("Тип") {
                                    return Ok(t.clone());
                                }
                                let uri = s
                                    .get("ПространствоИмен")
                                    .map(|v| v.to_1c_string())
                                    .unwrap_or_default();
                                let type_name = s
                                    .get("ИмяТипа")
                                    .map(|v| v.to_1c_string())
                                    .unwrap_or_default();
                                Ok(make_xdto_type(&uri, &type_name))
                            }
                            "скопировать" | "copy" => Ok(target.clone()),
                            _ => {
                                // Direct property access through a method-like
                                // call is not valid BSL, but returning the
                                // property value keeps modeled scripts alive.
                                if let Some(v) = xdto_lookup_property(s, name) {
                                    Ok(v)
                                } else {
                                    Err(LangError::Runtime(format!(
                                        "метод ОбъектXDTO.{} не поддерживается",
                                        name
                                    )))
                                }
                            }
                        },
                        "типxdto" | "типхдто" => match m.as_str() {
                            "имя" | "name" => Ok(arg(0)),
                            "скопировать" | "copy" => Ok(target.clone()),
                            _ => Ok(Value::Undefined),
                        },
                        "пакетxdto" | "пакетхдто" => match m.as_str() {
                            "тип" | "type" => {
                                let uri = s
                                    .get("URI")
                                    .map(|v| v.to_1c_string())
                                    .unwrap_or_default();
                                let type_name = arg(0).to_1c_string();
                                Ok(make_xdto_type(&uri, &type_name))
                            }
                            _ => Ok(Value::Undefined),
                        },
                        "наборзаписей" => match m.as_str() {
                            "записать" | "write" => self.write_record_set_marker(s),
                            "прочитать" | "read" | "очистить" | "clear" => Ok(Value::Undefined),
                            _ => Err(LangError::Runtime(format!(
                                "метод набора записей {} не поддерживается: {}",
                                own, name
                            ))),
                        },
                        "менеджерзаписи" => match m.as_str() {
                            "записать" | "write" => self.write_register_manager_marker(s),
                            "прочитать" | "read" => Ok(Value::Undefined),
                            _ => Err(LangError::Runtime(format!(
                                "метод менеджера записи {} не поддерживается: {}",
                                own, name
                            ))),
                        },
                        "метаданные" => match m.as_str() {
                            "найтипополномуимени" | "findbyfullname" => {
                                self.metadata_find_full(&arg(0).to_1c_string())
                            }
                            _ => Err(LangError::Runtime(format!(
                                "метод Метаданные.{} не поддерживается",
                                name
                            ))),
                        },
                        "объектметаданных" => match m.as_str() {
                            "скопировать" | "copy" => Ok(target.clone()),
                            "получитьмакет" | "getlayout" => {
                                Ok(self.make_layout_marker(Some(&own), &arg(0).to_1c_string()))
                            }
                            _ => Ok(Value::Undefined),
                        },
                        "метаданныеколлекция"
                        | "метаданныеподсистемы"
                        | "метаданныеопределяемыетипы"
                        | "метаданныеобщиемодули" => {
                            let items = self.marker_collection_items(s);
                            match m.as_str() {
                                "количество" | "count" => {
                                    Ok(Value::Number(items.len() as f64))
                                }
                                "найти" | "find" => {
                                    let wanted = arg(0).to_1c_string();
                                    if let Some(found) = items.iter().find(|item| {
                                        matches!(item, Value::Structure(fields) if fields
                                            .iter()
                                            .any(|(k, v)| names_eq(k, "Имя")
                                                && names_eq(&v.to_1c_string(), &wanted)))
                                    }) {
                                        return Ok(found.clone());
                                    }
                                    Ok(Value::Undefined)
                                }
                                "содержит" | "contains" => {
                                    let wanted = arg(0).to_1c_string();
                                    Ok(Value::Bool(items.iter().any(|item| {
                                        matches!(item, Value::Structure(fields) if fields
                                            .iter()
                                            .any(|(k, v)| names_eq(k, "Имя")
                                                && names_eq(&v.to_1c_string(), &wanted)))
                                    })))
                                }
                                "получить" | "get" => {
                                    if let Some(n) = args.first().and_then(|v| v.as_number()) {
                                        let idx = n as isize;
                                        if idx >= 0 && (idx as usize) < items.len() {
                                            return Ok(items[idx as usize].clone());
                                        }
                                        return Ok(Value::Undefined);
                                    }
                                    let wanted = arg(0).to_1c_string();
                                    Ok(items
                                        .iter()
                                        .find(|item| {
                                            matches!(item, Value::Structure(fields) if fields
                                                .iter()
                                                .any(|(k, v)| names_eq(k, "Имя")
                                                    && names_eq(&v.to_1c_string(), &wanted)))
                                        })
                                        .cloned()
                                        .unwrap_or(Value::Undefined))
                                }
                                "скопировать" | "copy" => Ok(target.clone()),
                                _ => Ok(Value::Undefined),
                            }
                        }
                        "файл" | "file" => {
                            let path_text = Self::file_path_text(target).unwrap_or_default();
                            let path = std::path::PathBuf::from(&path_text);
                            match m.as_str() {
                                "существует" | "exists" => {
                                    Ok(Value::Bool(path.exists()))
                                }
                                "этокаталог" | "isdirectory" | "isdir" => {
                                    Ok(Value::Bool(path.is_dir()))
                                }
                                "размер" | "size" => Ok(Value::Number(
                                    std::fs::metadata(&path)
                                        .map(|md| if md.is_file() { md.len() as f64 } else { 0.0 })
                                        .unwrap_or(0.0),
                                )),
                                "удалить" | "delete" => {
                                    let res = if path.is_dir() {
                                        std::fs::remove_dir_all(&path)
                                    } else {
                                        std::fs::remove_file(&path)
                                    };
                                    match res {
                                        Ok(()) => Ok(Value::Undefined),
                                        Err(e) => Err(LangError::Runtime(format!(
                                            "Файл.Удалить: {}: {}",
                                            path_text, e
                                        ))),
                                    }
                                }
                                "создатькаталог" | "createdirectory" => {
                                    match std::fs::create_dir_all(&path) {
                                        Ok(()) => Ok(Value::String(path_text)),
                                        Err(e) => Err(LangError::Runtime(format!(
                                            "Файл.СоздатьКаталог: {}: {}",
                                            path_text, e
                                        ))),
                                    }
                                }
                                "копировать" | "copy" => {
                                    let dest = Self::file_path_text(&arg(0)).ok_or_else(|| {
                                        LangError::Runtime(
                                            "Файл.Копировать: не указан путь назначения".into(),
                                        )
                                    })?;
                                    match std::fs::copy(&path, &dest) {
                                        Ok(_) => Ok(Value::Undefined),
                                        Err(e) => Err(LangError::Runtime(format!(
                                            "Файл.Копировать: {} -> {}: {}",
                                            path_text, dest, e
                                        ))),
                                    }
                                }
                                "переместить" | "move" => {
                                    let dest = Self::file_path_text(&arg(0)).ok_or_else(|| {
                                        LangError::Runtime(
                                            "Файл.Переместить: не указан путь назначения".into(),
                                        )
                                    })?;
                                    move_file_path(&path_text, &dest)?;
                                    Ok(Value::Undefined)
                                }
                                "получитьимя" | "getname" => Ok(Value::String(
                                    path.file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or_default(),
                                )),
                                "скопировать" | "copyobject" => Ok(target.clone()),
                                _ => Err(LangError::Runtime(format!(
                                    "метод Файл.{} не поддерживается",
                                    name
                                ))),
                            }
                        }
                        "блокировкаданных" | "datablock" => {
                            let id = match Self::block_id_of(s) {
                                Some(id) => id,
                                None => return Ok(Value::Undefined),
                            };
                            match m.as_str() {
                                "добавить" | "add" => {
                                    let full = arg(0).to_1c_string();
                                    let object = full
                                        .trim()
                                        .rsplit('.')
                                        .next()
                                        .unwrap_or("")
                                        .to_string();
                                    let blank = full.trim().is_empty();
                                    let block = self
                                        .data_blocks
                                        .get_mut(id)
                                        .ok_or_else(|| {
                                            LangError::Runtime(
                                                "объект БлокировкаДанных не найден".into(),
                                            )
                                        })?;
                                    if blank {
                                        return Err(LangError::Runtime(
                                            "БлокировкаДанных.Добавить: не указан источник данных"
                                                .into(),
                                        ));
                                    }
                                    let index = block.elements.len();
                                    block.elements.push(DataBlockElement {
                                        source: full.trim().to_string(),
                                        object,
                                        values: BTreeMap::new(),
                                        mode: LockMode::Exclusive,
                                    });
                                    Ok(self.make_block_element_handle(id, index))
                                }
                                "заблокировать" | "lock" => {
                                    let owner = self.effective_lock_owner();
                                    let keys: Vec<LockKey> = self
                                        .data_blocks
                                        .get(id)
                                        .map(|b| {
                                            b.elements
                                                .iter()
                                                .map(|el| self.block_element_key(el))
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    if keys.is_empty() {
                                        return Ok(Value::Undefined);
                                    }
                                    let mut newly_acquired = Vec::new();
                                    for key in keys {
                                        match self.lock_manager.acquire(
                                            &owner,
                                            key.clone(),
                                            LockMode::Exclusive,
                                        ) {
                                            Ok(()) => newly_acquired.push(key),
                                            Err(LockError::Conflict { key, owner: held }) => {
                                                for done in &newly_acquired {
                                                    self.lock_manager.release(&owner, done);
                                                }
                                                return Err(LangError::Runtime(format!(
                                                    "данные {} уже заблокированы пользователем {}",
                                                    key, held
                                                )));
                                            }
                                        }
                                    }
                                    if let Some(block) = self.data_blocks.get_mut(id) {
                                        block.acquired.extend(newly_acquired);
                                    }
                                    Ok(Value::Undefined)
                                }
                                "разблокировать" | "unlock" => {
                                    let owner = self.effective_lock_owner();
                                    if let Some(block) = self.data_blocks.get_mut(id) {
                                        let keys: Vec<LockKey> = block.acquired.drain(..).collect();
                                        for key in keys {
                                            self.lock_manager.release(&owner, &key);
                                        }
                                    }
                                    Ok(Value::Undefined)
                                }
                                "заместить" | "replace" => Ok(Value::Undefined),
                                "очистить" | "clear" => {
                                    let owner = self.effective_lock_owner();
                                    if let Some(block) = self.data_blocks.get_mut(id) {
                                        let keys: Vec<LockKey> = block.acquired.drain(..).collect();
                                        for key in keys {
                                            self.lock_manager.release(&owner, &key);
                                        }
                                        block.elements.clear();
                                    }
                                    Ok(Value::Undefined)
                                }
                                "количество" | "count" => Ok(Value::Number(
                                    self.data_blocks
                                        .get(id)
                                        .map(|b| b.elements.len() as f64)
                                        .unwrap_or(0.0),
                                )),
                                "скопировать" | "copy" => Ok(target.clone()),
                                _ => Err(LangError::Runtime(format!(
                                    "метод БлокировкаДанных.{} не поддерживается",
                                    name
                                ))),
                            }
                        }
                        "элементблокировкиданных" => {
                            let id = Self::block_id_of(s);
                            let index = s
                                .get(INDEX_KEY)
                                .and_then(|v| v.as_number())
                                .map(|n| n as usize);
                            let (Some(id), Some(index)) = (id, index) else {
                                return Err(LangError::Runtime(
                                    "элемент блокировки данных не найден".into(),
                                ));
                            };
                            match m.as_str() {
                                "установитьзначение" | "setvalue" => {
                                    let dim = arg(0).to_1c_string();
                                    let value = arg(1);
                                    if let Some(el) = self
                                        .data_blocks
                                        .get_mut(id)
                                        .and_then(|b| b.elements.get_mut(index))
                                    {
                                        el.values.insert(dim, value);
                                        Ok(Value::Undefined)
                                    } else {
                                        Err(LangError::Runtime(
                                            "элемент блокировки данных не найден".into(),
                                        ))
                                    }
                                }
                                "установитьметодблокировки" | "setlockmode" => {
                                    let text = arg(0).to_1c_string();
                                    let key = norm(&text);
                                    let mode = match key.as_str() {
                                        "разделяемая" | "shared" | "0" => LockMode::Shared,
                                        "исключительная" | "exclusive" | "1" => {
                                            LockMode::Exclusive
                                        }
                                        _ => {
                                            return Err(LangError::Runtime(format!(
                                                "неизвестный метод блокировки: {}",
                                                text
                                            )))
                                        }
                                    };
                                    if let Some(el) = self
                                        .data_blocks
                                        .get_mut(id)
                                        .and_then(|b| b.elements.get_mut(index))
                                    {
                                        el.mode = mode;
                                        Ok(Value::Undefined)
                                    } else {
                                        Err(LangError::Runtime(
                                            "элемент блокировки данных не найден".into(),
                                        ))
                                    }
                                }
                                "скопировать" | "copy" => Ok(target.clone()),
                                _ => Err(LangError::Runtime(format!(
                                    "метод ЭлементБлокировкиДанных.{} не поддерживается",
                                    name
                                ))),
                            }
                        }
                        "сообщениепользователю" | "usermessage" => match m.as_str() {
                            "сообщитьпользователю" | "sendtouser" => {
                                let text = s
                                    .iter()
                                    .find(|(k, _)| names_eq(k, "Текст"))
                                    .map(|(_, v)| v.to_1c_string())
                                    .unwrap_or_default();
                                self.user_messages.push(target.clone());
                                if !text.is_empty() {
                                    self.output.push(text);
                                }
                                Ok(Value::Undefined)
                            }
                            "скопировать" | "copy" => Ok(target.clone()),
                            _ => Err(LangError::Runtime(format!(
                                "метод СообщениеПользователю.{} не поддерживается",
                                name
                            ))),
                        },
                        "форма" | "form" => match m.as_str() {
                            "показать" | "show" | "открыть" | "open" | "закрыть"
                            | "close" | "обновить" | "refresh" | "активизировать"
                            | "activate" | "оповеститьозакрытии"
                            | "обновитьотображениеданных"
                            | "refreshdisplay" | "обновитьданные" | "обновитьсостав"
                            | "установитьзаголовококна" => {
                                if matches!(m.as_str(), "установитьзаголовококна" | "setwindowtitle")
                                {
                                    // handled below as no-op; title stays explicit
                                }
                                Ok(Value::Undefined)
                            }
                            "скопировать" | "copy" => Ok(target.clone()),
                            "получитьобъект" | "getobject" => Ok(s
                                .iter()
                                .find(|(k, _)| names_eq(k, "Объект"))
                                .map(|(_, v)| v.clone())
                                .unwrap_or(Value::Undefined)),
                            _ => Ok(Value::Undefined),
                        },
                        "элементформы" | "formitem" => match m.as_str() {
                            "установитьдействие" | "setaction" => {
                                let ev = arg(0).to_1c_string();
                                let action = match arg(1) {
                                    Value::Undefined | Value::Null => None,
                                    other => Some(other.to_1c_string()),
                                };
                                self.form_item_action_set(
                                    "ЭлементФормы",
                                    &own,
                                    &ev,
                                    action,
                                )?;
                                Ok(Value::Undefined)
                            }
                            "получитьдействие" | "getaction" => {
                                let ev = norm(&arg(0).to_1c_string());
                                Ok(self
                                    .form_elements
                                    .get(&norm(&own))
                                    .and_then(|st| st.actions.get(&ev).cloned())
                                    .map(Value::String)
                                    .unwrap_or(Value::Undefined))
                            }
                            "скопировать" | "copy" => Ok(target.clone()),
                            "показать" | "show" | "скрыть" | "hide" | "установитьфокус"
                            | "setfocus" | "активизировать" | "activate" | "обновить"
                            | "refresh" | "установитьпометкунедействительности"
                            | "setdeletionmark" => Ok(Value::Undefined),
                            _ => Err(LangError::Runtime(format!(
                                "метод ЭлементФормы.{} не поддерживается",
                                name
                            ))),
                        },
                        "командаформы" | "formcommand" => match m.as_str() {
                            "выполнить" | "execute" | "скопировать" | "copy" => {
                                Ok(Value::Undefined)
                            }
                            _ => Err(LangError::Runtime(format!(
                                "метод КомандаФормы.{} не поддерживается",
                                name
                            ))),
                        },
                        "реквизитформы" | "formattribute" => match m.as_str() {
                            "скопировать" | "copy" => Ok(target.clone()),
                            _ => Err(LangError::Runtime(format!(
                                "метод РеквизитФормы.{} не поддерживается",
                                name
                            ))),
                        },
                        "элементыформы" | "formitems" | "командыформы" | "formcommands"
                        | "реквизитыформы" | "formattributes" | "колонкиэлементаформы"
                        | "formitemcolumns" | "кнопкиформы" | "formbuttons" => {
                            let kind_key = norm(kind);
                            match m.as_str() {
                                "количество" | "count" => Ok(Value::Number(
                                    self.form_collection_items(&kind_key, &own).len() as f64,
                                )),
                                "получить" | "get" | "элемент" | "item" => {
                                    let idx = arg(0).as_number().unwrap_or(-1.0) as isize;
                                    let items = self.form_collection_items(&kind_key, &own);
                                    if idx >= 0 && (idx as usize) < items.len() {
                                        Ok(items[idx as usize].clone())
                                    } else {
                                        Err(LangError::Runtime(
                                            "индекс вне границ коллекции формы".into(),
                                        ))
                                    }
                                }
                                "найти" | "find" => {
                                    let wanted = arg(0).to_1c_string();
                                    let key = norm(&wanted);
                                    let exists = if let Some(part) =
                                        Self::form_collection_part(&kind_key)
                                    {
                                        self.form_elements.contains_key(&format!(
                                            "{}.{}.{}",
                                            norm(&own),
                                            part.to_lowercase(),
                                            key
                                        ))
                                    } else {
                                        match kind_key.as_str() {
                                            "командыформы" | "formcommands" => {
                                                self.form_commands.contains_key(&key)
                                            }
                                            "реквизитыформы" | "formattributes" => {
                                                self.form_attributes.contains_key(&key)
                                            }
                                            _ => self.form_elements.contains_key(&key),
                                        }
                                    };
                                    if exists {
                                        self.form_collection_field(&kind_key, &own, &wanted)
                                    } else {
                                        Ok(Value::Undefined)
                                    }
                                }
                                "добавить" | "add" | "вставить" | "insert" => {
                                    self.form_collection_add(&kind_key, &own, args)
                                }
                                "удалить" | "delete" => {
                                    self.form_collection_remove(&kind_key, &own, &arg(0))?;
                                    Ok(Value::Undefined)
                                }
                                "очистить" | "clear" => {
                                    self.form_collection_clear(&kind_key, &own);
                                    Ok(Value::Undefined)
                                }
                                "индекс" | "index" | "indexof" => Ok(Value::Number(
                                    self.form_collection_index(&kind_key, &own, &arg(0)),
                                )),
                                "скопировать" | "copy" => Ok(target.clone()),
                                _ => Err(LangError::Runtime(format!(
                                    "метод коллекции {} не поддерживается: {}",
                                    canonical_type_name(kind),
                                    name
                                ))),
                            }
                        }
                        "параметрыформы" | "formparameters" => match m.as_str() {
                            "свойство" | "property" => {
                                let key = norm(&arg(0).to_1c_string());
                                Ok(Value::Bool(self.form_parameters.contains_key(&key)))
                            }
                            "получить" | "get" => {
                                let key = norm(&arg(0).to_1c_string());
                                Ok(self
                                    .form_parameters
                                    .get(&key)
                                    .cloned()
                                    .unwrap_or(Value::Undefined))
                            }
                            "вставить" | "insert" => {
                                let key = norm(&arg(0).to_1c_string());
                                self.form_parameters.insert(key, arg(1));
                                Ok(Value::Undefined)
                            }
                            "удалить" | "delete" => {
                                let key = norm(&arg(0).to_1c_string());
                                self.form_parameters.remove(&key);
                                Ok(Value::Undefined)
                            }
                            "количество" | "count" => {
                                Ok(Value::Number(self.form_parameters.len() as f64))
                            }
                            "очистить" | "clear" => {
                                self.form_parameters.clear();
                                Ok(Value::Undefined)
                            }
                            "скопировать" | "copy" => Ok(target.clone()),
                            _ => Err(LangError::Runtime(format!(
                                "метод ПараметрыФормы.{} не поддерживается",
                                name
                            ))),
                        },
                    "регламентныезадания" | "scheduledjobs" => match m.as_str() {
                        "найти" | "find" | "получить" | "get" => Ok(Value::Undefined),
                        "создать" | "create" => {
                            let mut job = BTreeMap::new();
                            job.insert(
                                MARKER_KEY.to_string(),
                                Value::String("РегламентноеЗадание".into()),
                            );
                            job.insert(NAME_KEY.to_string(), Value::String(String::new()));
                            job.insert("Имя".to_string(), Value::String(String::new()));
                            Ok(Value::Structure(job))
                        }
                        "удалить" | "delete" => Ok(Value::Undefined),
                        "количество" | "count" => Ok(Value::Number(0.0)),
                        "скопировать" | "copy" => Ok(target.clone()),
                        _ => Ok(Value::Undefined),
                    },
                        "макет" | "layout" => {
                            let decoded = s
                                .get("ЕстьМакет")
                                .map(|v| v.truthy())
                                .unwrap_or(false);
                            let find_only =
                                matches!(m.as_str(), "найтиобласть" | "findarea");
                            match m.as_str() {
                                "получитьобласть" | "getarea" | "найтиобласть" | "findarea" => {
                                    if !decoded {
                                        if find_only {
                                            return Ok(Value::Undefined);
                                        }
                                        return Err(LangError::Runtime(format!(
                                            "макет не декодирован: {}",
                                            own
                                        )));
                                    }
                                    let area_name = arg(0).to_1c_string();
                                    if let Some(Value::Array(areas)) = s.get("Области") {
                                        for area in areas {
                                            if let Value::Structure(fields) = area {
                                                if let Some(found_name) = fields.get("Имя") {
                                                    if names_eq(
                                                        &found_name.to_1c_string(),
                                                        &area_name,
                                                    ) {
                                                        return Ok(area.clone());
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if area_name.trim().is_empty() {
                                        let rows =
                                            Self::grid_from_value(s.get("СтрокиВсего"));
                                        let params =
                                            mxl::collect_grid_parameters(&rows);
                                        return Ok(Self::make_layout_area_marker(
                                            "", &rows, &params,
                                        ));
                                    }
                                    if find_only {
                                        return Ok(Value::Undefined);
                                    }
                                    return Err(LangError::Runtime(format!(
                                        "область макета не найдена: {} (макет {})",
                                        area_name, own
                                    )));
                                }
                                "получитьтекст" | "gettext" => {
                                    if !decoded {
                                        return Err(LangError::Runtime(format!(
                                            "макет не декодирован: {}",
                                            own
                                        )));
                                    }
                                    if let Some(Value::String(area_name)) = args.first() {
                                        if !area_name.trim().is_empty() {
                                            if let Some(Value::Array(areas)) =
                                                s.get("Области")
                                            {
                                                for area in areas {
                                                    if let Value::Structure(fields) = area {
                                                        if fields
                                                            .get("Имя")
                                                            .map(|v| {
                                                                names_eq(
                                                                    &v.to_1c_string(),
                                                                    area_name,
                                                                )
                                                            })
                                                            .unwrap_or(false)
                                                        {
                                                            let rows = Self::grid_from_value(
                                                                fields.get("Строки"),
                                                            );
                                                            let params = Self::params_from_value(
                                                                fields.get("Параметры"),
                                                            );
                                                            return Ok(Value::String(
                                                                mxl::render_grid_text(
                                                                    &rows, &params,
                                                                ),
                                                            ));
                                                        }
                                                    }
                                                }
                                                if !areas.is_empty() {
                                                    return Err(LangError::Runtime(
                                                        format!(
                                                            "область макета не найдена: {} (макет {})",
                                                            area_name, own
                                                        ),
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                    let rows = Self::grid_from_value(s.get("СтрокиВсего"));
                                    let params = Self::params_from_value(args.first());
                                    Ok(Value::String(mxl::render_grid_text(&rows, &params)))
                                }
                                "скопировать" | "copy" => Ok(target.clone()),
                                _ => Err(LangError::Runtime(format!(
                                    "метод Макет.{} не поддерживается (макет {})",
                                    name, own
                                ))),
                            }
                        }
                        "областьмакета" | "layoutarea" | "templatearea" => match m.as_str() {
                            "получитьтекст" | "gettext" => {
                                let rows = Self::grid_from_value(s.get("Строки"));
                                let mut params =
                                    Self::params_from_value(s.get("Параметры"));
                                if let Some(extra) = args.first() {
                                    for (k, v) in Self::params_from_value(Some(extra)) {
                                        params.insert(k, v);
                                    }
                                }
                                Ok(Value::String(mxl::render_grid_text(&rows, &params)))
                            }
                            "скопировать" | "copy" => Ok(target.clone()),
                            _ => Err(LangError::Runtime(format!(
                                "метод ОбластьМакета.{} не поддерживается",
                                name
                            ))),
                        },
                        "табличныйдокумент" | "spreadsheetdocument" => match m.as_str() {
                            "получитьтекст" | "gettext" => {
                                Ok(Value::String(Self::spreadsheet_text(s)))
                            }
                            "скопировать" | "copy" => Ok(target.clone()),
                            _ => Err(LangError::Runtime(format!(
                                "метод ТабличныйДокумент.{} не поддерживается",
                                name
                            ))),
                        },
                        "хранилищеобщихнастроек" => {
                            self.apply_settings_method("common", name, args)
                        }
                        "хранилищесистемныхнастроек" => {
                            self.apply_settings_method("system", name, args)
                        }
                        "сеансинформационнойбазы" | "infobasesession" => match m.as_str() {
                            "получитьсоединение" | "getconnection" => {
                                Ok(Value::Undefined)
                            }
                            "скопировать" | "copy" => Ok(target.clone()),
                            _ => Ok(Value::Undefined),
                        },
                        "параметрыприложения" | "applicationsettings" => match m.as_str() {
                            "свойство" | "property" => Ok(Value::Bool(false)),
                            "получить" | "get" => Ok(Value::Undefined),
                            "количество" | "count" => Ok(Value::Number(0.0)),
                            "вставить" | "insert" | "удалить" | "delete" | "очистить"
                            | "clear" | "скопировать" | "copy" => Ok(Value::Undefined),
                            _ => Ok(Value::Undefined),
                        },
                        "пользователиинформационнойбазы" | "infobaseusers" => {
                            let user = self
                                .db
                                .as_ref()
                                .map(|db| db.session_user().to_string())
                                .unwrap_or_default();
                            match m.as_str() {
                                "текущийпользователь" | "currentuser" => {
                                    Ok(self.make_user_info_marker(&user))
                                }
                                "найтипоимени" | "findbyname" => {
                                    let wanted = arg(0).to_1c_string();
                                    if wanted.trim().is_empty() {
                                        Ok(Value::Undefined)
                                    } else if user.trim().is_empty()
                                        || names_eq(&wanted, &user)
                                    {
                                        Ok(self.make_user_info_marker(&wanted))
                                    } else {
                                        Ok(self.make_user_info_marker(&wanted))
                                    }
                                }
                                "найтипоуникальномуидентификатору"
                                | "findbyuuid" => Ok(self.make_user_info_marker(&user)),
                                "найтипополномуимени" | "findbyfullname" => {
                                    let wanted = arg(0).to_1c_string();
                                    Ok(self.make_user_info_marker(&wanted))
                                }
                                "создатьпользователя" | "createuser" => {
                                    let wanted = arg(0).to_1c_string();
                                    Ok(self.make_user_info_marker(&wanted))
                                }
                                "скопировать" | "copy" => Ok(target.clone()),
                                _ => Ok(Value::Undefined),
                            }
                        }
                        "пользовательинформационнойбазы" => match m.as_str() {
                            "проверитьпароль" | "checkpassword" => Ok(Value::Bool(true)),
                            "установитьпароль" | "setpassword" | "записать" | "write" => {
                                Ok(Value::Undefined)
                            }
                            "скопировать" | "copy" => Ok(target.clone()),
                            _ => Ok(Value::Undefined),
                        },
                        "чтениеjson" | "jsonreader" => {
                            let id = streaming_id(target).ok_or_else(|| {
                                LangError::Runtime("объект ЧтениеJSON не найден".into())
                            })?;
                            if matches!(m.as_str(), "открытьпоток" | "openstream") {
                                let text = self.binary_text_of(&arg(0)).ok_or_else(|| {
                                    LangError::Runtime(
                                        "ЧтениеJSON.ОткрытьПоток: поток не поддерживается"
                                            .into(),
                                    )
                                })?;
                                let state = self.json_readers.get_mut(id).ok_or_else(|| {
                                    LangError::Runtime("объект ЧтениеJSON не найден".into())
                                })?;
                                state.text = text;
                                state.open = true;
                                return Ok(Value::Undefined);
                            }
                            let state = self.json_readers.get_mut(id).ok_or_else(|| {
                                LangError::Runtime("объект ЧтениеJSON не найден".into())
                            })?;
                            match m.as_str() {
                                "установитьстроку" | "openstring" | "setstring" => {
                                    state.text = arg(0).to_1c_string();
                                    state.open = true;
                                    Ok(Value::Undefined)
                                }
                                "открытьфайл" | "openfile" => {
                                    let path = Self::file_path_text(&arg(0))
                                        .unwrap_or_else(|| arg(0).to_1c_string());
                                    let text = std::fs::read_to_string(&path).map_err(|e| {
                                        LangError::Runtime(format!(
                                            "ЧтениеJSON.ОткрытьФайл {}: {}",
                                            path, e
                                        ))
                                    })?;
                                    state.text = text;
                                    state.open = true;
                                    Ok(Value::Undefined)
                                }
                                "открытьпоток" | "openstream" => {
                                    let text = binary_data_text(&arg(0)).ok_or_else(|| {
                                        LangError::Runtime(
                                            "ЧтениеJSON.ОткрытьПоток: поток не поддерживается"
                                                .into(),
                                        )
                                    })?;
                                    state.text = text;
                                    state.open = true;
                                    Ok(Value::Undefined)
                                }
                                "прочитать" | "read" | "прочитатьjson" | "readjson" => {
                                    let text = state.text.trim();
                                    if text.is_empty() {
                                        return Err(LangError::Runtime(
                                            "ЧтениеJSON: источник данных не открыт или пуст"
                                                .into(),
                                        ));
                                    }
                                    json_parse(text).ok_or_else(|| {
                                        LangError::Runtime(
                                            "ЧтениеJSON.Прочитать: некорректный JSON".into(),
                                        )
                                    })
                                }
                                "закрыть" | "close" => {
                                    state.open = false;
                                    Ok(Value::Undefined)
                                }
                                "скопировать" | "copy" => Ok(target.clone()),
                                _ => Err(LangError::Runtime(format!(
                                    "метод ЧтениеJSON.{} не поддерживается",
                                    name
                                ))),
                            }
                        }
                        "записьjson" | "jsonwriter" => {
                            let id = streaming_id(target).ok_or_else(|| {
                                LangError::Runtime("объект ЗаписьJSON не найден".into())
                            })?;
                            let state = self.json_writers.get_mut(id).ok_or_else(|| {
                                LangError::Runtime("объект ЗаписьJSON не найден".into())
                            })?;
                            match m.as_str() {
                                "установитьстроку" | "setstring" => {
                                    *state = JsonWriterState {
                                        open: true,
                                        ..Default::default()
                                    };
                                    Ok(Value::Undefined)
                                }
                                "открытьфайл" | "openfile" => {
                                    let path = Self::file_path_text(&arg(0))
                                        .unwrap_or_else(|| arg(0).to_1c_string());
                                    if path.trim().is_empty() {
                                        return Err(LangError::Runtime(
                                            "ЗаписьJSON.ОткрытьФайл: не указан путь".into(),
                                        ));
                                    }
                                    *state = JsonWriterState {
                                        open: true,
                                        file_path: Some(path),
                                        ..Default::default()
                                    };
                                    Ok(Value::Undefined)
                                }
                                "записатьначалообъекта" | "writeobjectstart" => state
                                    .begin_container(true)
                                    .map(|_| Value::Undefined)
                                    .map_err(|e| {
                                        LangError::Runtime(format!("ЗаписьJSON: {}", e))
                                    }),
                                "записатьконецобъекта" | "writeobjectend" => state
                                    .end_container()
                                    .map(|_| Value::Undefined)
                                    .map_err(|e| {
                                        LangError::Runtime(format!("ЗаписьJSON: {}", e))
                                    }),
                                "записатьначаломассива" | "writearraystart" => state
                                    .begin_container(false)
                                    .map(|_| Value::Undefined)
                                    .map_err(|e| {
                                        LangError::Runtime(format!("ЗаписьJSON: {}", e))
                                    }),
                                "записатьконецмассива" | "writearrayend" => state
                                    .end_container()
                                    .map(|_| Value::Undefined)
                                    .map_err(|e| {
                                        LangError::Runtime(format!("ЗаписьJSON: {}", e))
                                    }),
                                "записатьимясвойства" | "writepropertyname" => {
                                    let prop = arg(0).to_1c_string();
                                    state.write_name(&prop).map(|_| Value::Undefined).map_err(
                                        |e| LangError::Runtime(format!("ЗаписьJSON: {}", e)),
                                    )
                                }
                                "записатьзначение" | "writevalue" => state
                                    .write_value(&arg(0))
                                    .map(|_| Value::Undefined)
                                    .map_err(|e| {
                                        LangError::Runtime(format!("ЗаписьJSON: {}", e))
                                    }),
                                "записатьсвойство" | "writeproperty" => {
                                    let prop = arg(0).to_1c_string();
                                    state
                                        .write_name(&prop)
                                        .and_then(|_| state.write_value(&arg(1)))
                                        .map(|_| Value::Undefined)
                                        .map_err(|e| {
                                            LangError::Runtime(format!("ЗаписьJSON: {}", e))
                                        })
                                }
                                "закрыть" | "close" => state
                                    .finish()
                                    .map(|text| {
                                        text.map(Value::String).unwrap_or(Value::Undefined)
                                    })
                                    .map_err(|e| {
                                        LangError::Runtime(format!("ЗаписьJSON.Закрыть: {}", e))
                                    }),
                                "скопировать" | "copy" => Ok(target.clone()),
                                _ => Err(LangError::Runtime(format!(
                                    "метод ЗаписьJSON.{} не поддерживается",
                                    name
                                ))),
                            }
                        }
                        "чтениеxml" | "xmlreader" => {
                            let id = streaming_id(target).ok_or_else(|| {
                                LangError::Runtime("объект ЧтениеXML не найден".into())
                            })?;
                            if matches!(m.as_str(), "открытьпоток" | "openstream") {
                                let text = self.binary_text_of(&arg(0)).ok_or_else(|| {
                                    LangError::Runtime(
                                        "ЧтениеXML.ОткрытьПоток: поток не поддерживается"
                                            .into(),
                                    )
                                })?;
                                let events = parse_xml_events(&text).map_err(|e| {
                                    LangError::Runtime(format!("ЧтениеXML: {}", e))
                                })?;
                                let state = self.xml_readers.get_mut(id).ok_or_else(|| {
                                    LangError::Runtime("объект ЧтениеXML не найден".into())
                                })?;
                                state.source_text = text;
                                state.events = events;
                                state.current = -1;
                                state.open = true;
                                return Ok(Value::Undefined);
                            }
                            let state = self.xml_readers.get_mut(id).ok_or_else(|| {
                                LangError::Runtime("объект ЧтениеXML не найден".into())
                            })?;
                            let load_text = |state: &mut XmlReaderState, text: String| {
                                let events = parse_xml_events(&text)
                                    .map_err(|e| LangError::Runtime(format!("ЧтениеXML: {}", e)))?;
                                state.source_text = text;
                                state.events = events;
                                state.current = -1;
                                state.open = true;
                                Ok::<(), LangError>(())
                            };
                            match m.as_str() {
                                "установитьстроку" | "setstring" => {
                                    load_text(state, arg(0).to_1c_string())?;
                                    Ok(Value::Undefined)
                                }
                                "открытьфайл" | "openfile" => {
                                    let path = Self::file_path_text(&arg(0))
                                        .unwrap_or_else(|| arg(0).to_1c_string());
                                    let text = std::fs::read_to_string(&path).map_err(|e| {
                                        LangError::Runtime(format!(
                                            "ЧтениеXML.ОткрытьФайл {}: {}",
                                            path, e
                                        ))
                                    })?;
                                    load_text(state, text)?;
                                    Ok(Value::Undefined)
                                }
                                "открытьпоток" | "openstream" => {
                                    let text = binary_data_text(&arg(0)).ok_or_else(|| {
                                        LangError::Runtime(
                                            "ЧтениеXML.ОткрытьПоток: поток не поддерживается"
                                                .into(),
                                        )
                                    })?;
                                    load_text(state, text)?;
                                    Ok(Value::Undefined)
                                }
                                "прочитать" | "read" | "next" => {
                                    let next = state.current + 1;
                                    if next >= 0 && (next as usize) < state.events.len() {
                                        state.current = next;
                                        Ok(Value::Bool(true))
                                    } else if !state.events.is_empty() {
                                        state.current = state.events.len() as isize - 1;
                                        Ok(Value::Bool(false))
                                    } else {
                                        Ok(Value::Bool(false))
                                    }
                                }
                                "перейтиксодержимому" | "movetocontent" => {
                                    if state.current <= 0 {
                                        if let Some(idx) = state
                                            .events
                                            .iter()
                                            .position(|e| e.kind == "НачалоЭлемента")
                                        {
                                            state.current = idx as isize;
                                        }
                                    } else if let Some(e) = state
                                        .events
                                        .get(state.current as usize)
                                    {
                                        if e.kind == "НачалоЭлемента"
                                            && state.current + 1 < state.events.len() as isize
                                        {
                                            state.current += 1;
                                        }
                                    }
                                    Ok(Value::Undefined)
                                }
                                "получитьатрибут" | "getattr" | "найтиатрибут"
                                | "findattr" => {
                                    let wanted = arg(0).to_1c_string();
                                    let value = if state.current >= 0 {
                                        state
                                            .events
                                            .get(state.current as usize)
                                            .and_then(|e| {
                                                e.attrs
                                                    .iter()
                                                    .find(|(k, _)| names_eq(k, &wanted))
                                                    .map(|(_, v)| v.clone())
                                            })
                                    } else {
                                        None
                                    };
                                    Ok(value
                                        .map(Value::String)
                                        .unwrap_or(Value::Undefined))
                                }
                                "закрыть" | "close" => {
                                    state.open = false;
                                    Ok(Value::Undefined)
                                }
                                "сбросить" | "reset" => {
                                    state.current = -1;
                                    Ok(Value::Undefined)
                                }
                                "скопировать" | "copy" => Ok(target.clone()),
                                _ => Err(LangError::Runtime(format!(
                                    "метод ЧтениеXML.{} не поддерживается",
                                    name
                                ))),
                            }
                        }
                        "записьxml" | "xmlwriter" => {
                            let id = streaming_id(target).ok_or_else(|| {
                                LangError::Runtime("объект ЗаписьXML не найден".into())
                            })?;
                            if matches!(
                                m.as_str(),
                                "установитьдвоичныеданные" | "setbinarydata"
                            ) {
                                let data = if args.is_empty() {
                                    String::new()
                                } else {
                                    self.binary_text_of(&arg(0)).unwrap_or_default()
                                };
                                let state = self.xml_writers.get_mut(id).ok_or_else(|| {
                                    LangError::Runtime(
                                        "объект ЗаписьXML не найден".into(),
                                    )
                                })?;
                                *state = XmlWriterState {
                                    buffer: data,
                                    open: true,
                                    ..Default::default()
                                };
                                return Ok(Value::Undefined);
                            }
                            let state = self.xml_writers.get_mut(id).ok_or_else(|| {
                                LangError::Runtime("объект ЗаписьXML не найден".into())
                            })?;
                            match m.as_str() {
                                "установитьстроку" | "setstring" => {
                                    *state = XmlWriterState {
                                        open: true,
                                        ..Default::default()
                                    };
                                    Ok(Value::Undefined)
                                }
                                "открытьфайл" | "openfile" => {
                                    let path = Self::file_path_text(&arg(0))
                                        .unwrap_or_else(|| arg(0).to_1c_string());
                                    if path.trim().is_empty() {
                                        return Err(LangError::Runtime(
                                            "ЗаписьXML.ОткрытьФайл: не указан путь".into(),
                                        ));
                                    }
                                    *state = XmlWriterState {
                                        open: true,
                                        file_path: Some(path),
                                        ..Default::default()
                                    };
                                    Ok(Value::Undefined)
                                }
                                "установитьдвоичныеданные" | "setbinarydata" => {
                                    let data = if args.is_empty() {
                                        String::new()
                                    } else {
                                        binary_data_text(&arg(0)).unwrap_or_default()
                                    };
                                    *state = XmlWriterState {
                                        buffer: data,
                                        open: true,
                                        ..Default::default()
                                    };
                                    Ok(Value::Undefined)
                                }
                                "записатьобъявлениеxml" | "writexmldeclaration" => {
                                    state.buffer.push_str(
                                        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
                                    );
                                    Ok(Value::Undefined)
                                }
                                "записатьначалоэлемента" | "writeelementstart" => {
                                    let elem = arg(0).to_1c_string();
                                    state.start_element(&elem).map(|_| Value::Undefined).map_err(
                                        |e| LangError::Runtime(format!("ЗаписьXML: {}", e)),
                                    )
                                }
                                "записатьконецэлемента" | "writeelementend" => state
                                    .end_element()
                                    .map(|_| Value::Undefined)
                                    .map_err(|e| {
                                        LangError::Runtime(format!("ЗаписьXML: {}", e))
                                    }),
                                "записатьатрибут" | "writeattribute" => {
                                    let attr = arg(0).to_1c_string();
                                    let value = attr_value_text(&arg(1));
                                    state
                                        .write_attribute(&attr, &value)
                                        .map(|_| Value::Undefined)
                                        .map_err(|e| {
                                            LangError::Runtime(format!("ЗаписьXML: {}", e))
                                        })
                                }
                                "записатьсоответствиепространстваимен"
                                | "writenamespacemapping" => {
                                    let prefix = arg(0).to_1c_string();
                                    let uri = arg(1).to_1c_string();
                                    let attr = if prefix.trim().is_empty() {
                                        "xmlns".to_string()
                                    } else {
                                        format!("xmlns:{}", prefix.trim())
                                    };
                                    state
                                        .write_attribute(&attr, &uri)
                                        .map(|_| Value::Undefined)
                                        .map_err(|e| {
                                            LangError::Runtime(format!("ЗаписьXML: {}", e))
                                        })
                                }
                                "записатьтекст" | "writetext" | "записатьтекстовыйузел"
                                | "writetextnode" => {
                                    let text = value_text_plain(&arg(0));
                                    state.write_text(&text);
                                    Ok(Value::Undefined)
                                }
                                "записатьзначение" | "writevalue" => {
                                    let text = xml_string(&arg(0));
                                    state.write_text(&text);
                                    Ok(Value::Undefined)
                                }
                                "записатькомментарий" | "writecomment" => {
                                    state.close_start_tag();
                                    state.buffer.push_str("<!--");
                                    state.buffer.push_str(&arg(0).to_1c_string());
                                    state.buffer.push_str("-->");
                                    Ok(Value::Undefined)
                                }
                                "записатьсекциюcdata" | "writecdatasection" => {
                                    state.close_start_tag();
                                    state.buffer.push_str("<![CDATA[");
                                    state.buffer.push_str(&arg(0).to_1c_string());
                                    state.buffer.push_str("]]>");
                                    Ok(Value::Undefined)
                                }
                                "закрыть" | "close" => state
                                    .finish()
                                    .map(|text| {
                                        text.map(Value::String).unwrap_or(Value::Undefined)
                                    })
                                    .map_err(|e| {
                                        LangError::Runtime(format!("ЗаписьXML.Закрыть: {}", e))
                                    }),
                                "скопировать" | "copy" => Ok(target.clone()),
                                _ => Err(LangError::Runtime(format!(
                                    "метод ЗаписьXML.{} не поддерживается",
                                    name
                                ))),
                            }
                        }
                        "генераторслучайныхчисел" => {
                            let id = streaming_id(target).ok_or_else(|| {
                                LangError::Runtime(
                                    "объект ГенераторСлучайныхЧисел не найден".into(),
                                )
                            })?;
                            match m.as_str() {
                                "случайноечисло" | "randomnumber" => {
                                    let seed = self.rng_states.get_mut(id).ok_or_else(|| {
                                        LangError::Runtime(
                                            "объект ГенераторСлучайныхЧисел не найден".into(),
                                        )
                                    })?;
                                    let (min, max) = match args.len() {
                                        0 => (0i64, 4294967295i64),
                                        1 => {
                                            let max = arg(0).as_number().unwrap_or(0.0).trunc();
                                            (0i64, max as i64)
                                        }
                                        _ => {
                                            let min = arg(0).as_number().unwrap_or(0.0).trunc();
                                            let max = arg(1).as_number().unwrap_or(0.0).trunc();
                                            (min as i64, max as i64)
                                        }
                                    };
                                    if max < min {
                                        return Err(LangError::Runtime(format!(
                                            "ГенераторСлучайныхЧисел.СлучайноеЧисло: максимум {} меньше минимума {}",
                                            max, min
                                        )));
                                    }
                                    // xorshift64
                                    let mut x = *seed;
                                    x ^= x << 13;
                                    x ^= x >> 7;
                                    x ^= x << 17;
                                    *seed = x;
                                    let range = (max as i128 - min as i128 + 1) as u128;
                                    let value = min as i128 + (x as u128 % range) as i128;
                                    Ok(Value::Number(value as f64))
                                }
                                "скопировать" | "copy" => Ok(target.clone()),
                                _ => Err(LangError::Runtime(format!(
                                    "метод ГенераторСлучайныхЧисел.{} не поддерживается",
                                    name
                                ))),
                            }
                        }
                        "форматированнаястрока" | "formattedstring" => match m.as_str() {
                            "количество" | "count" => {
                                let count = match s.get("Части") {
                                    Some(Value::Array(parts)) => parts.len(),
                                    _ => 0,
                                };
                                Ok(Value::Number(count as f64))
                            }
                            "получить" | "get" => {
                                let idx = arg(0).as_number().unwrap_or(-1.0) as isize;
                                if let Some(Value::Array(parts)) = s.get("Части") {
                                    if idx >= 0 && (idx as usize) < parts.len() {
                                        return Ok(parts[idx as usize].clone());
                                    }
                                }
                                Ok(Value::Undefined)
                            }
                            "скопировать" | "copy" => Ok(target.clone()),
                            "добавить" | "add" | "вставить" | "insert" | "удалить"
                            | "delete" | "очистить" | "clear" => Err(LangError::Runtime(
                                "изменение ФорматированнойСтроки возможно только через переменную"
                                    .into(),
                            )),
                            _ => Err(LangError::Runtime(format!(
                                "метод ФорматированнаяСтрока.{} не поддерживается",
                                name
                            ))),
                        },
                        "конструкторформатнойстроки" => match m.as_str() {
                            "показать" | "show" | "закрыть" | "close" => Ok(Value::Undefined),
                            "скопировать" | "copy" => Ok(target.clone()),
                            _ => Err(LangError::Runtime(format!(
                                "метод КонструкторФорматнойСтроки.{} не поддерживается",
                                name
                            ))),
                        },
                        "хранилищезначения" | "valuestorage" => match m.as_str() {
                            "получить" | "get" => Ok(s
                                .get("Значение")
                                .cloned()
                                .unwrap_or(Value::Undefined)),
                            "скопировать" | "copy" => Ok(target.clone()),
                            _ => Err(LangError::Runtime(format!(
                                "метод ХранилищеЗначения.{} не поддерживается",
                                name
                            ))),
                        },
                        "двоичныеданные" | "binarydata" => {
                            let data = self.value_bytes(target).unwrap_or_default();
                            match m.as_str() {
                                "размер" | "size" => Ok(Value::Number(data.len() as f64)),
                                "получить" | "get" => {
                                    if args.is_empty() {
                                        return Ok(Value::String(String::from_utf8_lossy(
                                            &data,
                                        )
                                        .into_owned()));
                                    }
                                    let start = arg(0).as_number().unwrap_or(0.0) as isize;
                                    let count = args
                                        .get(1)
                                        .and_then(|v| v.as_number())
                                        .map(|n| n as isize)
                                        .unwrap_or(data.len() as isize - start);
                                    if start < 0 || count < 0 {
                                        return Err(LangError::Runtime(
                                            "ДвоичныеДанные.Получить: некорректный диапазон"
                                                .into(),
                                        ));
                                    }
                                    let from = (start as usize).min(data.len());
                                    let to = (from + count as usize).min(data.len());
                                    Ok(Value::String(
                                        String::from_utf8_lossy(&data[from..to]).into_owned(),
                                    ))
                                }
                                "открытьпотокдлячтения" | "openreadstream" => {
                                    Ok(self.make_memory_stream_marker(data, 0))
                                }
                                "скопировать" | "copy" => Ok(target.clone()),
                                _ => Err(LangError::Runtime(format!(
                                    "метод ДвоичныеДанные.{} не поддерживается",
                                    name
                                ))),
                            }
                        }
                        "потоквпамяти" | "memorystream" => {
                            self.call_memory_stream_method(target, m.as_str(), args)
                        }
                        "буфердвоичныхданных" | "binarybuffer" | "binarydatabuffer" => {
                            self.call_binary_buffer_method(target, m.as_str(), args)
                        }
                        "чтениеданных" | "datareader" => {
                            self.call_data_reader_method(target, m.as_str(), args)
                        }
                        "записьданных" | "datawriter" => {
                            self.call_data_writer_method(target, m.as_str(), args)
                        }
                        "результатчтенияданных" | "datareadresult" => {
                            self.call_data_read_result_method(target, m.as_str(), args)
                        }
                        "результатdomxpath" | "domxpathresult" => {
                            self.call_xpath_result_method(target, m.as_str(), args)
                        }
                        "построительdom" | "dombuilder" => {
                            self.call_dom_builder_method(target, m.as_str(), args)
                        }
                        "записьdom" | "domwriter" => {
                            self.call_dom_writer_method(target, m.as_str(), args)
                        }
                        "чтениеhtml" | "htmlreader" => {
                            self.call_html_reader_method(target, m.as_str(), args)
                        }
                        "записьhtml" | "htmlwriter" => {
                            self.call_html_writer_method(target, m.as_str(), args)
                        }
                        "документdom" | "domdocument" | "элементdom" | "domelement"
                        | "атрибутdom" | "domattribute" | "текстdom" | "domtext"
                        | "комментарийdom" | "domcomment" | "узелdom" | "domnode"
                        | "инструкцияобработкиdom" => {
                            self.call_dom_node_method(target, m.as_str(), args)
                        }
                        "списокузловdom" | "domnodelist" | "коллекцияатрибутовdom"
                        | "domattributecollection" => {
                            self.call_dom_collection_method(target, kind, m.as_str(), args)
                        }
                        "описаниеоповещения" | "notificationdescription" => match m.as_str() {
                            "скопировать" | "copy" => Ok(target.clone()),
                            _ => Err(LangError::Runtime(format!(
                                "метод ОписаниеОповещения.{} не поддерживается",
                                name
                            ))),
                        },
                        _ => {
                            let k = norm(kind);
                            if k == "объектформы"
                                || k == "formobject"
                                || k.starts_with("обработкаобъект")
                                || k.starts_with("отчетобъект")
                            {
                                return match m.as_str() {
                                    "получитьмакет" | "getlayout" => {
                                        let object = if self.form_object_name.is_empty() {
                                            None
                                        } else {
                                            Some(self.form_object_name.clone())
                                        };
                                        Ok(self.make_layout_marker(
                                            object.as_deref(),
                                            &arg(0).to_1c_string(),
                                        ))
                                    }
                                    "получитьобъект" | "getobject" => {
                                        Ok(self.form_object_marker())
                                    }
                                    "метаданные" | "metadata" => {
                                        Ok(marker_object("Метаданные"))
                                    }
                                    "скопировать" | "copy" => Ok(target.clone()),
                                    _ => {
                                        if let Some((program, f)) =
                                            self.object_module_routine(&m)?
                                        {
                                            if !f.exported {
                                                return Err(LangError::Runtime(format!(
                                                    "процедура/функция {} не экспортирована из модуля объекта {}",
                                                    name, self.form_object_name
                                                )));
                                            }
                                            return self.invoke_object_module_routine(
                                                &m, f, program, args,
                                            );
                                        }
                                        if let Some(error) = &self.form_object_module_error {
                                            return Err(LangError::Runtime(error.clone()));
                                        }
                                        Ok(Value::Undefined)
                                    }
                                };
                            }
                            match m.as_str() {
                                "скопировать" | "copy" => Ok(target.clone()),
                                _ => Err(LangError::Runtime(format!(
                                    "метод {} у объекта {} не поддерживается",
                                    name, kind
                                ))),
                            }
                        }
                    };
                }
                match m.as_str() {
                    "количество" | "count" => Ok(Value::Number(s.len() as f64)),
                    "свойство" | "property" => {
                        let key = arg(0).to_1c_string();
                        Ok(Value::Bool(s.keys().any(|k| names_eq(k, &key))))
                    }
                    "получить" | "get" => {
                        let key = arg(0).to_1c_string();
                        Ok(s.iter()
                            .find(|(k, _)| names_eq(k, &key))
                            .map(|(_, v)| v.clone())
                            .unwrap_or(Value::Undefined))
                    }
                    "скопировать" | "copy" => Ok(target.clone()),
                    _ => Err(LangError::Runtime(format!("метод структуры {} не поддерживается", name))),
                }
            }
            Value::Map(map) => match m.as_str() {
                "количество" | "count" => Ok(Value::Number(map.len() as f64)),
                "получить" | "get" => {
                    let key = arg(0);
                    if !is_map_key(&key) {
                        return Err(LangError::Runtime(format!(
                            "ключ Соответствия должен быть строкой или числом, получено {}",
                            key
                        )));
                    }
                    Ok(map
                        .iter()
                        .find(|(k, _)| *k == key)
                        .map(|(_, v)| v.clone())
                        .unwrap_or(Value::Undefined))
                }
                "скопировать" | "copy" => Ok(target.clone()),
                _ => Err(LangError::Runtime(format!("метод соответствия {} не поддерживается", name))),
            },
            Value::Query(id) => match m.as_str() {
                "установитьтекст" | "settext" => {
                    let text = arg(0).to_1c_string();
                    let q = self.queries.get_mut(*id).ok_or_else(|| {
                        LangError::Runtime("объект Запрос не найден".into())
                    })?;
                    q.text = text;
                    Ok(Value::Undefined)
                }
                "установитьпараметр" | "setparameter" | "установитьзначениепараметра"
                | "setparametervalue" => {
                    let pname = arg(0).to_1c_string();
                    let value = arg(1);
                    let q = self.queries.get_mut(*id).ok_or_else(|| {
                        LangError::Runtime("объект Запрос не найден".into())
                    })?;
                    let lower_name = pname.to_lowercase();
                    if let Some(existing) = q
                        .params
                        .keys()
                        .find(|k| k.to_lowercase() == lower_name)
                        .cloned()
                    {
                        q.params.insert(existing, value);
                    } else {
                        q.params.insert(pname, value);
                    }
                    Ok(Value::Undefined)
                }
                "выполнить" | "execute" => self.exec_query_object(*id, false),
                "выполнитьпакет" | "executepackage" => self.exec_query_object(*id, true),
                "установитьменеджервременныхтаблиц" | "settemptablesmanager" => {
                    let value = arg(0);
                    let manager = match &value {
                        Value::Undefined | Value::Null => None,
                        Value::Structure(_) => {
                            let kind = marker_kind(&value).unwrap_or("");
                            if !names_eq(kind, "МенеджерВременныхТаблиц") {
                                return Err(LangError::Runtime(
                                    "Запрос.УстановитьМенеджерВременныхТаблиц: ожидался менеджер временных таблиц"
                                        .into(),
                                ));
                            }
                            let mid = streaming_id(&value)
                                .filter(|id| *id < self.temp_table_managers.len())
                                .ok_or_else(|| {
                                    LangError::Runtime(
                                        "менеджер временных таблиц не найден".into(),
                                    )
                                })?;
                            Some(mid)
                        }
                        other => {
                            return Err(LangError::Runtime(format!(
                                "Запрос.УстановитьМенеджерВременныхТаблиц: ожидался менеджер временных таблиц (получено {})",
                                other
                            )))
                        }
                    };
                    let q = self.queries.get_mut(*id).ok_or_else(|| {
                        LangError::Runtime("объект Запрос не найден".into())
                    })?;
                    q.temp_manager = manager;
                    Ok(Value::Undefined)
                }
                _ => Err(LangError::Runtime(format!(
                    "метод объекта Запрос {} не поддерживается",
                    name
                ))),
            },
            Value::QueryResult(id) => match m.as_str() {
                "выбрать" | "select" => {
                    if *id >= self.query_results.len() {
                        return Err(LangError::Runtime("результат запроса не найден".into()));
                    }
                    let sel_id = self.selections.len();
                    self.selections.push(QuerySelectionState {
                        result_id: *id,
                        pos: -1,
                    });
                    Ok(Value::QuerySelection(sel_id))
                }
                "выгрузить" | "unload" => {
                    let res = self.query_results.get(*id).ok_or_else(|| {
                        LangError::Runtime("результат запроса не найден".into())
                    })?;
                    let mut rows = Vec::with_capacity(res.rows.len());
                    for row in &res.rows {
                        let mut s = BTreeMap::new();
                        for (i, col) in res.columns.iter().enumerate() {
                            if let Some(v) = row.get(i) {
                                s.insert(col.clone(), v.clone());
                            }
                        }
                        rows.push(Value::Structure(s));
                    }
                    Ok(Value::Array(rows))
                }
                "пустой" | "isempty" => {
                    let res = self.query_results.get(*id).ok_or_else(|| {
                        LangError::Runtime("результат запроса не найден".into())
                    })?;
                    Ok(Value::Bool(res.rows.is_empty()))
                }
                "выгрузитьколонку" | "unloadcolumn" => {
                    let res = self.query_results.get(*id).ok_or_else(|| {
                        LangError::Runtime("результат запроса не найден".into())
                    })?;
                    let col_name = arg(0).to_1c_string();
                    let col = res.column_index(&col_name).ok_or_else(|| {
                        LangError::Runtime(format!(
                            "колонка {} не найдена в результате запроса",
                            col_name
                        ))
                    })?;
                    Ok(Value::Array(
                        res.rows
                            .iter()
                            .map(|r| r.get(col).cloned().unwrap_or(Value::Undefined))
                            .collect(),
                    ))
                }
                "колонки" | "columns" => {
                    let res = self.query_results.get(*id).ok_or_else(|| {
                        LangError::Runtime("результат запроса не найден".into())
                    })?;
                    Ok(Value::Array(
                        res.columns
                            .iter()
                            .map(|c| Value::String(c.clone()))
                            .collect(),
                    ))
                }
                _ => Err(LangError::Runtime(format!(
                    "метод результата запроса {} не поддерживается",
                    name
                ))),
            },
            Value::QuerySelection(id) => match m.as_str() {
                "следующий" | "next" => {
                    let sel = self.selections.get_mut(*id).ok_or_else(|| {
                        LangError::Runtime("выборка не найдена".into())
                    })?;
                    let total = self
                        .query_results
                        .get(sel.result_id)
                        .ok_or_else(|| LangError::Runtime("результат запроса не найден".into()))?
                        .rows
                        .len() as isize;
                    let next = sel.pos + 1;
                    if next < total {
                        sel.pos = next;
                        Ok(Value::Bool(true))
                    } else {
                        sel.pos = total;
                        Ok(Value::Bool(false))
                    }
                }
                "сбросить" | "reset" => {
                    let sel = self.selections.get_mut(*id).ok_or_else(|| {
                        LangError::Runtime("выборка не найдена".into())
                    })?;
                    sel.pos = -1;
                    Ok(Value::Undefined)
                }
                "количество" | "count" => {
                    let sel = self.selections.get(*id).ok_or_else(|| {
                        LangError::Runtime("выборка не найдена".into())
                    })?;
                    let total = self
                        .query_results
                        .get(sel.result_id)
                        .ok_or_else(|| LangError::Runtime("результат запроса не найден".into()))?
                        .rows
                        .len();
                    Ok(Value::Number(total as f64))
                }
                "обойти" | "bypass" => {
                    let sel = self.selections.get_mut(*id).ok_or_else(|| {
                        LangError::Runtime("выборка не найдена".into())
                    })?;
                    let total = self
                        .query_results
                        .get(sel.result_id)
                        .ok_or_else(|| LangError::Runtime("результат запроса не найден".into()))?
                        .rows
                        .len() as isize;
                    let next = sel.pos + 1;
                    if next < total {
                        sel.pos = next;
                        Ok(Value::Bool(true))
                    } else {
                        sel.pos = total;
                        Ok(Value::Bool(false))
                    }
                }
                "выбрать" | "select" => Ok(target.clone()),
                "владелец" | "owner" => {
                    let sel = self.selections.get(*id).ok_or_else(|| {
                        LangError::Runtime("выборка не найдена".into())
                    })?;
                    Ok(Value::QueryResult(sel.result_id))
                }
                "найтиследующий" | "findnext" => {
                    let needle = arg(0);
                    let cols: Option<Vec<String>> = match args.get(1) {
                        Some(Value::Undefined) | None => None,
                        Some(Value::String(text)) => Some(
                            text.split(',')
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect(),
                        ),
                        Some(Value::Array(items)) => {
                            Some(items.iter().map(|v| v.to_1c_string()).collect())
                        }
                        Some(other) => Some(vec![other.to_1c_string()]),
                    };
                    let (result_id, start_pos) = {
                        let sel = self.selections.get(*id).ok_or_else(|| {
                            LangError::Runtime("выборка не найдена".into())
                        })?;
                        (sel.result_id, sel.pos)
                    };
                    let res = self.query_results.get(result_id).ok_or_else(|| {
                        LangError::Runtime("результат запроса не найден".into())
                    })?;
                    let col_indices: Vec<usize> = match &cols {
                        Some(names) => names
                            .iter()
                            .filter_map(|n| res.column_index(n))
                            .collect(),
                        None => (0..res.columns.len()).collect(),
                    };
                    let mut found: Option<usize> = None;
                    for row_idx in ((start_pos + 1).max(0) as usize)..res.rows.len() {
                        let row = &res.rows[row_idx];
                        let matches = col_indices.iter().any(|ci| {
                            row.get(*ci)
                                .map(|v| *v == needle || v.to_1c_string() == needle.to_1c_string())
                                .unwrap_or(false)
                        });
                        if matches {
                            found = Some(row_idx);
                            break;
                        }
                    }
                    if let Some(found) = found {
                        if let Some(sel) = self.selections.get_mut(*id) {
                            sel.pos = found as isize;
                        }
                        Ok(Value::Bool(true))
                    } else {
                        Ok(Value::Bool(false))
                    }
                }
                _ => Err(LangError::Runtime(format!(
                    "метод выборки {} не поддерживается",
                    name
                ))),
            },
            Value::CatalogManager(catalog) => match m.as_str() {
                "создатьэлемент" | "createitem" => self.create_catalog_object(catalog),
                "найтипокоду" | "findbycode" => {
                    let code = arg(0).to_1c_string();
                    self.find_catalog_by_code(catalog, &code)
                }
                "найтипонаименованию" | "findbydescription" => {
                    let text = arg(0).to_1c_string();
                    self.find_catalog_by_description(catalog, &text)
                }
                "найтипореквизиту" | "findbyattribute" => {
                    let attr = arg(0).to_1c_string();
                    let value = arg(1);
                    self.find_catalog_by_attribute(catalog, &attr, &value)
                }
                "пустаяссылка" | "emptyref" => {
                    let meta = self.find_meta(catalog, ObjectKind::Catalog)?;
                    Ok(self.empty_manager_ref(&meta.name))
                }
                "выбрать" | "select" => self.catalog_choose(catalog),
                "получитьссылку" | "getref" => {
                    let meta = self.find_meta(catalog, ObjectKind::Catalog)?;
                    let key = arg(0).to_1c_string();
                    Ok(Value::Ref(Ref::new(&meta.name, &key)))
                }
                "метаданные" | "metadata" => {
                    let meta = self.find_meta(catalog, ObjectKind::Catalog)?;
                    Ok(self.meta_marker_from_meta(&meta))
                }
                "получитьмакет" | "getlayout" => {
                    Ok(self.make_layout_marker(Some(catalog), &arg(0).to_1c_string()))
                }
                _ => self.call_manager_module_exported(
                    ObjectKind::Catalog,
                    catalog,
                    name,
                    args,
                ),
            },
            Value::DocumentManager(doc_type) => match m.as_str() {
                "создатьдокумент" | "createdocument" => self.create_document_object(doc_type),
                "найтипономеру" | "findbynumber" => {
                    let number = arg(0).to_1c_string();
                    self.find_document_by_number(doc_type, &number)
                }
                "пустаяссылка" | "emptyref" => {
                    let meta = self.find_meta(doc_type, ObjectKind::Document)?;
                    Ok(self.empty_manager_ref(&meta.name))
                }
                "выбрать" | "select" => self.document_choose(doc_type),
                "получитьссылку" | "getref" => {
                    let meta = self.find_meta(doc_type, ObjectKind::Document)?;
                    let key = arg(0).to_1c_string();
                    Ok(Value::Ref(Ref::new(&meta.name, &key)))
                }
                "метаданные" | "metadata" => {
                    let meta = self.find_meta(doc_type, ObjectKind::Document)?;
                    Ok(self.meta_marker_from_meta(&meta))
                }
                "получитьмакет" | "getlayout" => {
                    Ok(self.make_layout_marker(Some(doc_type), &arg(0).to_1c_string()))
                }
                _ => self.call_manager_module_exported(
                    ObjectKind::Document,
                    doc_type,
                    name,
                    args,
                ),
            },
            Value::CatalogObject(id) => match m.as_str() {
                "записать" | "write" => self.write_catalog_object(*id),
                "прочитать" | "read" => self.read_catalog_object(*id),
                "удалить" | "delete" => self.delete_catalog_object(*id),
                "заполнить" | "fill" => {
                    if self.funcs.contains_key("заполнить") {
                        self.call_function("Заполнить", &[])
                    } else {
                        Ok(Value::Undefined)
                    }
                }
                "метаданные" | "metadata" => {
                    let meta = self
                        .catalog_objects
                        .get(*id)
                        .ok_or_else(|| LangError::Runtime("элемент справочника не найден".into()))?
                        .meta
                        .clone();
                    Ok(self.meta_marker_from_meta(&meta))
                }
                "этоновый" | "isnew" => Ok(Value::Bool(
                    !self
                        .catalog_objects
                        .get(*id)
                        .map(|o| o.written)
                        .unwrap_or(false),
                )),
                "получитьобъект" | "getobject" => {
                    let code = self
                        .catalog_objects
                        .get(*id)
                        .map(|o| o.code.clone())
                        .unwrap_or_default();
                    let meta = self
                        .catalog_objects
                        .get(*id)
                        .map(|o| o.meta.name.clone())
                        .unwrap_or_default();
                    self.ref_get_object(&Ref::new(&meta, &code))
                }
                _ => Err(LangError::Runtime(format!(
                    "метод элемента справочника {} не поддерживается",
                    name
                ))),
            },
            Value::DocumentObject(id) => match m.as_str() {
                "записать" | "write" => self.write_document_object(*id, false),
                "провести" | "post" => self.write_document_object(*id, true),
                "прочитать" | "read" => self.read_document_object(*id),
                "удалить" | "delete" => self.delete_document_object(*id),
                "заполнить" | "fill" => {
                    if self.funcs.contains_key("заполнить") {
                        self.call_function("Заполнить", &[])
                    } else {
                        Ok(Value::Undefined)
                    }
                }
                "метаданные" | "metadata" => {
                    let meta = self
                        .document_objects
                        .get(*id)
                        .ok_or_else(|| LangError::Runtime("документ не найден".into()))?
                        .meta
                        .clone();
                    Ok(self.meta_marker_from_meta(&meta))
                }
                "этоновый" | "isnew" => Ok(Value::Bool(
                    !self
                        .document_objects
                        .get(*id)
                        .map(|d| d.written)
                        .unwrap_or(false),
                )),
                _ => Err(LangError::Runtime(format!(
                    "метод документа {} не поддерживается",
                    name
                ))),
            },
            Value::Ref(r) => match m.as_str() {
                "получитьобъект" | "getobject" => self.ref_get_object(r),
                "пустой" | "isempty" => Ok(Value::Bool(r.key.is_empty())),
                "этоновый" | "isnew" => Ok(Value::Bool(false)),
                "метаданные" | "metadata" => {
                    if let Some(db) = &self.db {
                        if let Some(meta) = db
                            .config
                            .objects
                            .iter()
                            .find(|o| names_eq(&o.name, &r.object))
                        {
                            return Ok(self.meta_marker_from_meta(meta));
                        }
                    }
                    Ok(Value::Undefined)
                }
                _ => Err(LangError::Runtime(format!(
                    "метод ссылки {} не поддерживается",
                    name
                ))),
            },
            Value::TabularSection(id) => match m.as_str() {
                "добавить" | "add" => self.add_tabular_row(*id),
                "количество" | "count" => self.tabular_section_count(*id),
                "получить" | "get" => {
                    let idx = args
                        .first()
                        .and_then(|v| v.as_number())
                        .unwrap_or(-1.0) as isize;
                    self.section_row_handle(*id, idx)
                }
                "очистить" | "clear" => self.clear_tabular_section(*id),
                _ => Err(LangError::Runtime(format!(
                    "метод табличной части {} не поддерживается",
                    name
                ))),
            },
            Value::ValueTable(id) => match m.as_str() {
                "добавить" | "add" => self.vt_add_row(*id),
                "количество" | "count" => Ok(Value::Number(self.vt_table(*id)?.rows.len() as f64)),
                "получить" | "get" => {
                    let idx = arg(0).as_number().unwrap_or(-1.0) as isize;
                    self.vt_row_handle(*id, idx)
                }
                "удалить" | "delete" => {
                    let victim = arg(0);
                    if let Value::ValueTableRow(handle) = victim {
                        let (tid, ridx) = self.vt_row_parts(handle)?;
                        if tid != *id {
                            return Err(LangError::Runtime(
                                "ТаблицаЗначений.Удалить: строка принадлежит другой таблице"
                                    .into(),
                            ));
                        }
                        self.vt_delete_row(*id, ridx as isize)
                    } else {
                        let idx = victim.as_number().unwrap_or(-1.0) as isize;
                        self.vt_delete_row(*id, idx)
                    }
                }
                "очистить" | "clear" => {
                    let table = self.vt_table_mut(*id)?;
                    table.rows.clear();
                    Ok(Value::Undefined)
                }
                "выгрузитьколонку" | "unloadcolumn" => {
                    let col = arg(0).to_1c_string();
                    self.vt_unload_column(*id, &col)
                }
                "загрузитьколонку" | "loadcolumn" => {
                    let array = arg(0);
                    let col = arg(1).to_1c_string();
                    self.vt_load_column(&array, *id, &col)
                }
                "найти" | "find" => {
                    let value = arg(0);
                    let col = arg(1).to_1c_string();
                    self.vt_find(*id, &value, &col)
                }
                "сортировать" | "sort" => {
                    let spec = arg(0);
                    self.vt_sort(*id, &spec)
                }
                "найтистроки" | "findrows" => {
                    let filter = arg(0);
                    self.vt_find_rows(*id, &filter)
                }
                "вставить" | "insert" => {
                    let idx = arg(0).as_number().unwrap_or(-1.0) as isize;
                    self.vt_insert_row(*id, idx)
                }
                "скопировать" | "copy" => {
                    let state = self.vt_table(*id)?.clone();
                    let new_id = self.value_tables.len();
                    self.value_tables.push(state);
                    Ok(Value::ValueTable(new_id))
                }
                "свернуть" | "convolve" | "group" => {
                    let cols = arg(0);
                    let sums = arg(1);
                    self.vt_convolve(*id, &cols, &sums)
                }
                "заполнитьзначения" | "fillvalues" => {
                    let value = arg(0);
                    let cols = arg(1);
                    self.vt_fill_values(*id, &value, &cols)
                }
                "итог" | "total" => {
                    let col = arg(0).to_1c_string();
                    self.vt_total(*id, &col)
                }
                "выбратьстроку" | "chooserow" => self.vt_choose_row(*id),
                "выбратьстроки" | "chooserows" => self.vt_choose_rows(*id),
                "выгрузить" | "unload" => {
                    let cols = arg(0);
                    self.vt_unload(*id, &cols)
                }
                _ => Err(LangError::Runtime(format!(
                    "метод таблицы значений {} не поддерживается",
                    name
                ))),
            },
            Value::ValueTableColumns(id) => match m.as_str() {
                // Type descriptor arguments (length/precision) are accepted
                // and ignored (modeled).
                "добавить" | "add" => {
                    let col = arg(0).to_1c_string();
                    self.vt_columns_add(*id, &col)
                }
                "количество" | "count" => {
                    Ok(Value::Number(self.vt_table(*id)?.columns.len() as f64))
                }
                "найти" | "find" => {
                    let name = arg(0).to_1c_string();
                    self.vt_columns_find(*id, &name)
                }
                "удалить" | "delete" => {
                    let victim = arg(0);
                    if let Some(n) = victim.as_number() {
                        let idx = n as isize;
                        let name = self
                            .vt_table(*id)?
                            .columns
                            .get(idx.max(0) as usize)
                            .cloned()
                            .ok_or_else(|| {
                                LangError::Runtime(
                                    "КолонкиТаблицыЗначений.Удалить: индекс вне границ".into(),
                                )
                            })?;
                        self.vt_columns_remove(*id, &name)
                    } else {
                        let name = victim.to_1c_string();
                        self.vt_columns_remove(*id, &name)
                    }
                }
                "получить" | "get" => {
                    let idx = arg(0).as_number().unwrap_or(-1.0) as isize;
                    Ok(self
                        .vt_table(*id)?
                        .columns
                        .get(idx.max(0) as usize)
                        .map(|c| Value::String(c.clone()))
                        .unwrap_or(Value::Undefined))
                }
                _ => Err(LangError::Runtime(format!(
                    "метод колонок таблицы значений {} не поддерживается",
                    name
                ))),
            },
            Value::ValueTableRow(handle) => match m.as_str() {
                "владелец" | "owner" => {
                    let (table_id, _) = self.vt_row_parts(*handle)?;
                    Ok(Value::ValueTable(table_id))
                }
                "индекс" | "index" => {
                    let (_, row_idx) = self.vt_row_parts(*handle)?;
                    Ok(Value::Number(row_idx as f64))
                }
                "скопировать" | "copy" => {
                    let (table_id, row_idx) = self.vt_row_parts(*handle)?;
                    let table = self.vt_table(table_id)?;
                    let mut s = BTreeMap::new();
                    if let Some(row) = table.rows.get(row_idx) {
                        for c in &table.columns {
                            s.insert(
                                c.clone(),
                                row.get(c).cloned().unwrap_or(Value::Undefined),
                            );
                        }
                    }
                    Ok(Value::Structure(s))
                }
                _ => Err(LangError::Runtime(format!(
                    "метод строки таблицы значений {} не поддерживается",
                    name
                ))),
            },
            other => Err(LangError::Runtime(format!(
                "метод {} у значения типа {} не поддерживается",
                name, other
            ))),
        }
    }
}

fn names_eq(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn expr_field_chain(expr: &Expr) -> Option<(String, Vec<String>)> {
    match expr {
        Expr::Var(name) => Some((name.clone(), Vec::new())),
        Expr::Field { target, name } => {
            let (root, mut path) = expr_field_chain(target)?;
            path.push(name.clone());
            Some((root, path))
        }
        _ => None,
    }
}

fn assign_nested_structure_field(
    slot: &mut Value,
    path: &[String],
    name: &str,
    value: Value,
) -> Result<bool, LangError> {
    let Value::Structure(s) = slot else {
        return Ok(false);
    };
    if let Some(kind) = s.get(MARKER_KEY).and_then(|v| v.as_str()) {
        let kind = norm(kind);
        if kind == "фиксированнаяструктура" || kind == "fixedstructure" {
            return Err(LangError::Runtime(
                "ФиксированнаяСтруктура: изменение свойств невозможно".into(),
            ));
        }
        if matches!(
            kind.as_str(),
            "элементсписказначений"
                | "строкадеревазначений"
                | "уникальныйидентификатор"
                | "списокзначений"
                | "деревозначений"
                | "строкидеревазначений"
                | "колонкидеревазначений"
                | "менеджервременныхтаблиц"
                | "чтениетекста"
                | "записьтекста"
                | "потоквпамяти"
                | "memorystream"
                | "буфердвоичныхданных"
                | "binarybuffer"
                | "binarydatabuffer"
                | "чтениеданных"
                | "datareader"
                | "записьданных"
                | "datawriter"
                | "результатчтенияданных"
                | "datareadresult"
                | "построительdom"
                | "dombuilder"
                | "записьdom"
                | "domwriter"
                | "чтениеhtml"
                | "htmlreader"
                | "записьhtml"
                | "htmlwriter"
                | "документdom"
                | "domdocument"
                | "элементdom"
                | "domelement"
                | "атрибутdom"
                | "domattribute"
                | "текстdom"
                | "domtext"
                | "комментарийdom"
                | "domcomment"
                | "узелdom"
                | "domnode"
                | "инструкцияобработкиdom"
                | "списокузловdom"
                | "domnodelist"
                | "коллекцияатрибутовdom"
                | "domattributecollection"
                | "полекомпоновкиданных"
                | "datacompositionfield"
                | "параметркомпоновкиданных"
                | "datacompositionparameter"
                | "параметрвыбора"
                | "choiceparameter"
                | "описаниеоповещения"
                | "notificationdescription"
                | "результатdomxpath"
                | "domxpathresult"
                | "разыменовательпространствименdom"
        ) {
            return Ok(false);
        }
    }
    if path.is_empty() {
        let existing = s.keys().find(|k| names_eq(k, name)).cloned();
        s.insert(existing.unwrap_or_else(|| name.to_string()), value);
        return Ok(true);
    }
    let seg = &path[0];
    let existing = s.keys().find(|k| names_eq(k, seg)).cloned();
    if let Some(key) = existing {
        let child = s.get_mut(&key).unwrap();
        if matches!(child, Value::Undefined | Value::Null) {
            *child = Value::Structure(BTreeMap::new());
        }
        if !matches!(child, Value::Structure(_)) {
            return Ok(false);
        }
        return assign_nested_structure_field(child, &path[1..], name, value);
    }
    let mut child = Value::Structure(BTreeMap::new());
    if assign_nested_structure_field(&mut child, &path[1..], name, value)? {
        s.insert(seg.clone(), child);
        Ok(true)
    } else {
        Ok(false)
    }
}

fn lookup_attr<'a>(attrs: &'a BTreeMap<String, Value>, name: &str) -> Option<&'a Value> {
    attrs
        .get(name)
        .or_else(|| attrs.iter().find(|(k, _)| names_eq(k, name)).map(|(_, v)| v))
}

fn coerce_number_cell(value: Value, column: &str) -> Result<Value, LangError> {
    match value {
        Value::Number(n) => Ok(Value::Number(n)),
        Value::String(s) => {
            let t = s.trim().replace(' ', "").replace(',', ".");
            if t.is_empty() {
                Ok(Value::Number(0.0))
            } else {
                t.parse::<f64>().map(Value::Number).map_err(|_| {
                    LangError::Runtime(format!(
                        "не удалось преобразовать '{}' в число для колонки {}",
                        s, column
                    ))
                })
            }
        }
        other => Ok(other),
    }
}

fn normalize_date_assignment(value: Value, field: &str) -> Result<String, LangError> {
    match value {
        Value::Date(s) | Value::String(s) => {
            let trimmed = s.trim().to_string();
            if (trimmed.len() == 8 || trimmed.len() == 14)
                && trimmed.chars().all(|c| c.is_ascii_digit())
            {
                if let Value::Date(d) = parse_date_literal(&trimmed) {
                    return Ok(d);
                }
            }
            Ok(trimmed)
        }
        other => Err(LangError::Runtime(format!(
            "{}: ожидалась дата или строка, получено {}",
            field, other
        ))),
    }
}

/// Normalizes a `СубконтоДт`/`СубконтоКт` field value to a list of values:
/// an array keeps its filled items, a single value becomes one item, and
/// `Неопределено`/`Null`/empty arrays become an empty list.
fn subconto_values(value: &Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items
            .iter()
            .filter(|v| !matches!(v, Value::Undefined | Value::Null))
            .cloned()
            .collect(),
        Value::Undefined | Value::Null => Vec::new(),
        other => vec![other.clone()],
    }
}

/// The query engine only does ASCII case folding for parameter lookup, while
/// 1C parameter names are Unicode case-insensitive. Add exact-spelling keys for
/// every `&Параметр` mentioned in the query text.
fn effective_query_params(
    text: &str,
    params: &BTreeMap<String, Value>,
) -> BTreeMap<String, Value> {
    let mut out = params.clone();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '&' {
            let start = i + 1;
            let mut j = start;
            while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            if j > start {
                let name: String = chars[start..j].iter().collect();
                if !out.contains_key(&name) {
                    let lower = name.to_lowercase();
                    if let Some(value) = params
                        .iter()
                        .find(|(k, _)| k.to_lowercase() == lower)
                        .map(|(_, v)| v.clone())
                    {
                        out.insert(name, value);
                    }
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Sort key for value table columns: Undefined/Null last, numbers numeric,
/// strings lexicographic, dates chronologically when parseable, everything
/// else by its 1C string form.
fn compare_vt_values(a: &Value, b: &Value) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let an = matches!(a, Value::Undefined | Value::Null);
    let bn = matches!(b, Value::Undefined | Value::Null);
    if an || bn {
        return match (an, bn) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            _ => unreachable!(),
        };
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        (Value::String(x), Value::String(y)) => x.cmp(y),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::Date(x), Value::Date(y)) => match (parse_date_parts(x), parse_date_parts(y)) {
            (Some(px), Some(py)) => date_to_secs(px).cmp(&date_to_secs(py)),
            _ => x.cmp(y),
        },
        (Value::Ref(x), Value::Ref(y)) => {
            (x.object.as_str(), x.key.as_str()).cmp(&(y.object.as_str(), y.key.as_str()))
        }
        _ => a.to_1c_string().cmp(&b.to_1c_string()),
    }
}

fn is_map_key(v: &Value) -> bool {
    matches!(v, Value::String(_) | Value::Number(_))
}

/// Inserts or replaces a value in an insertion-ordered 1C map.
fn map_insert(map: &mut Vec<(Value, Value)>, key: Value, value: Value) {
    if let Some((_, existing)) = map.iter_mut().find(|(k, _)| *k == key) {
        *existing = value;
    } else {
        map.push((key, value));
    }
}

fn default_line_separator() -> String {
    if cfg!(windows) {
        "\r\n".to_string()
    } else {
        "\n".to_string()
    }
}

fn sort_direction_desc(v: &Value) -> bool {
    let text = value_text_plain(v).to_lowercase();
    text.contains("убыв") || text.contains("desc") || text.contains("вниз")
}

/// Parses 1C sort specifications like `"Ключ Убыв"`, `"Имя, Сумма Возр"` or
/// an array of such strings into `(column, descending)` pairs.
fn parse_sort_specs(spec: &Value) -> Vec<(String, bool)> {
    let mut parts: Vec<String> = Vec::new();
    match spec {
        Value::String(text) => {
            for part in text.split(',') {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    parts.push(trimmed.to_string());
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                parts.extend(parse_sort_specs(item).into_iter().map(|(c, d)| {
                    if d {
                        format!("{} Убыв", c)
                    } else {
                        c
                    }
                }));
            }
        }
        Value::Undefined | Value::Null => {}
        other => {
            let text = value_text_plain(other);
            for part in text.split(',') {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    parts.push(trimmed.to_string());
                }
            }
        }
    }
    let mut out = Vec::new();
    for part in parts {
        let lower = part.to_lowercase();
        let mut desc = false;
        let mut column = part.trim().to_string();
        for (suffix, is_desc) in [
            (" убыв", true),
            (" desc", true),
            (" убывание", true),
            (" возр", false),
            (" asc", false),
            (" возрастание", false),
        ] {
            if lower.ends_with(suffix) {
                let cut = part.len() - suffix.len();
                if part.is_char_boundary(cut) {
                    column = part[..cut].trim().to_string();
                    desc = is_desc;
                }
                break;
            }
        }
        if !column.is_empty() {
            out.push((column, desc));
        }
    }
    out
}

/// Splits a 1C query text into `;`-separated statements, ignoring separators
/// inside string literals, line comments and block comments. Statements keep
/// their original text (trimmed).
fn split_query_statements(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    let mut i = 0usize;
    let mut quote: Option<char> = None;
    let mut line_comment = false;
    let mut block_comment = false;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if line_comment {
            current.push(c);
            if c == '\n' {
                line_comment = false;
            }
            i += 1;
            continue;
        }
        if block_comment {
            current.push(c);
            if c == '*' && next == Some('/') {
                current.push('/');
                i += 2;
                block_comment = false;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(q) = quote {
            current.push(c);
            if c == q {
                if next == Some(q) {
                    current.push(q);
                    i += 2;
                    continue;
                }
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            quote = Some(c);
            current.push(c);
            i += 1;
            continue;
        }
        if c == '/' && next == Some('/') {
            line_comment = true;
            current.push(c);
            current.push('/');
            i += 2;
            continue;
        }
        if c == '/' && next == Some('*') {
            block_comment = true;
            current.push(c);
            current.push('*');
            i += 2;
            continue;
        }
        if c == ';' {
            let stmt = current.trim().to_string();
            if !stmt.is_empty() {
                out.push(stmt);
            }
            current.clear();
            i += 1;
            continue;
        }
        current.push(c);
        i += 1;
    }
    let stmt = current.trim().to_string();
    if !stmt.is_empty() {
        out.push(stmt);
    }
    out
}

/// Lowercase words of a query statement (string literals and comments are
/// skipped).
fn query_words(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    let mut i = 0usize;
    let mut quote: Option<char> = None;
    let mut line_comment = false;
    let mut block_comment = false;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if line_comment {
            if c == '\n' {
                line_comment = false;
            }
            i += 1;
            continue;
        }
        if block_comment {
            if c == '*' && next == Some('/') {
                block_comment = false;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(q) = quote {
            if c == q {
                if next == Some(q) {
                    i += 2;
                    continue;
                }
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            quote = Some(c);
            i += 1;
            continue;
        }
        if c == '/' && next == Some('/') {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            line_comment = true;
            i += 2;
            continue;
        }
        if c == '/' && next == Some('*') {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            block_comment = true;
            i += 2;
            continue;
        }
        if c.is_alphanumeric() || c == '_' {
            current.push(c);
        } else if !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
        i += 1;
    }
    if !current.is_empty() {
        out.push(current);
    }
    out.into_iter().map(|w| w.to_lowercase()).collect()
}

/// `Some((is_create, name))` when the query statement creates or destroys a
/// temporary table (`ПОМЕСТИТЬ <Имя>` / `УНИЧТОЖИТЬ <Имя>`).
fn query_temp_effect(statement: &str) -> Option<(bool, String)> {
    let words = query_words(statement);
    if words.is_empty() {
        return None;
    }
    if words[0] == "уничтожить" || words[0] == "destroy" {
        return words.get(1).cloned().map(|n| (false, n));
    }
    for i in 0..words.len() {
        if words[i] == "поместить" || words[i] == "into" {
            if let Some(name) = words.get(i + 1) {
                return Some((true, name.clone()));
            }
        }
    }
    None
}

fn str_find(hay: &str, needle: &str, backward: bool, start: Option<f64>) -> usize {
    let h: Vec<char> = hay.chars().collect();
    let n: Vec<char> = needle.chars().collect();
    if n.is_empty() || n.len() > h.len() {
        return 0;
    }
    if backward {
        let len = h.len();
        let sp = start.unwrap_or(len as f64);
        if !sp.is_finite() || sp < 1.0 {
            return 0;
        }
        let start0 = ((sp.trunc() as isize).clamp(1, len as isize) as usize) - 1;
        let mut i = start0.min(len - n.len());
        loop {
            if h[i..].starts_with(&n) {
                return i + 1;
            }
            if i == 0 {
                break;
            }
            i -= 1;
        }
        0
    } else {
        let sp = start.unwrap_or(1.0);
        if !sp.is_finite() || sp < 1.0 {
            return 0;
        }
        let from = (sp.trunc() as usize).saturating_sub(1);
        if from > h.len() {
            return 0;
        }
        let mut i = from;
        while i + n.len() <= h.len() {
            if h[i..].starts_with(&n) {
                return i + 1;
            }
            i += 1;
        }
        0
    }
}

/// `(year, month, day, hour, minute, second)`.
type DateParts = (i64, i64, i64, i64, i64, i64);

fn parse_date_parts(s: &str) -> Option<DateParts> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if matches!(t.len(), 8 | 12 | 14) && t.chars().all(|c| c.is_ascii_digit()) {
        let y: i64 = t[0..4].parse().ok()?;
        let mo: i64 = t[4..6].parse().ok()?;
        let d: i64 = t[6..8].parse().ok()?;
        let (h, mi, se) = if t.len() >= 12 {
            let se = if t.len() == 14 {
                t[12..14].parse().ok()?
            } else {
                0
            };
            (
                t[8..10].parse().ok()?,
                t[10..12].parse().ok()?,
                se,
            )
        } else {
            (0, 0, 0)
        };
        if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 59 {
            return None;
        }
        return Some((y, mo, d, h, mi, se));
    }
    let mut parts = t.split_whitespace();
    let date_part = parts.next()?;
    let time_part = parts.next().unwrap_or("");
    let dparts: Vec<&str> = date_part.split('.').collect();
    if dparts.len() != 3 {
        return None;
    }
    let d: i64 = dparts[0].trim().parse().ok()?;
    let mo: i64 = dparts[1].trim().parse().ok()?;
    let y: i64 = dparts[2].trim().parse().ok()?;
    let (h, mi, se) = if time_part.is_empty() {
        (0, 0, 0)
    } else {
        let tparts: Vec<&str> = time_part.split(':').collect();
        if tparts.len() < 2 || tparts.len() > 3 {
            return None;
        }
        let h: i64 = tparts[0].trim().parse().ok()?;
        let mi: i64 = tparts[1].trim().parse().ok()?;
        let se: i64 = if tparts.len() == 3 {
            tparts[2].trim().parse().ok()?
        } else {
            0
        };
        (h, mi, se)
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    Some((y, mo, d, h, mi, se))
}

fn format_date_parts(p: DateParts) -> String {
    let (y, mo, d, h, mi, se) = p;
    format!("{:02}.{:02}.{:04} {}:{:02}:{:02}", d, mo, y, h, mi, se)
}

fn date_arg_parts(v: &Value) -> Option<DateParts> {
    match v {
        Value::Date(s) | Value::String(s) => parse_date_parts(s),
        _ => None,
    }
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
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

fn date_to_secs(p: DateParts) -> i64 {
    let (y, mo, d, h, mi, se) = p;
    days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se
}

fn secs_to_date_string(total: i64) -> String {
    let days = total.div_euclid(86400);
    let rem = total.rem_euclid(86400);
    let (y, mo, d) = civil_from_days(days);
    let h = rem / 3600;
    let mi = (rem % 3600) / 60;
    let se = rem % 60;
    format_date_parts((y, mo, d, h, mi, se))
}

fn add_days_to_date(s: &str, days: f64) -> Value {
    if s.trim().is_empty() {
        return Value::Date(String::new());
    }
    let Some(p) = parse_date_parts(s) else {
        return Value::Date(s.to_string());
    };
    if !days.is_finite() {
        return Value::Date(s.to_string());
    }
    let delta = (days * 86400.0).round() as i64;
    let total = date_to_secs(p).saturating_add(delta);
    Value::Date(secs_to_date_string(total))
}

fn date_diff_seconds(a: &str, b: &str) -> f64 {
    let (Some(pa), Some(pb)) = (parse_date_parts(a), parse_date_parts(b)) else {
        return 0.0;
    };
    (date_to_secs(pa) - date_to_secs(pb)) as f64
}

fn add_months_to_date(s: &str, months: i64) -> Value {
    if s.trim().is_empty() {
        return Value::Date(String::new());
    }
    let Some((y, mo, d, h, mi, se)) = parse_date_parts(s) else {
        return Value::Date(s.to_string());
    };
    let total = y * 12 + (mo - 1) + months;
    let ny = total.div_euclid(12);
    let nmo = total.rem_euclid(12) + 1;
    let nd = d.min(days_in_month(ny, nmo));
    Value::Date(format_date_parts((ny, nmo, nd, h, mi, se)))
}

/// Date boundary helpers for НачалоМесяца/КонецМесяца/НачалоГода/КонецГода,
/// НачалоДня/КонецДня, НачалоЧаса/КонецЧаса and НачалоНедели/КонецНедели.
/// Starts return `0:00:00`, ends return `23:59:59` (weeks start on Monday);
/// unparseable/empty input returns an empty date.
#[derive(Clone, Copy)]
enum Boundary {
    MonthStart,
    MonthEnd,
    QuarterStart,
    QuarterEnd,
    YearStart,
    YearEnd,
    DayStart,
    DayEnd,
    HourStart,
    HourEnd,
    WeekStart,
    WeekEnd,
    MinuteStart,
    MinuteEnd,
    SecondStart,
    SecondEnd,
    DecadeStart,
    DecadeEnd,
    HalfYearStart,
    HalfYearEnd,
}

fn date_boundary(v: &Value, boundary: Boundary) -> Value {
    let Some((y, mo, d, h, mi, se)) = date_arg_parts(v) else {
        return Value::Date(String::new());
    };
    let days = days_from_civil(y, mo, d);
    let parts = match boundary {
        Boundary::MonthStart => (y, mo, 1, 0, 0, 0),
        Boundary::MonthEnd => (y, mo, days_in_month(y, mo), 23, 59, 59),
        Boundary::QuarterStart => {
            let qm = ((mo - 1) / 3) * 3 + 1;
            (y, qm, 1, 0, 0, 0)
        }
        Boundary::QuarterEnd => {
            let qm = ((mo - 1) / 3) * 3 + 3;
            (y, qm, days_in_month(y, qm), 23, 59, 59)
        }
        Boundary::HalfYearStart => {
            let hm = if mo <= 6 { 1 } else { 7 };
            (y, hm, 1, 0, 0, 0)
        }
        Boundary::HalfYearEnd => {
            let hm = if mo <= 6 { 6 } else { 12 };
            (y, hm, days_in_month(y, hm), 23, 59, 59)
        }
        Boundary::YearStart => (y, 1, 1, 0, 0, 0),
        Boundary::YearEnd => (y, 12, 31, 23, 59, 59),
        Boundary::DayStart => (y, mo, d, 0, 0, 0),
        Boundary::DayEnd => (y, mo, d, 23, 59, 59),
        Boundary::HourStart => (y, mo, d, h, 0, 0),
        Boundary::HourEnd => (y, mo, d, h, 59, 59),
        Boundary::MinuteStart => (y, mo, d, h, mi, 0),
        Boundary::MinuteEnd => (y, mo, d, h, mi, 59),
        Boundary::SecondStart => (y, mo, d, h, mi, se),
        Boundary::SecondEnd => (y, mo, d, h, mi, se),
        Boundary::DecadeStart => {
            let dd = ((d - 1) / 10) * 10 + 1;
            (y, mo, dd, 0, 0, 0)
        }
        Boundary::DecadeEnd => {
            let dd = (((d - 1) / 10) * 10 + 10).min(days_in_month(y, mo));
            (y, mo, dd, 23, 59, 59)
        }
        Boundary::WeekStart => {
            let weekday = (days + 3).rem_euclid(7);
            let (sy, smo, sd) = civil_from_days(days - weekday);
            (sy, smo, sd, 0, 0, 0)
        }
        Boundary::WeekEnd => {
            let weekday = (days + 3).rem_euclid(7);
            let (ey, emo, ed) = civil_from_days(days - weekday + 6);
            (ey, emo, ed, 23, 59, 59)
        }
    };
    Value::Date(format_date_parts(parts))
}

const MONTHS_NOMINATIVE_RU: [&str; 12] = [
    "Январь",
    "Февраль",
    "Март",
    "Апрель",
    "Май",
    "Июнь",
    "Июль",
    "Август",
    "Сентябрь",
    "Октябрь",
    "Ноябрь",
    "Декабрь",
];

const MONTHS_GENITIVE_RU: [&str; 12] = [
    "января",
    "февраля",
    "марта",
    "апреля",
    "мая",
    "июня",
    "июля",
    "августа",
    "сентября",
    "октября",
    "ноября",
    "декабря",
];

fn period_kind_norm(kind: &str) -> String {
    let k = kind.trim().to_lowercase();
    match k.as_str() {
        "год" | "year" => "год".into(),
        "полугодие" | "halfyear" | "half-year" => "полугодие".into(),
        "квартал" | "quarter" => "квартал".into(),
        "месяц" | "month" => "месяц".into(),
        "декада" | "decade" => "декада".into(),
        "неделя" | "week" => "неделя".into(),
        "день" | "day" => "день".into(),
        "час" | "hour" => "час".into(),
        "минута" | "minute" => "минута".into(),
        "секунда" | "second" => "секунда".into(),
        other => other.to_string(),
    }
}

fn period_boundary_by_kind(v: &Value, kind: &str, end: bool) -> Value {
    let boundary = match period_kind_norm(kind).as_str() {
        "год" => {
            if end {
                Boundary::YearEnd
            } else {
                Boundary::YearStart
            }
        }
        "полугодие" => {
            if end {
                Boundary::HalfYearEnd
            } else {
                Boundary::HalfYearStart
            }
        }
        "квартал" => {
            if end {
                Boundary::QuarterEnd
            } else {
                Boundary::QuarterStart
            }
        }
        "месяц" => {
            if end {
                Boundary::MonthEnd
            } else {
                Boundary::MonthStart
            }
        }
        "декада" => {
            if end {
                Boundary::DecadeEnd
            } else {
                Boundary::DecadeStart
            }
        }
        "неделя" => {
            if end {
                Boundary::WeekEnd
            } else {
                Boundary::WeekStart
            }
        }
        "час" => {
            if end {
                Boundary::HourEnd
            } else {
                Boundary::HourStart
            }
        }
        "минута" => {
            if end {
                Boundary::MinuteEnd
            } else {
                Boundary::MinuteStart
            }
        }
        "секунда" => {
            if end {
                Boundary::SecondEnd
            } else {
                Boundary::SecondStart
            }
        }
        _ => {
            if end {
                Boundary::DayEnd
            } else {
                Boundary::DayStart
            }
        }
    };
    date_boundary(v, boundary)
}

/// `ПредставлениеПериода(Дата, ВидПериода)` modeled after the Russian 1C
/// presentation:
/// * `Год` -> `2026`
/// * `Квартал` -> `3 квартал 2026 г.`
/// * `Месяц` -> `Декабрь 2026 г.`
/// * `Декада` -> `2 декада декабря 2026 г.`
/// * `Неделя` -> `Неделя 14.12.2026 - 20.12.2026`
/// * `День` -> `20 декабря 2026 г.`
/// * `Час` / `Минута` / `Секунда` -> `20 декабря 2026 г. 12` / `... 12:34`
///   / `... 12:34:56`.
fn period_presentation(v: &Value, kind: &str) -> String {
    let Some((y, mo, d, h, mi, se)) = date_arg_parts(v) else {
        return String::new();
    };
    let mo_idx = (mo - 1).clamp(0, 11) as usize;
    let month_nom = MONTHS_NOMINATIVE_RU[mo_idx];
    let month_gen = MONTHS_GENITIVE_RU[mo_idx];
    match period_kind_norm(kind).as_str() {
        "год" => format!("{:04}", y),
        "полугодие" => {
            let half = if mo <= 6 { 1 } else { 2 };
            format!("{} полугодие {} г.", half, y)
        }
        "квартал" => {
            let quarter = (mo - 1) / 3 + 1;
            format!("{} квартал {} г.", quarter, y)
        }
        "месяц" => format!("{} {} г.", month_nom, y),
        "декада" => {
            let decade = (d - 1) / 10 + 1;
            format!("{} декада {} {} г.", decade, month_gen, y)
        }
        "неделя" => {
            let days = days_from_civil(y, mo, d);
            let weekday = (days + 3).rem_euclid(7);
            let (sy, smo, sd) = civil_from_days(days - weekday);
            let (ey, emo, ed) = civil_from_days(days - weekday + 6);
            format!(
                "Неделя {:02}.{:02}.{:04} - {:02}.{:02}.{:04}",
                sd, smo, sy, ed, emo, ey
            )
        }
        "час" => format!("{:02} {} {} г. {:02}", d, month_gen, y, h),
        "минута" => format!(
            "{:02} {} {} г. {:02}:{:02}",
            d, month_gen, y, h, mi
        ),
        "секунда" => format!(
            "{:02} {} {} г. {:02}:{:02}:{:02}",
            d, month_gen, y, h, mi, se
        ),
        _ => format!("{:02} {} {} г.", d, month_gen, y),
    }
}

/// `НСтр`: picks a localized string from a template such as
/// `ru = 'Закрыть'; en = 'Close'` for the requested language (default `ru`,
/// falling back to `ru` and then to the first entry). A template without
/// language entries is returned unchanged (modeled).
fn nstr(template: &str, lang: &str) -> String {
    let chars: Vec<char> = template.chars().collect();
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        while i < chars.len() && (chars[i].is_whitespace() || chars[i] == ';') {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let start = i;
        while i < chars.len()
            && chars[i] != '='
            && chars[i] != ';'
            && !chars[i].is_whitespace()
        {
            i += 1;
        }
        let key: String = chars[start..i].iter().collect();
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() || chars[i] != '=' {
            continue;
        }
        i += 1;
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        let text = if i < chars.len() && (chars[i] == '\'' || chars[i] == '"') {
            let quote = chars[i];
            i += 1;
            let mut out = String::new();
            while i < chars.len() {
                if chars[i] == quote {
                    if i + 1 < chars.len() && chars[i + 1] == quote {
                        out.push(quote);
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                out.push(chars[i]);
                i += 1;
            }
            out
        } else {
            let from = i;
            while i < chars.len() && chars[i] != ';' {
                i += 1;
            }
            chars[from..i]
                .iter()
                .collect::<String>()
                .trim()
                .to_string()
        };
        if !key.is_empty() {
            entries.push((key.to_lowercase(), text));
        }
    }
    if entries.is_empty() {
        return template.to_string();
    }
    let want = lang.trim().to_lowercase();
    let base = want
        .split(|c| c == '_' || c == '-')
        .next()
        .unwrap_or("")
        .to_string();
    if let Some((_, value)) = entries
        .iter()
        .find(|(l, _)| *l == want || (!base.is_empty() && *l == base))
    {
        return value.clone();
    }
    if let Some((_, value)) = entries.iter().find(|(l, _)| l == "ru") {
        return value.clone();
    }
    entries
        .into_iter()
        .next()
        .map(|(_, value)| value)
        .unwrap_or_else(|| template.to_string())
}

/// `СтрокаСЧислом`: numeric plural-form template. The 1C template consists of
/// six `;`-separated forms selected by the numeral category (0/zero, 1/one,
/// 2/two, few, many, fractional/other); `%1` is replaced with the formatted
/// number. Empty forms fall back to the nearest applicable form (other/many),
/// which matches Russian (`;%1 день;;%1 дня;%1 дней;%1 дня`) and English
/// (`;left %1 day;;;;left %1 days`) templates.
fn string_with_number(template: &str, number: f64, _view: &str, fmt: &str) -> String {
    let formatted = if fmt.trim().is_empty() {
        format_value(&Value::Number(number), "ЧН=0;")
    } else {
        format_value(&Value::Number(number), fmt)
    };
    let parts: Vec<&str> = template.split(';').collect();
    if parts.len() < 6 {
        return template.replace("%1", &formatted);
    }
    let abs = number.abs();
    let fractional = (abs.fract() > 1e-9) && abs.is_finite();
    let integer_part = abs.trunc() as i64;
    let idx = if fractional {
        5
    } else if integer_part == 0 {
        0
    } else {
        let d = integer_part % 10;
        let h = integer_part % 100;
        if d == 1 && h != 11 {
            1
        } else if (2..=4).contains(&d) && !(12..=14).contains(&h) {
            3
        } else {
            4
        }
    };
    let mut chosen = parts[idx].to_string();
    if chosen.is_empty() {
        let fallbacks: &[usize] = match idx {
            0 => &[4, 5, 3, 1],
            5 => &[4, 0, 1, 3],
            _ => &[5, 4, 0, 1, 3],
        };
        for &candidate in fallbacks {
            if !parts[candidate].is_empty() {
                chosen = parts[candidate].to_string();
                break;
            }
        }
    }
    chosen.replace("%1", &formatted)
}

fn make_xdto_type(uri: &str, type_name: &str) -> Value {
    let mut s = BTreeMap::new();
    s.insert(MARKER_KEY.to_string(), Value::String("ТипXDTO".into()));
    s.insert("ПространствоИмен".to_string(), Value::String(uri.to_string()));
    s.insert("ИмяТипа".to_string(), Value::String(type_name.to_string()));
    s.insert("Имя".to_string(), Value::String(type_name.to_string()));
    Value::Structure(s)
}

fn make_xdto_package(uri: &str) -> Value {
    let mut s = BTreeMap::new();
    s.insert(MARKER_KEY.to_string(), Value::String("ПакетXDTO".into()));
    s.insert("URI".to_string(), Value::String(uri.to_string()));
    s.insert("ПространствоИмен".to_string(), Value::String(uri.to_string()));
    Value::Structure(s)
}

fn make_xdto_object(uri: &str, type_name: &str, input: Option<Value>) -> Value {
    let mut s = BTreeMap::new();
    s.insert(MARKER_KEY.to_string(), Value::String("ОбъектXDTO".into()));
    s.insert("ПространствоИмен".to_string(), Value::String(uri.to_string()));
    s.insert("ИмяТипа".to_string(), Value::String(type_name.to_string()));
    s.insert("Тип".to_string(), make_xdto_type(uri, type_name));
    match input {
        Some(v @ Value::Structure(_)) => {
            s.insert(XDTO_VALUE_KEY.to_string(), v);
        }
        Some(v) => {
            if !matches!(v, Value::Undefined | Value::Null) {
                s.insert("ЛексическоеЗначение".to_string(), v.clone());
            }
            s.insert(XDTO_VALUE_KEY.to_string(), v);
        }
        None => {
            s.insert(XDTO_VALUE_KEY.to_string(), Value::Undefined);
        }
    }
    Value::Structure(s)
}

fn xdto_lookup_property(s: &BTreeMap<String, Value>, name: &str) -> Option<Value> {
    for (k, v) in s {
        if k.starts_with('\u{1}') || matches!(k.as_str(), "ЛексическоеЗначение")
        {
            continue;
        }
        if names_eq(k, name) && !matches!(k.as_str(), "ПространствоИмен" | "ИмяТипа")
        {
            return Some(v.clone());
        }
    }
    if let Some(Value::Structure(inner)) = s.get(XDTO_VALUE_KEY) {
        for (k, v) in inner {
            if !k.starts_with('\u{1}') && names_eq(k, name) {
                return Some(v.clone());
            }
        }
    }
    match norm(name).as_str() {
        "лексическоезначение" | "lexicalvalue" => {
            if let Some(v) = s.get("ЛексическоеЗначение") {
                return Some(v.clone());
            }
            match s.get(XDTO_VALUE_KEY) {
                Some(v) if !matches!(v, Value::Structure(_)) => Some(v.clone()),
                _ => None,
            }
        }
        "имятипа" | "typename" => s.get("ИмяТипа").cloned(),
        "пространствоимен" | "namespace" => s.get("ПространствоИмен").cloned(),
        _ => None,
    }
}

fn xml_source_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Structure(s) => {
            let kind = s.get(MARKER_KEY).and_then(|v| v.as_str()).unwrap_or("");
            if names_eq(kind, "Файл") {
                let path = s
                    .get(PATH_KEY)
                    .map(|v| v.to_1c_string())
                    .unwrap_or_default();
                return std::fs::read_to_string(path).ok();
            }
            for key in ["Текст", "Строка", "Содержимое", "XML"] {
                if let Some(Value::String(text)) = s.get(key) {
                    return Some(text.clone());
                }
            }
            if names_eq(kind, "XMLЭлемент") {
                return None;
            }
            // Plain data structure passed to СериализаторXDTO.ПрочитатьJSON is
            // handled by the caller; XML requires a text source.
            None
        }
        _ => None,
    }
}

fn xdto_read_xml(source: &Value) -> Result<Value, LangError> {
    if is_marker(source, "XMLЭлемент") || is_marker(source, "ОбъектXDTO") {
        return Ok(source.clone());
    }
    let Some(text) = xml_source_text(source) else {
        return Err(LangError::Runtime(
            "ПрочитатьXML: ожидался текст XML, файл или объект ЧтениеXML с текстом".into(),
        ));
    };
    parse_xml_value(&text).map_err(|e| LangError::Runtime(format!("ПрочитатьXML: {}", e)))
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn xml_unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn write_xml_node(out: &mut String, name: &str, value: &Value) {
    let tag = if name.trim().is_empty() { "Значение" } else { name.trim() };
    match value {
        Value::Undefined | Value::Null => {
            out.push('<');
            out.push_str(tag);
            out.push_str("/>");
        }
        Value::Structure(s) => {
            let kind = s.get(MARKER_KEY).and_then(|v| v.as_str()).unwrap_or("");
            if names_eq(kind, "ОбъектXDTO") {
                if let Some(inner) = s.get(XDTO_VALUE_KEY) {
                    if !matches!(inner, Value::Undefined | Value::Null) {
                        write_xml_node(out, tag, inner);
                        return;
                    }
                }
            }
            out.push('<');
            out.push_str(tag);
            out.push('>');
            for (k, v) in s {
                if k.starts_with('\u{1}')
                    || matches!(
                        k.as_str(),
                        "ПространствоИмен" | "ИмяТипа" | "Тип"
                            | "ЛексическоеЗначение" | "Имя"
                    )
                {
                    continue;
                }
                if let Value::Array(items) = v {
                    for item in items {
                        write_xml_node(out, k, item);
                    }
                } else {
                    write_xml_node(out, k, v);
                }
            }
            out.push_str("</");
            out.push_str(tag);
            out.push('>');
        }
        Value::Array(items) => {
            for item in items {
                write_xml_node(out, tag, item);
            }
        }
        other => {
            out.push('<');
            out.push_str(tag);
            out.push('>');
            out.push_str(&xml_escape(&xml_string(other)));
            out.push_str("</");
            out.push_str(tag);
            out.push('>');
        }
    }
}

fn xdto_write_xml(value: &Value, root_name: &str) -> String {
    let mut out = String::new();
    write_xml_node(&mut out, root_name, value);
    out
}

struct XmlValueParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> XmlValueParser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            pos: 0,
        }
    }
    fn remaining(&self) -> &'a str {
        std::str::from_utf8(&self.bytes[self.pos..]).unwrap_or("")
    }
    fn starts_with(&self, pat: &str) -> bool {
        self.bytes[self.pos..].starts_with(pat.as_bytes())
    }
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }
    fn skip_until(&mut self, pat: &str) -> Result<(), String> {
        let rest = self.remaining();
        match rest.find(pat) {
            Some(off) => {
                self.pos += off + pat.len();
                Ok(())
            }
            None => Err(format!("XML: не найден разделитель {}", pat)),
        }
    }
    fn skip_misc(&mut self) -> Result<(), String> {
        loop {
            self.skip_ws();
            if self.starts_with("<?") {
                self.pos += 2;
                self.skip_until("?>")?;
            } else if self.starts_with("<!--") {
                self.pos += 4;
                self.skip_until("-->")?;
            } else if self.starts_with("<!DOCTYPE") || self.starts_with("<!doctype") {
                self.pos += 9;
                // Naive doctype skip: to next '>' (enough for modeled XML).
                self.skip_until(">")?;
            } else {
                break;
            }
        }
        Ok(())
    }
    fn parse_name(&mut self) -> String {
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() || matches!(b, b'/' | b'>' | b'=' | b'<' | b'"' | b'\'') {
                break;
            }
            self.pos += 1;
        }
        self.remaining_from(start, self.pos)
    }
    fn remaining_from(&self, start: usize, end: usize) -> String {
        std::str::from_utf8(&self.bytes[start..end])
            .unwrap_or("")
            .to_string()
    }
    fn parse_element(&mut self) -> Result<Value, String> {
        self.skip_misc()?;
        if self.pos >= self.bytes.len() || self.bytes[self.pos] != b'<' {
            return Err("XML: ожидался открывающий тег".into());
        }
        self.pos += 1;
        let name = self.parse_name();
        if name.is_empty() {
            return Err("XML: пустое имя элемента".into());
        }
        let mut fields: BTreeMap<String, Value> = BTreeMap::new();
        fields.insert(MARKER_KEY.to_string(), Value::String("XMLЭлемент".into()));
        fields.insert("Имя".to_string(), Value::String(name.clone()));
        loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return Err(format!("XML: незакрытый тег <{}>", name));
            }
            if self.starts_with("/>") {
                self.pos += 2;
                return Ok(Value::Structure(fields));
            }
            if self.bytes[self.pos] == b'>' {
                self.pos += 1;
                break;
            }
            let attr = self.parse_name();
            if attr.is_empty() {
                return Err(format!("XML: некорректный атрибут в <{}>", name));
            }
            self.skip_ws();
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'=' {
                self.pos += 1;
                self.skip_ws();
            }
            let quote = if self.pos < self.bytes.len()
                && (self.bytes[self.pos] == b'"' || self.bytes[self.pos] == b'\'')
            {
                let q = self.bytes[self.pos];
                self.pos += 1;
                q
            } else {
                return Err(format!("XML: ожидались кавычки у атрибута {}", attr));
            };
            let start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos] != quote {
                self.pos += 1;
            }
            if self.pos >= self.bytes.len() {
                return Err(format!("XML: незакрытый атрибут {}", attr));
            }
            let value = xml_unescape(&self.remaining_from(start, self.pos));
            self.pos += 1;
            fields.insert(attr, Value::String(value));
        }
        let mut text = String::new();
        loop {
            if self.pos >= self.bytes.len() {
                return Err(format!("XML: незакрытый элемент <{}>", name));
            }
            if self.starts_with("</") {
                self.pos += 2;
                let close_name = self.parse_name();
                self.skip_ws();
                if self.pos >= self.bytes.len() || self.bytes[self.pos] != b'>' {
                    return Err(format!("XML: некорректный закрывающий тег {}", close_name));
                }
                self.pos += 1;
                if !text.trim().is_empty() {
                    fields.insert(
                        "Текст".to_string(),
                        Value::String(xml_unescape(text.trim())),
                    );
                }
                return Ok(Value::Structure(fields));
            }
            if self.starts_with("<!--") {
                self.pos += 4;
                self.skip_until("-->")?;
                continue;
            }
            if self.starts_with("<![CDATA[") {
                self.pos += 9;
                let start = self.pos;
                self.skip_until("]]>")?;
                let end = self.pos - 3;
                text.push_str(&self.remaining_from(start, end));
                continue;
            }
            if self.bytes[self.pos] == b'<' {
                let child = self.parse_element()?;
                let child_name = match &child {
                    Value::Structure(c) => c
                        .get("Имя")
                        .map(|v| v.to_1c_string())
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                if child_name.is_empty() {
                    continue;
                }
                match fields.get_mut(&child_name) {
                    Some(Value::Array(items)) => items.push(child),
                    Some(existing) => {
                        let first = existing.clone();
                        *existing = Value::Array(vec![first, child]);
                    }
                    None => {
                        fields.insert(child_name, child);
                    }
                }
                continue;
            }
            let start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos] != b'<' {
                self.pos += 1;
            }
            text.push_str(&xml_unescape(&self.remaining_from(start, self.pos)));
        }
    }
}

fn parse_xml_value(text: &str) -> Result<Value, String> {
    let mut parser = XmlValueParser::new(text.trim_start_matches('\u{feff}'));
    let value = parser.parse_element()?;
    parser.skip_misc()?;
    if parser.pos < parser.bytes.len() {
        let _ = parser.remaining();
    }
    Ok(value)
}

/// `СтрШаблон`: substitutes `%1`..`%10` with arguments; `%%` yields a literal
/// `%`. Unknown placeholders are left as-is (modeled).
fn str_template(template: &str, args: &[Value]) -> String {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '%' && i + 1 < chars.len() {
            if chars[i + 1] == '%' {
                out.push('%');
                i += 2;
                continue;
            }
            if chars[i + 1].is_ascii_digit() {
                let d1 = chars[i + 1].to_digit(10).unwrap() as usize;
                let mut num = d1;
                let mut consumed = 1;
                if i + 2 < chars.len() && chars[i + 2].is_ascii_digit() {
                    let d2 = chars[i + 2].to_digit(10).unwrap() as usize;
                    let two = d1 * 10 + d2;
                    if two >= 1 && two <= args.len() {
                        num = two;
                        consumed = 2;
                    }
                }
                if num >= 1 && num <= args.len() {
                    out.push_str(&args[num - 1].to_1c_string());
                    i += 1 + consumed;
                    continue;
                }
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

/// `СтрРазделить`: keeps empty pieces. Modeled: an empty separator returns a
/// single-element array with the whole string.
/// XML text presentation of a value (`XMLСтрока`): dates as ISO 8601,
/// booleans as `true`/`false`, empty string for `Неопределено`/`NULL`.
fn xml_string(value: &Value) -> String {
    if let Some(text) = formatted_text_of(value) {
        return text;
    }
    if let Some(text) = uuid_text(value) {
        return text;
    }
    match value {
        Value::Undefined | Value::Null => String::new(),
        Value::Bool(b) => if *b { "true".into() } else { "false".into() },
        Value::Number(n) => {
            if n.fract() == 0.0 && n.is_finite() {
                format!("{}", *n as i64)
            } else {
                format!("{}", n)
            }
        }
        Value::String(s) => s.clone(),
        Value::Date(_) => match date_arg_parts(value) {
            Some((y, mo, d, h, mi, se)) => {
                format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", y, mo, d, h, mi, se)
            }
            None => value.to_1c_string(),
        },
        Value::Structure(s) => {
            if s.get(MARKER_KEY)
                .and_then(|v| v.as_str())
                .map(|k| names_eq(k, "ТипДанныхXML"))
                .unwrap_or(false)
            {
                return s
                    .get("ИмяТипа")
                    .map(|v| v.to_1c_string())
                    .unwrap_or_default();
            }
            other_to_string(value)
        }
        other => other.to_1c_string(),
    }
}

fn other_to_string(value: &Value) -> String {
    value.to_1c_string()
}

fn xml_type_name_of(v: &Value) -> String {
    match v {
        Value::Structure(s)
            if s.get(MARKER_KEY)
                .and_then(|k| k.as_str())
                .map(|k| names_eq(k, "ТипДанныхXML"))
                .unwrap_or(false) =>
        {
            s.get("ИмяТипа")
                .map(|x| x.to_1c_string())
                .unwrap_or_default()
        }
        other => other.to_1c_string(),
    }
}

fn normalize_xml_type_name(raw: &str) -> String {
    let t = raw.trim();
    let lower = t.to_lowercase();
    let bare = lower
        .strip_prefix("xs:")
        .or_else(|| lower.strip_prefix("xsd:"))
        .or_else(|| lower.strip_prefix("xsi:"))
        .unwrap_or(&lower);
    let mapped = match bare {
        "строка" | "string" => "xs:string",
        "число" | "number" | "decimal" | "integer" | "int" | "long" | "double"
        | "float" => "xs:decimal",
        "булево" | "boolean" => "xs:boolean",
        "дата" | "date" | "datetime" | "dateTime" => "xs:dateTime",
        "anytype" | "любой" => "xs:anyType",
        _ => return t.to_string(),
    };
    mapped.to_string()
}

/// Inverse of [`xml_string`] for the basic types (`XMLЗначение`).
fn xml_value(type_name: &str, text: &str) -> Value {
    let raw = type_name.trim().to_lowercase();
    let bare = raw
        .strip_prefix("xs:")
        .or_else(|| raw.strip_prefix("xsd:"))
        .or_else(|| raw.strip_prefix("xsi:"))
        .unwrap_or(&raw);
    match bare {
        "строка" | "string" | "anytype" | "любой" => Value::String(text.to_string()),
        "число" | "number" | "decimal" | "integer" | "int" | "long" | "double"
        | "float" => text
            .trim()
            .replace(',', ".")
            .parse::<f64>()
            .map(Value::Number)
            .unwrap_or(Value::Undefined),
        "булево" | "boolean" => Value::Bool(matches!(
            text.trim().to_lowercase().as_str(),
            "true" | "1" | "истина"
        )),
        "дата" | "date" | "datetime" | "time" => Value::Date(xml_date_to_display(text)),
        _ => Value::Undefined,
    }
}

/// `2026-12-16T18:30:05` -> `16.12.2026 18:30:05`.
fn xml_date_to_display(text: &str) -> String {
    let text = text.trim();
    if let Some((date, time)) = text.split_once('T') {
        let mut date_parts = date.split('-');
        if let (Some(y), Some(mo), Some(d)) =
            (date_parts.next(), date_parts.next(), date_parts.next())
        {
            let time = time.split('.').next().unwrap_or(time);
            let mut time_parts = time.split(':');
            let h: i64 = time_parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let mi: i64 = time_parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let se: i64 = time_parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            if let (Ok(y), Ok(mo), Ok(d)) =
                (y.parse::<i64>(), mo.parse::<i64>(), d.parse::<i64>())
            {
                return format_date_parts((y, mo, d, h, mi, se));
            }
        }
    }
    text.to_string()
}

const UNITS_MASCULINE: [&str; 10] = [
    "", "один", "два", "три", "четыре", "пять", "шесть", "семь", "восемь", "девять",
];
const UNITS_FEMININE: [&str; 10] = [
    "", "одна", "две", "три", "четыре", "пять", "шесть", "семь", "восемь", "девять",
];
const TEENS: [&str; 10] = [
    "десять",
    "одиннадцать",
    "двенадцать",
    "тринадцать",
    "четырнадцать",
    "пятнадцать",
    "шестнадцать",
    "семнадцать",
    "восемнадцать",
    "девятнадцать",
];
const TENS: [&str; 10] = [
    "", "", "двадцать", "тридцать", "сорок", "пятьдесят", "шестьдесят", "семьдесят",
    "восемьдесят", "девяносто",
];
const HUNDREDS: [&str; 10] = [
    "",
    "сто",
    "двести",
    "триста",
    "четыреста",
    "пятьсот",
    "шестьсот",
    "семьсот",
    "восемьсот",
    "девятьсот",
];

fn plural<'a>(n: u32, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    let n100 = n % 100;
    if (11..=14).contains(&n100) {
        return many;
    }
    match n % 10 {
        1 => one,
        2..=4 => few,
        _ => many,
    }
}

fn group_words(group: u32, feminine: bool) -> String {
    let mut words: Vec<&str> = Vec::new();
    let hundreds = (group / 100) as usize % 10;
    if hundreds > 0 {
        words.push(HUNDREDS[hundreds]);
    }
    let rest = group % 100;
    if (10..20).contains(&rest) {
        words.push(TEENS[(rest - 10) as usize]);
    } else {
        let tens = (rest / 10) as usize;
        if tens > 0 {
            words.push(TENS[tens]);
        }
        let units = (rest % 10) as usize;
        if units > 0 {
            words.push(if feminine {
                UNITS_FEMININE[units]
            } else {
                UNITS_MASCULINE[units]
            });
        }
    }
    words.join(" ")
}

/// Russian number in words (`ЧислоПрописью`), masculine gender, integer part
/// only (modeled restriction: no currency/format arguments yet).
fn number_in_words(n: i64) -> String {
    if n == 0 {
        return "ноль".to_string();
    }
    let mut parts: Vec<String> = Vec::new();
    if n < 0 {
        parts.push("минус".to_string());
    }
    let mut rest = n.unsigned_abs();
    let scales: [(&str, &str, &str, bool); 5] = [
        ("", "", "", false),
        ("тысяча", "тысячи", "тысяч", true),
        ("миллион", "миллиона", "миллионов", false),
        ("миллиард", "миллиарда", "миллиардов", false),
        ("триллион", "триллиона", "триллионов", false),
    ];
    let mut groups: Vec<u32> = Vec::new();
    while rest > 0 {
        groups.push((rest % 1000) as u32);
        rest /= 1000;
    }
    for (index, group) in groups.iter().enumerate().rev() {
        if *group == 0 {
            continue;
        }
        let (one, few, many, feminine) = scales[index.min(scales.len() - 1)];
        let words = group_words(*group, feminine);
        if !words.is_empty() {
            parts.push(words);
        }
        if index > 0 {
            parts.push(plural(*group, one, few, many).to_string());
        }
    }
    parts.join(" ")
}

/// `СтрРазделить`: splits by a separator; `include_empty` controls whether
/// empty pieces are kept (1C default `Истина`). Modeled: an empty separator
/// returns a single-element array with the whole string.
fn str_split(s: &str, sep: &str, include_empty: bool) -> Value {
    if sep.is_empty() {
        if include_empty || !s.is_empty() {
            return Value::Array(vec![Value::String(s.to_string())]);
        }
        return Value::Array(Vec::new());
    }
    Value::Array(
        s.split(sep)
            .filter(|p| include_empty || !p.is_empty())
            .map(|p| Value::String(p.to_string()))
            .collect(),
    )
}

/// `СтрСоединить`: joins array elements (via their 1C string form).
fn str_concat(v: &Value, sep: &str) -> Result<Value, LangError> {
    match v {
        Value::Array(a) => Ok(Value::String(
            a.iter()
                .map(|x| x.to_1c_string())
                .collect::<Vec<_>>()
                .join(sep),
        )),
        other => Err(LangError::Runtime(format!(
            "СтрСоединить: ожидался массив, получено {}",
            other
        ))),
    }
}

/// `ТипЗнч` type names (modeled for handle types).
fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Undefined => "Неопределено",
        Value::Null => "Null",
        Value::Bool(_) => "Булево",
        Value::Number(_) => "Число",
        Value::String(_) => "Строка",
        Value::Date(_) => "Дата",
        Value::Ref(_) => "Ссылка",
        Value::Array(_) => "Массив",
        Value::Structure(_) => "Структура",
        Value::Map(_) => "Соответствие",
        Value::Query(_) => "Запрос",
        Value::QueryResult(_) => "РезультатЗапроса",
        Value::QuerySelection(_) => "ВыборкаИзРезультатаЗапроса",
        Value::CatalogsRoot => "Справочники",
        Value::DocumentsRoot => "Документы",
        Value::CatalogManager(_) => "СправочникМенеджер",
        Value::DocumentManager(_) => "ДокументМенеджер",
        Value::CatalogObject(_) => "СправочникОбъект",
        Value::DocumentObject(_) => "ДокументОбъект",
        Value::TabularSection(_) => "ТабличнаяЧасть",
        Value::TabularRow(_) => "СтрокаТабличнойЧасти",
        Value::ValueTable(_) => "ТаблицаЗначений",
        Value::ValueTableColumns(_) => "КолонкиТаблицыЗначений",
        Value::ValueTableRow(_) => "СтрокаТаблицыЗначений",
    }
}

/// `Булево`: false for Undefined/Null/Lожь/0/"" and the strings
/// "0"/"Ложь"/"False" (case-insensitive); true otherwise (modeled).
fn to_boolean(v: &Value) -> bool {
    match v {
        Value::Undefined | Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => *n != 0.0,
        Value::String(s) => {
            let lower = s.to_lowercase();
            !(s.is_empty() || lower == "0" || lower == "ложь" || lower == "false")
        }
        _ => true,
    }
}

/// Modeled 1C rounding modes: mode 0 = half away from zero (standard),
/// mode 1 = toward zero (truncate).
fn round_with_mode(v: f64, digits: i32, mode: i64) -> f64 {
    if !v.is_finite() {
        return v;
    }
    let digits = digits.clamp(-15, 15);
    let factor = 10f64.powi(digits.abs());
    let trunc = mode == 1;
    if digits >= 0 {
        let scaled = v * factor;
        let rounded = if trunc { scaled.trunc() } else { scaled.round() };
        rounded / factor
    } else {
        let scaled = v / factor;
        let rounded = if trunc { scaled.trunc() } else { scaled.round() };
        rounded * factor
    }
}

/// Basic implementation of 1C `Формат`:
/// numeric parameters `ЧДЦ`, `ЧРД`, `ЧРГ`, `ЧН` and date parameters
/// `ДФ=dd.MM.yyyy`, `ДФ=dd.MM.yyyy HH:mm:ss`. Unsupported parameters or
/// values fall back to `Value::to_1c_string`.
fn format_value(value: &Value, fmt: &str) -> String {
    let fallback = || value.to_1c_string();
    let mut params: Vec<(String, String)> = Vec::new();
    for raw in fmt.split(';') {
        let seg = raw.trim_start();
        if seg.is_empty() {
            continue;
        }
        let Some((k, v)) = seg.split_once('=') else {
            return fallback();
        };
        let key = k.trim().to_uppercase();
        match key.as_str() {
            "ЧДЦ" | "ЧРД" | "ЧРГ" | "ЧН" | "ДФ" => {}
            _ => return fallback(),
        }
        params.push((key, v.to_string()));
    }
    if params.is_empty() {
        return fallback();
    }
    if params.iter().any(|(k, _)| k == "ДФ") {
        if params.len() != 1 {
            return fallback();
        }
        let pattern = &params[0].1;
        return format_date_value(value, pattern).unwrap_or_else(fallback);
    }
    let Value::Number(n) = value else {
        return fallback();
    };
    if !n.is_finite() {
        return fallback();
    }
    let mut digits: Option<i32> = None;
    let mut dec_sep = ",".to_string();
    let mut group_sep = String::new();
    let mut zero_display: Option<String> = None;
    for (k, v) in &params {
        match k.as_str() {
            "ЧДЦ" => match v.trim().parse::<i32>() {
                Ok(d) if (0..=15).contains(&d) => digits = Some(d),
                _ => return fallback(),
            },
            "ЧРД" => dec_sep = v.clone(),
            "ЧРГ" => group_sep = v.clone(),
            "ЧН" => zero_display = Some(v.clone()),
            _ => return fallback(),
        }
    }
    if *n == 0.0 {
        if let Some(z) = zero_display {
            return z;
        }
    }
    let neg = *n < 0.0;
    let abs = n.abs();
    let (int_part, frac_part) = match digits {
        Some(d) => {
            let rounded = round_with_mode(abs, d, 0);
            let s = format!("{:.*}", d as usize, rounded);
            match s.split_once('.') {
                Some((i, f)) => (i.to_string(), f.to_string()),
                None => (s, String::new()),
            }
        }
        None => {
            let s = crate::core::value::format_number(abs);
            match s.split_once(',') {
                Some((i, f)) => (i.to_string(), f.to_string()),
                None => (s, String::new()),
            }
        }
    };
    let grouped = if group_sep.is_empty() {
        int_part
    } else {
        let chars: Vec<char> = int_part.chars().collect();
        let mut out = String::new();
        for (i, ch) in chars.iter().enumerate() {
            if i > 0 && (chars.len() - i) % 3 == 0 {
                out.push_str(&group_sep);
            }
            out.push(*ch);
        }
        out
    };
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    out.push_str(&grouped);
    if !frac_part.is_empty() {
        out.push_str(&dec_sep);
        out.push_str(&frac_part);
    }
    out
}

fn format_date_value(value: &Value, pattern: &str) -> Option<String> {
    let Value::Date(s) = value else {
        return None;
    };
    let (y, mo, d, h, mi, se) = parse_date_parts(s)?;
    match pattern.trim().to_lowercase().as_str() {
        "dd.mm.yyyy" => Some(format!("{:02}.{:02}.{:04}", d, mo, y)),
        "dd.mm.yyyy hh:mm:ss" => Some(format!(
            "{:02}.{:02}.{:04} {:02}:{:02}:{:02}",
            d, mo, y, h, mi, se
        )),
        _ => None,
    }
}

/// Converts a 1C date literal (`YYYYMMDD` or `YYYYMMDDHHMMSS`) to the core
/// display form `DD.MM.YYYY H:MM:SS`.
fn title_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at_word_start = true;
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            if at_word_start {
                for up in ch.to_uppercase() {
                    out.push(up);
                }
            } else {
                for low in ch.to_lowercase() {
                    out.push(low);
                }
            }
            at_word_start = false;
        } else {
            out.push(ch);
            at_word_start = ch.is_whitespace() || ch == '-';
        }
    }
    out
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{:02x}", b);
    }
    out
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Option<Value> {
        self.skip_ws();
        let b = *self.bytes.get(self.pos)?;
        match b {
            b'{' => {
                self.pos += 1;
                let mut map = BTreeMap::new();
                self.skip_ws();
                if self.bytes.get(self.pos) == Some(&b'}') {
                    self.pos += 1;
                    return Some(Value::Structure(map));
                }
                loop {
                    self.skip_ws();
                    let key = self.parse_string()?;
                    self.skip_ws();
                    if self.bytes.get(self.pos) != Some(&b':') {
                        return None;
                    }
                    self.pos += 1;
                    let value = self.parse_value()?;
                    map.insert(key, value);
                    self.skip_ws();
                    match self.bytes.get(self.pos) {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            break;
                        }
                        _ => return None,
                    }
                }
                Some(Value::Structure(map))
            }
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                self.skip_ws();
                if self.bytes.get(self.pos) == Some(&b']') {
                    self.pos += 1;
                    return Some(Value::Array(items));
                }
                loop {
                    items.push(self.parse_value()?);
                    self.skip_ws();
                    match self.bytes.get(self.pos) {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            break;
                        }
                        _ => return None,
                    }
                }
                Some(Value::Array(items))
            }
            b'"' => Some(Value::String(self.parse_string()?)),
            b't' if self.bytes[self.pos..].starts_with(b"true") => {
                self.pos += 4;
                Some(Value::Bool(true))
            }
            b'f' if self.bytes[self.pos..].starts_with(b"false") => {
                self.pos += 5;
                Some(Value::Bool(false))
            }
            b'n' if self.bytes[self.pos..].starts_with(b"null") => {
                self.pos += 4;
                Some(Value::Null)
            }
            b'-' | b'0'..=b'9' => {
                let start = self.pos;
                self.pos += 1;
                while self.pos < self.bytes.len() {
                    let c = self.bytes[self.pos];
                    if c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'+' | b'-') {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                let text = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
                text.parse::<f64>().ok().map(Value::Number)
            }
            _ => None,
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return String::from_utf8(out).ok(),
                b'\\' => {
                    let esc = *self.bytes.get(self.pos)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let hex = std::str::from_utf8(self.bytes.get(self.pos..self.pos + 4)?)
                                .ok()?;
                            let code = u32::from_str_radix(hex, 16).ok()?;
                            self.pos += 4;
                            let ch = char::from_u32(code)?;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return None,
                    }
                }
                _ => out.push(b),
            }
        }
        None
    }
}

fn enum_choice_key(v: &Value) -> Option<String> {
    match v {
        Value::Ref(r) => Some(r.key.to_lowercase()),
        Value::Structure(s) => {
            if let Some(name) = s.get(NAME_KEY).and_then(|v| v.as_str()) {
                return Some(name.to_lowercase());
            }
            match s.get("Значение") {
                Some(inner) => enum_choice_key(inner),
                None => None,
            }
        }
        Value::String(s) => {
            let text = s.trim();
            if text.is_empty() {
                None
            } else {
                Some(
                    text.rsplit('.')
                        .next()
                        .unwrap_or(text)
                        .trim()
                        .to_lowercase(),
                )
            }
        }
        _ => None,
    }
}

const CP1251_HIGH: [char; 64] = [
    'Ђ', 'Ѓ', '‚', 'ѓ', '„', '…', '†', '‡', '€', '‰', 'Љ', '‹', 'Њ', 'Ќ', 'Ћ', 'Џ',
    'ђ', '‘', '’', '“', '”', '•', '–', '—', '\u{fffd}', '™', 'љ', '›', 'њ', 'ќ', 'ћ', 'џ',
    '\u{a0}', 'Ў', 'ў', 'Ј', '¤', 'Ґ', '¦', '§', 'Ё', '©', 'Є', '«', '¬', '\u{ad}', '®', 'Ї',
    '°', '±', 'І', 'і', 'ґ', 'µ', '¶', '·', 'ё', '№', 'є', '»', 'ј', 'Ѕ', 'ѕ', 'ї',
];

fn cp1251_decode_byte(b: u8) -> char {
    if b < 0x80 {
        b as char
    } else if b < 0xC0 {
        CP1251_HIGH[(b - 0x80) as usize]
    } else {
        char::from_u32(0x0410 + (b - 0xC0) as u32).unwrap_or('?')
    }
}

fn cp1251_encode_char(ch: char) -> Option<u8> {
    if (ch as u32) < 0x80 {
        return Some(ch as u8);
    }
    let code = ch as u32;
    if (0x0410..=0x044F).contains(&code) {
        return Some(0xC0 + (code - 0x0410) as u8);
    }
    CP1251_HIGH
        .iter()
        .position(|c| *c == ch)
        .map(|i| 0x80 + i as u8)
}

/// Normalizes a 1C encoding name/enum member to a canonical key.
fn normalize_encoding_key(raw: &str, big_endian: bool) -> Option<String> {
    let key: String = raw
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    match key.as_str() {
        "utf8" => Some("utf-8".into()),
        "utf16" | "unicode" => Some(if big_endian {
            "utf-16be".into()
        } else {
            "utf-16le".into()
        }),
        "utf16le" => Some("utf-16le".into()),
        "utf16be" => Some("utf-16be".into()),
        "windows1251" | "cp1251" | "win1251" | "ansi" | "oem" | "ascii" => {
            Some("windows-1251".into())
        }
        _ => None,
    }
}

/// Extracts a canonical encoding key from a `КодировкаТекста` enum value or a
/// string like `"utf-8"` / `"windows-1251"`. `None` for `Неопределено`.
fn encoding_key_from_value(
    v: &Value,
    big_endian: bool,
) -> Result<Option<String>, String> {
    match v {
        Value::Undefined | Value::Null => return Ok(None),
        _ => {}
    }
    let raw = match v {
        Value::String(s) => s.clone(),
        Value::Ref(r) => r.key.clone(),
        other => enum_choice_key(other).unwrap_or_else(|| other.to_1c_string()),
    };
    if raw.trim().is_empty() {
        return Ok(None);
    }
    normalize_encoding_key(&raw, big_endian)
        .map(Some)
        .ok_or_else(|| format!("неизвестная кодировка '{}'", raw))
}

fn byte_order_big_endian(v: &Value) -> Option<bool> {
    let key = enum_choice_key(v)?;
    match key.as_str() {
        "bigendian" | "big" => Some(true),
        "littleendian" | "little" => Some(false),
        _ => None,
    }
}

fn decode_text_bytes(bytes: &[u8], encoding: &str) -> String {
    match encoding {
        "utf-16le" | "utf-16be" => {
            let big = encoding == "utf-16be";
            let mut units: Vec<u16> = Vec::with_capacity(bytes.len() / 2);
            let mut i = 0usize;
            while i + 1 < bytes.len() {
                let u = if big {
                    ((bytes[i] as u16) << 8) | bytes[i + 1] as u16
                } else {
                    (bytes[i] as u16) | ((bytes[i + 1] as u16) << 8)
                };
                units.push(u);
                i += 2;
            }
            if units.first() == Some(&0xFEFF) {
                units.remove(0);
            }
            char::decode_utf16(units.into_iter())
                .map(|r| r.unwrap_or('\u{fffd}'))
                .collect()
        }
        "windows-1251" => {
            let s: String = bytes.iter().map(|b| cp1251_decode_byte(*b)).collect();
            s.strip_prefix('\u{feff}').unwrap_or(&s).to_string()
        }
        _ => {
            let s = String::from_utf8_lossy(bytes).into_owned();
            s.strip_prefix('\u{feff}').unwrap_or(&s).to_string()
        }
    }
}

fn encode_text_bytes(text: &str, encoding: &str) -> Result<Vec<u8>, String> {
    match encoding {
        "utf-8" => Ok(text.as_bytes().to_vec()),
        "utf-16le" | "utf-16be" => {
            let big = encoding == "utf-16be";
            let mut out = Vec::with_capacity(text.len() * 2);
            for unit in text.encode_utf16() {
                if big {
                    out.push((unit >> 8) as u8);
                    out.push((unit & 0xFF) as u8);
                } else {
                    out.push((unit & 0xFF) as u8);
                    out.push((unit >> 8) as u8);
                }
            }
            Ok(out)
        }
        "windows-1251" => Ok(text
            .chars()
            .map(|ch| cp1251_encode_char(ch).unwrap_or(b'?'))
            .collect()),
        other => Err(format!("кодировка {} не поддерживается", other)),
    }
}

fn read_uint_bytes(bytes: &[u8], start: usize, len: usize, big_endian: bool) -> Option<u64> {
    if start + len > bytes.len() || len == 0 || len > 8 {
        return None;
    }
    let mut value = 0u64;
    if big_endian {
        for b in &bytes[start..start + len] {
            value = (value << 8) | *b as u64;
        }
    } else {
        for (i, b) in bytes[start..start + len].iter().enumerate() {
            value |= (*b as u64) << (8 * i);
        }
    }
    Some(value)
}

fn write_uint_bytes(bytes: &mut [u8], start: usize, value: u64, len: usize, big_endian: bool) {
    if big_endian {
        for i in 0..len {
            let shift = 8 * (len - 1 - i);
            bytes[start + i] = ((value >> shift) & 0xFF) as u8;
        }
    } else {
        for i in 0..len {
            bytes[start + i] = ((value >> (8 * i)) & 0xFF) as u8;
        }
    }
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn bytes_from_array(items: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for item in items {
        match item {
            Value::Number(n) => {
                if n.is_finite() {
                    out.push((*n as i64 as u64 & 0xFF) as u8);
                }
            }
            Value::String(s) => out.extend_from_slice(s.as_bytes()),
            Value::Array(nested) => out.extend(bytes_from_array(nested)),
            other => {
                if let Some(b) = bytes_from_value_simple(other) {
                    out.extend(b);
                }
            }
        }
    }
    out
}

/// Extracts raw bytes from plain values and legacy binary markers without
/// accessing interpreter-owned state (`ПотокВПамяти`, `БуферДвоичныхДанных`).
fn bytes_from_value_simple(v: &Value) -> Option<Vec<u8>> {
    match v {
        Value::String(s) => Some(s.as_bytes().to_vec()),
        Value::Array(items) => Some(bytes_from_array(items)),
        Value::Structure(s) => {
            let kind = s.get(MARKER_KEY).and_then(|k| k.as_str()).unwrap_or("");
            if names_eq(kind, "ДвоичныеДанные") {
                if let Some(Value::Array(items)) = s.get("Байты") {
                    return Some(bytes_from_array(items));
                }
                if let Some(inner) = s.get("Данные") {
                    return bytes_from_value_simple(inner);
                }
                return Some(Vec::new());
            }
            if names_eq(kind, "ХранилищеЗначения") {
                return s.get("Значение").and_then(bytes_from_value_simple);
            }
            if names_eq(kind, "Файл") {
                let path = s
                    .get(PATH_KEY)
                    .map(|p| p.to_1c_string())
                    .unwrap_or_default();
                return std::fs::read(path).ok();
            }
            if names_eq(kind, "БуферДвоичныхДанных") {
                for key in ["Данные", "Байты", ITEMS_KEY] {
                    if let Some(inner) = s.get(key) {
                        if let Some(bytes) = bytes_from_value_simple(inner) {
                            return Some(bytes);
                        }
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn hex_decode_bytes(text: &str) -> Result<Vec<u8>, String> {
    let cleaned: Vec<u8> = text
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if cleaned.len() % 2 != 0 {
        return Err("нечётное число шестнадцатеричных символов".into());
    }
    let mut out = Vec::with_capacity(cleaned.len() / 2);
    for pair in cleaned.chunks(2) {
        let hi = (pair[0] as char)
            .to_digit(16)
            .ok_or_else(|| format!("некорректный шестнадцатеричный символ '{}'", pair[0] as char))?;
        let lo = (pair[1] as char)
            .to_digit(16)
            .ok_or_else(|| format!("некорректный шестнадцатеричный символ '{}'", pair[1] as char))?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

fn url_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                // 1C URL encoding uses %20 for spaces; '+' is left verbatim.
                out.push(b'+');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return None;
                }
                let hi = (bytes[i + 1] as char).to_digit(16)?;
                let lo = (bytes[i + 2] as char).to_digit(16)?;
                out.push(((hi << 4) | lo) as u8);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

fn json_value_to_map(value: Value) -> Value {
    match value {
        Value::Structure(s) => Value::Map(
            s.into_iter()
                .filter(|(k, _)| !k.starts_with('\u{1}'))
                .map(|(k, v)| (Value::String(k), json_value_to_map(v)))
                .collect(),
        ),
        Value::Array(items) => {
            Value::Array(items.into_iter().map(json_value_to_map).collect())
        }
        other => other,
    }
}

impl JsonWriterState {
    fn write_prefix(&mut self) -> Result<(), String> {
        if let Some(frame) = self.frames.last_mut() {
            if frame.is_object {
                let Some(name) = self.pending_name.take() else {
                    return Err("не указано имя свойства объекта JSON".into());
                };
                if !frame.first {
                    self.buffer.push(',');
                }
                frame.first = false;
                self.buffer.push_str(&json_quote(&name));
                self.buffer.push(':');
            } else {
                if !frame.first {
                    self.buffer.push(',');
                }
                frame.first = false;
            }
        } else if !self.buffer.trim().is_empty() {
            return Err("в записи JSON уже содержится значение".into());
        }
        Ok(())
    }

    fn write_value(&mut self, value: &Value) -> Result<(), String> {
        self.write_prefix()?;
        self.buffer.push_str(&json_write(value));
        Ok(())
    }

    fn write_value_text(&mut self, text: &str) -> Result<(), String> {
        self.write_prefix()?;
        self.buffer.push_str(text);
        Ok(())
    }

    fn begin_container(&mut self, is_object: bool) -> Result<(), String> {
        self.write_prefix()?;
        self.buffer.push(if is_object { '{' } else { '[' });
        self.frames.push(JsonWriterFrame {
            is_object,
            first: true,
        });
        Ok(())
    }

    fn end_container(&mut self) -> Result<(), String> {
        if self.pending_name.is_some() {
            return Err("после имени свойства не записано значение".into());
        }
        let Some(frame) = self.frames.pop() else {
            return Err("нет открытого объекта или массива JSON".into());
        };
        self.buffer.push(if frame.is_object { '}' } else { ']' });
        Ok(())
    }

    fn write_name(&mut self, name: &str) -> Result<(), String> {
        let Some(frame) = self.frames.last() else {
            return Err("имя свойства можно записать только внутри объекта JSON".into());
        };
        if !frame.is_object {
            return Err("имя свойства нельзя записать внутри массива JSON".into());
        }
        if self.pending_name.is_some() {
            return Err("предыдущее имя свойства ещё не получило значение".into());
        }
        self.pending_name = Some(name.to_string());
        Ok(())
    }

    fn finish(&mut self) -> Result<Option<String>, String> {
        if self.pending_name.is_some() {
            return Err("после имени свойства не записано значение".into());
        }
        while let Some(frame) = self.frames.pop() {
            self.buffer.push(if frame.is_object { '}' } else { ']' });
        }
        self.open = false;
        if let Some(path) = self.file_path.take() {
            std::fs::write(&path, self.buffer.as_bytes())
                .map_err(|e| format!("{}: {}", path, e))?;
            Ok(None)
        } else {
            Ok(Some(self.buffer.clone()))
        }
    }
}

impl XmlWriterState {
    fn close_start_tag(&mut self) {
        if self.tag_open {
            self.buffer.push('>');
            self.tag_open = false;
        }
    }

    fn start_element(&mut self, name: &str) -> Result<(), String> {
        if name.trim().is_empty() {
            return Err("не указано имя элемента XML".into());
        }
        self.close_start_tag();
        self.buffer.push('<');
        self.buffer.push_str(name.trim());
        self.stack.push(name.trim().to_string());
        self.tag_open = true;
        Ok(())
    }

    fn write_attribute(&mut self, name: &str, value: &str) -> Result<(), String> {
        if !self.tag_open {
            return Err("атрибут можно записать только после начала элемента".into());
        }
        self.buffer.push(' ');
        self.buffer.push_str(name.trim());
        self.buffer.push_str("=\"");
        self.buffer.push_str(&xml_escape(value));
        self.buffer.push('"');
        Ok(())
    }

    fn write_text(&mut self, text: &str) {
        self.close_start_tag();
        self.buffer.push_str(&xml_escape(text));
    }

    fn end_element(&mut self) -> Result<(), String> {
        let Some(name) = self.stack.pop() else {
            return Err("нет открытого элемента XML".into());
        };
        if self.tag_open {
            self.buffer.push_str("/>");
            self.tag_open = false;
        } else {
            self.buffer.push_str("</");
            self.buffer.push_str(&name);
            self.buffer.push('>');
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<Option<String>, String> {
        while !self.stack.is_empty() {
            self.end_element()?;
        }
        self.close_start_tag();
        self.open = false;
        if let Some(path) = self.file_path.take() {
            std::fs::write(&path, self.buffer.as_bytes())
                .map_err(|e| format!("{}: {}", path, e))?;
            Ok(None)
        } else {
            Ok(Some(self.buffer.clone()))
        }
    }
}

fn xml_node_type_ref(kind: &str) -> Value {
    Value::Ref(Ref::new("Перечисление.ТипУзлаXML", kind))
}

fn xml_local_name(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_string()
}

fn xml_prefix(name: &str) -> String {
    match name.rfind(':') {
        Some(pos) => name[..pos].to_string(),
        None => String::new(),
    }
}

fn parse_xml_attrs(text: &str) -> Result<Vec<(String, String)>, String> {
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let mut attrs = Vec::new();
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let name_start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && bytes[pos] != b'='
        {
            pos += 1;
        }
        let name = text[name_start..pos].to_string();
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if name.is_empty() || pos >= bytes.len() || bytes[pos] != b'=' {
            return Err(format!("некорректный атрибут XML: {}", text.trim()));
        }
        pos += 1;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let quote = match bytes.get(pos).copied() {
            Some(q @ (b'"' | b'\'')) => q,
            _ => return Err(format!("некорректный атрибут XML: {}", name)),
        };
        pos += 1;
        let value_start = pos;
        while pos < bytes.len() && bytes[pos] != quote {
            pos += 1;
        }
        if pos >= bytes.len() {
            return Err(format!("незакрытый атрибут XML: {}", name));
        }
        let value = xml_unescape(&text[value_start..pos]);
        attrs.push((name, value));
        pos += 1;
    }
    Ok(attrs)
}

fn parse_xml_events(text: &str) -> Result<Vec<XmlEvent>, String> {
    let text = text.trim_start_matches('\u{feff}');
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let mut events: Vec<XmlEvent> = Vec::new();
    events.push(XmlEvent {
        kind: "НачалоДокумента",
        name: String::new(),
        value: String::new(),
        attrs: Vec::new(),
    });
    while pos < bytes.len() {
        if bytes[pos] != b'<' {
            let start = pos;
            while pos < bytes.len() && bytes[pos] != b'<' {
                pos += 1;
            }
            let raw = &text[start..pos];
            if !raw.trim().is_empty() {
                let value = xml_unescape(raw.trim());
                events.push(XmlEvent {
                    kind: "Текст",
                    name: String::new(),
                    value,
                    attrs: Vec::new(),
                });
            }
            continue;
        }
        let rest = &text[pos..];
        if rest.starts_with("<!--") {
            let Some(end) = rest[4..].find("-->") else {
                return Err("незакрытый комментарий XML".into());
            };
            let value = rest[4..4 + end].to_string();
            events.push(XmlEvent {
                kind: "Комментарий",
                name: String::new(),
                value,
                attrs: Vec::new(),
            });
            pos += 4 + end + 3;
        } else if rest.starts_with("<![CDATA[") {
            let Some(end) = rest[9..].find("]]>") else {
                return Err("незакрытая секция CDATA".into());
            };
            let value = rest[9..9 + end].to_string();
            events.push(XmlEvent {
                kind: "СекцияCDATA",
                name: String::new(),
                value,
                attrs: Vec::new(),
            });
            pos += 9 + end + 3;
        } else if rest.starts_with("<?") {
            let Some(end) = rest[2..].find("?>") else {
                return Err("незакрытая инструкция обработки XML".into());
            };
            let inner = &rest[2..2 + end];
            let trimmed = inner.trim();
            if !trimmed.to_lowercase().starts_with("xml") {
                events.push(XmlEvent {
                    kind: "ИнструкцияОбработки",
                    name: trimmed.split_whitespace().next().unwrap_or("").to_string(),
                    value: trimmed.to_string(),
                    attrs: Vec::new(),
                });
            }
            pos += 2 + end + 2;
        } else if rest.starts_with("<!") {
            let Some(end) = rest.find('>') else {
                return Err("незакрытая декларация XML".into());
            };
            pos += end + 1;
        } else if rest.starts_with("</") {
            let Some(end) = rest.find('>') else {
                return Err("незакрытый закрывающий тег XML".into());
            };
            let name = rest[2..end].trim().to_string();
            if name.is_empty() {
                return Err("пустое имя закрывающего тега XML".into());
            }
            events.push(XmlEvent {
                kind: "КонецЭлемента",
                name,
                value: String::new(),
                attrs: Vec::new(),
            });
            pos += end + 1;
        } else {
            let start = pos + 1;
            let mut j = start;
            let mut quote: Option<u8> = None;
            while j < bytes.len() {
                let c = bytes[j];
                if let Some(q) = quote {
                    if c == q {
                        quote = None;
                    }
                } else if c == b'"' || c == b'\'' {
                    quote = Some(c);
                } else if c == b'>' {
                    break;
                }
                j += 1;
            }
            if j >= bytes.len() {
                return Err("незакрытый начальный тег XML".into());
            }
            let mut inner = text[start..j].trim_end();
            let self_closing = inner.ends_with('/');
            if self_closing {
                inner = inner[..inner.len() - 1].trim_end();
            }
            let name_end = inner
                .find(|c: char| c.is_whitespace())
                .unwrap_or(inner.len());
            let name = inner[..name_end].to_string();
            if name.is_empty() {
                return Err("пустое имя элемента XML".into());
            }
            let attrs = parse_xml_attrs(&inner[name_end..])?;
            events.push(XmlEvent {
                kind: "НачалоЭлемента",
                name: name.clone(),
                value: String::new(),
                attrs: attrs.clone(),
            });
            if self_closing {
                events.push(XmlEvent {
                    kind: "КонецЭлемента",
                    name,
                    value: String::new(),
                    attrs: Vec::new(),
                });
            }
            pos = j + 1;
        }
    }
    events.push(XmlEvent {
        kind: "КонецДокумента",
        name: String::new(),
        value: String::new(),
        attrs: Vec::new(),
    });
    Ok(events)
}

fn json_parse(text: &str) -> Option<Value> {
    let mut parser = JsonParser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos == parser.bytes.len() {
        Some(value)
    } else {
        None
    }
}

fn json_quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_write(value: &Value) -> String {
    if let Some(text) = formatted_text_of(value) {
        return json_quote(&text);
    }
    match value {
        Value::Undefined | Value::Null => "null".to_string(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::Number(n) => {
            if n.is_finite() {
                let s = format!("{}", n);
                s
            } else {
                "0".to_string()
            }
        }
        Value::String(s) => json_quote(s),
        Value::Date(_) => json_quote(&xml_string(value)),
        Value::Ref(r) => json_quote(&r.to_string()),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(json_write).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Structure(map) => {
            let parts: Vec<String> = map
                .iter()
                .filter(|(k, _)| !k.starts_with('\u{1}'))
                .map(|(k, v)| format!("{}:{}", json_quote(k), json_write(v)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Map(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}:{}", json_quote(&k.to_1c_string()), json_write(v)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        other => json_quote(&other.to_1c_string()),
    }
}

fn current_universal_ms() -> f64 {
    let unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0);
    // 1C counts milliseconds since 01.01.0001 00:00:00.
    let days_to_1970 = -days_from_civil(1, 1, 1) as f64;
    unix_ms + days_to_1970 * 86_400_000.0
}

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let value = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let cleaned: Vec<u8> = text
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    let mut out = Vec::new();
    for chunk in cleaned.chunks(4) {
        if chunk.len() < 2 {
            break;
        }
        let a = value(chunk[0])? as u32;
        let b = value(chunk[1])? as u32;
        let c = chunk.get(2).and_then(|&x| value(x)).unwrap_or(0) as u32;
        let d = chunk.get(3).and_then(|&x| value(x)).unwrap_or(0) as u32;
        let triple = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((triple >> 16) & 0xff) as u8);
        if chunk.get(2).copied() != Some(b'=') && chunk.len() > 2 {
            out.push(((triple >> 8) & 0xff) as u8);
        }
        if chunk.get(3).copied() != Some(b'=') && chunk.len() > 3 {
            out.push((triple & 0xff) as u8);
        }
    }
    Some(out)
}

fn url_encode(text: &str) -> String {
    let mut out = String::new();
    for &b in text.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn move_file_path(from: &str, to: &str) -> Result<(), LangError> {
    let from_path = std::path::Path::new(from);
    if !from_path.exists() {
        return Err(LangError::Runtime(format!(
            "ПереместитьФайл: источник не найден: {}",
            from
        )));
    }
    let mut to_path = std::path::PathBuf::from(to);
    if to_path.is_dir() {
        if let Some(name) = from_path.file_name() {
            to_path = to_path.join(name);
        }
    }
    let to_text = to_path.to_string_lossy().into_owned();
    match std::fs::rename(from_path, &to_path) {
        Ok(()) => Ok(()),
        Err(rename_err) => {
            if from_path.is_file() {
                std::fs::copy(from_path, &to_path)
                    .and_then(|_| std::fs::remove_file(from_path))
                    .map(|_| ())
                    .map_err(|e| {
                        LangError::Runtime(format!(
                            "ПереместитьФайл: {} -> {}: {} (rename: {})",
                            from, to_text, e, rename_err
                        ))
                    })
            } else {
                Err(LangError::Runtime(format!(
                    "ПереместитьФайл: {} -> {}: {}",
                    from, to_text, rename_err
                )))
            }
        }
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_text = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            star_text = ti;
        } else if let Some(s) = star {
            pi = s + 1;
            star_text += 1;
            ti = star_text;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn file_mask_matches(mask: &str, name: &str) -> bool {
    let mask = mask.trim();
    if mask.is_empty() || mask == "*" || mask == "*.*" {
        return true;
    }
    mask.split(';')
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .any(|part| {
            if part == "*" || part == "*.*" {
                true
            } else {
                wildcard_match(part, name)
            }
        })
}

fn collect_find_files(dir: &std::path::Path, mask: &str, recursive: bool, out: &mut Vec<Value>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .collect();
    paths.sort_by(|a, b| {
        a.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
            .cmp(&b.file_name().unwrap_or_default().to_string_lossy().to_lowercase())
            .then_with(|| a.cmp(b))
    });
    for path in paths {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if file_mask_matches(mask, &name) {
            out.push(Interp::make_file_marker(&path));
        }
        if recursive && path.is_dir() {
            collect_find_files(&path, mask, recursive, out);
        }
    }
}

fn find_files(dir_text: &str, mask: &str, recursive: bool) -> Result<Value, LangError> {
    let dir = std::path::Path::new(dir_text);
    if dir_text.trim().is_empty() {
        return Ok(Value::Array(Vec::new()));
    }
    if !dir.exists() {
        return Ok(Value::Array(Vec::new()));
    }
    if dir.is_file() {
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if file_mask_matches(mask, &name) {
            return Ok(Value::Array(vec![Interp::make_file_marker(dir)]));
        }
        return Ok(Value::Array(Vec::new()));
    }
    let mut out = Vec::new();
    collect_find_files(dir, mask, recursive, &mut out);
    Ok(Value::Array(out))
}

// ---- Internal value serialization (`ЗначениеВСтрокуВнутр`) ----------------

fn internal_write_string(out: &mut String, text: &str) {
    out.push_str(&text.chars().count().to_string());
    out.push(':');
    out.push_str(text);
}

fn write_internal_value(
    v: &Value,
    tables: &[ValueTableState],
    out: &mut String,
    depth: usize,
) -> Result<(), LangError> {
    if depth > 256 {
        return Err(LangError::Runtime(
            "ЗначениеВСтрокуВнутр: превышена глубина вложенности".into(),
        ));
    }
    match v {
        Value::Undefined => out.push('u'),
        Value::Null => out.push('n'),
        Value::Bool(b) => out.push_str(if *b { "b1" } else { "b0" }),
        Value::Number(n) => {
            if !n.is_finite() {
                return Err(LangError::Runtime(
                    "ЗначениеВСтрокуВнутр: недопустимое число".into(),
                ));
            }
            out.push('d');
            let text = format!("{}", n);
            internal_write_string(out, &text);
        }
        Value::String(s) => {
            out.push('s');
            internal_write_string(out, s);
        }
        Value::Date(s) => {
            out.push('t');
            internal_write_string(out, s);
        }
        Value::Ref(r) => {
            out.push('r');
            internal_write_string(out, &r.object);
            internal_write_string(out, &r.key);
        }
        Value::Array(items) => {
            out.push('a');
            out.push_str(&items.len().to_string());
            out.push(':');
            for item in items {
                write_internal_value(item, tables, out, depth + 1)?;
            }
        }
        Value::Structure(s) => {
            if s.contains_key(MARKER_KEY) {
                let kind = s
                    .get(MARKER_KEY)
                    .map(|k| k.to_1c_string())
                    .unwrap_or_default();
                if names_eq(&kind, "УникальныйИдентификатор") {
                    out.push('g');
                    internal_write_string(out, &uuid_text(v).unwrap_or_default());
                    return Ok(());
                }
                return Err(LangError::Runtime(format!(
                    "ЗначениеВСтрокуВнутр: сериализация значения типа {} не поддерживается",
                    kind
                )));
            }
            out.push('o');
            out.push_str(&s.len().to_string());
            out.push(':');
            for (key, val) in s {
                internal_write_string(out, key);
                write_internal_value(val, tables, out, depth + 1)?;
            }
        }
        Value::Map(entries) => {
            out.push('m');
            out.push_str(&entries.len().to_string());
            out.push(':');
            for (key, val) in entries {
                write_internal_value(key, tables, out, depth + 1)?;
                write_internal_value(val, tables, out, depth + 1)?;
            }
        }
        Value::ValueTable(id) => {
            let table = tables.get(*id).ok_or_else(|| {
                LangError::Runtime("ЗначениеВСтрокуВнутр: таблица значений не найдена".into())
            })?;
            out.push('v');
            out.push_str(&table.columns.len().to_string());
            out.push(':');
            out.push_str(&table.rows.len().to_string());
            out.push(':');
            for col in &table.columns {
                internal_write_string(out, col);
            }
            for row in &table.rows {
                for col in &table.columns {
                    let cell = row.get(col).cloned().unwrap_or(Value::Undefined);
                    write_internal_value(&cell, tables, out, depth + 1)?;
                }
            }
        }
        other => {
            return Err(LangError::Runtime(format!(
                "ЗначениеВСтрокуВнутр: сериализация значения типа {} не поддерживается",
                other
            )))
        }
    }
    Ok(())
}

fn value_to_internal_string(v: &Value, tables: &[ValueTableState]) -> Result<String, LangError> {
    let mut out = String::new();
    write_internal_value(v, tables, &mut out, 0)?;
    Ok(out)
}

fn internal_read_count(chars: &[char], pos: &mut usize) -> Result<usize, LangError> {
    let start = *pos;
    let mut value: usize = 0;
    while *pos < chars.len() && chars[*pos].is_ascii_digit() {
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add(chars[*pos].to_digit(10).unwrap_or(0) as usize))
            .ok_or_else(|| LangError::Runtime("ЗначениеИзСтрокиВнутр: слишком большое число".into()))?;
        *pos += 1;
    }
    if *pos == start || *pos >= chars.len() || chars[*pos] != ':' {
        return Err(LangError::Runtime(
            "ЗначениеИзСтрокиВнутр: некорректный формат (ожидалось число с ':')".into(),
        ));
    }
    *pos += 1;
    Ok(value)
}

fn internal_read_string(chars: &[char], pos: &mut usize) -> Result<String, LangError> {
    let len = internal_read_count(chars, pos)?;
    let remaining = chars.len().saturating_sub(*pos);
    if len > remaining {
        return Err(LangError::Runtime(
            "ЗначениеИзСтрокиВнутр: обрезанная строка".into(),
        ));
    }
    let text: String = chars[*pos..*pos + len].iter().collect();
    *pos += len;
    Ok(text)
}

fn read_internal_value(
    chars: &[char],
    pos: &mut usize,
    depth: usize,
    tables: &mut Vec<ValueTableState>,
) -> Result<Value, LangError> {
    if depth > 256 {
        return Err(LangError::Runtime(
            "ЗначениеИзСтрокиВнутр: превышена глубина вложенности".into(),
        ));
    }
    if *pos >= chars.len() {
        return Err(LangError::Runtime(
            "ЗначениеИзСтрокиВнутр: неожиданный конец строки".into(),
        ));
    }
    let tag = chars[*pos];
    *pos += 1;
    let remaining = chars.len().saturating_sub(*pos);
    match tag {
        'u' => Ok(Value::Undefined),
        'n' => Ok(Value::Null),
        'b' => {
            if *pos >= chars.len() {
                return Err(LangError::Runtime(
                    "ЗначениеИзСтрокиВнутр: ожидалось значение Булево".into(),
                ));
            }
            let bit = chars[*pos];
            *pos += 1;
            match bit {
                '1' => Ok(Value::Bool(true)),
                '0' => Ok(Value::Bool(false)),
                _ => Err(LangError::Runtime(
                    "ЗначениеИзСтрокиВнутр: некорректное Булево".into(),
                )),
            }
        }
        'd' => {
            let text = internal_read_string(chars, pos)?;
            let n = text.parse::<f64>().map_err(|_| {
                LangError::Runtime(format!(
                    "ЗначениеИзСтрокиВнутр: некорректное число '{}'",
                    text
                ))
            })?;
            if !n.is_finite() {
                return Err(LangError::Runtime(
                    "ЗначениеИзСтрокиВнутр: недопустимое число".into(),
                ));
            }
            Ok(Value::Number(n))
        }
        's' => Ok(Value::String(internal_read_string(chars, pos)?)),
        'g' => {
            let text = internal_read_string(chars, pos)?;
            Ok(make_uuid_marker(
                &normalize_uuid_text(&text).unwrap_or(text),
            ))
        }
        't' => {
            let text = internal_read_string(chars, pos)?;
            Ok(Value::Date(text))
        }
        'r' => {
            let object = internal_read_string(chars, pos)?;
            let key = internal_read_string(chars, pos)?;
            Ok(Value::Ref(Ref::new(&object, &key)))
        }
        'a' => {
            let count = internal_read_count(chars, pos)?;
            if count > chars.len().saturating_sub(*pos) {
                return Err(LangError::Runtime(
                    "ЗначениеИзСтрокиВнутр: некорректная длина массива".into(),
                ));
            }
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(read_internal_value(chars, pos, depth + 1, tables)?);
            }
            Ok(Value::Array(items))
        }
        'o' => {
            let count = internal_read_count(chars, pos)?;
            if count > remaining {
                return Err(LangError::Runtime(
                    "ЗначениеИзСтрокиВнутр: некорректный размер структуры".into(),
                ));
            }
            let mut s = BTreeMap::new();
            for _ in 0..count {
                let key = internal_read_string(chars, pos)?;
                let val = read_internal_value(chars, pos, depth + 1, tables)?;
                s.insert(key, val);
            }
            Ok(Value::Structure(s))
        }
        'm' => {
            let count = internal_read_count(chars, pos)?;
            if count > remaining {
                return Err(LangError::Runtime(
                    "ЗначениеИзСтрокиВнутр: некорректный размер соответствия".into(),
                ));
            }
            let mut entries = Vec::with_capacity(count);
            for _ in 0..count {
                let key = read_internal_value(chars, pos, depth + 1, tables)?;
                let val = read_internal_value(chars, pos, depth + 1, tables)?;
                entries.push((key, val));
            }
            Ok(Value::Map(entries))
        }
        'v' => {
            let cols = internal_read_count(chars, pos)?;
            let rows = internal_read_count(chars, pos)?;
            if cols > remaining || rows > remaining {
                return Err(LangError::Runtime(
                    "ЗначениеИзСтрокиВнутр: некорректный размер таблицы значений".into(),
                ));
            }
            let mut columns = Vec::with_capacity(cols);
            for _ in 0..cols {
                columns.push(internal_read_string(chars, pos)?);
            }
            let id = tables.len();
            tables.push(ValueTableState {
                columns: columns.clone(),
                rows: Vec::new(),
            });
            let mut parsed_rows = Vec::with_capacity(rows);
            for _ in 0..rows {
                let mut row = BTreeMap::new();
                for col in &columns {
                    let val = read_internal_value(chars, pos, depth + 1, tables)?;
                    row.insert(col.clone(), val);
                }
                parsed_rows.push(row);
            }
            if let Some(table) = tables.get_mut(id) {
                table.rows = parsed_rows;
            }
            Ok(Value::ValueTable(id))
        }
        other => Err(LangError::Runtime(format!(
            "ЗначениеИзСтрокиВнутр: неизвестный тип '{}'",
            other
        ))),
    }
}

fn value_from_internal_string(
    text: &str,
    tables: &mut Vec<ValueTableState>,
) -> Result<Value, LangError> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return Err(LangError::Runtime(
            "ЗначениеИзСтрокиВнутр: пустая строка".into(),
        ));
    }
    let mut pos = 0usize;
    let value = read_internal_value(&chars, &mut pos, 0, tables)?;
    if pos != chars.len() {
        return Err(LangError::Runtime(
            "ЗначениеИзСтрокиВнутр: лишние данные после значения".into(),
        ));
    }
    Ok(value)
}

fn parse_date_literal(s: &str) -> Value {
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    if matches!(digits.len(), 8 | 12 | 14) {
        let y: i32 = digits[0..4].parse().unwrap_or(0);
        let mo: u32 = digits[4..6].parse().unwrap_or(0);
        let d: u32 = digits[6..8].parse().unwrap_or(0);
        let (h, mi, se) = if digits.len() >= 12 {
            let se = if digits.len() == 14 {
                digits[12..14].parse::<u32>().unwrap_or(0)
            } else {
                0
            };
            (
                digits[8..10].parse::<u32>().unwrap_or(0),
                digits[10..12].parse::<u32>().unwrap_or(0),
                se,
            )
        } else {
            (0, 0, 0)
        };
        Value::Date(format!("{:02}.{:02}.{:04} {}:{:02}:{:02}", d, mo, y, h, mi, se))
    } else {
        // Already a display-form date string.
        Value::Date(s.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::run_module;

    #[test]
    fn debugger_pauses_on_breakpoint_and_steps_statements() {
        use crate::lang::debug::{DebugCommand, Debugger};
        let source = "Перем А;\r\nА = 1;\r\nА = А + 1;\r\nА = А + 1;\r\n";
        let module = crate::lang::parse_module(source).unwrap();
        let mut debugger = Debugger::new();
        debugger.set_breakpoint(3, None);
        let hits = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let recorded = hits.clone();
        let mut interp = Interp::new();
        interp.set_debugger(debugger);
        interp.set_debug_hook(move |debugger, _locals| {
            let line = debugger.paused().unwrap().position.line;
            recorded.borrow_mut().push(line);
            if line == 3 {
                debugger.command(DebugCommand::StepInto);
            } else {
                debugger.command(DebugCommand::Continue);
            }
        });
        interp.run(&module).unwrap();
        assert_eq!(*hits.borrow(), vec![3, 4]);
    }

    #[test]
    fn debugger_respects_conditional_breakpoints() {
        use crate::lang::debug::{DebugCommand, Debugger};
        let source = "Перем А;\r\nА = 1;\r\nА = А + 1;\r\nА = А + 1;\r\n";
        let module = crate::lang::parse_module(source).unwrap();
        let mut debugger = Debugger::new();
        debugger.set_breakpoint(3, Some("А = 2".into()));
        debugger.set_breakpoint(4, Some("А = 2".into()));
        let hits = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let recorded = hits.clone();
        let mut interp = Interp::new();
        interp.set_debugger(debugger);
        interp.set_debug_hook(move |debugger, _locals| {
            let line = debugger.paused().unwrap().position.line;
            recorded.borrow_mut().push(line);
            debugger.command(DebugCommand::Continue);
        });
        interp.run(&module).unwrap();
        // At line 3 A=1 (condition false); at line 4 A=2 (condition true).
        assert_eq!(*hits.borrow(), vec![4]);
    }

    #[test]
    fn executes_functions_loops_and_builtins() {
        let res = run_module(
            r#"
            Перем Итог;
            Функция Сумма(А, Б)
                Возврат А + Б;
            КонецФункции
            Процедура Тест()
                Итог = 0;
                Для Инд = 1 По 5 Цикл
                    Если Инд % 2 = 0 Тогда
                        Продолжить;
                    КонецЕсли;
                    Итог = Итог + Инд;
                КонецЦикла;
                Массив = Новый Массив;
                Массив.Добавить(10);
                Массив.Добавить(20);
                Для Каждого Эл Из Массив Цикл
                    Итог = Итог + Эл;
                КонецЦикла;
                Сообщить("Сумма: " + Строка(Сумма(2, 3)) + " / " + Строка(Итог));
            КонецПроцедуры
            Тест();
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["Сумма: 5 / 39".to_string()]);
        assert_eq!(res.globals.get("итог"), Some(&Value::Number(39.0)));
    }

    #[test]
    fn strings_structures_and_case_insensitive_names() {
        let res = run_module(
            r#"
            переменная = "привет";
            ВРег = ВРег(переменная);
            С = Новый Структура;
            С.Вставить("Ключ", 42);
            С.Другое = "значение";
            Сообщить(ВРег + " " + Строка(С["Ключ"]) + " " + С.Другое);
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["ПРИВЕТ 42 значение".to_string()]);
    }

    #[test]
    fn try_catch_and_raise() {
        let res = run_module(
            r#"
            Сообщить("до");
            Попытка
                ВызватьИсключение "ошибка";
                Сообщить("не должно");
            Исключение
                Сообщить("поймано");
            КонецПопытки;
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["до", "поймано"]);
    }

    #[test]
    fn recursion_and_dates() {
        let res = run_module(
            r#"
            Функция Факт(N)
                Если N <= 1 Тогда
                    Возврат 1;
                КонецЕсли;
                Возврат N * Факт(N - 1);
            КонецФункции
            Сообщить(Строка(Факт(5)));
            Сообщить(Строка('20261215131913'));
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["120", "15.12.2026 13:19:13"]);
    }

    #[test]
    fn maps_insert_get_iterate_and_index() {
        let res = run_module(
            r#"
            М = Новый Соответствие;
            М.Вставить("А", 1);
            М.Вставить(2, "два");
            М["Б"] = 3;
            М[2] = "ДВА";
            Сообщить(Строка(М.Количество()) + " " + Строка(М.Получить("А")) + " " + М.Получить("нет"));
            Сообщить(Строка(М["Б"]) + " " + Строка(М[2]));
            Итог = "";
            Для Каждого К Из М Цикл
                Итог = Итог + Строка(К) + ";";
            КонецЦикла;
            Сообщить(Итог);
            М.Удалить("А");
            Сообщить(Строка(М.Количество()));
            М.Очистить();
            Сообщить(Строка(М.Количество()) + " " + Строка(ЗначениеЗаполнено(М)));
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec!["3 1 ", "3 ДВА", "А;2;Б;", "2", "0 Нет"]
        );
    }

    #[test]
    fn structure_constructor_with_keys_and_values() {
        let res = run_module(
            r#"
            С1 = Новый Структура("Ключ1, Ключ2", 10, "два");
            С2 = Новый Структура("Ключ1 Ключ2");
            С3 = Новый Структура;
            Сообщить(Строка(С1.Ключ1) + " " + С1.Ключ2 + " " + Строка(С2.Количество()) + " " + Строка(ЗначениеЗаполнено(С2.Ключ2)) + " " + Строка(С3.Количество()));
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["10 два 2 Нет 0"]);
    }

    #[test]
    fn string_functions_and_methods() {
        let res = run_module(
            r#"
            Сообщить("[" + СокрЛ("  абв  ") + "]");
            Сообщить("[" + СокрП("  абв  ") + "]");
            Сообщить(Строка(ПустаяСтрока("   ")) + " " + Строка(ПустаяСтрока(" а ")));
            Сообщить(Символ(1040) + Символ(1041));
            Сообщить(Строка(КодСимвола("АБВ", 2)) + " " + Строка(КодСимвола("АБВ", 10)));
            Сообщить(Строка(СтрНайти("абвгде", "вг")) + " " + Строка(СтрНайти("абвгде", "zz")));
            Сообщить(Строка(СтрНайти("абвгде", "в", -1)) + " " + Строка(СтрНайти("абвгде", "в", 1, 4)));
            Сообщить(СтрЗаменить("а-б-в", "-", "+"));
            Сообщить("[" + "  х  ".СокрЛ() + "][" + "  х  ".СокрП() + "][" + Строка("   ".ПустаяСтрока()) + "]");
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "[абв  ]",
                "[  абв]",
                "Да Нет",
                "АБ",
                "1041 0",
                "3 0",
                "3 0",
                "а+б+в",
                "[х  ][  х][Да]",
            ]
        );
    }

    #[test]
    fn date_components_arithmetic_and_add_month() {
        let res = run_module(
            r#"
            Д = '20261215131913';
            Сообщить(Строка(Год(Д)) + "." + Строка(Месяц(Д)) + "." + Строка(День(Д)) + " " + Строка(Час(Д)) + ":" + Строка(Минута(Д)) + ":" + Строка(Секунда(Д)));
            Сообщить(Строка(Д + 1));
            Сообщить(Строка(Д + 0.5));
            Сообщить(Строка(Д - 1));
            Сообщить(Строка('20261216000000' - Д));
            Сообщить(Строка(ДобавитьМесяц('20260131151500', 1)));
            Сообщить(Строка(ДобавитьМесяц('20260331120000', -1)));
            Сообщить(Строка(ДобавитьМесяц('20231231120000', 2)));
            Пустая = Дата("");
            Сообщить(Строка(Год(Пустая)) + " " + Строка(Пустая + 5));
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "2026.12.15 13:19:13",
                "16.12.2026 13:19:13",
                "16.12.2026 1:19:13",
                "14.12.2026 13:19:13",
                "38447",
                "28.02.2026 15:15:00",
                "28.02.2026 12:00:00",
                "29.02.2024 12:00:00",
                "0 ",
            ]
        );
    }

    #[test]
    fn rounding_with_digits_and_modes() {
        let res = run_module(
            r#"
            Сообщить(Строка(Окр(2.5)));
            Сообщить(Строка(Окр(2.375, 2)));
            Сообщить(Строка(Окр(2.375, 2, 1)));
            Сообщить(Строка(Окр(-2.375, 2)));
            Сообщить(Строка(Окр(-2.375, 2, 1)));
            Сообщить(Строка(Окр(1250, -2)));
            Сообщить(Строка(Окр(1250, -2, 1)));
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec!["3", "2,38", "2,37", "-2,38", "-2,37", "1300", "1200"]
        );
    }

    #[test]
    fn format_numbers_and_dates() {
        let res = run_module(
            r#"
            Сообщить(Формат(1234.5, "ЧДЦ=2; ЧРГ= ; ЧРД=,"));
            Сообщить(Формат(1234.5, "ЧДЦ=0; ЧРГ=."));
            Сообщить(Формат(-1234.567, "ЧДЦ=2; ЧРГ= ; ЧРД=,"));
            Сообщить(Формат(0, "ЧДЦ=2; ЧН=нет"));
            Сообщить(Формат(1234.5, ""));
            Сообщить(Формат(1234.5, "НЕИЗВЕСТНО=1"));
            Сообщить(Формат('20261215131913', "ДФ=dd.MM.yyyy"));
            Сообщить(Формат('20261215131913', "ДФ=dd.MM.yyyy HH:mm:ss"));
            Сообщить(Формат('20261215131913', "ДФ=yyyy-MM-dd"));
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "1 234,50",
                "1.235",
                "-1 234,57",
                "нет",
                "1234,5",
                "1234,5",
                "15.12.2026",
                "15.12.2026 13:19:13",
                "15.12.2026 13:19:13",
            ]
        );
    }

    use crate::core::{Db, PostingRule, TabularRow};
    use crate::lang::{run_module_with_db, run_module_with_db_mut};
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
        let nom = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();

        let mut doc1 = db.new_document("Заказы").unwrap();
        doc1.date = "15.12.2026 13:19:13".into();
        doc1.attrs
            .insert("Комментарий".into(), Value::String("Первый".into()));
        let mut row = TabularRow::new();
        row.insert("Номенклатура".into(), Value::Ref(nom.clone()));
        row.insert("Цена".into(), Value::Number(100.0));
        row.insert("Количество".into(), Value::Number(2.0));
        row.insert("Скидка".into(), Value::Number(10.0));
        row.insert("Сумма".into(), Value::Number(180.0));
        doc1.tabular_rows_mut("Товары").push(row);
        let _ = db.save_document("Заказы", doc1).unwrap();

        let mut doc2 = db.new_document("Заказы").unwrap();
        doc2.date = "16.12.2026 09:00:00".into();
        doc2.attrs
            .insert("Комментарий".into(), Value::String("Второй".into()));
        let mut r1 = TabularRow::new();
        r1.insert("Номенклатура".into(), Value::Ref(nom.clone()));
        r1.insert("Цена".into(), Value::Number(100.0));
        r1.insert("Количество".into(), Value::Number(2.0));
        r1.insert("Скидка".into(), Value::Number(10.0));
        r1.insert("Сумма".into(), Value::Number(180.0));
        let mut r2 = TabularRow::new();
        r2.insert("Номенклатура".into(), Value::Ref(nom));
        r2.insert("Цена".into(), Value::Number(250.0));
        r2.insert("Количество".into(), Value::Number(4.0));
        r2.insert("Скидка".into(), Value::Number(0.0));
        r2.insert("Сумма".into(), Value::Number(1000.0));
        doc2.tabular_rows_mut("Товары").push(r1);
        doc2.tabular_rows_mut("Товары").push(r2);
        let _ = db.save_document("Заказы", doc2).unwrap();
        db
    }

    #[test]
    fn query_object_executes_and_selection_iterates() {
        let db = demo_db();
        let res = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.УстановитьТекст("ВЫБРАТЬ Номер, Дата ИЗ Заказы УПОРЯДОЧИТЬ ПО Номер");
            Результат = Запрос.Выполнить();
            Выборка = Результат.Выбрать();
            Пока Выборка.Следующий() Цикл
                Сообщить(Выборка.Номер + " " + Выборка.Дата);
            КонецЦикла;
            Сообщить(Строка(Выборка.Количество()));
            Выборка.Сбросить();
            Сообщить(Строка(Выборка.Следующий()) + " " + Выборка.Номер);
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "00000001 15.12.2026 13:19:13",
                "00000002 16.12.2026 09:00:00",
                "2",
                "Да 00000001",
            ]
        );
    }

    #[test]
    fn query_parameters_and_text_property() {
        let db = demo_db();
        let res = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.Текст = "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Номер = &Номер";
            Сообщить(Запрос.Текст);
            Запрос.УстановитьПараметр("номер", "00000001");
            Результат = Запрос.Выполнить();
            Выборка = Результат.Выбрать();
            Пока Выборка.Следующий() Цикл
                Сообщить(Выборка.Номер);
            КонецЦикла;
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Номер = &Номер",
                "00000001",
            ]
        );
    }

    #[test]
    fn query_unload_returns_array_of_structures() {
        let db = demo_db();
        let res = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.УстановитьТекст("ВЫБРАТЬ Номер, Дата ИЗ Заказы УПОРЯДОЧИТЬ ПО Номер");
            Результат = Запрос.Выполнить();
            Сообщить(Строка(Результат.Пустой()));
            Для Каждого Стр Из Результат.Выгрузить() Цикл
                Сообщить(Стр.Номер);
            КонецЦикла;
            Запрос2 = Новый Запрос;
            Запрос2.УстановитьТекст("ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Номер = &Нет");
            Запрос2.УстановитьПараметр("Нет", "00000099");
            Результат2 = Запрос2.Выполнить();
            Сообщить(Строка(Результат2.Пустой()));
            Выборка2 = Результат2.Выбрать();
            Сообщить(Строка(Выборка2.Следующий()));
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec!["Нет", "00000001", "00000002", "Да", "Нет"]
        );
    }

    #[test]
    fn query_tabular_source_and_selection_field_index() {
        let db = demo_db();
        let res = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.Текст = "ВЫБРАТЬ Т.Номер, Т.Цена, Т.Количество ИЗ Заказы.Товары КАК Т УПОРЯДОЧИТЬ ПО Т.Номер, Т.Цена";
            Результат = Запрос.Выполнить();
            Выборка = Результат.Выбрать();
            Пока Выборка.Следующий() Цикл
                Сообщить(Выборка.Номер + " " + Строка(Выборка.Цена) + " " + Строка(Выборка["Количество"]));
            КонецЦикла;
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "00000001 100 2",
                "00000002 100 2",
                "00000002 250 4",
            ]
        );
    }

    #[test]
    fn query_errors_without_db_and_on_bad_query() {
        let db = demo_db();
        let err = run_module(
            r#"
            Запрос = Новый Запрос;
            Запрос.УстановитьТекст("ВЫБРАТЬ Номер ИЗ Заказы");
            Результат = Запрос.Выполнить();
            "#,
        )
        .unwrap_err();
        assert!(matches!(
            err,
            LangError::Runtime(ref m) if m.contains("без контекста базы данных")
        ));

        let err = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.УстановитьТекст("ВЫБРАТЬ * ИЗ НетТакойТаблицы");
            Результат = Запрос.Выполнить();
            "#,
        )
        .unwrap_err();
        assert!(matches!(err, LangError::Runtime(_)));
    }

    #[test]
    fn query_selection_requires_current_row_and_resets() {
        let db = demo_db();
        let err = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.УстановитьТекст("ВЫБРАТЬ Номер ИЗ Заказы УПОРЯДОЧИТЬ ПО Номер");
            Выборка = Запрос.Выполнить().Выбрать();
            Сообщить(Выборка.Номер);
            "#,
        )
        .unwrap_err();
        assert!(matches!(err, LangError::Runtime(_)));

        let res = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.УстановитьТекст("ВЫБРАТЬ Номер ИЗ Заказы УПОРЯДОЧИТЬ ПО Номер");
            Выборка = Запрос.Выполнить().Выбрать();
            Сообщить(Строка(Выборка.Следующий()) + " " + Выборка.Номер);
            Сообщить(Строка(Выборка.Следующий()) + " " + Выборка["Номер"]);
            Сообщить(Строка(Выборка.Следующий()));
            Выборка.Сбросить();
            Сообщить(Строка(Выборка.Следующий()) + " " + Выборка.Номер);
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec!["Да 00000001", "Да 00000002", "Нет", "Да 00000001"]
        );
    }

    #[test]
    fn query_english_aliases() {
        let db = demo_db();
        let res = run_module_with_db(
            &db,
            r#"
            Q = New Query;
            Q.SetText("ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Номер = &N УПОРЯДОЧИТЬ ПО Номер");
            Q.SetParameter("n", "00000002");
            R = Q.Execute();
            Сообщить(Строка(R.IsEmpty()));
            S = R.Select();
            Сообщить(Строка(S.Count()));
            Пока S.Next() Цикл
                Сообщить(S.Номер);
            КонецЦикла;
            S.Reset();
            Rows = R.Unload();
            Сообщить(Строка(Rows.Количество()));
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["Нет", "1", "00000002", "1"]);
    }

    #[test]
    fn catalog_data_access_create_write_and_query() {
        let mut db = Db::new(demo_configuration());
        let _ = db
            .create_catalog_item("Номенклатура", "", "Товар 1")
            .unwrap();
        let _ = db
            .create_catalog_item("Номенклатура", "", "Товар 2")
            .unwrap();
        let res = run_module_with_db_mut(
            &mut db,
            r#"
            Об = Справочники.Номенклатура.СоздатьЭлемент();
            Сообщить(Строка(Об.Код));
            Сообщить(Строка(Об.Ссылка = Неопределено));
            Об.Наименование = "Тест-товар";
            Об.Цена = 123.45;
            Ссылка = Об.Записать();
            Сообщить(Об.Код);
            Сообщить(Строка(Об.Ссылка = Ссылка));
            Сообщить(Строка(Справочники.Номенклатура.НайтиПоКоду("000000003") = Об.Ссылка));
            Сообщить(Строка(Справочники.Номенклатура.НайтиПоНаименованию("Тест-товар") = Об.Ссылка));
            Сообщить(Строка(Справочники.Номенклатура.НайтиПоКоду("999") = Неопределено));
            Запрос = Новый Запрос;
            Запрос.Текст = "ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура ГДЕ Код = &Код";
            Запрос.УстановитьПараметр("Код", Об.Код);
            Выборка = Запрос.Выполнить().Выбрать();
            Пока Выборка.Следующий() Цикл
                Сообщить(Выборка.Наименование + " " + Строка(Выборка.Цена));
            КонецЦикла;
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "",
                "Да",
                "000000003",
                "Да",
                "Да",
                "Да",
                "Да",
                "Тест-товар 123,45",
            ]
        );
        let item = db.catalog_item("Номенклатура", "000000003").unwrap();
        assert_eq!(item.description, "Тест-товар");
        assert_eq!(item.attrs.get("Цена"), Some(&Value::Number(123.45)));

        let mut fresh = Db::new(demo_configuration());
        let res = run_module_with_db_mut(
            &mut fresh,
            r#"
            Об = Справочники.Номенклатура.СоздатьЭлемент();
            Об.Наименование = "Первый";
            Об.Записать();
            Сообщить(Об.Код);
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["000000001"]);
    }

    #[test]
    fn document_data_access_write_post_and_query() {
        let mut db = Db::new(demo_configuration());
        db.add_posting_rule(PostingRule {
            document: "Заказы".into(),
            tabular_section: "Товары".into(),
            register: "ОстаткиТоваров".into(),
            dim_map: vec![("Номенклатура".into(), "Номенклатура".into())],
            resource_map: vec![("Количество".into(), "Количество".into())],
        });
        let _ = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        let res = run_module_with_db_mut(
            &mut db,
            r#"
            Ном = Справочники.Номенклатура.НайтиПоКоду("000000001");
            Док = Документы.Заказы.СоздатьДокумент();
            Док.Дата = '20260115120000';
            Стр1 = Док.Товары.Добавить();
            Стр1.Номенклатура = Ном;
            Стр1.Цена = 100;
            Стр1.Количество = 2;
            Стр1.Скидка = 10;
            Стр1.Сумма = 180;
            Стр2 = Док.Товары.Добавить();
            Док.Товары[1].Номенклатура = Ном;
            Док.Товары[1].Цена = "50,5";
            Док.Товары[1].Количество = 4;
            Док.Товары[1].Скидка = 0;
            Док.Товары[1].Сумма = 202;
            Док.Товары[0].Цена = 120;
            Сообщить(Строка(Док.Товары.Количество()));
            Сообщить(Строка(Док.Товары[0].Цена));
            Сообщить(Строка(Док.Товары.Получить(1).Цена));
            Сообщить(Строка(Док.Проведен));
            Сообщить(Строка(Док.Номер));
            Сообщить(Строка(Док.Ссылка = Неопределено));
            Док.Записать();
            Сообщить(Док.Номер);
            Сообщить(Строка(Док.Ссылка = Док.Ссылка));
            Сообщить(Строка(Док.Проведен));
            Док.Провести();
            Сообщить(Строка(Док.Проведен));
            Сообщить(Строка(Док.Дата));
            Запрос = Новый Запрос;
            Запрос.Текст = "ВЫБРАТЬ Номер ИЗ Заказы";
            Выборка = Запрос.Выполнить().Выбрать();
            Пока Выборка.Следующий() Цикл
                Сообщить(Выборка.Номер);
            КонецЦикла;
            "#,
        )
        .unwrap();
        assert_eq!(
            res.output,
            vec![
                "2",
                "120",
                "50,5",
                "Нет",
                "",
                "Да",
                "00000001",
                "Да",
                "Нет",
                "Да",
                "15.01.2026 12:00:00",
                "00000001",
            ]
        );
        let doc = db.document("Заказы", "00000001").unwrap();
        assert_eq!(doc.date, "15.01.2026 12:00:00");
        assert!(doc.posted);
        assert_eq!(doc.tabular_rows("Товары").len(), 2);
        assert_eq!(
            doc.tabular_rows("Товары")[0].get("Цена"),
            Some(&Value::Number(120.0))
        );
        assert_eq!(
            doc.tabular_rows("Товары")[1].get("Цена"),
            Some(&Value::Number(50.5))
        );
        assert_eq!(
            doc.tabular_rows("Товары")[1].get("Количество"),
            Some(&Value::Number(4.0))
        );
        let balance = db.register_balance("ОстаткиТоваров").unwrap();
        assert_eq!(balance.len(), 1);
        assert_eq!(balance[0].1, 6.0);
        assert_eq!(balance[0].0[0].to_string(), "Номенклатура.000000001");
    }

    #[test]
    fn document_tabular_clear_and_bounds() {
        let mut db = Db::new(demo_configuration());
        let res = run_module_with_db_mut(
            &mut db,
            r#"
            Док = Документы.Заказы.СоздатьДокумент();
            Док.Товары.Добавить();
            Док.Товары.Добавить();
            Сообщить(Строка(Док.Товары.Количество()));
            Док.Товары.Очистить();
            Сообщить(Строка(Док.Товары.Количество()));
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["2", "0"]);

        let err = run_module_with_db_mut(
            &mut db,
            r#"
            Док = Документы.Заказы.СоздатьДокумент();
            Сообщить(Строка(Док.Товары[0].Цена));
            "#,
        )
        .unwrap_err();
        assert!(matches!(err, LangError::Runtime(_)));
    }

    #[test]
    fn data_access_rolls_back_on_error() {
        let mut db = Db::new(demo_configuration());
        let err = run_module_with_db_mut(
            &mut db,
            r#"
            Об = Справочники.Номенклатура.СоздатьЭлемент();
            Об.Наименование = "Откат";
            Об.Записать();
            ВызватьИсключение "boom";
            "#,
        )
        .unwrap_err();
        assert!(matches!(err, LangError::Runtime(ref m) if m.contains("boom")));
        assert!(db.catalog_items("Номенклатура").is_empty());
    }

    #[test]
    fn read_only_context_cannot_write_but_queries_work() {
        let db = demo_db();
        let err = run_module_with_db(
            &db,
            r#"
            Об = Справочники.Номенклатура.СоздатьЭлемент();
            Об.Наименование = "Нельзя";
            Об.Записать();
            "#,
        )
        .unwrap_err();
        assert!(matches!(err, LangError::Runtime(_)));
        assert_eq!(db.catalog_items("Номенклатура").len(), 1);

        let res = run_module_with_db(
            &db,
            r#"
            Запрос = Новый Запрос;
            Запрос.Текст = "ВЫБРАТЬ Номер ИЗ Заказы УПОРЯДОЧИТЬ ПО Номер";
            Выборка = Запрос.Выполнить().Выбрать();
            Пока Выборка.Следующий() Цикл
                Сообщить(Выборка.Номер);
            КонецЦикла;
            "#,
        )
        .unwrap();
        assert_eq!(res.output, vec!["00000001", "00000002"]);

        let err = run_module("Об = Справочники.Номенклатура.СоздатьЭлемент();").unwrap_err();
        assert!(matches!(
            err,
            LangError::Runtime(ref m) if m.contains("нет контекста базы данных")
        ));
    }
}
