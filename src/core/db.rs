//! In-memory runtime database: catalogs, documents, tabular sections, posting,
//! registers and snapshot transactions.
//!
//! This is the engine the GUI, headless API and the 1C language interpreter will
//! share. A future persistence adapter mirrors it into `1Cv8.1CD` tables through
//! [`crate::storage::Cd1File`].

use super::value::{shrink_string, shrink_vec, Ref, Value};
use super::rowmap::{AttrKey, RowMap};
use super::eventlog::{EventLevel, EventLog};
use super::raw_store::{RawTable, RawTableStore};
use crate::meta::rights::{Right, RightsManager, RlsTemplate};
use crate::meta::{Configuration, ObjectKind, TypeDef};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbError {
    ObjectNotFound(String),
    NotACatalog(String),
    NotADocument(String),
    NotARegister(String),
    DuplicateKey(String),
    AttributeNotFound(String),
    NotPosted(String),
    Transaction(String),
    Storage(String),
    /// The document object module cancelled the write (`ПередЗаписью` set `Отказ`).
    WriteCancelled(String),
    /// The document object module cancelled posting (`ОбработкаПроведения` set `Отказ`).
    PostingCancelled(String),
    /// The document object module failed (message includes the handler name).
    Module(String),
    /// Unknown or disabled user (or an empty user name).
    AuthenticationFailed(String),
    /// The current user has no right to perform the operation.
    PermissionDenied {
        user: String,
        object: String,
        right: String,
    },
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DbError::ObjectNotFound(s) => write!(f, "object not found: {}", s),
            DbError::NotACatalog(s) => write!(f, "not a catalog: {}", s),
            DbError::NotADocument(s) => write!(f, "not a document: {}", s),
            DbError::NotARegister(s) => write!(f, "not a register: {}", s),
            DbError::DuplicateKey(s) => write!(f, "duplicate key: {}", s),
            DbError::AttributeNotFound(s) => write!(f, "attribute not found: {}", s),
            DbError::NotPosted(s) => write!(f, "document is not posted: {}", s),
            DbError::Transaction(s) => write!(f, "transaction failed: {}", s),
            DbError::Storage(s) => write!(f, "storage error: {}", s),
            DbError::WriteCancelled(s) => write!(f, "document write cancelled by module: {}", s),
            DbError::PostingCancelled(s) => {
                write!(f, "document posting cancelled by module: {}", s)
            }
            DbError::Module(s) => write!(f, "document module error: {}", s),
            DbError::AuthenticationFailed(s) => write!(f, "authentication failed: {}", s),
            DbError::PermissionDenied {
                user,
                object,
                right,
            } => write!(
                f,
                "user '{}' has no right {} on '{}'",
                user, right, object
            ),
        }
    }
}

impl std::error::Error for DbError {}

#[derive(Debug, Clone, Default)]
pub struct CatalogItem {
    pub code: String,
    pub description: String,
    pub attrs: RowMap<Value>,
    pub marked: bool,
    /// Tabular section rows keyed by tabular section name.
    pub tabular: RowMap<Vec<TabularRow>>,
}

impl CatalogItem {
    pub fn tabular_rows(&self, section: &str) -> &[TabularRow] {
        self.tabular.get(section).map(|v| v.as_slice()).unwrap_or(&[])
    }
    pub fn tabular_rows_mut(&mut self, section: &str) -> &mut Vec<TabularRow> {
        self.tabular.entry(section.to_string()).or_default()
    }
}

pub type TabularRow = RowMap<Value>;

#[derive(Debug, Clone, Default)]
pub struct DocumentObject {
    pub number: String,
    pub date: String,
    pub posted: bool,
    pub written: bool,
    pub marked: bool,
    pub attrs: RowMap<Value>,
    /// Tabular section rows keyed by tabular section name.
    pub tabular: RowMap<Vec<TabularRow>>,
}

impl DocumentObject {
    pub fn tabular_rows(&self, section: &str) -> &[TabularRow] {
        self.tabular.get(section).map(|v| v.as_slice()).unwrap_or(&[])
    }
    pub fn tabular_rows_mut(&mut self, section: &str) -> &mut Vec<TabularRow> {
        self.tabular.entry(section.to_string()).or_default()
    }
}

#[derive(Debug, Clone)]
pub struct Movement {
    /// Registrar reference ("Заказы.00000001").
    pub registrar: Ref,
    /// Register dimensions (non-numeric attributes by metadata).
    pub dims: RowMap<Value>,
    /// Register resources (numeric attributes by metadata).
    pub resources: RowMap<f64>,
    /// Physical `_RecordKind` of the accumulation-register record:
    /// `0` = приход (receipt, adds to balances/turnover),
    /// `1` = расход (expense, subtracts from balances/turnover).
    /// Programmatically posted movements default to `0` (receipt).
    pub record_kind: f64,
}

impl Movement {
    /// `true` for a `_RecordKind = 1` (расход) record.
    pub fn is_expense(&self) -> bool {
        self.record_kind != 0.0
    }

    /// Sign applied by virtual balance/turnover tables: `+1` for приход,
    /// `-1` for расход.
    pub fn sign(&self) -> f64 {
        if self.is_expense() {
            -1.0
        } else {
            1.0
        }
    }
}

/// Record of an information register. Periodic registers store `period`
/// (the standard `Период` field); non-periodic records leave it `None`.
#[derive(Debug, Clone, PartialEq)]
pub struct InformationRecord {
    pub period: Option<String>,
    pub recorder: Option<Ref>,
    pub dims: RowMap<Value>,
    pub resources: RowMap<Value>,
}

/// Record of an accounting register (`РегистрБухгалтерии`).
///
/// Besides its metadata dimensions and resources every record carries the
/// standard 1C accounting fields: `Период`, `Регистратор`, `НомерСтроки`,
/// `СчетДт`, `СчетКт`, `СубконтоДт` and `СубконтоКт`. Accounts and subconto
/// values are kept as [`Value`] because the modeled platform does not yet
/// decode a chart of accounts into typed account references; explicit roles
/// of the register attributes decide what goes to `dims`/`resources`, with
/// the numeric-attribute fallback used for accumulation/information registers.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountingEntry {
    /// Registrar document reference ("Заказы.00000001") when known.
    pub recorder: Option<Ref>,
    /// Line number inside the registrar (`НомерСтроки`).
    pub line_no: u32,
    /// Movement date (`Период`) in the 1C display form when present.
    pub period: Option<String>,
    /// Debit account reference or code (`СчетДт`); `Null` when empty.
    pub debit_account: Value,
    /// Credit account reference or code (`СчетКт`); `Null` when empty.
    pub credit_account: Value,
    /// Debit subconto values (`СубконтоДт`), in subconto order.
    pub debit_subconto: Vec<Value>,
    /// Credit subconto values (`СубконтоКт`), in subconto order.
    pub credit_subconto: Vec<Value>,
    /// Register dimensions keyed by metadata attribute name.
    pub dims: RowMap<Value>,
    /// Register resources keyed by metadata attribute name.
    pub resources: RowMap<Value>,
}

impl Default for AccountingEntry {
    fn default() -> Self {
        AccountingEntry {
            recorder: None,
            line_no: 0,
            period: None,
            debit_account: Value::Null,
            credit_account: Value::Null,
            debit_subconto: Vec::new(),
            credit_subconto: Vec::new(),
            dims: RowMap::new(),
            resources: RowMap::new(),
        }
    }
}

/// Item of a mapped typed object stored in a single physical table with a
/// code/number key, description, marked flag and attribute columns: charts of
/// accounts (`ПланыСчетов`), characteristic types (`ПланыВидовХарактеристик`),
/// calculation types (`ПланыВидовРасчета`), exchange plans (`ПланыОбмена`) and
/// filter criteria (`КритерииОтбора`). Mirrors [`CatalogItem`] plus optional
/// tabular sections (the tabular sections of characteristic/calculation types
/// and exchange plans live in `VT` sub-tables).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObjectItem {
    pub code: String,
    pub description: String,
    pub marked: bool,
    pub attrs: RowMap<Value>,
    pub tabular: RowMap<Vec<TabularRow>>,
}

impl ObjectItem {
    pub fn tabular_rows(&self, section: &str) -> &[TabularRow] {
        self.tabular.get(section).map(|v| v.as_slice()).unwrap_or(&[])
    }
    pub fn tabular_rows_mut(&mut self, section: &str) -> &mut Vec<TabularRow> {
        self.tabular.entry(section.to_string()).or_default()
    }
}

/// Record of a calculation register (`РегистрРасчета`).
///
/// Carries the standard calculation-register fields (`Период`, `Регистратор`,
/// `НомерСтроки`, `Активность`, `ВидРасчета`/`ПериодДействия`/.../`Сторно`)
/// next to the metadata dimensions and resources, like [`AccountingEntry`]
/// does for accounting registers. Dates use the 1C display form.
#[derive(Debug, Clone, PartialEq)]
pub struct CalculationRecord {
    pub recorder: Option<Ref>,
    pub line_no: u32,
    pub period: Option<String>,
    /// `ВидРасчета` (`CalcKind`): a reference to the calculation-types chart
    /// or another value; `Null` when empty.
    pub calc_kind: Value,
    pub active: bool,
    pub storno: bool,
    pub action_period: Option<String>,
    pub action_period_from: Option<String>,
    pub action_period_till: Option<String>,
    pub base_period_from: Option<String>,
    pub base_period_till: Option<String>,
    pub dims: RowMap<Value>,
    pub resources: RowMap<Value>,
}

impl Default for CalculationRecord {
    fn default() -> Self {
        CalculationRecord {
            recorder: None,
            line_no: 0,
            period: None,
            calc_kind: Value::Null,
            active: true,
            storno: false,
            action_period: None,
            action_period_from: None,
            action_period_till: None,
            base_period_from: None,
            base_period_till: None,
            dims: RowMap::new(),
            resources: RowMap::new(),
        }
    }
}

/// Boundary record of a sequence (`Последовательность`): the period, the
/// document that moved the boundary, the sequence dimensions and any
/// resource values.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SequenceBoundary {
    pub period: Option<String>,
    pub recorder: Option<Ref>,
    pub dims: RowMap<Value>,
    pub resources: RowMap<Value>,
}

/// Data-driven posting rule: a document tabular section writes register
/// movements. Field names map register attribute -> document tabular attribute.
///
/// The target register is either an accumulation register (`Движения`) or an
/// accounting register (`Записи`). For accounting registers the standard
/// fields `Период`, `СчетДт`, `СчетКт`, `СубконтоДт` and `СубконтоКт` are
/// read from the tabular row (or through an explicit mapping in `dim_map` /
/// `resource_map` when the document column has a different name).
#[derive(Debug, Clone)]
pub struct PostingRule {
    pub document: String,
    pub tabular_section: String,
    pub register: String,
    pub dim_map: Vec<(String, String)>,
    pub resource_map: Vec<(String, String)>,
}

fn posting_row_value<'a>(
    row: &'a TabularRow,
    rule: &PostingRule,
    register_attr: &str,
) -> Option<&'a Value> {
    rule.dim_map
        .iter()
        .chain(rule.resource_map.iter())
        .find(|(reg_attr, _)| reg_attr == register_attr)
        .and_then(|(_, doc_attr)| row.get(doc_attr))
        .or_else(|| row.get(register_attr))
}

fn accounting_period(row: &TabularRow, rule: &PostingRule, doc: &DocumentObject) -> Option<String> {
    if let Some(value) = posting_row_value(row, rule, "Период") {
        let period = match value {
            Value::Date(s) | Value::String(s) => s.clone(),
            Value::Undefined | Value::Null => String::new(),
            other => other.to_1c_string(),
        };
        if !period.is_empty() {
            return Some(period);
        }
    }
    if doc.date.is_empty() {
        None
    } else {
        Some(doc.date.clone())
    }
}

fn accounting_account(row: &TabularRow, rule: &PostingRule, attr: &str) -> Value {
    match posting_row_value(row, rule, attr) {
        None | Some(Value::Undefined) | Some(Value::Null) => Value::Null,
        Some(Value::String(s)) if s.is_empty() => Value::Null,
        Some(other) => other.clone(),
    }
}

fn accounting_subconto(row: &TabularRow, rule: &PostingRule, attr: &str) -> Vec<Value> {
    match posting_row_value(row, rule, attr) {
        None | Some(Value::Undefined) | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => values.clone(),
        Some(Value::String(s)) if s.is_empty() => Vec::new(),
        Some(other) if other.is_filled() => vec![other.clone()],
        Some(_) => Vec::new(),
    }
}

/// Copy-on-write shared container for own/borrowed read access to immutable
/// data. Cloning is O(1) (an `Arc` bump); mutating through `DerefMut` deep
/// clones the inner value only when other clones are alive (`Arc::make_mut`).
///
/// [`Db`] uses it for its data collections so sessions, transactions and form
/// rollback snapshots share an immutable base until they actually write.
#[derive(Debug)]
pub struct Shared<T> {
    inner: Arc<T>,
}

impl<T> Shared<T> {
    /// Wraps an owned value.
    pub fn new(value: T) -> Self {
        Shared {
            inner: Arc::new(value),
        }
    }

    /// Wraps an already shared value.
    pub fn from_arc(inner: Arc<T>) -> Self {
        Shared { inner }
    }

    /// Borrows the shared handle.
    pub fn arc(&self) -> &Arc<T> {
        &self.inner
    }

    /// Unwraps the shared handle.
    pub fn into_arc(self) -> Arc<T> {
        self.inner
    }

    /// Number of owners of the shared value.
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.inner)
    }

    /// `true` when this handle is the only owner (writes are in place).
    pub fn is_unique(&self) -> bool {
        Arc::strong_count(&self.inner) == 1
    }

    /// Whether two handles point at the same allocation.
    pub fn ptr_eq(&self, other: &Shared<T>) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Mutable access with copy-on-write (clones the value when shared).
    pub fn make_mut(&mut self) -> &mut T
    where
        T: Clone,
    {
        Arc::make_mut(&mut self.inner)
    }
}

impl<T> From<T> for Shared<T> {
    fn from(value: T) -> Self {
        Shared::new(value)
    }
}

impl<T: Default> Default for Shared<T> {
    fn default() -> Self {
        Shared::new(T::default())
    }
}

impl<T: Clone> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Shared {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> std::ops::Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T: Clone> std::ops::DerefMut for Shared<T> {
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.inner)
    }
}

impl<T: PartialEq> PartialEq for Shared<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner) || *self.inner == *other.inner
    }
}

impl<T: Eq> Eq for Shared<T> {}

impl<T: Clone> IntoIterator for Shared<T>
where
    T: IntoIterator,
{
    type Item = T::Item;
    type IntoIter = T::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        match Arc::try_unwrap(self.inner) {
            Ok(value) => value.into_iter(),
            Err(arc) => (*arc).clone().into_iter(),
        }
    }
}

impl<'a, T> IntoIterator for &'a Shared<T>
where
    &'a T: IntoIterator,
{
    type Item = <&'a T as IntoIterator>::Item;
    type IntoIter = <&'a T as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        (&*self.inner).into_iter()
    }
}

impl<'a, T: Clone> IntoIterator for &'a mut Shared<T>
where
    &'a mut T: IntoIterator,
{
    type Item = <&'a mut T as IntoIterator>::Item;
    type IntoIter = <&'a mut T as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        std::ops::DerefMut::deref_mut(self).into_iter()
    }
}

impl<T, A> FromIterator<A> for Shared<T>
where
    T: FromIterator<A>,
{
    fn from_iter<I: IntoIterator<Item = A>>(iter: I) -> Self {
        Shared::new(T::from_iter(iter))
    }
}

#[derive(Debug, Clone)]
pub struct Db {
    pub config: Configuration,
    pub catalogs: Shared<BTreeMap<String, Vec<CatalogItem>>>,
    pub documents: Shared<BTreeMap<String, Vec<DocumentObject>>>,
    pub registers: Shared<BTreeMap<String, Vec<Movement>>>,
    /// Records of information registers (`РегистрыСведений`).
    pub information_registers: Shared<BTreeMap<String, Vec<InformationRecord>>>,
    /// Records of accounting registers (`РегистрыБухгалтерии`).
    pub accounting_registers: Shared<BTreeMap<String, Vec<AccountingEntry>>>,
    /// Items of charts of accounts (`ПланыСчетов`), keyed by chart name.
    pub chart_of_accounts: Shared<BTreeMap<String, Vec<ObjectItem>>>,
    /// Items of charts of characteristic types (`ПланыВидовХарактеристик`).
    pub chart_of_characteristic_types: Shared<BTreeMap<String, Vec<ObjectItem>>>,
    /// Items of charts of calculation types (`ПланыВидовРасчета`).
    pub chart_of_calculation_types: Shared<BTreeMap<String, Vec<ObjectItem>>>,
    /// Exchange plan nodes (`ПланыОбмена`).
    pub exchange_plans: Shared<BTreeMap<String, Vec<ObjectItem>>>,
    /// Filter criteria (`КритерииОтбора`); real infobases keep no data table
    /// for them, so the store is empty unless metadata maps one.
    pub filter_criteria: Shared<BTreeMap<String, Vec<ObjectItem>>>,
    /// Records of calculation registers (`РегистрыРасчета`).
    pub calculation_registers: Shared<BTreeMap<String, Vec<CalculationRecord>>>,
    /// Boundary records of sequences (`Последовательности`).
    pub sequences: Shared<BTreeMap<String, Vec<SequenceBoundary>>>,
    /// Values of constants (`Константы`). A non-periodic constant has a single
    /// value; the map is keyed by the constant name.
    pub constants: Shared<BTreeMap<String, Value>>,
    /// Values of enumerations (`Перечисления`) in `EnumOrder` order. Each
    /// value is stored as `Value::Ref` to the enumeration object.
    pub enumerations: Shared<BTreeMap<String, Vec<Value>>>,
    pub posting_rules: Shared<Vec<PostingRule>>,
    /// Journal of data events (writes, postings, deletions).
    pub event_log: Shared<EventLog>,
    /// Roles, users and effective-rights checks of the infobase.
    pub rights: RightsManager,
    /// User and timestamp stamped into new event log entries.
    session_user: String,
    session_date: String,
    /// Session parameter values available to RLS expressions
    /// (`&ИмяПараметра`). Lowercase name -> value. These are runtime session
    /// state and are not persisted into snapshots/project files.
    session_parameters: BTreeMap<String, Value>,
    /// RLS access-restriction templates (`#Имя(...)`) available for expanding
    /// template scripts during RLS evaluation. Populated automatically by
    /// [`Db::new`] from the configuration's decoded role templates; empty when
    /// the configuration carries none (unknown templates stay fail-closed).
    rls_templates: Vec<RlsTemplate>,
    /// Object module source (1C built-in language) per document type.
    /// Attached programmatically via [`Db::set_document_module`]; the real
    /// `CONFIG` module extraction is a later slice.
    pub(crate) document_modules: Shared<BTreeMap<String, String>>,
    /// Re-entrancy guard: greater than zero while an object module handler
    /// runs, so a `Записать()` inside a handler does not run modules again.
    module_depth: usize,
    pub(crate) next_catalog_code: BTreeMap<String, u64>,
    pub(crate) next_document_number: BTreeMap<String, u64>,
    /// Generic rows of modeled but not yet specially handled objects
    /// (document journals, business processes, tasks), keyed by object name.
    pub object_rows: Shared<BTreeMap<String, Vec<RowMap<Value>>>>,
    /// Managed form extensions loaded from `.fext` files; applied whenever a
    /// form model is built for a matching object/form.
    pub form_extensions: Shared<Vec<crate::forms::managed::FormExtension>>,
    /// Typed raw tables of the source `.dt` dump: every schema table with rows,
    /// including object kinds that are not modeled yet (accounting registers,
    /// charts of accounts, sequences, service/change-log tables, ...).
    ///
    /// Shared behind `Arc` so cloning `Db` (snapshots for transactions and
    /// document-module rollback) is cheap; mutation via [`Db::raw_tables_mut`]
    /// is copy-on-write.
    pub raw_tables: Arc<RawTableStore>,
}

