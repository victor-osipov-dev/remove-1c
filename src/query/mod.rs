//! 1C query language engine.
//!
//! Self-contained lexer/parser/executor over `core::Db`. Sources: catalogs,
//! documents, document tabular sections, registers, register virtual tables
//! (`ОстаткиТоваров.Остатки[(Период)]` and
//! `ОстаткиТоваров.Обороты[(Начало, Конец, Периодичность)]`, also prefixed with
//! `РегистрНакопления.`/`AccumulationRegister.`) and information registers:
//! direct reads (`КурсыВалют`, `ИнформационныйРегистр.КурсыВалют`,
//! `InformationRegister.КурсыВалют`) and virtual slices
//! `КурсыВалют.СрезПоследних[(Период)]` / `.СрезПервых[(Период)]` (also
//! prefixed with `ИнформационныйРегистр.`/`InformationRegister.`, English
//! `SliceLast`/`SliceFirst`). Periodic information registers expose the
//! standard `Период` column first; a slice groups records by dimensions and
//! picks the latest record `<= Период` (or earliest `>= Период`) per group
//! with inclusive, optional bounds. Non-periodic registers have no `Период`
//! column, store records keyed by dimensions and reject a slice period
//! argument (modeled restriction). Supports INNER / LEFT / RIGHT / FULL joins
//! (including chained joins) plus comma-separated (cross) sources.
//! Turnover bounds are inclusive to the second and may be omitted
//! (`Обороты(, Конец)`). The optional third argument is the periodicity:
//! `Секунда`/`Минута`/`Час`/`День`/`Неделя`/`Декада`/`Месяц`/`Квартал`/
//! `Полугодие`/`Год` (English names accepted) buckets movements by calendar
//! period and exposes a `Период` column with the bucket start;
//! `Регистратор` groups by registrar and exposes a `Регистратор` column.
//! `Авто` is modeled as `Регистратор` (no register periodicity metadata yet).
//! `ОстаткиИОбороты(Начало, Конец[, Периодичность[, МетодДополнения]][, Условие])`
//! also supports calendar periodicity: each bucket (Секунда..Год) produces a
//! row with `Период` = bucket start, its own opening/closing balance and
//! receipt/expense/net turnover; buckets without movements are not emitted.
//! For balances-and-turnovers `Авто` is a modeled no-op (no `Период` column)
//! and `Регистратор` periodicity is an explicit `Unsupported` limitation.
//! The trailing condition argument (`Остатки(, Условие)`,
//! `Обороты(Начало, Конец, Периодичность, Условие)`) filters the result
//! rows by any expression over the virtual table columns. The same condition
//! argument is accepted by information-register slices
//! (`СрезПоследних(Период, Условие)`).
//! Supports `ВЫБРАТЬ`/`SELECT`, `РАЗРЕШЕННЫЕ`/`ALLOWED` (no-op),
//! `РАЗЛИЧНЫЕ`/`DISTINCT`, `ПЕРВЫЕ`/`TOP`, arithmetic,
//! `ВЫБОР ... КОГДА ... ТОГДА ... ИНАЧЕ ... КОНЕЦ`/`CASE` expressions,
//! scalar functions (`ЕСТЬNULL`/`ISNULL`/`COALESCE`, `ПРЕДСТАВЛЕНИЕ`,
//! `ТИПЗНАЧЕНИЯ`, `ПОДСТРОКА`, `ДЛИНАСТРОКИ`, `ВРЕГ`/`НРЕГ`, `СОКР*`,
//! `СТРНАЙТИ`, `СТРЗАМЕНИТЬ`, `ОКР`/`ЦЕЛ`/`АБС`, `МАКС`/`МИН`, `СТРОКА`,
//! `ЧИСЛО`, date parts, `ВЫРАЗИТЬ(... КАК Тип)`, `ЗНАЧЕНИЕ(...)`),
//! aggregates (`СУММА`/`SUM`, `КОЛИЧЕСТВО`/`COUNT`, `МАКСИМУМ`/`MAX`,
//! `МИНИМУМ`/`MIN`, `СРЕДНЕЕ`/`AVG`), `СГРУППИРОВАТЬ ПО`/
//! `GROUP BY`, `ИМЕЮЩИЕ`/`HAVING`, `ГДЕ`/`WHERE` (with `В`/`IN`,
//! `МЕЖДУ`/`BETWEEN`, `ПОДОБНО`/`LIKE`, `ЕСТЬ NULL`/`IS NULL`, negated infix
//! forms), `УПОРЯДОЧИТЬ ПО`/`ORDER BY` (fields, ordinals, arbitrary
//! expressions and output aliases inside expressions, also in grouped
//! queries), `АВТОУПОРЯДОЧИВАНИЕ`/`AUTOORDER`, and query packages with
//! temporary tables (`;`-separated statements, `ПОМЕСТИТЬ <Имя>`,
//! `УНИЧТОЖИТЬ <Имя>`, temp tables as sources; `execute` returns the last
//! SELECT result). The `ИТОГИ ... ПО ...` and `ИНДЕКСИРОВАТЬ ПО ...` clauses
//! are parsed and accepted as modeled no-ops (no extra result sets / indexes).
//! Sources may also be a table parameter `ИЗ &Имя` holding an array of row
//! structures/maps (or the name of a loaded temp/raw table). BSL
//! multiline-string markers `|`, line/block comments and empty lines are
//! ignored by the query lexer (`|` outside literals is whitespace).
//! Subqueries are supported as FROM/JOIN sources (`ИЗ (ВЫБРАТЬ ...) КАК П`,
//! nested arbitrarily) and in `В`/`IN` predicates (`... В (ВЫБРАТЬ ...)`,
//! including `НЕ В`); an IN subquery must return exactly one column.
//! Subqueries execute independently of the outer row (no correlated field
//! references; modeled restriction) but share query parameters.
//! Strings compare case-sensitively (modeled restriction); dates compare
//! chronologically by parsed date key; LIKE/ПОДОБНО is case-insensitive
//! (including Cyrillic). Predicates follow 1C/SQL three-valued logic: unknown
//! results are `Value::Null` (`NULL = NULL` and `NULL = Неопределено` yield
//! NULL, `НЕ NULL`/`NULL И ИСТИНА`/`NULL ИЛИ ЛОЖЬ` yield NULL while
//! `NULL И ЛОЖЬ` is false and `NULL ИЛИ ИСТИНА` is true). WHERE/HAVING/JOIN ON
//! accept only definite true; `ПРЕДСТАВЛЕНИЕ(NULL)` returns NULL;
//! `ЕСТЬ NULL` is true only for SQL NULL (not `Неопределено`). String
//! functions (`ДЛИНАСТРОКИ`, `ВРЕГ`/`НРЕГ`, `СОКР*`, `СТРНАЙТИ`,
//! `СТРЗАМЕНИТЬ`, `ПОДСТРОКА`) propagate a NULL argument as NULL;
//! `СТРОКА(NULL)` is an empty string.
//!
//! ## Raw `.dt` tables
//!
//! Any table stored in [`Db::raw_tables`] can be queried directly:
//! `ИЗ Reference53`, `ИЗ Document56_VT57`, `ИЗ VT57` (short schema name of a
//! sub-table), `ИЗ Document56.VT57` (owner + sub-table) or with the explicit
//! `raw.` / `сырые.` prefix (`ИЗ raw.Reference53`, `ИЗ сырые.Document56.VT57`).
//! Modeled objects (catalogs, documents, accumulation/information registers)
//! keep priority: their names resolve to the typed storage first; raw table
//! names are a fallback. Field names come from `RawTable::fields`; sub-table
//! prefix values (parent reference and service columns) are exposed as
//! `_Prefix1`, `_Prefix2`, ... when present. Source fields can be qualified
//! by the table name, schema name, `Owner.VT` or the query alias. Raw rows
//! feed the same pipeline as modeled rows, so WHERE/ORDER/GROUP/HAVING/JOIN/
//! subqueries/aggregates/UNION all work. `RawValue` conversion: `Null` ->
//! `Value::Null` (matched by `ЕСТЬ NULL`), `Bool`/`Number`/`String`/`Date`
//! map directly, `Guid`/`Bytes` -> lowercase hex string,
//! `Ref { table, id }` -> `Value::Ref(Ref::new(table, hex(id)))` (empty id ->
//! `Value::Undefined`), `List` (composite/generic reference fields) -> a
//! single non-null item is unwrapped, `[tag, GUID|bytes]` becomes a reference
//! with an empty object name, other lists become a comma-joined string.
//!
//! ## Metadata object names and mapped fields
//!
//! Every 1C source kind can be addressed with its Russian or English prefix
//! followed by the metadata object name, or by the bare object name:
//! `Справочник.X`/`Catalog.X`, `Документ.X`/`Document.X`,
//! `ЖурналДокументов.X`/`DocumentJournal.X`,
//! `БизнесПроцесс.X`/`BusinessProcess.X`, `Задача.X`/`Task.X`,
//! `РегистрНакопления.X`/`AccumulationRegister.X`,
//! `РегистрСведений.X`/`ИнформационныйРегистр.X`/`InformationRegister.X`,
//! `РегистрБухгалтерии.X`/`AccountingRegister.X`,
//! `РегистрРасчета.X`/`CalculationRegister.X`,
//! `ПланСчетов.X`/`ChartOfAccounts.X`,
//! `ПланВидовХарактеристик.X`/`ChartOfCharacteristicTypes.X`,
//! `ПланВидовРасчета.X`/`ChartOfCalculationTypes.X`,
//! `ПланОбмена.X`/`ExchangePlan.X`, `Последовательность.X`/`Sequence.X`,
//! `КритерийОтбора.X`/`FilterCriterion.X`,
//! `ВнешнийИсточник.X`/`ExternalDataSource.X`, `Константа.X`/`Constant.X`,
//! `Перечисление.X`/`Enumeration.X`. Fields can be qualified by the object
//! name, alias or the full prefixed name (`Справочник.X.Поле`).
//!
//! For object kinds without typed storage the source comes from
//! [`crate::meta::Configuration::object_tables`] (filled by the `.dt` loaders
//! from `DBSchema`/`DBNames`/`*.si`/CONFIG attribute GUIDs): the raw table is
//! exposed under metadata names. Standard fields (`ID` -> `Ссылка`, `Code` ->
//! `Код`, `Description` -> `Наименование`, `Marked` -> `ПометкаУдаления`,
//! `Number` -> `Номер`, `Date_Time` -> `Дата`, `Posted` -> `Проведен`,
//! `Period` -> `Период`, `Recorder` -> `Регистратор` with alias `Recorder`,
//! `Active` -> `Активность` with alias `Active`) and metadata attributes /
//! dimensions / resources map `FldNNN` -> attribute name. Unmapped raw fields
//! keep their raw names (`Fld999`, `AccountDt`, ...). A mapped table absent
//! from `RawTableStore` yields a zero-row source with the mapped columns.
//! Tabular sections of mapped objects (`Документ.X.Товары`,
//! `ПланВидовХарактеристик.X.Диапазон`, `X.Товары`) read the mapped raw
//! sub-table (`Document56_VT57`): attributes use metadata names, the row
//! number becomes `НомерСтроки`, and the owner reference prefix becomes
//! `Ссылка` (remaining prefixes stay `_PrefixN`). Typed document tabular
//! storage still wins when it has rows.
//!
//! Accounting registers also have typed storage: when
//! [`crate::core::Db::accounting_entries`] has records for the object, a
//! direct query (`РегистрБухгалтерии.X`/`AccountingRegister.X`/bare name)
//! reads them with the standard fields `Период`, `Регистратор`,
//! `НомерСтроки`, `СчетДт`, `СчетКт`, `СубконтоДт` (array or `Null`),
//! `СубконтоКт` and metadata dimensions/resources. With no typed records
//! the mapped raw table is used as before; virtual accounting tables always
//! read the raw mapped table.
//!
//! ## New virtual tables
//!
//! Accounting registers (`РегистрБухгалтерии.X`/`AccountingRegister.X`,
//! real layout `AccRg...`: `AccountDt`/`AccountCt`, `ValueDt1..N`/`ValueCt1..N`,
//! numeric resources with optional `...Dt`/`...Ct` pairs):
//! * `Остатки(Период[, Условие])` -> `Счет`, `Субконто1..N`,
//!   `<Ресурс>Остаток` (balance = debit - credit up to the period).
//! * `Обороты(Начало, Конец[, Авто[, Условие]])` -> `Счет`, `Субконто1..N`,
//!   `<Ресурс>Оборот` (= ОборотДт + ОборотКт), `<Ресурс>ОборотДт`,
//!   `<Ресурс>ОборотКт`.
//! * `ОстаткиИОбороты(Начало, Конец[, Авто[, МетодДополнения][, Условие]])`
//!   -> `Счет`, `Субконто1..N`, `<Ресурс>ОстатокНачало`,
//!   `<Ресурс>ОстатокКонец`, `<Ресурс>Остаток` (= end balance),
//!   `<Ресурс>Оборот`, `<Ресурс>ОборотДт`, `<Ресурс>ОборотКт`.
//! * `ОборотыДтКт(Начало, Конец[, Авто][, Условие])` -> modeled
//!   correspondence rows grouped by `(СчетДт, СчетКт, СубконтоДт*, СубконтоКт*)`
//!   with `<Ресурс>Оборот` (= ОборотДт + ОборотКт), `<Ресурс>ОборотДт`,
//!   `<Ресурс>ОборотКт`.
//! * `ДвиженияССубконто(Начало, Конец[, Авто][, Условие])` -> modeled
//!   `Счет`, `Субконто1..N`, `<Ресурс>Оборот`, `<Ресурс>ОборотДт`,
//!   `<Ресурс>ОборотКт` (same grouping as `Обороты`).
//! Each raw posting produces a debit movement (AccountDt + ValueDt* +
//! resource `...Dt` or single fields) and a credit movement (AccountCt +
//! ValueCt* + `...Ct` or single fields); rows with `Active = Ложь` are
//! skipped. Subconto values are the `ValueDtN`/`ValueCtN` cells (the kind
//! fields `KindDtN`/`KindCtN` are not exposed). Limitations: explicit
//! periodicity other than `Авто` is rejected with `Unsupported` (modeled
//! limitation), `Авто` is not `Регистратор` grouping, and the addition-method
//! argument of `ОстаткиИОбороты` is accepted as a no-op. Condition arguments
//! are validated against the virtual table columns and filter result rows.
//! The four-argument form of `ОстаткиИОбороты` treats its 4th argument as the
//! condition when the 5th is omitted.
//!
//! Calculation registers (`РегистрРасчета.X`/`CalculationRegister.X`, real
//! layout `CRg...`): dimensions = non-numeric mapped attributes, resources =
//! numeric mapped attributes (`Storno = Истина` negates, `Active = Ложь`
//! rows are skipped). `Остатки(Период)` -> dimensions +
//! `<Ресурс>Остаток`; `Обороты(Начало, Конец)` -> dimensions +
//! `<Ресурс>Оборот`; `ОстаткиИОбороты(Начало, Конец)` -> dimensions +
//! `<Ресурс>ОстатокНачало`, `<Ресурс>ОстатокКонец`, `<Ресурс>Остаток`,
//! `<Ресурс>Оборот`. `ДанныеГрафика` and `БазаНачисления` return modeled
//! schedule/base rows; `ФактическийПериодДействия(Условие)` exposes active
//! typed calculation-register records with `ПериодДействия*` fields (the
//! displacement recalculation of action periods is not modeled yet).
//! `БазовыеДанные` and other unknown calculation virtual tables remain
//! explicit `Unsupported` errors.
//!
//! Sequences (`Последовательность.X`/`Sequence.X`, real layout `Seq...` with
//! `Period`/`Recorder`): direct read exposes `Период`, `Регистратор` and the
//! mapped dimensions; `ГраницыПоследовательности([Период])`/`Boundaries`
//! returns the same rows filtered by `Период <= bound` when a period argument
//! is given. Other virtual tables of sequences are explicit errors.
//!
//! Charts of accounts/characteristic/calculation types, exchange plans,
//! document journals, business processes, tasks, constants and enumerations
//! are read directly from their mapped raw tables; they have no virtual
//! tables. `FilterCriterion` and `ExternalDataSource` have no data table in
//! 1C and are not mapped (queries by object name return `UnknownTable`).

