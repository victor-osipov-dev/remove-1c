//! Query console helpers for the Configurator.
//!
//! The console executes a 1C query text against an in-memory [`Db`] built from
//! the current project model and/or the loaded session base, and turns the
//! result into a display-friendly table (strings per cell) for the GUI.
//!
//! Everything here is UI-free so it can be unit-tested without egui:
//! * [`resolve_query_db`] chooses/prepares the database for a query;
//! * [`execute_query_console`] runs the query and classifies errors;
//! * [`parse_query_params`] parses the console's `&Имя = значение` parameter
//!   line;
//! * [`QueryConsoleResult::to_table_text`] formats the table as TSV.
//!
//! Modeled semantics:
//! * errors are split into parse errors ([`QueryError::Syntax`]) and
//!   execution errors (unknown table/field, unsupported query);
//! * parameter values support strings (quoted or unquoted), numbers
//!   (dot or comma decimal separator), booleans (`Истина`/`Ложь`,
//!   `True`/`False`); dates/refs are passed as strings;
//! * cell values are rendered with [`Value::to_1c_string`] and control
//!   characters (newlines/tabs) are flattened to spaces so a row is one line.

use std::collections::BTreeMap;

use crate::apply_config;
use crate::core::{Db, Value};
use crate::query::{self, QueryError};

use super::model::ConfigModel;

/// Which database the query console runs against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QueryDbMode {
    /// Fresh in-memory database built from the project model only
    /// (`apply_config::enterprise_db`, no records).
    ProjectModel,
    /// The loaded session database as-is (includes its data, but not
    /// unsaved project model edits).
    SessionBase,
    /// A copy of the loaded session database with the project model merged
    /// on top (data is kept, new model objects are added). Default.
    #[default]
    BaseWithModel,
}

impl QueryDbMode {
    pub const ALL: [QueryDbMode; 3] = [
        QueryDbMode::BaseWithModel,
        QueryDbMode::SessionBase,
        QueryDbMode::ProjectModel,
    ];

    pub fn label(self) -> &'static str {
        match self {
            QueryDbMode::BaseWithModel => "База сеанса + модель проекта",
            QueryDbMode::SessionBase => "База сеанса (как загружена)",
            QueryDbMode::ProjectModel => "Модель проекта (новая пустая база)",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            QueryDbMode::BaseWithModel => {
                "Копия загруженной базы с наложенной моделью проекта (данные сохраняются, новые объекты добавляются)."
            }
            QueryDbMode::SessionBase => {
                "Текущая загруженная база без несохранённых правок модели проекта."
            }
            QueryDbMode::ProjectModel => {
                "Новая база только из модели проекта (apply_config::enterprise_db), без записей."
            }
        }
    }
}

/// Result of running a query in the console.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryConsoleOutcome {
    Success,
    ParseError,
    ExecutionError,
}

/// Console result: columns, formatted rows, row count and a human message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryConsoleResult {
    pub outcome: QueryConsoleOutcome,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub row_count: usize,
    pub message: String,
}

impl QueryConsoleResult {
    pub fn is_success(&self) -> bool {
        self.outcome == QueryConsoleOutcome::Success
    }

    pub fn success(columns: Vec<String>, rows: Vec<Vec<String>>) -> Self {
        let row_count = rows.len();
        let column_count = columns.len();
        QueryConsoleResult {
            outcome: QueryConsoleOutcome::Success,
            columns,
            rows,
            row_count,
            message: format!(
                "Запрос выполнен: строк {}, колонок {}",
                row_count, column_count
            ),
        }
    }

    pub fn parse_error(message: impl Into<String>) -> Self {
        let message = message.into();
        QueryConsoleResult {
            outcome: QueryConsoleOutcome::ParseError,
            columns: Vec::new(),
            rows: Vec::new(),
            row_count: 0,
            message,
        }
    }

    pub fn execution_error(message: impl Into<String>) -> Self {
        let message = message.into();
        QueryConsoleResult {
            outcome: QueryConsoleOutcome::ExecutionError,
            columns: Vec::new(),
            rows: Vec::new(),
            row_count: 0,
            message,
        }
    }

    /// Tab-separated table text (header line + data rows); errors render as
    /// their message. Used by the console's «Копировать» button and tests.
    pub fn to_table_text(&self) -> String {
        if !self.is_success() {
            return self.message.clone();
        }
        let mut out = String::new();
        out.push_str(&self.columns.join("\t"));
        for row in &self.rows {
            out.push('\n');
            out.push_str(&row.join("\t"));
        }
        out
    }
}

/// Formats a query cell value as one display-safe line.
pub fn format_query_cell(value: &Value) -> String {
    let raw = value.to_1c_string();
    raw.chars()
        .map(|c| match c {
            '\r' | '\n' | '\t' => ' ',
            other => other,
        })
        .collect()
}