// ---- Typed row compaction and footprint estimate -------------------------

fn compact_row_map<V>(map: &mut RowMap<V>) -> u64 {
    let before = map.capacity();
    map.shrink_to_fit();
    before.saturating_sub(map.capacity()) as u64 * std::mem::size_of::<(AttrKey, V)>() as u64
}

fn compact_value_map(map: &mut RowMap<Value>) -> u64 {
    let mut freed = compact_row_map(map);
    for value in map.values_mut() {
        freed += value.shrink_to_fit();
    }
    freed
}

fn compact_tabular(tabular: &mut RowMap<Vec<TabularRow>>) -> u64 {
    let mut freed = compact_row_map(tabular);
    for rows in tabular.values_mut() {
        freed += shrink_vec(rows);
        for row in rows.iter_mut() {
            freed += compact_value_map(row);
        }
    }
    freed
}

fn compact_option_string(text: &mut Option<String>) -> u64 {
    text.as_mut().map(shrink_string).unwrap_or(0)
}

fn compact_catalog_items(items: &mut Vec<CatalogItem>) -> u64 {
    let mut freed = shrink_vec(items);
    for item in items {
        freed += shrink_string(&mut item.code);
        freed += shrink_string(&mut item.description);
        freed += compact_value_map(&mut item.attrs);
        freed += compact_tabular(&mut item.tabular);
    }
    freed
}

fn compact_documents(documents: &mut Vec<DocumentObject>) -> u64 {
    let mut freed = shrink_vec(documents);
    for doc in documents {
        freed += shrink_string(&mut doc.number);
        freed += shrink_string(&mut doc.date);
        freed += compact_value_map(&mut doc.attrs);
        freed += compact_tabular(&mut doc.tabular);
    }
    freed
}

fn compact_object_items(items: &mut Vec<ObjectItem>) -> u64 {
    let mut freed = shrink_vec(items);
    for item in items {
        freed += shrink_string(&mut item.code);
        freed += shrink_string(&mut item.description);
        freed += compact_value_map(&mut item.attrs);
        freed += compact_tabular(&mut item.tabular);
    }
    freed
}

fn compact_movements(list: &mut Vec<Movement>) -> u64 {
    let mut freed = shrink_vec(list);
    for movement in list {
        freed += shrink_string(&mut movement.registrar.object);
        freed += shrink_string(&mut movement.registrar.key);
        freed += compact_value_map(&mut movement.dims);
        freed += compact_row_map(&mut movement.resources);
    }
    freed
}

fn compact_information_records(list: &mut Vec<InformationRecord>) -> u64 {
    let mut freed = shrink_vec(list);
    for record in list {
        freed += compact_option_string(&mut record.period);
        freed += compact_value_map(&mut record.dims);
        freed += compact_value_map(&mut record.resources);
    }
    freed
}

fn compact_accounting_entries(list: &mut Vec<AccountingEntry>) -> u64 {
    let mut freed = shrink_vec(list);
    for entry in list {
        if let Some(recorder) = entry.recorder.as_mut() {
            freed += shrink_string(&mut recorder.object);
            freed += shrink_string(&mut recorder.key);
        }
        freed += compact_option_string(&mut entry.period);
        freed += entry.debit_account.shrink_to_fit();
        freed += entry.credit_account.shrink_to_fit();
        for subconto in [
            &mut entry.debit_subconto,
            &mut entry.credit_subconto,
        ] {
            freed += shrink_vec(subconto);
            for value in subconto.iter_mut() {
                freed += value.shrink_to_fit();
            }
        }
        freed += compact_value_map(&mut entry.dims);
        freed += compact_value_map(&mut entry.resources);
    }
    freed
}

fn compact_calculation_records(list: &mut Vec<CalculationRecord>) -> u64 {
    let mut freed = shrink_vec(list);
    for record in list {
        if let Some(recorder) = record.recorder.as_mut() {
            freed += shrink_string(&mut recorder.object);
            freed += shrink_string(&mut recorder.key);
        }
        freed += compact_option_string(&mut record.period);
        freed += record.calc_kind.shrink_to_fit();
        for period in [
            &mut record.action_period,
            &mut record.action_period_from,
            &mut record.action_period_till,
            &mut record.base_period_from,
            &mut record.base_period_till,
        ] {
            freed += compact_option_string(period);
        }
        freed += compact_value_map(&mut record.dims);
        freed += compact_value_map(&mut record.resources);
    }
    freed
}

fn compact_sequences(list: &mut Vec<SequenceBoundary>) -> u64 {
    let mut freed = shrink_vec(list);
    for boundary in list {
        freed += compact_option_string(&mut boundary.period);
        if let Some(recorder) = boundary.recorder.as_mut() {
            freed += shrink_string(&mut recorder.object);
            freed += shrink_string(&mut recorder.key);
        }
        freed += compact_value_map(&mut boundary.dims);
        freed += compact_value_map(&mut boundary.resources);
    }
    freed
}

fn compact_posting_rules(rules: &mut Vec<PostingRule>) -> u64 {
    let mut freed = shrink_vec(rules);
    for rule in rules {
        freed += shrink_string(&mut rule.document);
        freed += shrink_string(&mut rule.tabular_section);
        freed += shrink_string(&mut rule.register);
        for pairs in [&mut rule.dim_map, &mut rule.resource_map] {
            freed += shrink_vec(pairs);
            for (name, doc_name) in pairs.iter_mut() {
                freed += shrink_string(name);
                freed += shrink_string(doc_name);
            }
        }
    }
    freed
}

/// Fixed-capacity slots in a std `BTreeMap` node (B = 6 -> 11 keys/values).
const BTREE_NODE_SLOTS: u64 = 11;

/// Approximate node count of a `BTreeMap` with `entries` items: a single
/// leaf for up to 11 entries, then leaves split and internal nodes appear.
fn btree_node_count(entries: usize) -> u64 {
    if entries == 0 {
        return 0;
    }
    let mut nodes = 0u64;
    let mut level = entries.div_ceil(BTREE_NODE_SLOTS as usize) as u64;
    loop {
        nodes += level;
        if level <= 1 {
            break;
        }
        level = level.div_ceil(BTREE_NODE_SLOTS);
    }
    nodes
}

/// Approximate heap bytes of a `BTreeMap` node tree (each node reserves
/// fixed slots for keys and values even when it stores only a few entries).
fn btree_map_bytes<K, V>(map: &BTreeMap<K, V>) -> u64 {
    let entry_bytes = (std::mem::size_of::<K>() + std::mem::size_of::<V>()) as u64;
    btree_node_count(map.len()) * (entry_bytes * BTREE_NODE_SLOTS + 24)
}

fn value_heap_bytes(value: &Value) -> u64 {
    match value {
        Value::String(s) | Value::Date(s) => s.capacity() as u64,
        Value::Ref(reference) => (reference.object.capacity() + reference.key.capacity()) as u64,
        Value::CatalogManager(name) | Value::DocumentManager(name) => name.capacity() as u64,
        Value::Array(items) => {
            let mut total = (items.capacity() * std::mem::size_of::<Value>()) as u64;
            for item in items {
                total += value_heap_bytes(item);
            }
            total
        }
        Value::Structure(map) => btree_value_map_bytes(map),
        Value::Map(pairs) => {
            let mut total =
                (pairs.capacity() * std::mem::size_of::<(Value, Value)>()) as u64;
            for (key, value) in pairs {
                total += value_heap_bytes(key) + value_heap_bytes(value);
            }
            total
        }
        Value::Undefined
        | Value::Null
        | Value::Bool(_)
        | Value::Number(_)
        | Value::Query(_)
        | Value::QueryResult(_)
        | Value::QuerySelection(_)
        | Value::CatalogsRoot
        | Value::DocumentsRoot
        | Value::CatalogObject(_)
        | Value::DocumentObject(_)
        | Value::TabularSection(_)
        | Value::TabularRow(_)
        | Value::ValueTable(_)
        | Value::ValueTableColumns(_)
        | Value::ValueTableRow(_) => 0,
    }
}

/// Heap bytes of a compact row map: the sorted entry buffer (keys are
/// interned process-wide as `AttrKey` and counted once by the interner, not
/// per row) plus nested value buffers.
fn row_map_bytes<V, F>(map: &RowMap<V>, mut value_bytes: F) -> u64
where
    F: FnMut(&V) -> u64,
{
    let mut total =
        (map.capacity() * std::mem::size_of::<(AttrKey, V)>()) as u64;
    for value in map.values() {
        total += value_bytes(value);
    }
    total
}

fn value_map_bytes(map: &RowMap<Value>) -> u64 {
    row_map_bytes(map, value_heap_bytes)
}

fn btree_value_map_bytes(map: &BTreeMap<String, Value>) -> u64 {
    let mut total = btree_map_bytes(map);
    for (key, value) in map {
        total += key.capacity() as u64 + value_heap_bytes(value);
    }
    total
}

fn f64_map_bytes(map: &RowMap<f64>) -> u64 {
    row_map_bytes(map, |_| 0)
}

fn tabular_bytes(tabular: &RowMap<Vec<TabularRow>>) -> u64 {
    let mut total =
        (tabular.capacity() * std::mem::size_of::<(AttrKey, Vec<TabularRow>)>()) as u64;
    for rows in tabular.values() {
        total += (rows.capacity() * std::mem::size_of::<TabularRow>()) as u64;
        for row in rows {
            total += value_map_bytes(row);
        }
    }
    total
}

fn string_map_collection_bytes<T, F>(
    map: &BTreeMap<String, Vec<T>>,
    mut item_bytes: F,
) -> u64
where
    F: FnMut(&T) -> u64,
{
    let mut total = btree_map_bytes(map);
    for (name, items) in map {
        total += name.capacity() as u64;
        total += (items.capacity() * std::mem::size_of::<T>()) as u64;
        for item in items {
            total += item_bytes(item);
        }
    }
    total
}

/// Row fields of a typed catalog item for RLS evaluation (lowercase names,
/// matching both 1C field names and model aliases).
fn catalog_item_fields(catalog: &str, item: &CatalogItem) -> BTreeMap<String, Value> {
    let mut fields = BTreeMap::new();
    fields.insert("код".to_string(), Value::String(item.code.clone()));
    fields.insert("code".to_string(), Value::String(item.code.clone()));
    fields.insert(
        "наименование".to_string(),
        Value::String(item.description.clone()),
    );
    fields.insert(
        "description".to_string(),
        Value::String(item.description.clone()),
    );
    fields.insert("пометкаудаления".to_string(), Value::Bool(item.marked));
    fields.insert("marked".to_string(), Value::Bool(item.marked));
    fields.insert(
        "ссылка".to_string(),
        Value::Ref(Ref::new(catalog, &item.code)),
    );
    for (key, value) in &item.attrs {
        fields.insert(key.to_lowercase(), value.clone());
    }
    fields
}

/// Row fields of a typed document for RLS evaluation.
fn document_fields(doc_type: &str, doc: &DocumentObject) -> BTreeMap<String, Value> {
    let mut fields = BTreeMap::new();
    fields.insert("номер".to_string(), Value::String(doc.number.clone()));
    fields.insert("number".to_string(), Value::String(doc.number.clone()));
    fields.insert("дата".to_string(), Value::Date(doc.date.clone()));
    fields.insert("date".to_string(), Value::Date(doc.date.clone()));
    fields.insert("проведен".to_string(), Value::Bool(doc.posted));
    fields.insert("posted".to_string(), Value::Bool(doc.posted));
    fields.insert("пометкаудаления".to_string(), Value::Bool(doc.marked));
    fields.insert("marked".to_string(), Value::Bool(doc.marked));
    fields.insert(
        "ссылка".to_string(),
        Value::Ref(Ref::new(doc_type, &doc.number)),
    );
    for (key, value) in &doc.attrs {
        fields.insert(key.to_lowercase(), value.clone());
    }
    fields
}

impl Db {
    pub fn new(config: Configuration) -> Db {
        let rights = RightsManager::from_configuration(&config);
        let rls_templates = crate::meta::rights::rls_templates_from_configuration(&config);
        let mut db = Db {
            config,
            catalogs: Shared::default(),
            documents: Shared::default(),
            registers: Shared::default(),
            information_registers: Shared::default(),
            accounting_registers: Shared::default(),
            chart_of_accounts: Shared::default(),
            chart_of_characteristic_types: Shared::default(),
            chart_of_calculation_types: Shared::default(),
            exchange_plans: Shared::default(),
            filter_criteria: Shared::default(),
            calculation_registers: Shared::default(),
            sequences: Shared::default(),
            constants: Shared::default(),
            enumerations: Shared::default(),
            posting_rules: Shared::default(),
            event_log: Shared::new(EventLog::new(1000)),
            rights,
            session_user: String::new(),
            session_date: String::new(),
            session_parameters: BTreeMap::new(),
            rls_templates,
            document_modules: Shared::default(),
            module_depth: 0,
            next_catalog_code: BTreeMap::new(),
            next_document_number: BTreeMap::new(),
            object_rows: Shared::default(),
            form_extensions: Shared::default(),
            raw_tables: Arc::new(RawTableStore::default()),
        };
        for o in &db.config.objects {
            match o.kind {
                ObjectKind::Catalog => {
                    db.catalogs.insert(o.name.clone(), Vec::new());
                    db.next_catalog_code.insert(o.name.clone(), 1);
                }
                ObjectKind::Document => {
                    db.documents.insert(o.name.clone(), Vec::new());
                    db.next_document_number.insert(o.name.clone(), 1);
                }
                ObjectKind::AccumulationRegister => {
                    db.registers.insert(o.name.clone(), Vec::new());
                }
                ObjectKind::InformationRegister => {
                    db.information_registers.insert(o.name.clone(), Vec::new());
                }
                ObjectKind::AccountingRegister => {
                    db.accounting_registers
                        .insert(o.name.clone(), Vec::new());
                }
                ObjectKind::ChartOfAccounts => {
                    db.chart_of_accounts.insert(o.name.clone(), Vec::new());
                }
                ObjectKind::ChartOfCharacteristicTypes => {
                    db.chart_of_characteristic_types
                        .insert(o.name.clone(), Vec::new());
                }
                ObjectKind::ChartOfCalculationTypes => {
                    db.chart_of_calculation_types
                        .insert(o.name.clone(), Vec::new());
                }
                ObjectKind::ExchangePlan => {
                    db.exchange_plans.insert(o.name.clone(), Vec::new());
                }
                ObjectKind::FilterCriterion => {
                    db.filter_criteria.insert(o.name.clone(), Vec::new());
                }
                ObjectKind::CalculationRegister => {
                    db.calculation_registers.insert(o.name.clone(), Vec::new());
                }
                ObjectKind::Sequence => {
                    db.sequences.insert(o.name.clone(), Vec::new());
                }
                ObjectKind::Constant => {
                    db.constants
                        .entry(o.name.clone())
                        .or_insert(Value::Undefined);
                }
                ObjectKind::Enumeration => {
                    db.enumerations.insert(o.name.clone(), Vec::new());
                }
                _ => {}
            }
        }
        db.sync_document_modules_from_config();
        db
    }

    /// Builds a database from a loaded configuration, auto-wiring the rights
    /// model (roles, object rights, decoded row-level restrictions and role
    /// RLS template definitions) via [`RightsManager::from_configuration`] and
    /// [`crate::meta::rights::rls_templates_from_configuration`]. Equivalent
    /// to [`Db::new`].
    pub fn from_configuration(config: Configuration) -> Db {
        Db::new(config)
    }

    /// Like [`Db::from_configuration`], additionally registering/replacing
    /// RLS access-restriction templates supplied by the caller (after the
    /// templates auto-wired from the configuration).
    pub fn from_configuration_with_templates(
        config: Configuration,
        templates: impl IntoIterator<Item = RlsTemplate>,
    ) -> Db {
        let mut db = Db::new(config);
        db.set_rls_templates(templates);
        db
    }

    /// Replaces the RLS templates (used by snapshot restore and base loading).
    pub(crate) fn replace_rls_templates(&mut self, templates: Vec<RlsTemplate>) {
        self.rls_templates = templates;
    }

    /// Replaces the session parameter map (used by snapshot restore).
    pub(crate) fn replace_session_parameters(&mut self, params: BTreeMap<String, Value>) {
        self.session_parameters = params;
    }

    /// Installs RLS templates decoded from raw CONFIG entries of a loaded
    /// base, keeping any templates already registered when the base exposes
    /// none (for synthetically constructed databases).
    pub fn apply_rls_templates_from_entries(
        &mut self,
        entries: &[crate::storage::dt::DtEntry],
        role_guids: &[String],
    ) {
        let templates = crate::meta::rights::rls_templates_from_config_entries(entries, role_guids);
        if !templates.is_empty() {
            self.set_rls_templates(templates);
        }
    }

    /// Attach the object modules declared by `self.config` to the runtime:
    /// every document with a non-empty module gets it registered for
    /// [`Db::save_document`]/[`Db::post_document`], modules of documents that
    /// were removed or whose module was cleared are dropped.
    ///
    /// Applying a configuration calls this after the new metadata is
    /// installed, so modules authored in the designer model and stored in
    /// `CONFIG` execute without a separate `set_document_module` call.
    pub fn sync_document_modules_from_config(&mut self) {
        let modules: BTreeMap<String, String> = self
            .config
            .objects
            .iter()
            .filter(|o| o.kind == ObjectKind::Document && !o.module.trim().is_empty())
            .map(|o| (o.name.clone(), o.module.clone()))
            .collect();
        self.document_modules = modules.into();
    }

    /// Set the user and timestamp stamped into event log entries.
    pub fn set_session_context(&mut self, user: impl Into<String>, date: impl Into<String>) {
        self.session_user = user.into();
        self.session_date = date.into();
    }

    pub fn session_user(&self) -> &str {
        &self.session_user
    }

    pub fn session_date(&self) -> &str {
        &self.session_date
    }

    /// Sets a session parameter available to RLS expressions as
    /// `&ИмяПараметра` (case-insensitive name; a leading `&` is allowed).
    ///
    /// Session parameters are runtime session state; they are not written to
    /// data snapshots or project files.
    pub fn set_session_parameter(&mut self, name: &str, value: Value) {
        let key = name
            .trim()
            .trim_start_matches('&')
            .to_lowercase();
        if !key.is_empty() {
            self.session_parameters.insert(key, value);
        }
    }

    /// Current value of a session parameter (case-insensitive lookup).
    pub fn session_parameter(&self, name: &str) -> Option<Value> {
        let key = name
            .trim()
            .trim_start_matches('&')
            .to_lowercase();
        self.session_parameters.get(&key).cloned()
    }