mod lexer;
pub(crate) mod parser;
mod exec;
pub mod dcs;
pub mod builder;
pub mod com;
pub mod constructor;
pub mod external;

use crate::core::{Db, Value};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryError {
    Syntax(String),
    UnknownTable(String),
    UnknownField(String),
    Unsupported(String),
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryError::Syntax(s) => write!(f, "query syntax error: {}", s),
            QueryError::UnknownTable(s) => write!(f, "unknown table: {}", s),
            QueryError::UnknownField(s) => write!(f, "unknown field: {}", s),
            QueryError::Unsupported(s) => write!(f, "unsupported query: {}", s),
        }
    }
}

impl std::error::Error for QueryError {}

#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

impl QueryResult {
    /// Case-insensitive lookup of an output column index.
    pub fn column_index(&self, name: &str) -> Option<usize> {
        let wanted = name.to_lowercase();
        self.columns
            .iter()
            .position(|c| c.to_lowercase() == wanted)
    }
}

/// Parse and execute a 1C query (or a `;`-separated query package with
/// temporary tables) against `db`.
///
/// A package runs its statements in order; `ПОМЕСТИТЬ` stores a result in a
/// temporary table visible to later statements, `УНИЧТОЖИТЬ` removes it, and
/// the result of the last SELECT statement is returned.
pub fn execute(
    db: &Db,
    query: &str,
    params: &BTreeMap<String, Value>,
) -> Result<QueryResult, QueryError> {
    let statements = parser::parse_package(query)?;
    exec::execute_package(db, &statements, params)
}