/// Runs `query` against `db` with `params`, converting values and errors into
/// a console-friendly result. An empty/whitespace query is a parse error.
pub fn execute_query_console(
    db: &Db,
    query: &str,
    params: &BTreeMap<String, Value>,
) -> QueryConsoleResult {
    if query.trim().is_empty() {
        return QueryConsoleResult::parse_error("Запрос пуст");
    }
    match query::execute(db, query, params) {
        Ok(result) => {
            let columns = result.columns;
            let rows = result
                .rows
                .iter()
                .map(|row| row.iter().map(format_query_cell).collect())
                .collect();
            QueryConsoleResult::success(columns, rows)
        }
        Err(QueryError::Syntax(message)) => {
            QueryConsoleResult::parse_error(format!("Ошибка разбора запроса: {}", message))
        }
        Err(other) => {
            QueryConsoleResult::execution_error(format!("Ошибка выполнения запроса: {}", other))
        }
    }
}

/// Builds the database for a console run.
///
/// * [`QueryDbMode::ProjectModel`] requires a project model and creates a
///   fresh database with [`apply_config::enterprise_db`];
/// * [`QueryDbMode::SessionBase`] requires a loaded base and clones it;
/// * [`QueryDbMode::BaseWithModel`] requires a project model; it clones the
///   loaded base when present and merges the model with
///   [`apply_config::apply_model_merged`] (falls back to `enterprise_db` when
///   no base is loaded).
pub fn resolve_query_db(
    mode: QueryDbMode,
    model: Option<&ConfigModel>,
    base: Option<&Db>,
) -> Result<Db, String> {
    match mode {
        QueryDbMode::ProjectModel => {
            let model = model.ok_or_else(|| "Нет открытого проекта".to_string())?;
            apply_config::enterprise_db(model)
                .map_err(|e| format!("Не удалось применить модель проекта к базе: {}", e))
        }
        QueryDbMode::SessionBase => base
            .cloned()
            .ok_or_else(|| "Нет загруженной базы сеанса".to_string()),
        QueryDbMode::BaseWithModel => {
            let model = model.ok_or_else(|| "Нет открытого проекта".to_string())?;
            match base {
                Some(db) => {
                    let mut db = db.clone();
                    apply_config::apply_model_merged(model, &mut db)
                        .map_err(|e| format!("Не удалось наложить модель проекта на базу: {}", e))?;
                    Ok(db)
                }
                None => apply_config::enterprise_db(model).map_err(|e| {
                    format!("Не удалось применить модель проекта к базе: {}", e)
                }),
            }
        }
    }
}

/// Parses the console parameter line: `Имя = Значение` entries separated by
/// `;` or newlines (`&` before the name is optional). See the module docs for
/// the modeled value syntax.
pub fn parse_query_params(text: &str) -> Result<BTreeMap<String, Value>, String> {
    let mut params = BTreeMap::new();
    for raw in text.split(|c| c == ';' || c == '\n' || c == '\r') {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((name, value)) = entry.split_once('=') else {
            return Err(format!(
                "Параметр должен иметь вид «Имя = Значение»: «{}»",
                entry
            ));
        };
        let name = name.trim().trim_start_matches('&').trim();
        if name.is_empty() {
            return Err(format!("Пустое имя параметра: «{}»", entry));
        }
        params.insert(name.to_string(), parse_param_value(value.trim()));
    }
    Ok(params)
}