    /// All session parameter values (lowercase names).
    pub fn session_parameters(&self) -> &BTreeMap<String, Value> {
        &self.session_parameters
    }

    /// Removes a session parameter; returns the previous value when present.
    pub fn remove_session_parameter(&mut self, name: &str) -> Option<Value> {
        let key = name
            .trim()
            .trim_start_matches('&')
            .to_lowercase();
        self.session_parameters.remove(&key)
    }

    /// Clears every session parameter.
    pub fn clear_session_parameters(&mut self) {
        self.session_parameters.clear();
    }

    /// Registers an RLS access-restriction template (`#Имя(...)`) so template
    /// scripts decoded from CONFIG can be expanded during RLS evaluation.
    pub fn set_rls_template(&mut self, template: RlsTemplate) {
        if let Some(existing) = self
            .rls_templates
            .iter_mut()
            .find(|t| t.name.to_lowercase() == template.name.to_lowercase())
        {
            *existing = template;
        } else {
            self.rls_templates.push(template);
        }
    }

    /// Registers several RLS templates, replacing same-named ones.
    pub fn set_rls_templates(&mut self, templates: impl IntoIterator<Item = RlsTemplate>) {
        for template in templates {
            self.set_rls_template(template);
        }
    }

    /// Registered RLS templates.
    pub fn rls_templates(&self) -> &[RlsTemplate] {
        &self.rls_templates
    }

    /// Removes all registered RLS templates.
    pub fn clear_rls_templates(&mut self) {
        self.rls_templates.clear();
    }

    // ---- Rights and authentication ----------------------------------------

    /// Roles and users of the infobase.
    pub fn rights(&self) -> &RightsManager {
        &self.rights
    }

    pub fn rights_mut(&mut self) -> &mut RightsManager {
        &mut self.rights
    }

    /// Current session user, or `None` when nobody is logged in.
    pub fn current_user(&self) -> Option<&str> {
        if self.session_user.is_empty() {
            None
        } else {
            Some(self.session_user.as_str())
        }
    }

    /// Log in as `user`. When the rights model has no registered users
    /// (demo/real configurations without modeled users) any non-empty name is
    /// accepted for backward compatibility. Otherwise the user must exist and
    /// not be disabled; the canonical user name becomes the session user.
    ///
    /// Users that have a password configured cannot log in through this
    /// passwordless entry point: use [`Db::authenticate_with_password`].
    pub fn authenticate(&mut self, user: &str) -> Result<String, DbError> {
        self.authenticate_internal(user, None)
    }

    /// Log in as `user` with a password. When the rights model has no
    /// registered users the name is accepted as in [`Db::authenticate`].
    /// Users with a stored password require a matching password; users
    /// without a password log in as before (the password is ignored).
    /// Unknown/disabled users and wrong passwords fail with
    /// [`DbError::AuthenticationFailed`] and leave the session user unchanged.
    pub fn authenticate_with_password(
        &mut self,
        user: &str,
        password: &str,
    ) -> Result<String, DbError> {
        self.authenticate_internal(user, Some(password))
    }

    fn authenticate_internal(
        &mut self,
        user: &str,
        password: Option<&str>,
    ) -> Result<String, DbError> {
        let name = user.trim();
        if name.is_empty() {
            return Err(DbError::AuthenticationFailed(
                "empty user name".to_string(),
            ));
        }
        if !self.rights.has_users() {
            self.session_user = name.to_string();
            self.sync_user_session_parameters();
            return Ok(self.session_user.clone());
        }
        let Some(candidate) = self.rights.user(name).cloned() else {
            return Err(DbError::AuthenticationFailed(name.to_string()));
        };
        if candidate.disabled {
            return Err(DbError::AuthenticationFailed(name.to_string()));
        }
        if candidate.has_password() {
            let Some(password) = password else {
                return Err(DbError::AuthenticationFailed(format!(
                    "user '{}' requires a password",
                    candidate.name
                )));
            };
            if !candidate.check_password(password) {
                return Err(DbError::AuthenticationFailed(format!(
                    "invalid password for user '{}'",
                    candidate.name
                )));
            }
        }
        let canonical = candidate.name.clone();
        self.session_user = canonical.clone();
        self.sync_user_session_parameters();
        Ok(canonical)
    }

    /// Standard 1C session parameters derived from the logged-in user, used by
    /// real role RLS expressions such as `ГДЕ Пользователь = &ТекущийПользователь`.
    fn sync_user_session_parameters(&mut self) {
        let user = self.session_user.clone();
        if user.is_empty() {
            return;
        }
        self.session_parameters
            .insert("текущийпользователь".to_string(), Value::String(user.clone()));
        self.session_parameters
            .insert("авторизованныйпользователь".to_string(), Value::String(user));
    }

    pub fn logout(&mut self) {
        self.session_user.clear();
        self.session_parameters.remove("текущийпользователь");
        self.session_parameters.remove("авторизованныйпользователь");
    }

    /// `true` when the session user may perform `right` on `object`.
    ///
    /// Without registered users all operations are allowed (backward
    /// compatibility with demo/test/real bases).
    pub fn has_right(&self, object: &str, right: Right) -> bool {
        if !self.rights.has_users() {
            return true;
        }
        match self.current_user() {
            Some(user) => self.rights.has_right(user, object, right),
            None => false,
        }
    }

    /// Fails with [`DbError::PermissionDenied`] when the session user has no
    /// `right` on `object`. Without registered users this always succeeds.
    pub fn check_right(&self, object: &str, right: Right) -> Result<(), DbError> {
        if !self.rights.has_users() {
            return Ok(());
        }
        if self.has_right(object, right) {
            return Ok(());
        }
        Err(DbError::PermissionDenied {
            user: self
                .current_user()
                .unwrap_or("<anonymous>")
                .to_string(),
            object: object.to_string(),
            right: right.as_str().to_string(),
        })
    }

    // ---- Row-level security (RLS) -----------------------------------------

    /// Row-level restriction expressions of the current session user on
    /// `object`, united across the user's roles. Empty when there are no
    /// registered users, nobody is logged in, the user is an administrator or
    /// no role defines a restriction for the object.
    pub fn row_restrictions(&self, object: &str) -> Vec<String> {
        if !self.rights.has_users() {
            return Vec::new();
        }
        match self.current_user() {
            Some(user) => self.rights.row_restrictions_for(user, object),
            None => Vec::new(),
        }
    }

    /// `true` when the session must not see any rows: users are configured
    /// but nobody is logged in, or the logged-in user is unknown/disabled.
    pub fn row_access_denied(&self) -> bool {
        if !self.rights.has_users() {
            return false;
        }
        match self.current_user() {
            None => true,
            Some(user) => match self.rights.user(user) {
                Some(record) if !record.disabled => false,
                _ => true,
            },
        }
    }

    /// `true` when the current session user is an administrator (sees all
    /// rows regardless of RLS).
    pub fn is_admin_session(&self) -> bool {
        self.current_user()
            .map(|user| self.rights.user_is_admin(user))
            .unwrap_or(false)
    }

    /// Evaluates RLS for one row of `object` for the current session user.
    ///
    /// Fail-closed: without registered users everything is allowed (demo
    /// compatibility); with users configured anonymous/unknown/disabled
    /// sessions are denied; a restricted object is visible only when at least
    /// one expression from the user's roles evaluates to `true`; an unknown
    /// field or evaluation error never allows the row.
    pub fn row_allowed(&self, object: &str, fields: &BTreeMap<String, Value>) -> bool {
        if !self.rights.has_users() {
            return true;
        }
        if self.row_access_denied() {
            return false;
        }
        if self.is_admin_session() {
            return true;
        }
        let expressions = self.row_restrictions(object);
        if expressions.is_empty() {
            return true;
        }
        let context = crate::meta::rights::RlsExpansionContext::with_table_name(object);
        expressions.iter().any(|expression| {
            crate::meta::rights::row_matches_restriction_with_context_names(
                expression,
                fields,
                &self.session_parameters,
                &self.rls_templates,
                &context,
            )
        })
    }

    /// Evaluates RLS for one row of `object` where the field map is not
    /// pre-normalized to lowercase keys.
    pub fn row_allowed_values(&self, object: &str, fields: &BTreeMap<String, Value>) -> bool {
        let mut normalized = BTreeMap::new();
        for (key, value) in fields {
            normalized.insert(key.to_lowercase(), value.clone());
        }
        self.row_allowed(object, &normalized)
    }

    /// Catalog items visible to the current session user (RLS-filtered).
    /// Without restrictions/administrator returns every item.
    pub fn visible_catalog_items(&self, catalog: &str) -> Vec<&CatalogItem> {
        self.catalog_items(catalog)
            .iter()
            .filter(|item| {
                if !self.rights.has_users() || self.is_admin_session() {
                    return true;
                }
                let fields = catalog_item_fields(catalog, item);
                self.row_allowed(catalog, &fields)
            })
            .collect()
    }

    /// Documents visible to the current session user (RLS-filtered).
    pub fn visible_documents(&self, doc_type: &str) -> Vec<&DocumentObject> {
        self.documents(doc_type)
            .iter()
            .filter(|doc| {
                if !self.rights.has_users() || self.is_admin_session() {
                    return true;
                }
                let fields = document_fields(doc_type, doc);
                self.row_allowed(doc_type, &fields)
            })
            .collect()
    }

    fn log(
        &mut self,
        level: EventLevel,
        event: &str,
        metadata: &str,
        data: &str,
        comment: &str,
    ) {
        let user = self.session_user.clone();
        let date = self.session_date.clone();
        self.event_log
            .write(date, level, event, user, metadata, data, comment, 0);
    }

    /// Set the next auto-generated catalog code counter (used by the
    /// persistence loader to continue numbering after loaded items).
    pub(crate) fn set_next_catalog_code(&mut self, catalog: &str, next: u64) {
        self.next_catalog_code.insert(catalog.to_string(), next);
    }

    /// Set the next auto-generated document number counter (used by the
    /// persistence loader to continue numbering after loaded documents).
    pub(crate) fn set_next_document_number(&mut self, doc_type: &str, next: u64) {
        self.next_document_number.insert(doc_type.to_string(), next);
    }

    // ---- Document object modules -----------------------------------------

    /// Attach an object module (1C built-in language source) to a document
    /// type. The module is executed on [`Db::save_document`] and
    /// [`Db::post_document`] (see there for the supported handlers).
    ///
    /// The real demo infobase has no modules in `CONFIG`, so this slice stores
    /// modules programmatically; extracting them from `CONFIG` is a later
    /// slice. An empty/whitespace-only source is treated as "no module".
    pub fn set_document_module(&mut self, doc_type: &str, source: &str) {
        self.document_modules
            .insert(doc_type.to_string(), source.to_string());
    }

    /// Object module source attached to a document type, if any.
    pub fn document_module(&self, doc_type: &str) -> Option<&str> {
        self.document_modules.get(doc_type).map(|s| s.as_str())
    }

    /// Finds a common module (общий модуль) by name, case-insensitively.
    pub fn common_module(&self, name: &str) -> Option<&crate::meta::CommonModule> {
        self.config.common_module(name)
    }

    /// BSL source of a common module, if the module exists and its resource
    /// was decoded.
    pub fn common_module_source(&self, name: &str) -> Option<&str> {
        self.config
            .common_module(name)
            .map(|m| m.module.as_str())
    }

    /// BSL source of an object's manager module (empty when absent).
    pub fn manager_module(&self, object: &str) -> &str {
        self.config.manager_module(object)
    }

    /// BSL source of a register's record set module (empty when absent).
    pub fn record_set_module(&self, object: &str) -> &str {
        self.config.record_set_module(object)
    }

    /// Remove a previously attached document object module.
    pub fn clear_document_module(&mut self, doc_type: &str) {
        self.document_modules.remove(doc_type);
    }

    // ---- Managed form extensions -----------------------------------------

    /// Registers a parsed form extension (applied when matching forms are built).
    /// Duplicate registrations are ignored.
    pub fn add_form_extension(&mut self, extension: crate::forms::managed::FormExtension) -> bool {
        if self.form_extensions.contains(&extension) {
            return false;
        }
        self.form_extensions.push(extension);
        true
    }