/// Executes a query package and returns the result of every `ВЫБРАТЬ`
/// statement in order (1C `Запрос.ВыполнитьПакет()`).
pub fn execute_all(
    db: &Db,
    query: &str,
    params: &BTreeMap<String, Value>,
) -> Result<Vec<QueryResult>, QueryError> {
    let statements = parser::parse_package(query)?;
    exec::execute_package_all(db, &statements, params)
}

/// Executes a parsed query package, returning both the results and the
/// schemas (column names) of temporary tables present at the end.
pub(crate) fn execute_statements_with_temps(
    db: &Db,
    statements: &[parser::Statement],
    params: &BTreeMap<String, Value>,
) -> Result<(Vec<QueryResult>, BTreeMap<String, Vec<String>>), QueryError> {
    exec::execute_package_all_with_temps(db, statements, params)
}

/// Executes a parsed package starting from existing temporary-table state.
pub(crate) fn execute_statements_with_state(
    db: &Db,
    statements: &[parser::Statement],
    params: &BTreeMap<String, Value>,
    initial_temps: &BTreeMap<String, QueryResult>,
) -> Result<(Vec<QueryResult>, BTreeMap<String, QueryResult>), QueryError> {
    exec::execute_package_all_with_state(db, statements, params, initial_temps)
}

/// Checks the syntax of a query (or query package) without executing it.
pub fn check_syntax(query: &str) -> Result<(), QueryError> {
    parser::parse_package(query).map(|_| ())
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_w26;