fn parse_param_value(text: &str) -> Value {
    if text.len() >= 2 {
        let bytes = text.as_bytes();
        let first = bytes[0] as char;
        let last = bytes[text.len() - 1] as char;
        if (first == '"' && last == '"') || (first == '\'' && last == '\'') {
            return Value::String(text[1..text.len() - 1].to_string());
        }
    }
    let lower = text.to_lowercase();
    match lower.as_str() {
        "истина" | "true" => return Value::Bool(true),
        "ложь" | "false" => return Value::Bool(false),
        _ => {}
    }
    if let Ok(n) = text.parse::<f64>() {
        return Value::Number(n);
    }
    if text.contains(',') {
        if let Ok(n) = text.replace(',', ".").parse::<f64>() {
            return Value::Number(n);
        }
    }
    Value::String(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::CatalogItem;
    use crate::meta::demo::demo_configuration;

    fn demo_model() -> ConfigModel {
        ConfigModel::from_configuration(&demo_configuration())
    }

    fn demo_base() -> Db {
        let model = demo_model();
        let mut db = apply_config::enterprise_db(&model).unwrap();
        let mut item = CatalogItem {
            code: "000000001".into(),
            description: "Демо-товар".into(),
            ..Default::default()
        };
        item.attrs
            .insert("Цена".into(), Value::Number(150.0));
        db.catalogs
            .entry("Номенклатура".into())
            .or_default()
            .push(item);
        db
    }

    #[test]
    fn console_runs_query_and_formats_table() {
        let model = demo_model();
        let db = demo_base();
        let res = execute_query_console(
            &db,
            "ВЫБРАТЬ Код, Наименование, Цена ИЗ Номенклатура",
            &BTreeMap::new(),
        );
        assert!(res.is_success(), "{}", res.message);
        assert_eq!(res.columns, vec!["Код", "Наименование", "Цена"]);
        assert_eq!(res.row_count, 1);
        assert_eq!(res.rows[0], vec!["000000001", "Демо-товар", "150"]);
        assert_eq!(res.message, "Запрос выполнен: строк 1, колонок 3");
        let text = res.to_table_text();
        assert_eq!(
            text,
            "Код\tНаименование\tЦена\n000000001\tДемо-товар\t150"
        );

        // Mode BaseWithModel keeps the base rows and merges the model.
        let merged = resolve_query_db(QueryDbMode::BaseWithModel, Some(&model), Some(&db)).unwrap();
        let again = execute_query_console(
            &merged,
            "ВЫБРАТЬ Наименование ИЗ Номенклатура",
            &BTreeMap::new(),
        );
        assert_eq!(again.row_count, 1);

        // Mode ProjectModel creates a fresh database without records.
        let fresh = resolve_query_db(QueryDbMode::ProjectModel, Some(&model), Some(&db)).unwrap();
        let empty = execute_query_console(
            &fresh,
            "ВЫБРАТЬ Наименование ИЗ Номенклатура",
            &BTreeMap::new(),
        );
        assert!(empty.is_success(), "{}", empty.message);
        assert_eq!(empty.row_count, 0);
        assert_eq!(empty.columns, vec!["Наименование"]);

        // Mode SessionBase returns a clone of the given base.
        let base_only =
            resolve_query_db(QueryDbMode::SessionBase, None, Some(&db)).unwrap();
        assert_eq!(base_only.catalogs["Номенклатура"].len(), 1);
    }

    #[test]
    fn console_reports_parse_and_execution_errors() {
        let model = demo_model();
        let db = resolve_query_db(QueryDbMode::ProjectModel, Some(&model), None).unwrap();

        let empty = execute_query_console(&db, "   \n", &BTreeMap::new());
        assert_eq!(empty.outcome, QueryConsoleOutcome::ParseError);
        assert_eq!(empty.message, "Запрос пуст");
        assert_eq!(empty.to_table_text(), "Запрос пуст");
        assert!(!empty.is_success());

        let syntax = execute_query_console(&db, "ВЫБРАТЬ ИЗ Заказы", &BTreeMap::new());
        assert_eq!(syntax.outcome, QueryConsoleOutcome::ParseError);
        assert!(
            syntax.message.starts_with("Ошибка разбора запроса:"),
            "{}",
            syntax.message
        );

        let table = execute_query_console(
            &db,
            "ВЫБРАТЬ Поле ИЗ НетТакойТаблицы",
            &BTreeMap::new(),
        );
        assert_eq!(table.outcome, QueryConsoleOutcome::ExecutionError);
        assert!(
            table.message.starts_with("Ошибка выполнения запроса:"),
            "{}",
            table.message
        );
        assert!(table.rows.is_empty());
        assert_eq!(table.row_count, 0);

        // Missing project model is reported clearly.
        let missing =
            resolve_query_db(QueryDbMode::ProjectModel, None, Some(&db)).unwrap_err();
        assert_eq!(missing, "Нет открытого проекта");
        let missing_base =
            resolve_query_db(QueryDbMode::SessionBase, Some(&model), None).unwrap_err();
        assert_eq!(missing_base, "Нет загруженной базы сеанса");
    }

    #[test]
    fn console_parameters_are_parsed_and_applied() {
        let params = parse_query_params(
            "&Мин = 100; Название = \"Демо-товар\"\nФлаг = Истина; Пусто = ''\nЦена = 12,5",
        )
        .unwrap();
        assert_eq!(params["Мин"], Value::Number(100.0));
        assert_eq!(params["Название"], Value::String("Демо-товар".into()));
        assert_eq!(params["Флаг"], Value::Bool(true));
        assert_eq!(params["Пусто"], Value::String(String::new()));
        assert_eq!(params["Цена"], Value::Number(12.5));
        assert!(parse_query_params("  ").unwrap().is_empty());
        assert!(parse_query_params("БезРавно").is_err());
        assert!(parse_query_params(" = 1").is_err());
        // Unquoted bare words become strings.
        assert_eq!(
            parse_query_params("Имя = Товар").unwrap()["Имя"],
            Value::String("Товар".into())
        );

        let db = demo_base();
        let res = execute_query_console(
            &db,
            "ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Цена >= &Мин",
            &params,
        );
        assert!(res.is_success(), "{}", res.message);
        assert_eq!(res.row_count, 1);
    }

    #[test]
    fn console_cells_flatten_control_characters() {
        assert_eq!(
            format_query_cell(&Value::String("строка 1\nстрока\t2".into())),
            "строка 1 строка 2"
        );
        assert_eq!(format_query_cell(&Value::Undefined), "");
        assert_eq!(format_query_cell(&Value::Bool(false)), "Нет");
        assert_eq!(format_query_cell(&Value::Number(1.5)), "1,5");
        assert_eq!(QueryDbMode::ALL.len(), 3);
        assert!(!QueryDbMode::BaseWithModel.label().is_empty());
    }
}