    /// Loads form extensions from a `.fext` file or every `*.fext` file in a
    /// directory (sorted by path). Returns how many extensions were loaded.
    pub fn load_form_extensions(&mut self, path: &std::path::Path) -> Result<usize, String> {
        let mut files = Vec::new();
        if path.is_dir() {
            let entries = std::fs::read_dir(path)
                .map_err(|e| format!("read extension dir {}: {}", path.display(), e))?;
            for entry in entries {
                let entry = entry.map_err(|e| e.to_string())?;
                let file = entry.path();
                if file.is_file()
                    && file
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("fext"))
                        .unwrap_or(false)
                {
                    files.push(file);
                }
            }
            files.sort();
        } else {
            files.push(path.to_path_buf());
        }
        let mut loaded = 0;
        for file in files {
            let extension = crate::forms::managed::FormExtension::load_from_file(&file)
                .map_err(|e| format!("load {}: {}", file.display(), e))?;
            if self.add_form_extension(extension) {
                loaded += 1;
            }
        }
        Ok(loaded)
    }

    /// Applies all loaded form extensions whose target matches `model`, in
    /// registration order. Failed extensions leave the model unchanged.
    pub fn apply_form_extensions(
        &self,
        model: &mut crate::forms::FormModel,
    ) -> Vec<Result<crate::forms::managed::ExtensionReport, crate::forms::managed::FormExtensionError>>
    {
        let mut out = Vec::new();
        for extension in &self.form_extensions {
            if extension.targets(model) {
                out.push(extension.apply(model));
            }
        }
        out
    }

    /// True when a non-empty module is attached and no handler is already
    /// running (re-entrant writes from a handler do not re-run the module).
    fn module_attached(&self, doc_type: &str) -> bool {
        self.module_depth == 0
            && self
                .document_modules
                .get(doc_type)
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false)
    }

    /// Run one object module event, if a module is attached. Db changes made
    /// by the module are committed by the language layer on success.
    fn run_module_event(
        &mut self,
        doc_type: &str,
        doc: &DocumentObject,
        event: crate::lang::DocumentEvent,
    ) -> Result<Option<crate::lang::DocumentEventOutcome>, DbError> {
        if !self.module_attached(doc_type) {
            return Ok(None);
        }
        let source = self
            .document_modules
            .get(doc_type)
            .cloned()
            .unwrap_or_default();
        self.module_depth += 1;
        let result = crate::lang::run_document_event(self, doc_type, doc, &source, event);
        self.module_depth -= 1;
        match result {
            Ok(outcome) => Ok(Some(outcome)),
            Err(e) => Err(DbError::Module(format!("{}: {}", event.handler_name(), e))),
        }
    }

    /// Restore a pre-write snapshot (the write/posting acts as one
    /// transaction: a cancelled or failed handler leaves the Db unchanged).
    fn restore_snapshot(&mut self, snapshot: &Option<Db>) {
        if let Some(snap) = snapshot {
            *self = snap.clone();
        }
    }

    fn check_kind(&self, name: &str, kind: ObjectKind) -> Result<(), DbError> {
        if self.config.object_of_kind(name, kind.clone()).is_some() {
            return Ok(());
        }
        if self
            .config
            .objects
            .iter()
            .any(|o| o.name.eq_ignore_ascii_case(name))
        {
            return Err(match kind {
                ObjectKind::Catalog => DbError::NotACatalog(name.into()),
                ObjectKind::Document => DbError::NotADocument(name.into()),
                _ => DbError::NotARegister(name.into()),
            });
        }
        Err(DbError::ObjectNotFound(name.into()))
    }

    // ---- Catalogs ---------------------------------------------------------

    /// Add a catalog item. An empty `code` auto-generates the next 9-digit code.
    pub fn create_catalog_item(
        &mut self,
        catalog: &str,
        code: &str,
        description: &str,
    ) -> Result<Ref, DbError> {
        self.check_kind(catalog, ObjectKind::Catalog)?;
        self.check_right(catalog, Right::Insert)?;
        let code = if code.is_empty() {
            let n = *self.next_catalog_code.get(catalog).unwrap_or(&1);
            self.next_catalog_code.insert(catalog.to_string(), n + 1);
            format!("{:09}", n)
        } else {
            code.to_string()
        };
        let items = self.catalogs.get_mut(catalog).unwrap();
        if items.iter().any(|i| i.code == code) {
            return Err(DbError::DuplicateKey(code));
        }
        items.push(CatalogItem {
            code: code.clone(),
            description: description.to_string(),
            attrs: RowMap::new(),
            marked: false,
            tabular: RowMap::new(),
        });
        let reference = Ref::new(catalog, &code);
        self.log(
            EventLevel::Information,
            "Данные.Добавление",
            catalog,
            &code,
            description,
        );
        Ok(reference)
    }

    /// Append a fully built catalog item from a loader. Unlike
    /// [`Db::create_catalog_item`] it performs no linear duplicate scan (the
    /// loader deduplicates in its own set), so loading a real catalog with
    /// tens of thousands of rows is O(n) instead of O(n^2); it still checks
    /// the catalog kind/rights and logs the same event.
    pub(crate) fn push_loaded_catalog_item(
        &mut self,
        catalog: &str,
        item: CatalogItem,
    ) -> Result<Ref, DbError> {
        self.check_kind(catalog, ObjectKind::Catalog)?;
        self.check_right(catalog, Right::Insert)?;
        let Some(items) = self.catalogs.get_mut(catalog) else {
            return Err(DbError::NotACatalog(catalog.to_string()));
        };
        let code = item.code.clone();
        let description = item.description.clone();
        items.push(item);
        let reference = Ref::new(catalog, &code);
        self.log(
            EventLevel::Information,
            "Данные.Добавление",
            catalog,
            &code,
            &description,
        );
        Ok(reference)
    }

    /// Materializes predefined catalog items declared by configuration
    /// metadata. A fresh infobase created from a configuration already
    /// contains its predefined items, so configuration-only sessions must
    /// expose them to queries, `НайтиПоКоду` and object access.
    pub fn seed_predefined_catalog_items(&mut self) {
        let mut additions: Vec<(String, Vec<CatalogItem>)> = Vec::new();
        for obj in &self.config.objects {
            if obj.kind != ObjectKind::Catalog {
                continue;
            }
            let Some(extras) = self.config.object_extras_for(&obj.name) else {
                continue;
            };
            if extras.predefined_catalog_items.is_empty() {
                continue;
            }
            let existing = self
                .catalogs
                .get(&obj.name)
                .map(|v| v.as_slice())
                .unwrap_or(&[]);
            let mut items: Vec<CatalogItem> = Vec::new();
            for (name, raw_code) in &extras.predefined_catalog_items {
                let trimmed = raw_code.trim();
                let code = if trimmed.is_empty() {
                    name.as_str()
                } else {
                    trimmed
                };
                let already_present = existing.iter().chain(items.iter()).any(|item| {
                    item.code.eq_ignore_ascii_case(code)
                        || item.attrs.iter().any(|(key, value)| {
                            key.eq_ignore_ascii_case("ИмяПредопределенныхДанных")
                                && matches!(value, Value::String(s) if s.eq_ignore_ascii_case(name))
                        })
                });
                if already_present {
                    continue;
                }
                let mut attrs = RowMap::new();
                attrs.insert(
                    "ИмяПредопределенныхДанных".to_string(),
                    Value::String(name.clone()),
                );
                attrs.insert("Предопределенный".to_string(), Value::Bool(true));
                items.push(CatalogItem {
                    code: code.to_string(),
                    description: name.clone(),
                    attrs,
                    marked: false,
                    tabular: RowMap::new(),
                });
            }
            if !items.is_empty() {
                additions.push((obj.name.clone(), items));
            }
        }
        for (name, items) in additions {
            self.catalogs.entry(name).or_default().extend(items);
        }
    }

    pub fn catalog_items(&self, catalog: &str) -> &[CatalogItem] {
        self.catalogs.get(catalog).map(|v| v.as_slice()).unwrap_or(&[])
    }

    pub fn catalog_item(&self, catalog: &str, code: &str) -> Option<&CatalogItem> {
        self.catalogs.get(catalog)?.iter().find(|i| i.code == code)
    }

    pub fn catalog_item_mut(&mut self, catalog: &str, code: &str) -> Option<&mut CatalogItem> {
        self.catalogs.get_mut(catalog)?.iter_mut().find(|i| i.code == code)
    }

    /// Delete a catalog item by code (marks nothing; removes the row).
    pub fn delete_catalog_item(&mut self, catalog: &str, code: &str) -> Result<(), DbError> {
        self.check_kind(catalog, ObjectKind::Catalog)?;
        self.check_right(catalog, Right::Delete)?;
        let items = self.catalogs.get_mut(catalog).unwrap();
        let before = items.len();
        items.retain(|i| i.code != code);
        if items.len() == before {
            return Err(DbError::ObjectNotFound(format!("{}.{}", catalog, code)));
        }
        self.log(
            EventLevel::Information,
            "Данные.Удаление",
            catalog,
            code,
            "",
        );
        Ok(())
    }

    // ---- Documents --------------------------------------------------------

    /// Create a blank document with an auto number reserved at save time.
    pub fn new_document(&self, doc_type: &str) -> Result<DocumentObject, DbError> {
        self.check_kind(doc_type, ObjectKind::Document)?;
        Ok(DocumentObject {
            number: String::new(),
            date: crate::app::now_date(),
            ..Default::default()
        })
    }

    /// Write (insert or update) a document. Empty number gets the next
    /// 8-digit number. Returns the assigned number.
    ///
    /// When an object module is attached ([`Db::set_document_module`]) the
    /// handlers run around persistence:
    /// * `ПередЗаписью(Отказ)` / `BeforeWrite(Cancel)` before the write; if it
    ///   sets `Отказ = Истина` the write is cancelled and
    ///   [`DbError::WriteCancelled`] is returned;
    /// * `ПриЗаписи()` / `OnWrite()` after the object is persisted. In 1C 8.3
    ///   it has no `Отказ` parameter and cannot cancel the write; changes it
    ///   makes to `ЭтотОбъект` are not written back (the object is already
    ///   stored, modeled after 1C).
    ///
    /// A cancelled or failed handler leaves the database unchanged (the write
    /// is transactional), including the auto-number counter.
    pub fn save_document(
        &mut self,
        doc_type: &str,
        mut doc: DocumentObject,
    ) -> Result<String, DbError> {
        self.check_kind(doc_type, ObjectKind::Document)?;
        let exists = !doc.number.is_empty()
            && self
                .documents
                .get(doc_type)
                .map(|docs| docs.iter().any(|d| d.number == doc.number))
                .unwrap_or(false);
        self.check_right(
            doc_type,
            if exists {
                Right::Update
            } else {
                Right::Insert
            },
        )?;
        let has_module = self.module_attached(doc_type);
        let snapshot = if has_module {
            Some(self.clone())
        } else {
            None
        };
        // Key of an existing record; a module may renumber the document.
        let previous_number = doc.number.clone();
        if let Some(o) = self.config.object(doc_type) {
            let len = o.number_length.max(1) as usize;
            if doc.number.is_empty() {
                let n = *self.next_document_number.get(doc_type).unwrap_or(&1);
                self.next_document_number.insert(doc_type.to_string(), n + 1);
                doc.number = format!("{:0width$}", n, width = len);
            }
        }
        match self.run_module_event(doc_type, &doc, crate::lang::DocumentEvent::BeforeWrite) {
            Ok(Some(outcome)) => {
                if outcome.cancel {
                    let label = format!("{}.{}", doc_type, doc.number);
                    self.restore_snapshot(&snapshot);
                    return Err(DbError::WriteCancelled(label));
                }
                doc = outcome.document;
            }
            Ok(None) => {}
            Err(e) => {
                self.restore_snapshot(&snapshot);
                return Err(e);
            }
        }
        doc.written = true;
        let number = doc.number.clone();
        if has_module {
            // The stored copy is taken before `ПриЗаписи` so module-side
            // changes after the write are not persisted; the handler still
            // receives the written document.
            self.store_document_row(doc_type, &previous_number, &number, doc.clone());
            if let Err(e) =
                self.run_module_event(doc_type, &doc, crate::lang::DocumentEvent::OnWrite)
            {
                self.restore_snapshot(&snapshot);
                return Err(e);
            }
        } else {
            // No object module can observe the document afterwards: move it
            // into the table instead of deep-cloning attrs/tabular sections.
            self.store_document_row(doc_type, &previous_number, &number, doc);
        }
        self.log(
            EventLevel::Information,
            "Данные.Запись",
            doc_type,
            &number,
            "",
        );
        Ok(number)
    }

    /// Insert or replace a stored document row, dropping an older row when a
    /// module renumbered the document during `ПередЗаписью`.
    fn store_document_row(
        &mut self,
        doc_type: &str,
        previous_number: &str,
        number: &str,
        doc: DocumentObject,
    ) {
        let docs = self.documents.get_mut(doc_type).unwrap();
        // ПередЗаписью may renumber an existing document: drop the old row so
        // the object is not duplicated under both numbers.
        if !previous_number.is_empty() && previous_number != number {
            docs.retain(|d| d.number != previous_number);
        }
        match docs.iter_mut().find(|d| d.number == number) {
            Some(existing) => *existing = doc,
            None => docs.push(doc),
        }
    }

    /// Store a document restored from a dump without running object modules.
    ///
    /// A dump already contains the stored state of the document; executing
    /// `ПередЗаписью`/`ПриЗаписи`/`ОбработкаПроведения` handlers for every
    /// loaded row is neither what 1C does when restoring data nor practical on
    /// real configurations (BP has hundreds of objects with modules, and a
    /// single handler run takes seconds in the interpreter). Loader keys are
    /// unique, so no duplicate scan is needed either.
    pub(crate) fn push_loaded_document(
        &mut self,
        doc_type: &str,
        doc: DocumentObject,
    ) -> Result<(), DbError> {
        self.check_kind(doc_type, ObjectKind::Document)?;
        self.check_right(doc_type, Right::Insert)?;
        let Some(docs) = self.documents.get_mut(doc_type) else {
            return Err(DbError::ObjectNotFound(doc_type.to_string()));
        };
        let number = doc.number.clone();
        docs.push(doc);
        self.log(
            EventLevel::Information,
            "Данные.Запись",
            doc_type,
            &number,
            "",
        );
        Ok(())
    }

    pub fn documents(&self, doc_type: &str) -> &[DocumentObject] {
        self.documents.get(doc_type).map(|v| v.as_slice()).unwrap_or(&[])
    }

    pub fn document(&self, doc_type: &str, number: &str) -> Option<&DocumentObject> {
        self.documents.get(doc_type)?.iter().find(|d| d.number == number)
    }

    pub fn document_mut(&mut self, doc_type: &str, number: &str) -> Option<&mut DocumentObject> {
        self.documents.get_mut(doc_type)?.iter_mut().find(|d| d.number == number)
    }

    pub fn add_posting_rule(&mut self, rule: PostingRule) {
        self.posting_rules.push(rule);
    }

    /// Post a saved document: mark it posted and write register movements
    /// according to the configured posting rules.
    ///
    /// When an object module is attached, `ОбработкаПроведения(Отказ)` /
    /// `Posting(Cancel)` runs before the document is marked posted and before
    /// the movements are generated; changes it makes to `ЭтотОбъект` are
    /// saved and the posting rules see the modified tabular sections. If it
    /// sets `Отказ = Истина`, [`DbError::PostingCancelled`] is returned, the
    /// document stays unposted, no movements are written and the database is
    /// left unchanged.
    pub fn post_document(&mut self, doc_type: &str, number: &str) -> Result<(), DbError> {
        self.check_kind(doc_type, ObjectKind::Document)?;
        self.check_right(doc_type, Right::Post)?;
        let mut doc = match self.document(doc_type, number) {
            Some(d) => d.clone(),
            None => return Err(DbError::ObjectNotFound(format!("{}.{}", doc_type, number))),
        };
        if !doc.written {
            return Err(DbError::NotPosted(format!("{}.{}", doc_type, number)));
        }
        let snapshot = if self.module_attached(doc_type) {
            Some(self.clone())
        } else {
            None
        };
        let registrar = Ref::new(doc_type, number);
        // Clear previous recorder movements/entries before module execution so
        // ОбработкаПроведения can write fresh register records (1C-tur style).
        for movements in self.registers.values_mut() {
            movements.retain(|m| m.registrar != registrar);
        }
        for entries in self.accounting_registers.values_mut() {
            entries.retain(|entry| entry.recorder.as_ref() != Some(&registrar));
        }
        for records in self.calculation_registers.values_mut() {
            records.retain(|r| r.recorder.as_ref() != Some(&registrar));
        }
        for records in self.information_registers.values_mut() {
            records.retain(|r| r.recorder.as_ref() != Some(&registrar));
        }
        match self.run_module_event(doc_type, &doc, crate::lang::DocumentEvent::Posting) {
            Ok(Some(outcome)) => {
                if outcome.cancel {
                    self.restore_snapshot(&snapshot);
                    return Err(DbError::PostingCancelled(format!(
                        "{}.{}",
                        doc_type, number
                    )));
                }
                let mut modified = outcome.document;
                // Номер identifies the registrar during posting: renumbering
                // in ОбработкаПроведения is ignored (modeled).
                modified.number = doc.number.clone();
                // Проведен is managed by the posting itself, not by the handler.
                modified.posted = doc.posted;
                doc = modified;
                if let Some(stored) = self.document_mut(doc_type, number) {
                    *stored = doc.clone();
                }
            }
            Ok(None) => {}
            Err(e) => {
                self.restore_snapshot(&snapshot);
                return Err(e);
            }
        }
        for rule in self.posting_rules.clone() {
            if rule.document != doc_type {
                continue;
            }
            let Some(register_meta) = self.config.object(&rule.register) else {
                continue;
            };
            let register_is_accounting =
                matches!(register_meta.kind, ObjectKind::AccountingRegister);
            // Posting only filters mapped attributes by metadata presence;
            // clone the small attribute-name list instead of the whole
            // metadata object (forms/modules/synonyms) for every rule.
            let register_attrs: Vec<String> = register_meta
                .attributes
                .iter()
                .map(|attribute| attribute.name.clone())
                .collect();
            let has_register_attr = |name: &str| register_attrs.iter().any(|attr| attr == name);
            let rows = doc.tabular_rows(&rule.tabular_section);
            if register_is_accounting {
                for row in rows {
                    let mut dims = RowMap::new();
                    for (reg_attr, doc_attr) in &rule.dim_map {
                        let v = row.get(doc_attr).cloned().unwrap_or(Value::Undefined);
                        dims.insert(reg_attr.clone(), v);
                    }
                    let mut resources = RowMap::new();
                    for (reg_attr, doc_attr) in &rule.resource_map {
                        let v = row
                            .get(doc_attr)
                            .cloned()
                            .unwrap_or(Value::Number(0.0));
                        resources.insert(reg_attr.clone(), v);
                    }
                    dims.retain(|k, _| has_register_attr(k));
                    resources.retain(|k, _| has_register_attr(k));
                    let mut entry = AccountingEntry {
                        recorder: Some(registrar.clone()),
                        line_no: 0,
                        period: accounting_period(row, &rule, &doc),
                        debit_account: accounting_account(row, &rule, "СчетДт"),
                        credit_account: accounting_account(row, &rule, "СчетКт"),
                        debit_subconto: accounting_subconto(row, &rule, "СубконтоДт"),
                        credit_subconto: accounting_subconto(row, &rule, "СубконтоКт"),
                        dims,
                        resources,
                    };
                    let list = self
                        .accounting_registers
                        .entry(rule.register.clone())
                        .or_default();
                    entry.line_no = list
                        .iter()
                        .map(|e| e.line_no)
                        .max()
                        .unwrap_or(0)
                        .saturating_add(1);
                    list.push(entry);
                }
                continue;
            }
            let target = self.registers.entry(rule.register.clone()).or_default();
            for row in rows {
                let mut dims = RowMap::new();
                for (reg_attr, doc_attr) in &rule.dim_map {
                    let v = row.get(doc_attr).cloned().unwrap_or(Value::Undefined);
                    dims.insert(reg_attr.clone(), v);
                }
                let mut resources = RowMap::new();
                for (reg_attr, doc_attr) in &rule.resource_map {
                    let v = row.get(doc_attr).and_then(|v| v.as_number()).unwrap_or(0.0);
                    resources.insert(reg_attr.clone(), v);
                }
                // Only register attributes defined in metadata are kept.
                dims.retain(|k, _| has_register_attr(k));
                resources.retain(|k, _| has_register_attr(k));
                target.push(Movement {
                    registrar: registrar.clone(),
                    dims,
                    resources,
                    record_kind: 0.0,
                });
            }
        }
        if let Some(d) = self.document_mut(doc_type, number) {
            d.posted = true;
        }
        self.log(
            EventLevel::Information,
            "Данные.Проведение",
            doc_type,
            number,
            "",
        );
        Ok(())
    }

    /// Unpost: mark unposted and remove its register movements.
    pub fn unpost_document(&mut self, doc_type: &str, number: &str) -> Result<(), DbError> {
        self.check_kind(doc_type, ObjectKind::Document)?;
        self.check_right(doc_type, Right::Post)?;
        let registrar = Ref::new(doc_type, number);
        for movements in self.registers.values_mut() {
            movements.retain(|m| m.registrar != registrar);
        }
        for entries in self.accounting_registers.values_mut() {
            entries.retain(|entry| entry.recorder.as_ref() != Some(&registrar));
        }
        for records in self.calculation_registers.values_mut() {
            records.retain(|r| r.recorder.as_ref() != Some(&registrar));
        }
        for records in self.information_registers.values_mut() {
            records.retain(|r| r.recorder.as_ref() != Some(&registrar));
        }
        match self.document_mut(doc_type, number) {
            Some(d) => {
                d.posted = false;
            }
            None => return Err(DbError::ObjectNotFound(format!("{}.{}", doc_type, number))),
        }
        self.log(
            EventLevel::Information,
            "Данные.ОтменаПроведения",
            doc_type,
            number,
            "",
        );
        Ok(())
    }

    // ---- Registers --------------------------------------------------------

    pub fn register_movements(&self, register: &str) -> &[Movement] {
        self.registers.get(register).map(|v| v.as_slice()).unwrap_or(&[])
    }

    // ---- Information registers -------------------------------------------

    /// Records of an information register (empty when none were written).
    pub fn information_records(&self, register: &str) -> &[InformationRecord] {
        self.information_registers
            .get(register)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Write an information register record. For periodic registers the
    /// period is part of the key; a record with the same period and dimension
    /// values replaces the existing one. Non-periodic registers ignore the
    /// supplied period and key records by dimensions. Returns
    /// [`DbError::ObjectNotFound`] / [`DbError::NotARegister`] when the object
    /// is missing or is not an information register.
    pub fn write_information_record(
        &mut self,
        register: &str,
        mut record: InformationRecord,
    ) -> Result<(), DbError> {
        let periodic = match self
            .config
            .object_of_kind(register, ObjectKind::InformationRegister)
        {
            Some(m) => m.periodic,
            None => {
                if self
                    .config
                    .objects
                    .iter()
                    .any(|o| o.name.eq_ignore_ascii_case(register))
                {
                    return Err(DbError::NotARegister(register.into()));
                }
                return Err(DbError::ObjectNotFound(register.into()));
            }
        };
        if !periodic {
            record.period = None;
        }
        let exists = self
            .information_registers
            .get(register)
            .map(|list| {
                list.iter()
                    .any(|r| r.period == record.period && r.dims == record.dims)
            })
            .unwrap_or(false);
        self.check_right(
            register,
            if exists {
                Right::Update
            } else {
                Right::Insert
            },
        )?;
        let data = record.period.clone().unwrap_or_default();
        let list = self
            .information_registers
            .entry(register.to_string())
            .or_default();
        if let Some(existing) = list
            .iter_mut()
            .find(|r| r.period == record.period && r.dims == record.dims)
        {
            *existing = record;
        } else {
            list.push(record);
        }
        self.log(
            EventLevel::Information,
            "Данные.Запись",
            register,
            &data,
            "Информационный регистр",
        );
        Ok(())
    }

    // ---- Accounting registers -------------------------------------------

    /// Records of an accounting register (empty when none were written).
    pub fn accounting_entries(&self, register: &str) -> &[AccountingEntry] {
        self.accounting_registers
            .get(register)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Write an accounting register record.
    ///
    /// A record with a known registrar and non-zero line number replaces the
    /// existing record with the same `(recorder, line_no)`; otherwise the
    /// record is appended and, when `line_no` is `0`, gets the next line number
    /// of the register. Returns [`DbError::ObjectNotFound`] /
    /// [`DbError::NotARegister`] when the object is missing or is not an
    /// accounting register.
    pub fn write_accounting_entry(
        &mut self,
        register: &str,
        mut entry: AccountingEntry,
    ) -> Result<(), DbError> {
        if self
            .config
            .object_of_kind(register, ObjectKind::AccountingRegister)
            .is_none()
        {
            if self
                .config
                .objects
                .iter()
                .any(|o| o.name.eq_ignore_ascii_case(register))
            {
                return Err(DbError::NotARegister(register.into()));
            }
            return Err(DbError::ObjectNotFound(register.into()));
        }
        let existing = if entry.recorder.is_some() && entry.line_no > 0 {
            self.accounting_registers
                .get(register)
                .and_then(|list| {
                    list.iter().position(|e| {
                        e.recorder == entry.recorder && e.line_no == entry.line_no
                    })
                })
        } else {
            None
        };
        self.check_right(
            register,
            if existing.is_some() {
                Right::Update
            } else {
                Right::Insert
            },
        )?;
        let data = entry.period.clone().unwrap_or_default();
        let list = self
            .accounting_registers
            .entry(register.to_string())
            .or_default();
        match existing {
            Some(index) => list[index] = entry,
            None => {
                if entry.line_no == 0 {
                    entry.line_no = list
                        .iter()
                        .map(|e| e.line_no)
                        .max()
                        .unwrap_or(0)
                        .saturating_add(1);
                }
                list.push(entry);
            }
        }
        self.log(
            EventLevel::Information,
            "Данные.Запись",
            register,
            &data,
            "Регистр бухгалтерии",
        );
        Ok(())
    }

    /// Write a calculation register record.
    pub fn write_calculation_record(
        &mut self,
        register: &str,
        mut rec: CalculationRecord,
    ) -> Result<(), DbError> {
        if self
            .config
            .object_of_kind(register, ObjectKind::CalculationRegister)
            .is_none()
        {
            if self
                .config
                .objects
                .iter()
                .any(|o| o.name.eq_ignore_ascii_case(register))
            {
                return Err(DbError::NotARegister(register.into()));
            }
            return Err(DbError::ObjectNotFound(register.into()));
        }
        let existing = if rec.recorder.is_some() && rec.line_no > 0 {
            self.calculation_registers
                .get(register)
                .and_then(|list| {
                    list.iter().position(|e| {
                        e.recorder == rec.recorder && e.line_no == rec.line_no
                    })
                })
        } else {
            None
        };
        self.check_right(
            register,
            if existing.is_some() { Right::Update } else { Right::Insert },
        )?;
        let data = rec.period.clone().unwrap_or_default();
        let list = self
            .calculation_registers
            .entry(register.to_string())
            .or_default();
        match existing {
            Some(index) => list[index] = rec,
            None => {
                if rec.line_no == 0 {
                    rec.line_no = list.iter().map(|e| e.line_no).max().unwrap_or(0).saturating_add(1);
                }
                list.push(rec);
            }
        }
        self.log(
            EventLevel::Information,
            "Данные.Запись",
            register,
            &data,
            "Регистр расчета",
        );
        Ok(())
    }

    pub fn clear_register_records_for_recorder(&mut self, register: &str, registrar: &Ref) {
        if let Some(list) = self.registers.get_mut(register) {
            list.retain(|m| &m.registrar != registrar);
        }
        if let Some(list) = self.accounting_registers.get_mut(register) {
            list.retain(|e| e.recorder.as_ref() != Some(registrar));
        }
        if let Some(list) = self.calculation_registers.get_mut(register) {
            list.retain(|e| e.recorder.as_ref() != Some(registrar));
        }
        if let Some(list) = self.information_registers.get_mut(register) {
            list.retain(|e| e.recorder.as_ref() != Some(registrar));
        }
    }

    // ---- Mapped typed objects (charts, exchange plans, filters) ---------

    /// Items of a chart of accounts (empty when none were loaded/written).
    pub fn chart_of_account_items(&self, name: &str) -> &[ObjectItem] {
        self.chart_of_accounts
            .get(name)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Items of a chart of characteristic types.
    pub fn chart_of_characteristic_type_items(&self, name: &str) -> &[ObjectItem] {
        self.chart_of_characteristic_types
            .get(name)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Items of a chart of calculation types.
    pub fn chart_of_calculation_type_items(&self, name: &str) -> &[ObjectItem] {
        self.chart_of_calculation_types
            .get(name)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Nodes of an exchange plan.
    pub fn exchange_plan_items(&self, name: &str) -> &[ObjectItem] {
        self.exchange_plans
            .get(name)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Filter criterion items.
    pub fn filter_criterion_items(&self, name: &str) -> &[ObjectItem] {
        self.filter_criteria
            .get(name)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Items of a mapped typed object by metadata object name across the
    /// chart/exchange-plan/filter-criterion stores.
    pub fn object_items(&self, object: &str) -> &[ObjectItem] {
        for map in [
            &self.chart_of_accounts,
            &self.chart_of_characteristic_types,
            &self.chart_of_calculation_types,
            &self.exchange_plans,
            &self.filter_criteria,
        ] {
            if let Some(items) = map.get(object) {
                return items.as_slice();
            }
        }
        &[]
    }

    /// The item store of one of the mapped object kinds, if the kind has one.
    pub(crate) fn mapped_items_map(
        &self,
        kind: &ObjectKind,
    ) -> Option<&BTreeMap<String, Vec<ObjectItem>>> {
        match kind {
            ObjectKind::ChartOfAccounts => Some(&self.chart_of_accounts),
            ObjectKind::ChartOfCharacteristicTypes => Some(&self.chart_of_characteristic_types),
            ObjectKind::ChartOfCalculationTypes => Some(&self.chart_of_calculation_types),
            ObjectKind::ExchangePlan => Some(&self.exchange_plans),
            ObjectKind::FilterCriterion => Some(&self.filter_criteria),
            _ => None,
        }
    }

    /// Mutable item store of one of the mapped object kinds.
    pub(crate) fn mapped_items_map_mut(
        &mut self,
        kind: &ObjectKind,
    ) -> Option<&mut BTreeMap<String, Vec<ObjectItem>>> {
        match kind {
            ObjectKind::ChartOfAccounts => Some(&mut self.chart_of_accounts),
            ObjectKind::ChartOfCharacteristicTypes => Some(&mut self.chart_of_characteristic_types),
            ObjectKind::ChartOfCalculationTypes => Some(&mut self.chart_of_calculation_types),
            ObjectKind::ExchangePlan => Some(&mut self.exchange_plans),
            ObjectKind::FilterCriterion => Some(&mut self.filter_criteria),
            _ => None,
        }
    }

    /// Mutable item by key inside one mapped-object store (used when attaching
    /// tabular-section rows from `.dt` dumps).
    pub(crate) fn mapped_item_mut(
        &mut self,
        kind: &ObjectKind,
        object: &str,
        key: &str,
    ) -> Option<&mut ObjectItem> {
        let store = self.mapped_items_map_mut(kind)?;
        store
            .get_mut(object)?
            .iter_mut()
            .find(|item| item.code == key)
    }

    // ---- Calculation registers / sequences --------------------------------

    /// Records of a calculation register (empty when none were loaded/written).
    pub fn calculation_records(&self, register: &str) -> &[CalculationRecord] {
        self.calculation_registers
            .get(register)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Boundary records of a sequence (empty when none were loaded/written).
    pub fn sequence_boundaries(&self, sequence: &str) -> &[SequenceBoundary] {
        self.sequences
            .get(sequence)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Balance of an accumulation register grouped by its dimension values.
    /// Returns rows keyed by "dim1|dim2|..." in metadata attribute order, with
    /// the summed resources in the same order as the metadata attributes.
    pub fn register_balance(&self, register: &str) -> Result<Vec<(Vec<Value>, f64)>, DbError> {
        let meta = match self
            .config
            .object_of_kind(register, ObjectKind::AccumulationRegister)
        {
            Some(m) => m,
            None => return Err(DbError::ObjectNotFound(register.into())),
        };
        let dims: Vec<String> = meta
            .attributes
            .iter()
            .filter(|a| !matches!(a.ty, TypeDef::Number { .. }))
            .map(|a| a.name.clone())
            .collect();
        let resources: Vec<String> = meta
            .attributes
            .iter()
            .filter(|a| matches!(a.ty, TypeDef::Number { .. }))
            .map(|a| a.name.clone())
            .collect();
        let mut acc: BTreeMap<Vec<String>, (Vec<Value>, Vec<f64>)> = BTreeMap::new();
        for m in self.register_movements(register) {
            let key: Vec<String> = dims
                .iter()
                .map(|d| m.dims.get(d).map(|v| v.to_1c_string()).unwrap_or_default())
                .collect();
            let values: Vec<Value> = dims
                .iter()
                .map(|d| m.dims.get(d).cloned().unwrap_or(Value::Undefined))
                .collect();
            let entry = acc.entry(key).or_insert_with(|| (values, vec![0.0; resources.len()]));
            for (i, r) in resources.iter().enumerate() {
                *entry.1.get_mut(i).unwrap() += m.resources.get(r).copied().unwrap_or(0.0);
            }
        }
        Ok(acc
            .into_values()
            .map(|(vals, sums)| (vals, sums.into_iter().sum()))
            .collect())
    }

    // ---- Raw `.dt` tables -------------------------------------------------

    /// Raw tables loaded from a `.dt` dump (empty until one is loaded or
    /// attached).
    pub fn raw_tables(&self) -> &RawTableStore {
        &self.raw_tables
    }

    /// Mutable access to the raw tables; clones the shared store first when
    /// other `Db` clones still reference it (copy-on-write).
    pub fn raw_tables_mut(&mut self) -> &mut RawTableStore {
        Arc::make_mut(&mut self.raw_tables)
    }

    /// Attach a raw table store (replaces any previous one).
    pub fn set_raw_tables(&mut self, tables: RawTableStore) {
        self.raw_tables = Arc::new(tables);
        // Loaders attach raw tables as their last step after building the
        // typed rows (`.dt` import, `1Cv8.1CD` reads); trim spare capacity left
        // by row-by-row appends so it does not stay resident.
        let _ = self.compact_typed_storage();
    }

    /// One raw table by full name (`Reference53`, `Document56_VT57`) or by the
    /// short schema name of a sub-table (`VT57`).
    pub fn raw_table(&self, name: &str) -> Option<&RawTable> {
        self.raw_tables.table(name)
    }

    /// Metadata object -> raw table/field mapping by object name
    /// (case-insensitive; filled from `.dt` params by the loaders).
    pub fn object_table(&self, name: &str) -> Option<&crate::meta::ObjectTableMapping> {
        self.config.object_table(name)
    }

    /// Raw table backing a metadata object (through its
    /// [`ObjectTableMapping`](crate::meta::ObjectTableMapping)).
    pub fn raw_table_for_object(&self, name: &str) -> Option<&RawTable> {
        let mapping = self.config.object_table(name)?;
        self.raw_table(&mapping.table)
    }

    // ---- Memory accounting ------------------------------------------------

    /// Reclaims spare capacity in the typed row collections (over-allocated
    /// `Vec`s, strings and nested `Value` containers) without changing any
    /// stored value. Only collections owned exclusively by this `Db` are
    /// compacted: copy-on-write collections shared with a forked session are
    /// skipped so compaction never forces a full clone. Returns the estimated
    /// number of bytes released.
    pub fn compact_typed_storage(&mut self) -> u64 {
        let mut freed = 0u64;
        if self.catalogs.is_unique() {
            for items in self.catalogs.make_mut().values_mut() {
                freed += compact_catalog_items(items);
            }
        }
        if self.documents.is_unique() {
            for docs in self.documents.make_mut().values_mut() {
                freed += compact_documents(docs);
            }
        }
        if self.registers.is_unique() {
            for list in self.registers.make_mut().values_mut() {
                freed += compact_movements(list);
            }
        }
        if self.information_registers.is_unique() {
            for list in self.information_registers.make_mut().values_mut() {
                freed += compact_information_records(list);
            }
        }
        if self.accounting_registers.is_unique() {
            for list in self.accounting_registers.make_mut().values_mut() {
                freed += compact_accounting_entries(list);
            }
        }
        for map in [
            &mut self.chart_of_accounts,
            &mut self.chart_of_characteristic_types,
            &mut self.chart_of_calculation_types,
            &mut self.exchange_plans,
            &mut self.filter_criteria,
        ] {
            if map.is_unique() {
                for items in map.make_mut().values_mut() {
                    freed += compact_object_items(items);
                }
            }
        }
        if self.calculation_registers.is_unique() {
            for list in self.calculation_registers.make_mut().values_mut() {
                freed += compact_calculation_records(list);
            }
        }
        if self.sequences.is_unique() {
            for list in self.sequences.make_mut().values_mut() {
                freed += compact_sequences(list);
            }
        }
        if self.constants.is_unique() {
            for value in self.constants.make_mut().values_mut() {
                freed += value.shrink_to_fit();
            }
        }
        if self.enumerations.is_unique() {
            for values in self.enumerations.make_mut().values_mut() {
                freed += shrink_vec(values);
                for value in values.iter_mut() {
                    freed += value.shrink_to_fit();
                }
            }
        }
        if self.posting_rules.is_unique() {
            freed += compact_posting_rules(self.posting_rules.make_mut());
        }
        if self.object_rows.is_unique() {
            for rows in self.object_rows.make_mut().values_mut() {
                freed += shrink_vec(rows);
                for row in rows.iter_mut() {
                    freed += compact_value_map(row);
                }
            }
        }
        freed
    }

    /// Footprint estimate of the typed runtime rows (catalogs, documents,
    /// registers, charts, generic object rows, constants/enumerations and
    /// posting rules) in bytes. Unlike [`Db::estimated_memory_bytes`], which
    /// stays a cheap estimate suitable for per-request accounting, this walks
    /// the rows and counts `Vec` capacities, fixed-capacity `BTreeMap` node
    /// slots, string buffers and nested `Value` containers. Deterministic,
    /// approximate and allocation-free; it does not include metadata
    /// (`config`/`rights`), the raw table store or the event log.
    pub fn typed_memory_bytes(&self) -> u64 {
        let item_fields = |code: &String,
                           description: &String,
                           attrs: &RowMap<Value>,
                           tabular: &RowMap<Vec<TabularRow>>| {
            code.capacity() as u64
                + description.capacity() as u64
                + value_map_bytes(attrs)
                + tabular_bytes(tabular)
        };
        let mut total = 0u64;
        total += string_map_collection_bytes(&self.catalogs, |item: &CatalogItem| {
            item_fields(&item.code, &item.description, &item.attrs, &item.tabular)
        });
        total += string_map_collection_bytes(&self.documents, |doc: &DocumentObject| {
            doc.number.capacity() as u64
                + doc.date.capacity() as u64
                + value_map_bytes(&doc.attrs)
                + tabular_bytes(&doc.tabular)
        });
        for maps in [
            &self.chart_of_accounts,
            &self.chart_of_characteristic_types,
            &self.chart_of_calculation_types,
            &self.exchange_plans,
            &self.filter_criteria,
        ] {
            total += string_map_collection_bytes(maps, |item: &ObjectItem| {
                item_fields(&item.code, &item.description, &item.attrs, &item.tabular)
            });
        }
        total += string_map_collection_bytes(&self.registers, |movement: &Movement| {
            movement.registrar.object.capacity() as u64
                + movement.registrar.key.capacity() as u64
                + value_map_bytes(&movement.dims)
                + f64_map_bytes(&movement.resources)
        });
        total +=
            string_map_collection_bytes(&self.information_registers, |record: &InformationRecord| {
                record
                    .period
                    .as_ref()
                    .map(|p| p.capacity() as u64)
                    .unwrap_or(0)
                    + value_map_bytes(&record.dims)
                    + value_map_bytes(&record.resources)
            });
        total +=
            string_map_collection_bytes(&self.accounting_registers, |entry: &AccountingEntry| {
                let mut bytes = entry
                    .recorder
                    .as_ref()
                    .map(|r| (r.object.capacity() + r.key.capacity()) as u64)
                    .unwrap_or(0)
                    + entry
                        .period
                        .as_ref()
                        .map(|p| p.capacity() as u64)
                        .unwrap_or(0)
                    + value_heap_bytes(&entry.debit_account)
                    + value_heap_bytes(&entry.credit_account)
                    + value_map_bytes(&entry.dims)
                    + value_map_bytes(&entry.resources);
                for subconto in [&entry.debit_subconto, &entry.credit_subconto] {
                    bytes += (subconto.capacity() * std::mem::size_of::<Value>()) as u64;
                    for value in subconto {
                        bytes += value_heap_bytes(value);
                    }
                }
                bytes
            });
        total +=
            string_map_collection_bytes(&self.calculation_registers, |record: &CalculationRecord| {
                let mut bytes = record
                    .recorder
                    .as_ref()
                    .map(|r| (r.object.capacity() + r.key.capacity()) as u64)
                    .unwrap_or(0)
                    + value_heap_bytes(&record.calc_kind)
                    + value_map_bytes(&record.dims)
                    + value_map_bytes(&record.resources);
                for period in [
                    &record.period,
                    &record.action_period,
                    &record.action_period_from,
                    &record.action_period_till,
                    &record.base_period_from,
                    &record.base_period_till,
                ] {
                    if let Some(text) = period {
                        bytes += text.capacity() as u64;
                    }
                }
                bytes
            });
        total += string_map_collection_bytes(&self.sequences, |boundary: &SequenceBoundary| {
            boundary
                .period
                .as_ref()
                .map(|p| p.capacity() as u64)
                .unwrap_or(0)
                + boundary
                    .recorder
                    .as_ref()
                    .map(|r| (r.object.capacity() + r.key.capacity()) as u64)
                    .unwrap_or(0)
                + value_map_bytes(&boundary.dims)
                + value_map_bytes(&boundary.resources)
        });
        total += btree_map_bytes(&self.constants);
        for (name, value) in &self.constants {
            total += name.capacity() as u64 + value_heap_bytes(value);
        }
        total += string_map_collection_bytes(&self.enumerations, |value: &Value| {
            value_heap_bytes(value)
        });
        total += (self.posting_rules.capacity() * std::mem::size_of::<PostingRule>()) as u64;
        for rule in &self.posting_rules {
            total += rule.document.capacity() as u64
                + rule.tabular_section.capacity() as u64
                + rule.register.capacity() as u64;
            for pairs in [&rule.dim_map, &rule.resource_map] {
                total += (pairs.capacity() * std::mem::size_of::<(String, String)>()) as u64;
                for (name, doc_name) in pairs {
                    total += name.capacity() as u64 + doc_name.capacity() as u64;
                }
            }
        }
        total += string_map_collection_bytes(
            &self.object_rows,
            |row: &RowMap<Value>| value_map_bytes(row),
        );
        total
    }

    /// Rough in-memory footprint of this database in bytes (deep estimate of
    /// all owned and shared collections), used for session/shared-base memory
    /// accounting. The estimate is deterministic and allocation-free but
    /// approximate: it counts container/struct sizes plus string payloads.
    pub fn estimated_memory_bytes(&self) -> u64 {
        self.estimate_collections(false)
    }

    /// Rough footprint that is *exclusive* to this database: copy-on-write
    /// collections still shared with a forked base contribute 0, while
    /// collections this instance has already copied on write (and the
    /// configuration, when not a placeholder) count fully.
    pub fn estimated_exclusive_bytes(&self) -> u64 {
        self.estimate_collections(true)
    }

    fn estimate_collections(&self, exclusive_only: bool) -> u64 {
        let counted = |shared: bool| !exclusive_only || shared;
        let mut total = 0u64;
        total += estimate_configuration(&self.config);
        total += std::mem::size_of::<RightsManager>() as u64;
        total += std::mem::size_of::<Db>() as u64;
        if counted(self.catalogs.is_unique()) {
            total += estimate_btree(&self.catalogs);
        }
        if counted(self.documents.is_unique()) {
            total += estimate_btree(&self.documents);
        }
        if counted(self.registers.is_unique()) {
            total += estimate_btree(&self.registers);
        }
        if counted(self.information_registers.is_unique()) {
            total += estimate_btree(&self.information_registers);
        }
        if counted(self.accounting_registers.is_unique()) {
            total += estimate_btree(&self.accounting_registers);
        }
        if counted(self.chart_of_accounts.is_unique()) {
            total += estimate_btree(&self.chart_of_accounts);
        }
        if counted(self.chart_of_characteristic_types.is_unique()) {
            total += estimate_btree(&self.chart_of_characteristic_types);
        }
        if counted(self.chart_of_calculation_types.is_unique()) {
            total += estimate_btree(&self.chart_of_calculation_types);
        }
        if counted(self.exchange_plans.is_unique()) {
            total += estimate_btree(&self.exchange_plans);
        }
        if counted(self.filter_criteria.is_unique()) {
            total += estimate_btree(&self.filter_criteria);
        }
        if counted(self.calculation_registers.is_unique()) {
            total += estimate_btree(&self.calculation_registers);
        }
        if counted(self.sequences.is_unique()) {
            total += estimate_btree(&self.sequences);
        }
        if counted(self.constants.is_unique()) {
            total += estimate_btree(&self.constants);
        }
        if counted(self.enumerations.is_unique()) {
            total += estimate_btree(&self.enumerations);
        }
        if counted(self.posting_rules.is_unique()) {
            total += estimate_vec(&self.posting_rules);
        }
        if counted(self.event_log.is_unique()) {
            total += estimate_event_log(&self.event_log);
        }
        if counted(self.object_rows.is_unique()) {
            total += estimate_object_rows(&self.object_rows);
        }
        if counted(self.document_modules.is_unique()) {
            total += estimate_document_modules(&self.document_modules);
        }
        if counted(self.form_extensions.is_unique()) {
            total += estimate_vec(&self.form_extensions);
        }
        total += estimate_string_map(&self.next_catalog_code);
        total += estimate_string_map(&self.next_document_number);
        total += estimate_session_parameters(&self.session_parameters);
        total
    }

    // ---- Transactions -----------------------------------------------------

    /// Run `f` against a snapshot of the database; commit by replacing `self`,
    /// roll back by dropping the snapshot on error.
    pub fn transaction<R, E>(
        &mut self,
        f: impl FnOnce(&mut Db) -> Result<R, E>,
    ) -> Result<R, E>
    where
        E: From<DbError>,
    {
        let mut working = self.clone();
        match f(&mut working) {
            Ok(r) => {
                *self = working;
                Ok(r)
            }
            Err(e) => Err(e),
        }
    }
}

fn estimate_configuration(config: &Configuration) -> u64 {
    let mut total = std::mem::size_of::<Configuration>() as u64;
    total += (config.name.len() + config.synonym.len() + config.version.len()) as u64;
    for obj in &config.objects {
        total += std::mem::size_of::<crate::meta::MetadataObject>() as u64;
        total += (obj.name.len() + obj.synonym.len() + obj.module.len()) as u64;
        total += obj.attributes.len() as u64
            * (std::mem::size_of::<crate::meta::Attribute>() as u64 + 64);
        total += obj.tabular_sections.len() as u64 * 128;
        total += obj.forms.len() as u64 * std::mem::size_of::<crate::meta::FormMeta>() as u64;
    }
    total += config.object_tables.len() as u64
        * (std::mem::size_of::<crate::meta::ObjectTableMapping>() as u64 + 64);
    total += config.metadata_refs.len() as u64
        * (std::mem::size_of::<crate::meta::MetadataRef>() as u64 + 96);
    total += config.common_modules.len() as u64 * 128;
    total += config.templates.len() as u64 * 128;
    total += config.object_extras.len() as u64 * 256;
    total
}

fn estimate_btree<K, V>(map: &BTreeMap<K, V>) -> u64 {
    std::mem::size_of_val(map) as u64
        + map.len() as u64
            * (std::mem::size_of::<K>() as u64
                + std::mem::size_of::<V>() as u64
                + 48)
}

fn estimate_vec<T>(vec: &Vec<T>) -> u64 {
    std::mem::size_of_val(vec) as u64 + vec.len() as u64 * std::mem::size_of::<T>() as u64
}

fn estimate_string_map<V>(map: &BTreeMap<String, V>) -> u64 {
    let mut total = estimate_btree(map);
    for k in map.keys() {
        total += k.len() as u64;
    }
    total
}

fn estimate_document_modules(map: &BTreeMap<String, String>) -> u64 {
    let mut total = estimate_string_map(map);
    for v in map.values() {
        total += v.len() as u64;
    }
    total
}

fn estimate_event_log(log: &EventLog) -> u64 {
    let mut total = std::mem::size_of::<EventLog>() as u64;
    for entry in log.entries() {
        total += std::mem::size_of::<crate::core::eventlog::EventLogEntry>() as u64
            + (entry.date.len()
                + entry.event.len()
                + entry.user.len()
                + entry.metadata.len()
                + entry.data.len()
                + entry.comment.len()) as u64;
    }
    total
}

fn estimate_object_rows(map: &BTreeMap<String, Vec<RowMap<Value>>>) -> u64 {
    let mut total = estimate_btree(map);
    for (k, rows) in map {
        total += k.len() as u64;
        total += (rows.capacity() * std::mem::size_of::<RowMap<Value>>()) as u64;
        for row in rows {
            total += (row.capacity() * std::mem::size_of::<(AttrKey, Value)>()) as u64;
            for value in row.values() {
                total += std::mem::size_of_val(value) as u64;
            }
        }
    }
    total
}

fn estimate_session_parameters(params: &BTreeMap<String, Value>) -> u64 {
    let mut total = estimate_btree(params);
    for (name, value) in params {
        total += name.len() as u64 + std::mem::size_of_val(value) as u64;
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn seeds_predefined_catalog_items_without_duplicating() {
        let mut config = demo_configuration();
        let mut extras = crate::meta::ObjectExtras::default();
        extras
            .predefined_catalog_items
            .insert("Код2000".to_string(), "2000".to_string());
        config
            .object_extras
            .insert("Номенклатура".to_string(), extras);
        let mut db = Db::new(config);
        db.seed_predefined_catalog_items();
        assert_eq!(db.catalog_items("Номенклатура").len(), 1);
        let item = &db.catalog_items("Номенклатура")[0];
        assert_eq!(item.code, "2000");
        assert_eq!(item.description, "Код2000");
        assert_eq!(
            item.attrs.get("Предопределенный").map(|v| v.truthy()),
            Some(true)
        );
        // Repeated seeding (and an existing item with the same code) must not
        // duplicate the predefined row.
        db.seed_predefined_catalog_items();
        assert_eq!(db.catalog_items("Номенклатура").len(), 1);
        let mut config = demo_configuration();
        let mut extras = crate::meta::ObjectExtras::default();
        extras
            .predefined_catalog_items
            .insert("Код2000".to_string(), "2000".to_string());
        config
            .object_extras
            .insert("Номенклатура".to_string(), extras);
        let mut loaded = Db::new(config);
        loaded
            .catalogs
            .get_mut("Номенклатура")
            .unwrap()
            .push(CatalogItem {
                code: "2000".to_string(),
                description: "Загруженный".to_string(),
                ..CatalogItem::default()
            });
        loaded.seed_predefined_catalog_items();
        assert_eq!(loaded.catalog_items("Номенклатура").len(), 1);
    }

    #[test]
    fn catalog_auto_code() {
        let mut db = Db::new(demo_configuration());
        let r1 = db.create_catalog_item("Номенклатура", "", "Демо-товар").unwrap();
        assert_eq!(r1.key, "000000001");
        let r2 = db.create_catalog_item("Номенклатура", "", "ДТест-товар").unwrap();
        assert_eq!(r2.key, "000000002");
        assert_eq!(db.catalog_items("Номенклатура").len(), 2);
        assert_eq!(db.catalog_item("Номенклатура", "000000001").unwrap().description, "Демо-товар");
    }

    #[test]
    fn document_numbering_posting_and_balances() {
        let mut db = demo_db();
        let nom = db.create_catalog_item("Номенклатура", "", "Демо-товар").unwrap();
        let mut doc = db.new_document("Заказы").unwrap();
        doc.date = "15.12.2026 13:19:13".into();
        let mut row = TabularRow::new();
        row.insert("Номенклатура".into(), Value::Ref(nom.clone()));
        row.insert("Цена".into(), Value::Number(100.0));
        row.insert("Количество".into(), Value::Number(2.0));
        doc.tabular_rows_mut("Товары").push(row);
        let number = db.save_document("Заказы", doc).unwrap();
        assert_eq!(number, "00000001");
        assert_eq!(db.documents("Заказы").len(), 1);

        db.post_document("Заказы", &number).unwrap();
        assert!(db.document("Заказы", &number).unwrap().posted);
        assert_eq!(db.register_movements("ОстаткиТоваров").len(), 1);
        let bal = db.register_balance("ОстаткиТоваров").unwrap();
        assert_eq!(bal.len(), 1);
        assert_eq!(bal[0].1, 2.0);
        assert_eq!(bal[0].0[0].to_1c_string(), "000000001");

        // Re-posting must not duplicate movements.
        db.post_document("Заказы", &number).unwrap();
        assert_eq!(db.register_movements("ОстаткиТоваров").len(), 1);

        db.unpost_document("Заказы", &number).unwrap();
        assert!(!db.document("Заказы", &number).unwrap().posted);
        assert_eq!(db.register_movements("ОстаткиТоваров").len(), 0);
    }

    #[test]
    fn transaction_rolls_back_on_error() {
        let mut db = Db::new(demo_configuration());
        let res: Result<(), DbError> = db.transaction(|tx| {
            tx.create_catalog_item("Номенклатура", "", "A")?;
            Err(DbError::Transaction("boom".into()))
        });
        assert!(res.is_err());
        assert_eq!(db.catalog_items("Номенклатура").len(), 0);

        let res: Result<Ref, DbError> = db.transaction(|tx| tx.create_catalog_item("Номенклатура", "", "B"));
        assert!(res.is_ok());
        assert_eq!(db.catalog_items("Номенклатура").len(), 1);
    }

    fn add_demo_information_register(db: &mut Db) {
        if db.config.object("КурсыВалют").is_none() {
            db.config
                .objects
                .push(crate::meta::demo::demo_information_register());
            db.information_registers
                .insert("КурсыВалют".into(), Vec::new());
        }
    }

    fn accounting_register_metadata() -> crate::meta::MetadataObject {
        use crate::meta::{Attribute, AttributeRole, MetadataObject, ObjectKind, TypeDef};
        MetadataObject {
            name: "БухУчет".into(),
            synonym: "Бухгалтерский учёт".into(),
            kind: ObjectKind::AccountingRegister,
            attributes: vec![
                Attribute {
                    name: "Организация".into(),
                    synonym: "Организация".into(),
                    ty: TypeDef::String { length: 10 },
                    required: false,
                    role: AttributeRole::Dimension,
                },
                Attribute {
                    name: "Сумма".into(),
                    synonym: "Сумма".into(),
                    ty: TypeDef::Number {
                        length: 15,
                        precision: 2,
                    },
                    required: false,
                    role: AttributeRole::Resource,
                },
            ],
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
    fn accounting_register_entries_upsert_by_recorder_and_line() {
        let mut cfg = demo_configuration();
        cfg.objects.push(accounting_register_metadata());
        let mut db = Db::new(cfg);
        assert!(db.accounting_entries("БухУчет").is_empty());

        let mut first = AccountingEntry::default();
        first.period = Some("15.01.2026 00:00:00".into());
        first.debit_account = Value::String("41".into());
        first.credit_account = Value::String("60".into());
        first.debit_subconto = vec![Value::String("Товар".into())];
        first
            .dims
            .insert("Организация".into(), Value::String("ООО".into()));
        first.resources.insert("Сумма".into(), Value::Number(120.0));
        db.write_accounting_entry("БухУчет", first.clone()).unwrap();
        let mut second = AccountingEntry::default();
        second
            .recorder
            .replace(Ref::new("Заказы", "00000001"));
        second.line_no = 2;
        second.debit_account = Value::String("90".into());
        db.write_accounting_entry("БухУчет", second).unwrap();

        let entries = db.accounting_entries("БухУчет");
        assert_eq!(entries.len(), 2);
        let mut expected_first = first.clone();
        expected_first.line_no = 1;
        assert_eq!(entries[0], expected_first);
        assert_eq!(entries[0].line_no, 1);
        assert_eq!(entries[1].line_no, 2);
        assert_eq!(entries[1].credit_account, Value::Null);

        // Same registrar and line number replaces the record in place.
        let mut replaced = AccountingEntry::default();
        replaced
            .recorder
            .replace(Ref::new("Заказы", "00000001"));
        replaced.line_no = 2;
        replaced.debit_account = Value::String("91".into());
        db.write_accounting_entry("БухУчет", replaced).unwrap();
        let entries = db.accounting_entries("БухУчет");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].debit_account, Value::String("91".into()));

        // New record without line number continues the register numbering.
        db.write_accounting_entry("БухУчет", AccountingEntry::default())
            .unwrap();
        assert_eq!(db.accounting_entries("БухУчет").len(), 3);
        assert_eq!(db.accounting_entries("БухУчет")[2].line_no, 3);

        assert!(matches!(
            db.write_accounting_entry("НетТакого", AccountingEntry::default()),
            Err(DbError::ObjectNotFound(_))
        ));
        assert!(matches!(
            db.write_accounting_entry("Номенклатура", AccountingEntry::default()),
            Err(DbError::NotARegister(_))
        ));
    }

    #[test]
    fn posting_writes_accounting_entries_and_unpost_removes_them() {
        let mut cfg = demo_configuration();
        cfg.objects.push(accounting_register_metadata());
        let mut db = Db::new(cfg);
        db.add_posting_rule(PostingRule {
            document: "Заказы".into(),
            tabular_section: "Товары".into(),
            register: "БухУчет".into(),
            dim_map: vec![("Организация".into(), "Склад".into())],
            resource_map: vec![("Сумма".into(), "Сумма".into())],
        });

        let nom = db.create_catalog_item("Номенклатура", "", "Товар").unwrap();
        let mut doc = db.new_document("Заказы").unwrap();
        doc.date = "15.12.2026 13:19:13".into();
        let mut first = TabularRow::new();
        first.insert("Номенклатура".into(), Value::Ref(nom.clone()));
        first.insert("Количество".into(), Value::Number(2.0));
        first.insert("Сумма".into(), Value::Number(200.0));
        first.insert("Склад".into(), Value::String("Основной".into()));
        first.insert("СчетДт".into(), Value::String("41".into()));
        first.insert("СчетКт".into(), Value::String("60".into()));
        first.insert(
            "СубконтоДт".into(),
            Value::Array(vec![Value::String("Товар".into())]),
        );
        first.insert(
            "СубконтоКт".into(),
            Value::Array(vec![
                Value::String("Поставщик".into()),
                Value::String("Договор".into()),
            ]),
        );
        doc.tabular_rows_mut("Товары").push(first);

        // Second row overrides the period from the document date.
        let mut second = TabularRow::new();
        second.insert("Сумма".into(), Value::Number(80.0));
        second.insert("Склад".into(), Value::String("Розница".into()));
        second.insert("Период".into(), Value::String("31.12.2026 23:59:59".into()));
        second.insert("СчетДт".into(), Value::String("90".into()));
        second.insert("СчетКт".into(), Value::String("41".into()));
        doc.tabular_rows_mut("Товары").push(second);

        let number = db.save_document("Заказы", doc).unwrap();
        db.post_document("Заказы", &number).unwrap();
        let entries = db.accounting_entries("БухУчет");
        assert_eq!(entries.len(), 2);
        let first = &entries[0];
        assert_eq!(first.recorder, Some(Ref::new("Заказы", &number)));
        assert_eq!(first.line_no, 1);
        assert_eq!(first.period.as_deref(), Some("15.12.2026 13:19:13"));
        assert_eq!(first.debit_account, Value::String("41".into()));
        assert_eq!(first.credit_account, Value::String("60".into()));
        assert_eq!(first.debit_subconto, vec![Value::String("Товар".into())]);
        assert_eq!(
            first.credit_subconto,
            vec![
                Value::String("Поставщик".into()),
                Value::String("Договор".into()),
            ]
        );
        assert_eq!(
            first.dims.get("Организация"),
            Some(&Value::String("Основной".into()))
        );
        assert_eq!(
            first.resources.get("Сумма"),
            Some(&Value::Number(200.0))
        );

        let second = &entries[1];
        assert_eq!(second.line_no, 2);
        assert_eq!(second.period.as_deref(), Some("31.12.2026 23:59:59"));
        assert_eq!(second.debit_account, Value::String("90".into()));
        assert_eq!(second.credit_account, Value::String("41".into()));
        assert!(second.debit_subconto.is_empty());
        assert!(second.credit_subconto.is_empty());
        assert_eq!(
            second.dims.get("Организация"),
            Some(&Value::String("Розница".into()))
        );
        assert_eq!(
            second.resources.get("Сумма"),
            Some(&Value::Number(80.0))
        );

        // Re-posting replaces the registrar's entries instead of duplicating.
        db.post_document("Заказы", &number).unwrap();
        assert_eq!(db.accounting_entries("БухУчет").len(), 2);

        db.unpost_document("Заказы", &number).unwrap();
        assert!(db.accounting_entries("БухУчет").is_empty());
        db.post_document("Заказы", &number).unwrap();
        assert_eq!(db.accounting_entries("БухУчет").len(), 2);
    }

    fn db_with_users() -> Db {
        use crate::meta::rights::{Role, User};
        let mut db = demo_db();
        add_demo_information_register(&mut db);
        let mut manager = RightsManager::new();

        let mut reader = Role::new("Читатель");
        reader.grant_object("Номенклатура", Right::Read);
        reader.grant_object("Заказы", Right::Read);
        reader.grant_object("КурсыВалют", Right::Read);
        manager.add_role(reader).unwrap();

        let mut clerk = Role::new("Клерк");
        clerk.grant_object("Номенклатура", Right::Read);
        clerk.grant_object("Номенклатура", Right::Insert);
        clerk.grant_object("Заказы", Right::Read);
        clerk.grant_object("Заказы", Right::Insert);
        clerk.grant_object("Заказы", Right::Update);
        clerk.grant_object("Заказы", Right::Post);
        clerk.grant_object("КурсыВалют", Right::Read);
        clerk.grant_object("КурсыВалют", Right::Insert);
        manager.add_role(clerk).unwrap();

        let mut admin = Role::new("Администратор");
        admin.grant(Right::Administration);
        manager.add_role(admin).unwrap();

        manager
            .add_user(User::new("Читатель").with_role("Читатель"))
            .unwrap();
        manager
            .add_user(User::new("Клерк").with_role("Клерк"))
            .unwrap();
        manager
            .add_user(User::new("Уволенный").with_role("Клерк").disabled())
            .unwrap();
        manager
            .add_user(User::new("Админ").with_role("Администратор"))
            .unwrap();
        db.rights = manager;
        db
    }

    fn info_record(period: &str) -> InformationRecord {
        let mut dims = RowMap::new();
        dims.insert("Валюта".into(), Value::String("USD".into()));
        let mut resources = RowMap::new();
        resources.insert("Курс".into(), Value::Number(75.0));
        InformationRecord {
            period: Some(period.into()),
            recorder: None,
            dims,
            resources,
        }
    }

    #[test]
    fn without_users_all_operations_are_allowed() {
        use crate::meta::rights::User;
        let mut db = demo_db();
        add_demo_information_register(&mut db);
        assert!(!db.rights().has_users());
        assert_eq!(db.current_user(), None);
        assert!(db.has_right("Номенклатура", Right::Delete));
        assert!(db.check_right("Что угодно", Right::Administration).is_ok());

        // Legacy login accepts any non-empty name.
        assert_eq!(db.authenticate("  Гость  ").unwrap(), "Гость");
        assert_eq!(db.current_user(), Some("Гость"));
        assert_eq!(db.authenticate("").unwrap_err(), DbError::AuthenticationFailed("empty user name".into()));
        db.logout();
        assert_eq!(db.current_user(), None);
        // Operations still work without a session user.
        let reference = db.create_catalog_item("Номенклатура", "", "Товар").unwrap();
        assert_eq!(reference.key, "000000001");
        db.delete_catalog_item("Номенклатура", "000000001").unwrap();
        let number = db.save_document("Заказы", db.new_document("Заказы").unwrap()).unwrap();
        db.post_document("Заказы", &number).unwrap();
        db.unpost_document("Заказы", &number).unwrap();
        db.write_information_record("КурсыВалют", info_record("20260101")).unwrap();
        let mut record = info_record("20260101");
        record.resources.insert("Курс".into(), Value::Number(80.0));
        db.write_information_record("КурсыВалют", record).unwrap();
        assert!(db.rights().authenticate("Гость").is_none());
        let mut manager = RightsManager::new();
        manager.add_user(User::new("X")).unwrap();
        db.rights = manager;
        assert!(db.authenticate("X").is_ok());
    }

    #[test]
    fn authentication_rejects_unknown_and_disabled_users() {
        let mut db = db_with_users();
        assert!(db.rights().has_users());
        assert!(matches!(
            db.authenticate("Нет такого"),
            Err(DbError::AuthenticationFailed(_))
        ));
        assert!(matches!(
            db.authenticate("уволенный"),
            Err(DbError::AuthenticationFailed(_))
        ));
        assert!(matches!(
            db.authenticate("   "),
            Err(DbError::AuthenticationFailed(_))
        ));
        assert_eq!(db.current_user(), None);

        // Case-insensitive login stores the canonical user name.
        assert_eq!(db.authenticate("клерк").unwrap(), "Клерк");
        assert_eq!(db.current_user(), Some("Клерк"));
        db.logout();
        assert_eq!(db.current_user(), None);

        // A failed login does not change the current user.
        db.authenticate("Админ").unwrap();
        assert!(db.authenticate("уволенный").is_err());
        assert_eq!(db.current_user(), Some("Админ"));
    }

    #[test]
    fn checks_rights_on_db_operations() {
        let mut db = db_with_users();

        // Without login every operation is denied before any mutation.
        assert_eq!(
            db.create_catalog_item("Номенклатура", "", "Товар").unwrap_err(),
            DbError::PermissionDenied {
                user: "<anonymous>".into(),
                object: "Номенклатура".into(),
                right: "Insert".into()
            }
        );
        assert!(db.catalog_items("Номенклатура").is_empty());
        let banner = db
            .check_right("Номенклатура", Right::Read)
            .unwrap_err()
            .to_string();
        assert!(banner.contains("<anonymous>"), "{}", banner);
        assert!(banner.contains("Read"), "{}", banner);

        // Reader: read-only role.
        db.authenticate("Читатель").unwrap();
        assert!(db.has_right("Номенклатура", Right::Read));
        assert!(!db.has_right("Номенклатура", Right::Insert));
        let err = db.create_catalog_item("Номенклатура", "", "Товар").unwrap_err();
        assert_eq!(
            err,
            DbError::PermissionDenied {
                user: "Читатель".into(),
                object: "Номенклатура".into(),
                right: "Insert".into()
            }
        );
        assert!(err.to_string().contains("has no right Insert"), "{}", err);
        assert!(matches!(
            db.save_document("Заказы", db.new_document("Заказы").unwrap()),
            Err(DbError::PermissionDenied { right, .. }) if right == "Insert"
        ));
        assert!(matches!(
            db.write_information_record("КурсыВалют", info_record("20260101")),
            Err(DbError::PermissionDenied { right, .. }) if right == "Insert"
        ));
        // Failed inserts did not consume auto-number counters.
        assert_eq!(db.catalog_items("Номенклатура").len(), 0);
        assert_eq!(db.documents("Заказы").len(), 0);
        assert!(db.information_records("КурсыВалют").is_empty());

        // Admin seeds one item, one document and one information record.
        db.logout();
        db.authenticate("Админ").unwrap();
        let reference = db.create_catalog_item("Номенклатура", "", "Товар").unwrap();
        assert_eq!(reference.key, "000000001");
        let number = db
            .save_document("Заказы", db.new_document("Заказы").unwrap())
            .unwrap();
        assert_eq!(number, "00000001");
        db.write_information_record("КурсыВалют", info_record("20260101")).unwrap();

        // Reader cannot update/delete/post existing data.
        db.logout();
        db.authenticate("Читатель").unwrap();
        assert!(matches!(
            db.delete_catalog_item("Номенклатура", "000000001"),
            Err(DbError::PermissionDenied { right, .. }) if right == "Delete"
        ));
        let mut doc = db.new_document("Заказы").unwrap();
        doc.number = number.clone();
        assert!(matches!(
            db.save_document("Заказы", doc),
            Err(DbError::PermissionDenied { right, .. }) if right == "Update"
        ));
        assert!(matches!(
            db.post_document("Заказы", &number),
            Err(DbError::PermissionDenied { right, .. }) if right == "Post"
        ));
        assert!(matches!(
            db.unpost_document("Заказы", &number),
            Err(DbError::PermissionDenied { right, .. }) if right == "Post"
        ));
        assert!(matches!(
            db.write_information_record("КурсыВалют", info_record("20260101")),
            Err(DbError::PermissionDenied { right, .. }) if right == "Update"
        ));
        assert_eq!(db.catalog_items("Номенклатура").len(), 1);
        assert!(!db.document("Заказы", &number).unwrap().posted);
        assert!(db.document("Заказы", &number).is_some());

        // Clerk: Insert on catalog, Insert/Update/Post on documents, Insert on
        // information register, but no Update on catalog, no Delete, no Update
        // on information register.
        db.logout();
        db.authenticate("клерк").unwrap();
        assert_eq!(db.current_user(), Some("Клерк"));
        let item = db.create_catalog_item("Номенклатура", "", "Второй").unwrap();
        assert_eq!(item.key, "000000002");
        assert!(!db.has_right("Номенклатура", Right::Update));
        assert!(!db.has_right("Номенклатура", Right::Delete));
        assert!(matches!(
            db.delete_catalog_item("Номенклатура", "000000002"),
            Err(DbError::PermissionDenied { right, .. }) if right == "Delete"
        ));
        let mut doc = db.new_document("Заказы").unwrap();
        let new_number = db.save_document("Заказы", doc.clone()).unwrap();
        doc.number = new_number.clone();
        // Updating an existing document needs Update (clerk has it).
        db.save_document("Заказы", doc).unwrap();
        db.post_document("Заказы", &new_number).unwrap();
        assert!(db.document("Заказы", &new_number).unwrap().posted);
        db.unpost_document("Заказы", &new_number).unwrap();
        assert!(!db.document("Заказы", &new_number).unwrap().posted);

        // Clerk may insert a new information record ...
        let mut fresh = info_record("20260102");
        fresh.resources.insert("Курс".into(), Value::Number(76.0));
        db.write_information_record("КурсыВалют", fresh).unwrap();
        // ... but updating an existing one requires Update.
        assert!(matches!(
            db.write_information_record("КурсыВалют", info_record("20260101")),
            Err(DbError::PermissionDenied { right, .. }) if right == "Update"
        ));

        // Admin can do everything.
        db.logout();
        db.authenticate("Админ").unwrap();
        assert!(db.has_right("Номенклатура", Right::Delete));
        assert!(db.has_right("КурсыВалют", Right::Update));
        db.delete_catalog_item("Номенклатура", "000000002").unwrap();
        assert!(db.catalog_item("Номенклатура", "000000002").is_none());
        let mut doc = db.new_document("Заказы").unwrap();
        doc.number = new_number.clone();
        db.save_document("Заказы", doc).unwrap();
        db.post_document("Заказы", &new_number).unwrap();
        db.unpost_document("Заказы", &new_number).unwrap();
        db.write_information_record("КурсыВалют", info_record("20260101")).unwrap();
    }

    #[test]
    fn rights_survive_transaction_rollback_and_commit() {
        let mut db = db_with_users();
        db.authenticate("Админ").unwrap();
        let before = db.rights.clone();
        let res: Result<(), DbError> = db.transaction(|tx| {
            tx.create_catalog_item("Номенклатура", "", "A")?;
            Err(DbError::Transaction("boom".into()))
        });
        assert!(res.is_err());
        assert_eq!(db.rights, before);
        assert_eq!(db.current_user(), Some("Админ"));
        db.transaction(|tx| -> Result<(), DbError> {
            tx.create_catalog_item("Номенклатура", "", "B")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(db.catalog_items("Номенклатура").len(), 1);
    }

    fn sample_raw_store() -> RawTableStore {
        use crate::core::raw_store::{RawTable, RawValue};
        let mut store = RawTableStore::new();
        store.insert(RawTable {
            name: "Reference53".into(),
            schema_name: "Reference53".into(),
            kind: "N".into(),
            owner: String::new(),
            fields: vec!["ID".into(), "Code".into()],
            field_types: vec![
                vec!["R->Reference53".into()],
                vec!["S".into()],
            ],
            rows: vec![vec![
                RawValue::Guid([1; 16]),
                RawValue::String("001".into()),
            ]],
            prefixes: Vec::new(),
        });
        store
    }

    #[test]
    fn raw_tables_are_shared_by_clone_and_survive_transactions() {
        let mut db = demo_db();
        assert!(db.raw_tables().is_empty());
        assert!(db.raw_table("Reference53").is_none());
        db.set_raw_tables(sample_raw_store());
        assert_eq!(db.raw_tables().len(), 1);
        assert_eq!(db.raw_table("Reference53").unwrap().row_count(), 1);

        // Cloning Db (transaction/module snapshots) shares the store.
        let clone = db.clone();
        assert!(Arc::ptr_eq(&db.raw_tables, &clone.raw_tables));

        // Successful transaction keeps the raw tables.
        db.transaction(|tx| -> Result<(), DbError> {
            tx.create_catalog_item("Номенклатура", "", "A")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(db.raw_table("Reference53").unwrap().row_count(), 1);

        // Rolled-back transaction keeps the raw tables even if it mutated
        // them (copy-on-write) and restores the original store.
        let res: Result<(), DbError> = db.transaction(|tx| {
            tx.raw_tables_mut().clear();
            assert!(tx.raw_tables().is_empty());
            Err(DbError::Transaction("rollback".into()))
        });
        assert!(res.is_err());
        assert_eq!(db.raw_table("Reference53").unwrap().row_count(), 1);

        // Committed mutation through raw_tables_mut copies on write: the old
        // clone still sees the original table.
        let before = db.clone();
        assert!(Arc::ptr_eq(&db.raw_tables, &before.raw_tables));
        db.transaction(|tx| -> Result<(), DbError> {
            tx.raw_tables_mut().insert(RawTable {
                name: "AccumRg1".into(),
                schema_name: "AccumRg1".into(),
                kind: "N".into(),
                owner: String::new(),
                fields: vec!["ID".into()],
                field_types: vec![vec!["R->AccumRg1".into()]],
                rows: vec![vec![crate::core::raw_store::RawValue::Guid([2; 16])]],
                prefixes: Vec::new(),
            });
            Ok(())
        })
        .unwrap();
        assert_eq!(db.raw_tables().len(), 2);
        assert_eq!(before.raw_tables().len(), 1);
        assert_eq!(before.raw_table("Reference53").unwrap().row_count(), 1);
        assert!(before.raw_table("AccumRg1").is_none());
    }

    #[test]
    fn db_password_authentication_requires_password_when_set() {
        let mut db = db_with_users();
        db.rights_mut()
            .set_user_password("Клерк", "секрет")
            .unwrap();

        // Passwordless login is refused for a user with a password.
        assert!(matches!(
            db.authenticate("Клерк"),
            Err(DbError::AuthenticationFailed(_))
        ));
        assert_eq!(db.current_user(), None);
        // Wrong / empty password leaves the session unchanged.
        assert!(db.authenticate_with_password("Клерк", "неверный").is_err());
        assert!(db.authenticate_with_password("Клерк", "").is_err());
        assert_eq!(db.current_user(), None);

        // Correct password logs in (case-insensitive name, canonical stored).
        assert_eq!(
            db.authenticate_with_password("клерк", "секрет").unwrap(),
            "Клерк"
        );
        assert_eq!(db.current_user(), Some("Клерк"));
        db.logout();

        // Users without a password log in through both methods.
        assert!(db.authenticate("Читатель").is_ok());
        db.logout();
        assert!(db.authenticate_with_password("Читатель", "что угодно").is_ok());
        assert_eq!(db.current_user(), Some("Читатель"));

        // Disabled users fail even with the right password.
        db.rights_mut()
            .set_user_password("Уволенный", "секрет")
            .unwrap();
        db.logout();
        assert!(db.authenticate_with_password("Уволенный", "секрет").is_err());
        assert_eq!(db.current_user(), None);

        // Without registered users any name/password is accepted as before.
        let mut open = demo_db();
        assert_eq!(open.authenticate_with_password("Гость", "x").unwrap(), "Гость");
    }

    #[test]
    fn db_rls_filters_visible_catalog_items_and_documents() {
        use crate::meta::rights::{Role, User};
        let mut db = demo_db();
        db.create_catalog_item("Номенклатура", "", "Товар1").unwrap();
        db.create_catalog_item("Номенклатура", "", "Товар2").unwrap();
        db.save_document("Заказы", db.new_document("Заказы").unwrap())
            .unwrap();
        db.save_document("Заказы", db.new_document("Заказы").unwrap())
            .unwrap();

        let mut manager = RightsManager::new();
        let mut manager_role = Role::new("Менеджер");
        manager_role.grant_object("Номенклатура", Right::Read);
        manager_role.grant_object("Заказы", Right::Read);
        let mut observer = Role::new("Наблюдатель");
        observer.grant_object("Номенклатура", Right::Read);
        observer.grant_object("Заказы", Right::Read);
        let mut admin = Role::new("ПолныеПрава");
        admin.grant(Right::Administration);
        manager.add_role(manager_role).unwrap();
        manager.add_role(observer).unwrap();
        manager.add_role(admin).unwrap();
        manager
            .set_row_restriction("Менеджер", "Номенклатура", "Наименование = 'Товар1'")
            .unwrap();
        manager
            .set_row_restriction("Менеджер", "Заказы", "Номер = '00000001'")
            .unwrap();
        manager
            .add_user(User::new("Иванов").with_role("Менеджер"))
            .unwrap();
        manager
            .add_user(User::new("Петров").with_role("Наблюдатель"))
            .unwrap();
        manager
            .add_user(User::new("Админ").with_role("ПолныеПрава"))
            .unwrap();
        db.rights = manager;

        // No session user with configured users: fail-closed.
        assert!(db.row_access_denied());
        assert!(db.visible_catalog_items("Номенклатура").is_empty());
        assert!(db.visible_documents("Заказы").is_empty());

        // Manager sees only the allowed rows (typed storage).
        db.authenticate("Иванов").unwrap();
        assert!(!db.row_access_denied());
        assert_eq!(
            db.row_restrictions("Номенклатура"),
            vec!["Наименование = 'Товар1'".to_string()]
        );
        let items: Vec<&str> = db
            .visible_catalog_items("Номенклатура")
            .iter()
            .map(|i| i.description.as_str())
            .collect();
        assert_eq!(items, vec!["Товар1"]);
        let docs: Vec<&str> = db
            .visible_documents("Заказы")
            .iter()
            .map(|d| d.number.as_str())
            .collect();
        assert_eq!(docs, vec!["00000001"]);

        // Row predicate API (case-insensitive field names, fail-closed).
        let mut fields = BTreeMap::new();
        fields.insert("наименование".to_string(), Value::String("Товар1".into()));
        assert!(db.row_allowed("Номенклатура", &fields));
        fields.insert("наименование".to_string(), Value::String("Товар2".into()));
        assert!(!db.row_allowed("Номенклатура", &fields));
        let mut unknown = BTreeMap::new();
        unknown.insert("неизвестно".to_string(), Value::String("x".into()));
        assert!(!db.row_allowed("Номенклатура", &unknown));
        // An object without restrictions is unrestricted for this user.
        assert!(db.row_allowed("КурсыВалют", &unknown));

        // Another role without restrictions sees everything.
        db.logout();
        db.authenticate("Петров").unwrap();
        assert!(db.row_restrictions("Номенклатура").is_empty());
        assert_eq!(db.visible_catalog_items("Номенклатура").len(), 2);
        assert_eq!(db.visible_documents("Заказы").len(), 2);

        // Administrator sees everything.
        db.logout();
        db.authenticate("Админ").unwrap();
        assert!(db.row_restrictions("Номенклатура").is_empty());
        assert_eq!(db.visible_catalog_items("Номенклатура").len(), 2);
        assert_eq!(db.visible_documents("Заказы").len(), 2);

        // Switching back to the manager changes visibility again.
        db.logout();
        db.authenticate("Иванов").unwrap();
        assert_eq!(db.visible_catalog_items("Номенклатура").len(), 1);

        // Without registered users all rows are visible (demo compatibility).
        let mut open = demo_db();
        open.create_catalog_item("Номенклатура", "", "A").unwrap();
        assert_eq!(open.visible_catalog_items("Номенклатура").len(), 1);
        assert!(!open.row_access_denied());
    }

    #[test]
    fn db_rls_uses_session_parameters_and_templates() {
        use crate::meta::rights::{Role, User};
        let mut db = demo_db();
        db.create_catalog_item("Номенклатура", "", "Товар1").unwrap();
        db.create_catalog_item("Номенклатура", "", "Товар2").unwrap();

        let mut manager = RightsManager::new();
        let mut role = Role::new("Менеджер");
        role.grant_object("Номенклатура", Right::Read);
        manager.add_role(role).unwrap();
        manager
            .set_row_restriction(
                "Менеджер",
                "Номенклатура",
                "ГДЕ Наименование = &Товар И &Флаг",
            )
            .unwrap();
        manager
            .add_user(User::new("Иванов").with_role("Менеджер"))
            .unwrap();
        db.rights = manager;
        db.authenticate("Иванов").unwrap();

        // Parameters are not set: fail-closed (even with NOT/unknown fields).
        assert_eq!(db.visible_catalog_items("Номенклатура").len(), 0);
        assert_eq!(db.session_parameter("Товар"), None);

        // Setting parameters (case-insensitive, optional leading '&') opens
        // only the matching row.
        db.set_session_parameter("&Товар", Value::String("Товар2".into()));
        db.set_session_parameter("флаг", Value::Bool(true));
        assert_eq!(
            db.session_parameter("товар"),
            Some(Value::String("Товар2".into()))
        );
        let visible: Vec<&str> = db
            .visible_catalog_items("Номенклатура")
            .iter()
            .map(|i| i.description.as_str())
            .collect();
        assert_eq!(visible, vec!["Товар2"]);
        let mut fields = BTreeMap::new();
        fields.insert("наименование".to_string(), Value::String("Товар1".into()));
        assert!(!db.row_allowed("Номенклатура", &fields));
        fields.insert("наименование".to_string(), Value::String("Товар2".into()));
        assert!(db.row_allowed("Номенклатура", &fields));

        // A missing/removed parameter fails closed again.
        assert_eq!(
            db.remove_session_parameter("ТОВАР"),
            Some(Value::String("Товар2".into()))
        );
        assert_eq!(db.visible_catalog_items("Номенклатура").len(), 0);
        db.set_session_parameter("Товар", Value::String("Товар2".into()));
        db.set_session_parameter("Флаг", Value::Bool(false));
        assert_eq!(db.visible_catalog_items("Номенклатура").len(), 0);
        db.clear_session_parameters();
        assert!(db.session_parameters().is_empty());

        // Template scripts are expanded with registered templates/parameters.
        // The model API validates restrictions with `parse` (which rejects
        // template scripts), so attach the raw expression like CONFIG loading.
        db.set_rls_template(crate::meta::rights::RlsTemplate::from_signature(
            "ДляОбъекта(ПолеОбъекта)",
            "ГДЕ #ПолеОбъекта = &Товар",
        ));
        db.rights_mut()
            .role_mut("Менеджер")
            .unwrap()
            .restrictions
            .insert(
                "Номенклатура".into(),
                vec!["#ДляОбъекта(\"Наименование\")".into()],
            );
        db.set_session_parameter("Товар", Value::String("Товар1".into()));
        assert_eq!(db.visible_catalog_items("Номенклатура").len(), 1);
        // Unknown template remains fail-closed.
        db.rights_mut()
            .role_mut("Менеджер")
            .unwrap()
            .restrictions
            .insert(
                "Номенклатура".into(),
                vec!["#Неизвестный(\"x\")".into()],
            );
        db.clear_rls_templates();
        assert_eq!(db.visible_catalog_items("Номенклатура").len(), 0);
    }

    #[test]
    fn db_auto_wires_config_roles_restrictions_templates_and_user_params() {
        use crate::meta::rights::{RlsTemplate, User, RIGHT_GUID_READ};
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
            guid: "role-reader".into(),
            kind_code: 6,
            name: "Читатель".into(),
            synonym: "Читатель".into(),
        });
        let mut extras = HashMap::new();
        let mut restrictions = BTreeMap::new();
        restrictions.insert(
            "Менеджер".to_string(),
            vec!["#ДляОбъекта(\"Наименование\")".to_string()],
        );
        restrictions.insert(
            "Читатель".to_string(),
            vec!["ГДЕ Наименование = &ТекущийПользователь".to_string()],
        );
        extras.insert(
            "Номенклатура".to_string(),
            ObjectExtras {
                rights: vec![
                    RoleRights {
                        role_guid: "role-manager".into(),
                        role_name: "Менеджер".into(),
                        granted_rights: vec![RIGHT_GUID_READ.into()],
                    },
                    RoleRights {
                        role_guid: "role-reader".into(),
                        role_name: "Читатель".into(),
                        granted_rights: vec![RIGHT_GUID_READ.into()],
                    },
                ],
                row_restrictions: restrictions,
                ..Default::default()
            },
        );
        config.object_extras = extras;

        // Restrictions are wired by Db::new/from_configuration automatically;
        // templates are supplied through from_configuration_with_templates.
        let templates = [RlsTemplate::from_signature(
            "ДляОбъекта(ПолеОбъекта)",
            "#Если &Флаг #Тогда ГДЕ #ПолеОбъекта = &ТекущийПользователь #Иначе ГДЕ ЛОЖЬ #КонецЕсли",
        )];
        let mut db = Db::from_configuration_with_templates(config.clone(), templates.clone());
        assert_eq!(db.rls_templates().len(), 1);
        assert_eq!(
            db.rights().row_restrictions_for_role("Менеджер", "Номенклатура"),
            vec!["#ДляОбъекта(\"Наименование\")".to_string()]
        );
        db.create_catalog_item("Номенклатура", "", "Иванов").unwrap();
        db.create_catalog_item("Номенклатура", "", "Петров").unwrap();
        db.rights_mut()
            .add_user(User::new("Иванов").with_role("Менеджер"))
            .unwrap();
        db.rights_mut()
            .add_user(User::new("Петров").with_role("Читатель"))
            .unwrap();

        // Login publishes the standard user session parameters.
        db.authenticate("Иванов").unwrap();
        assert_eq!(
            db.session_parameter("&ТекущийПользователь"),
            Some(Value::String("Иванов".into()))
        );
        assert_eq!(
            db.session_parameter("АвторизованныйПользователь"),
            Some(Value::String("Иванов".into()))
        );
        // Template condition parameter is missing -> fail-closed.
        assert!(db.visible_catalog_items("Номенклатура").is_empty());
        db.set_session_parameter("Флаг", Value::Bool(true));
        let names: Vec<&str> = db
            .visible_catalog_items("Номенклатура")
            .iter()
            .map(|i| i.description.as_str())
            .collect();
        assert_eq!(names, vec!["Иванов"]);
        db.set_session_parameter("Флаг", Value::Bool(false));
        assert!(db.visible_catalog_items("Номенклатура").is_empty());
        db.set_session_parameter("Флаг", Value::Bool(true));

        // Plain restriction in another role uses &ТекущийПользователь directly.
        db.logout();
        assert_eq!(db.session_parameter("ТекущийПользователь"), None);
        db.authenticate("Петров").unwrap();
        assert_eq!(
            db.session_parameter("ТекущийПользователь"),
            Some(Value::String("Петров".into()))
        );
        let names: Vec<&str> = db
            .visible_catalog_items("Номенклатура")
            .iter()
            .map(|i| i.description.as_str())
            .collect();
        assert_eq!(names, vec!["Петров"]);
        // row_allowed API sees the same restriction.
        let mut fields = BTreeMap::new();
        fields.insert("наименование".to_string(), Value::String("Петров".into()));
        assert!(db.row_allowed("Номенклатура", &fields));
        fields.insert("наименование".to_string(), Value::String("Иванов".into()));
        assert!(!db.row_allowed("Номенклатура", &fields));

        // from_configuration keeps the same auto-wired restrictions (without
        // templates the template call stays fail-closed).
        let mut plain = Db::from_configuration(config);
        assert_eq!(
            plain.rights().row_restrictions_for_role("Читатель", "Номенклатура"),
            vec!["ГДЕ Наименование = &ТекущийПользователь".to_string()]
        );
        plain.create_catalog_item("Номенклатура", "", "Петров").unwrap();
        plain
            .rights_mut()
            .add_user(User::new("Петров").with_role("Читатель"))
            .unwrap();
        plain.authenticate("Петров").unwrap();
        assert_eq!(plain.visible_catalog_items("Номенклатура").len(), 1);
    }

    #[test]
    fn db_new_copies_configuration_role_rls_templates_and_applies_conflict_rule() {
        use crate::meta::rights::{RlsTemplate, User, RIGHT_GUID_READ};
        use crate::meta::{ConfigurationRlsTemplate, MetadataRef, ObjectExtras, RoleRights};
        use std::collections::HashMap;

        let role_template = |role_guid: &str, role_name: &str, name: &str, params: &[&str], body: &str| {
            ConfigurationRlsTemplate {
                role_guid: role_guid.into(),
                role_name: role_name.into(),
                signature: if params.is_empty() {
                    name.to_string()
                } else {
                    format!("{}({})", name, params.join(","))
                },
                name: name.to_string(),
                params: params.iter().map(|p| p.to_string()).collect(),
                body: body.to_string(),
            }
        };
        let config_with = |templates: Vec<ConfigurationRlsTemplate>| {
            let mut config = demo_configuration();
            config.metadata_refs.push(MetadataRef {
                guid: "role-manager".into(),
                kind_code: 6,
                name: "Менеджер".into(),
                synonym: "Менеджер".into(),
            });
            let mut restrictions = BTreeMap::new();
            restrictions.insert(
                "Менеджер".to_string(),
                vec!["#ДляОбъекта(\"Наименование\")".to_string()],
            );
            let mut extras = HashMap::new();
            extras.insert(
                "Номенклатура".to_string(),
                ObjectExtras {
                    rights: vec![RoleRights {
                        role_guid: "role-manager".into(),
                        role_name: "Менеджер".into(),
                        granted_rights: vec![RIGHT_GUID_READ.into()],
                    }],
                    row_restrictions: restrictions,
                    ..Default::default()
                },
            );
            config.object_extras = extras;
            config.set_rls_templates(templates);
            config
        };

        // Configuration-level templates are copied by Db::new/from_configuration
        // without any manual set_rls_templates call.
        let config = config_with(vec![role_template(
            "role-manager",
            "Менеджер",
            "ДляОбъекта",
            &["ПолеОбъекта"],
            "ГДЕ #ПолеОбъекта = &ТекущийПользователь",
        )]);
        let mut db = Db::from_configuration(config.clone());
        assert_eq!(
            db.rls_templates(),
            &[RlsTemplate::new(
                "ДляОбъекта",
                vec!["ПолеОбъекта".to_string()],
                "ГДЕ #ПолеОбъекта = &ТекущийПользователь"
            )]
        );
        db.create_catalog_item("Номенклатура", "", "Иванов").unwrap();
        db.create_catalog_item("Номенклатура", "", "Петров").unwrap();
        db.rights_mut()
            .add_user(User::new("Иванов").with_role("Менеджер"))
            .unwrap();
        db.authenticate("Иванов").unwrap();
        let names: Vec<&str> = db
            .visible_catalog_items("Номенклатура")
            .iter()
            .map(|i| i.description.as_str())
            .collect();
        assert_eq!(names, vec!["Иванов"]);
        let mut row = BTreeMap::new();
        row.insert("наименование".to_string(), Value::String("Иванов".into()));
        assert!(db.row_allowed("Номенклатура", &row));
        row.insert("наименование".to_string(), Value::String("Петров".into()));
        assert!(!db.row_allowed("Номенклатура", &row));

        // Clearing templates on a constructed db stays possible and is not
        // undone by later Db construction from the same configuration.
        let mut cleared = Db::new(config.clone());
        cleared.clear_rls_templates();
        assert!(cleared.rls_templates().is_empty());
        assert_eq!(Db::new(config).rls_templates().len(), 1);

        // Ambiguous same-named declarations (different bodies) are omitted;
        // identical duplicates are kept.
        let conflicting = config_with(vec![
            role_template("role-a", "РольА", "ДляОбъекта", &["ПолеОбъекта"], "ГДЕ ЛОЖЬ"),
            role_template(
                "role-b",
                "РольБ",
                "ДляОбъекта",
                &["ПолеОбъекта"],
                "ГДЕ Истина",
            ),
            role_template("role-a", "РольА", "Другой", &[], "ГДЕ Истина"),
            role_template("role-b", "РольБ", "Другой", &[], "ГДЕ Истина"),
        ]);
        let conflict_db = Db::new(conflicting);
        assert_eq!(
            conflict_db.rls_templates(),
            &[RlsTemplate::new("Другой", Vec::new(), "ГДЕ Истина")]
        );
    }

    #[test]
    fn cloned_db_shares_collections_until_write_and_isolates_changes() {
        let mut base = demo_db();
        base.create_catalog_item("Номенклатура", "001", "Base item").unwrap();
        let base_items = base.catalog_items("Номенклатура").len();
        let base_events = base.event_log.len();

        let mut fork = base.clone();
        assert!(base.catalogs.ptr_eq(&fork.catalogs));
        assert!(base.documents.ptr_eq(&fork.documents));
        assert!(base.registers.ptr_eq(&fork.registers));
        assert!(base.event_log.ptr_eq(&fork.event_log));
        assert!(base.catalogs.strong_count() >= 2);

        // Reading/estimating does not detach anything.
        let before = fork.estimated_exclusive_bytes();
        assert_eq!(fork.catalog_items("Номенклатура").len(), base_items);

        // First write copies only the touched collection (COW).
        fork.create_catalog_item("Номенклатура", "002", "Fork item").unwrap();
        assert!(!base.catalogs.ptr_eq(&fork.catalogs));
        assert_eq!(base.catalog_items("Номенклатура").len(), base_items);
        assert_eq!(fork.catalog_items("Номенклатура").len(), base_items + 1);
        assert!(base.documents.ptr_eq(&fork.documents));
        assert!(!base.event_log.ptr_eq(&fork.event_log));
        assert_eq!(base.event_log.len(), base_events);
        assert!(fork.estimated_exclusive_bytes() > before);
        assert!(base.estimated_memory_bytes() > 0);

        // A snapshot of the base never observes the fork's delta.
        assert!(!base
            .catalog_items("Номенклатура")
            .iter()
            .any(|i| i.description == "Fork item"));

        // Transactions on the fork keep the same COW isolation.
        let failed: Result<(), DbError> = fork.transaction(|tx| {
            tx.create_catalog_item("Номенклатура", "003", "Rolled back")?;
            Err(DbError::Transaction("rollback".into()))
        });
        assert!(failed.is_err());
        assert_eq!(fork.catalog_items("Номенклатура").len(), base_items + 1);
        assert_eq!(base.catalog_items("Номенклатура").len(), base_items);
    }

    fn over_allocated_text(text: &str, extra: usize) -> String {
        let mut s = String::with_capacity(text.len() + extra);
        s.push_str(text);
        s
    }

    #[test]
    fn compact_typed_storage_reclaims_slack_and_preserves_state() {
        let mut db = demo_db();
        db.create_catalog_item("Номенклатура", "001", "Item").unwrap();
        add_demo_information_register(&mut db);
        let mut record = InformationRecord {
            period: Some("15.01.2026 00:00:00".into()),
            recorder: None,
            dims: RowMap::new(),
            resources: RowMap::new(),
        };
        record.dims.insert(
            "Валюта".into(),
            Value::String(over_allocated_text("USD", 80)),
        );
        record
            .resources
            .insert("Курс".into(), Value::Number(10.5));
        db.write_information_record("КурсыВалют", record).unwrap();

        // Create spare capacity in the row vectors, strings and nested values
        // (loaders and snapshot readers leave such slack after push/append).
        db.catalogs
            .make_mut()
            .get_mut("Номенклатура")
            .unwrap()
            .reserve(32);
        db.information_registers
            .make_mut()
            .get_mut("КурсыВалют")
            .unwrap()
            .reserve(16);
        {
            let item = db.catalog_item_mut("Номенклатура", "001").unwrap();
            item.description.reserve(64);
            item.attrs.insert(
                "Комментарий".into(),
                Value::String(over_allocated_text("текст", 120)),
            );
            item.attrs.insert(
                "Список".into(),
                Value::Array({
                    let mut items = Vec::with_capacity(16);
                    items.push(Value::String(over_allocated_text("x", 40)));
                    items
                }),
            );
            item.tabular_rows_mut("Товары").reserve(16);
        }
        {
            let record = &mut db
                .information_registers
                .make_mut()
                .get_mut("КурсыВалют")
                .unwrap()[0];
            let period = record.period.as_mut().unwrap();
            period.reserve(64);
        }

        let before_snapshot = crate::core::snapshot::snapshot_data(&db).unwrap();
        let before_bytes = db.typed_memory_bytes();
        let freed = db.compact_typed_storage();
        let after_bytes = db.typed_memory_bytes();
        assert!(freed > 0, "compaction should release spare capacity");
        assert!(after_bytes < before_bytes);
        assert_eq!(
            crate::core::snapshot::snapshot_data(&db).unwrap(),
            before_snapshot,
            "compaction must not change persisted row content"
        );
        assert_eq!(
            db.catalog_item("Номенклатура", "001")
                .unwrap()
                .description,
            "Item"
        );
        let item = db.catalog_item("Номенклатура", "001").unwrap();
        assert_eq!(
            item.attrs.get("Комментарий"),
            Some(&Value::String("текст".to_string()))
        );
        let description = &item.description;
        assert_eq!(description.capacity(), description.len());
        let period = db.information_records("КурсыВалют")[0]
            .period
            .as_ref()
            .unwrap();
        assert_eq!(period.capacity(), period.len());
        assert_eq!(db.catalogs.get("Номенклатура").unwrap().capacity(), 1);
        assert_eq!(
            db.information_registers
                .get("КурсыВалют")
                .unwrap()
                .capacity(),
            1
        );
        // Compaction is idempotent once the slack is gone.
        assert_eq!(db.compact_typed_storage(), 0);
    }

    #[test]
    fn compact_typed_storage_skips_shared_collections() {
        let mut base = demo_db();
        base.create_catalog_item("Номенклатура", "001", "Base").unwrap();
        base.catalogs
            .make_mut()
            .get_mut("Номенклатура")
            .unwrap()
            .reserve(32);
        let mut fork = base.clone();
        assert!(base.catalogs.ptr_eq(&fork.catalogs));
        assert_eq!(fork.compact_typed_storage(), 0);
        assert!(
            base.catalogs.ptr_eq(&fork.catalogs),
            "compacting a fork must not trigger a copy-on-write clone"
        );
        assert!(base.catalogs.strong_count() >= 2);
    }

    #[test]
    fn typed_memory_bytes_tracks_rows_maps_and_nested_values() {
        let mut db = Db::new(demo_configuration());
        let empty = db.typed_memory_bytes();
        db.create_catalog_item("Номенклатура", "001", "Item").unwrap();
        let one_item = db.typed_memory_bytes();
        assert!(one_item > empty);
        let mut nested = Vec::with_capacity(256);
        nested.push(Value::String(over_allocated_text("payload", 200)));
        {
            let item = db.catalog_item_mut("Номенклатура", "001").unwrap();
            item.attrs.insert("Цена".into(), Value::Number(10.0));
            item.attrs.insert("Массив".into(), Value::Array(nested));
        }
        let with_attrs = db.typed_memory_bytes();
        assert!(with_attrs > one_item);
        db.catalog_item_mut("Номенклатура", "001")
            .unwrap()
            .attrs
            .remove("Массив");
        let after_remove = db.typed_memory_bytes();
        assert!(after_remove < with_attrs);

        add_demo_information_register(&mut db);
        let before_records = db.typed_memory_bytes();
        let mut record = InformationRecord {
            period: None,
            recorder: None,
            dims: RowMap::new(),
            resources: RowMap::new(),
        };
        record
            .dims
            .insert("Валюта".into(), Value::String("USD".into()));
        record.resources.insert("Курс".into(), Value::Number(1.0));
        db.write_information_record("КурсыВалют", record).unwrap();
        assert!(db.typed_memory_bytes() > before_records);
    }

    #[test]
    fn saved_document_rows_are_isolated_from_later_edits() {
        let mut db = demo_db();
        let mut doc = db.new_document("Заказы").unwrap();
        doc.number = "0001".into();
        doc.date = "15.12.2026 13:19:13".into();
        doc.attrs.insert(
            "Комментарий".into(),
            Value::String("initial".into()),
        );
        db.save_document("Заказы", doc).unwrap();
        assert_eq!(db.documents("Заказы").len(), 1);

        // Editing a clone of the stored document does not affect the stored row.
        let mut copy = db.document("Заказы", "0001").unwrap().clone();
        copy.attrs
            .insert("Комментарий".into(), Value::String("changed".into()));
        copy.tabular_rows_mut("Товары").push(TabularRow::new());
        let stored = db.document("Заказы", "0001").unwrap();
        assert_eq!(
            stored.attrs.get("Комментарий"),
            Some(&Value::String("initial".into()))
        );
        assert!(stored.tabular.is_empty());

        // Re-saving replaces the existing row without duplicating it.
        let mut updated = stored.clone();
        updated.attrs.insert(
            "Комментарий".into(),
            Value::String("updated".into()),
        );
        db.save_document("Заказы", updated).unwrap();
        assert_eq!(db.documents("Заказы").len(), 1);
        assert_eq!(
            db.document("Заказы", "0001")
                .unwrap()
                .attrs
                .get("Комментарий"),
            Some(&Value::String("updated".into()))
        );
    }
}
