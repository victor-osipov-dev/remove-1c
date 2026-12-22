//! Data composition system (СКД) slice 1.
//!
//! A [`CompositionSchema`] combines one query dataset with composition
//! settings (field selection, filter, order, grouping and aggregates) and
//! executes it against [`Db`]. The report pipeline is:
//!
//! 1. run the dataset query through the query engine;
//! 2. keep rows matching the filter;
//! 3. when no grouping is configured, output the selected detail fields in
//!    the requested order;
//! 4. when grouping is configured, output one row per group with aggregate
//!    values, plus an optional grand-total row.
//!
//! [`compose`] applies the settings to an already executed [`QueryResult`],
//! which keeps the report logic testable without a database.
//!
//! Calculated-field expressions support arithmetic (`+ - * /`, unary minus),
//! string concatenation with `+`, parentheses, field names, string literals,
//! comparisons (`= <> < > <= >=`), logical `И`/`ИЛИ`/`НЕ` (`AND`/`OR`/`NOT`),
//! `ВЫБОР КОГДА ... ТОГДА ... ИНАЧЕ ... КОНЕЦ`/`CASE`, and functions
//! (`ЕСТЬNULL`/`ISNULL`/`COALESCE`, `ПРЕДСТАВЛЕНИЕ`, `СТРОКА`, `ЧИСЛО`,
//! `ПОДСТРОКА`, `ДЛИНАСТРОКИ`, `ВРЕГ`/`НРЕГ`, `СОКР*`, `ОКР`, `ЦЕЛ`, `АБС`,
//! `МАКС`, `МИН`). Filter/order resolve against dataset columns including
//! calculated fields; ORDER BY also works on dataset fields that are not in
//! the output field selection.
//!
//! Modeled restrictions: one query dataset per schema, no nested groups or
//! chart settings yet; filter/order/group names resolve case-insensitively
//! against the dataset columns, unknown names are skipped. The dataset query
//! may read raw `.dt` tables (`Reference53`, `raw.Document56_VT57`) just like
//! modeled objects, and may be a query package with temporary tables.

use super::{execute, QueryError, QueryResult};
use crate::core::{Db, Value};
use crate::meta::{Configuration, DcsTemplateDef};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

/// The single query dataset of a schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryDataSet {
    pub name: String,
    pub query: String,
}

impl QueryDataSet {
    pub fn new(name: impl Into<String>, query: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            query: query.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDirection {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderItem {
    pub field: String,
    pub direction: SortDirection,
}

impl OrderItem {
    pub fn asc(field: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            direction: SortDirection::Asc,
        }
    }

    pub fn desc(field: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            direction: SortDirection::Desc,
        }
    }
}

/// Filter comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    /// Substring match for strings (case-insensitive).
    Contains,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FilterItem {
    pub field: String,
    pub comparison: Comparison,
    pub value: Value,
}

impl FilterItem {
    pub fn new(field: impl Into<String>, comparison: Comparison, value: Value) -> Self {
        Self {
            field: field.into(),
            comparison,
            value,
        }
    }
}

/// Aggregate function of a grouping row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateOp {
    Sum,
    Count,
    Max,
    Min,
    Avg,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aggregate {
    pub field: String,
    pub op: AggregateOp,
    /// Output column name.
    pub alias: String,
}

impl Aggregate {
    pub fn new(field: impl Into<String>, op: AggregateOp, alias: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            op,
            alias: alias.into(),
        }
    }
}

/// Calculated field: a column computed from the dataset fields with a small
/// arithmetic expression (`"Цена * Количество"`, `"Наименование + \" (архив)\""`).
///
/// Supported: numbers, string literals in double quotes, field names
/// (case-insensitive), `+ - * /`, unary minus and parentheses. `+` concatenates
/// strings. An unknown field or a division by zero yields `Неопределено`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalculatedField {
    pub name: String,
    pub expression: String,
}

impl CalculatedField {
    pub fn new(name: impl Into<String>, expression: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            expression: expression.into(),
        }
    }
}

/// Composition settings applied to the dataset result.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    /// Detail field names in output order; empty means every dataset column.
    pub fields: Vec<String>,
    pub filter: Vec<FilterItem>,
    pub order: Vec<OrderItem>,
    /// Grouping fields; empty means detail output.
    pub grouping: Vec<String>,
    /// Aggregates computed per group (and for the grand total).
    pub aggregates: Vec<Aggregate>,
    /// Append a grand-total row after the groups.
    pub include_totals: bool,
    /// Columns computed before filtering/grouping; they can be used everywhere.
    pub calculated_fields: Vec<CalculatedField>,
}

/// Composed report output.
#[derive(Debug, Clone, PartialEq)]
pub struct CompositionResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

impl CompositionResult {
    /// Case-insensitive lookup of an output column index.
    pub fn column_index(&self, name: &str) -> Option<usize> {
        let wanted = name.to_lowercase();
        self.columns
            .iter()
            .position(|c| c.to_lowercase() == wanted)
    }
}

/// A data composition schema: one query dataset plus settings.
#[derive(Debug, Clone, PartialEq)]
pub struct CompositionSchema {
    pub name: String,
    pub data_set: QueryDataSet,
    pub settings: Settings,
}

impl CompositionSchema {
    pub fn new(name: impl Into<String>, query: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            data_set: QueryDataSet::new("Набор данных", query),
            settings: Settings::default(),
        }
    }

    /// Runs the dataset query and composes the report.
    pub fn execute(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
    ) -> Result<CompositionResult, QueryError> {
        let data = execute(db, &self.data_set.query, params)?;
        Ok(compose(&data, &self.settings))
    }
}

/// Applies composition settings to an executed query result.
pub fn compose(data: &QueryResult, settings: &Settings) -> CompositionResult {
    let extended = extend(data, &settings.calculated_fields);
    let data = &extended;
    let columns = &data.columns;
    let filtered: Vec<&Vec<Value>> = data
        .rows
        .iter()
        .filter(|row| {
            settings
                .filter
                .iter()
                .all(|item| matches_filter(row, columns, item))
        })
        .collect();

    if settings.grouping.is_empty() {
        return compose_detail(&filtered, columns, settings);
    }
    compose_groups(&filtered, columns, settings)
}

fn compose_detail(
    rows: &[&Vec<Value>],
    columns: &[String],
    settings: &Settings,
) -> CompositionResult {
    let selected: Vec<(String, usize)> = if settings.fields.is_empty() {
        columns
            .iter()
            .enumerate()
            .map(|(index, name)| (name.clone(), index))
            .collect()
    } else {
        settings
            .fields
            .iter()
            .filter_map(|name| {
                field_index(columns, name).map(|index| (columns[index].clone(), index))
            })
            .collect()
    };

    let out_columns: Vec<String> = selected.iter().map(|(name, _)| name.clone()).collect();
    let mut ordered: Vec<&Vec<Value>> = rows.to_vec();
    // ORDER BY resolves against all dataset/calculated fields, even ones
    // that are not included in the output field selection.
    if !settings.order.is_empty() {
        ordered.sort_by(|a, b| compare_rows(a, b, columns, &settings.order));
    }
    let out_rows: Vec<Vec<Value>> = ordered
        .iter()
        .map(|row| selected.iter().map(|(_, index)| row[*index].clone()).collect())
        .collect();
    CompositionResult {
        columns: out_columns,
        rows: out_rows,
    }
}

fn compose_groups(
    rows: &[&Vec<Value>],
    columns: &[String],
    settings: &Settings,
) -> CompositionResult {
    let group_fields: Vec<(String, usize)> = settings
        .grouping
        .iter()
        .filter_map(|name| field_index(columns, name).map(|index| (columns[index].clone(), index)))
        .collect();

    let mut groups: BTreeMap<Vec<String>, (Vec<Value>, Vec<&Vec<Value>>)> = BTreeMap::new();
    for row in rows {
        let values: Vec<Value> = group_fields
            .iter()
            .map(|(_, index)| row[*index].clone())
            .collect();
        let key: Vec<String> = values.iter().map(presentation).collect();
        groups
            .entry(key)
            .or_insert_with(|| (values, Vec::new()))
            .1
            .push(row);
    }

    let mut out_columns: Vec<String> = group_fields.iter().map(|(name, _)| name.clone()).collect();
    out_columns.extend(settings.aggregates.iter().map(|a| a.alias.clone()));

    let mut out_rows: Vec<Vec<Value>> = Vec::new();
    for (_, (values, group_rows)) in groups {
        let mut row = values;
        for aggregate in &settings.aggregates {
            row.push(aggregate_value(aggregate, &group_rows, columns));
        }
        out_rows.push(row);
    }
    out_rows.sort_by(|a, b| compare_rows(a, b, &out_columns, &settings.order));

    if settings.include_totals {
        let mut row: Vec<Value> = group_fields
            .iter()
            .map(|_| Value::String(String::new()))
            .collect();
        for aggregate in &settings.aggregates {
            row.push(aggregate_value(aggregate, rows, columns));
        }
        out_rows.push(row);
    }

    CompositionResult {
        columns: out_columns,
        rows: out_rows,
    }
}

fn field_index(columns: &[String], name: &str) -> Option<usize> {
    let wanted = name.to_lowercase();
    columns.iter().position(|c| c.to_lowercase() == wanted)
}

fn matches_filter(row: &[Value], columns: &[String], item: &FilterItem) -> bool {
    let Some(index) = field_index(columns, &item.field) else {
        return false;
    };
    let value = &row[index];
    match item.comparison {
        Comparison::Eq => values_equal(value, &item.value),
        Comparison::Ne => !values_equal(value, &item.value),
        Comparison::Contains => match (value, &item.value) {
            (Value::String(text), Value::String(pattern)) => {
                text.to_lowercase().contains(&pattern.to_lowercase())
            }
            _ => false,
        },
        comparison => compare_values(value, &item.value)
            .map(|ordering| match comparison {
                Comparison::Lt => ordering == Ordering::Less,
                Comparison::Le => ordering != Ordering::Greater,
                Comparison::Gt => ordering == Ordering::Greater,
                Comparison::Ge => ordering != Ordering::Less,
                _ => false,
            })
            .unwrap_or(false),
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    a == b || compare_values(a, b) == Some(Ordering::Equal)
}

/// Compares simple 1C values; `None` for incomparable pairs.
fn compare_values(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.partial_cmp(y),
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Date(x), Value::Date(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        (Value::Ref(x), Value::Ref(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

fn compare_rows(
    a: &[Value],
    b: &[Value],
    columns: &[String],
    order: &[OrderItem],
) -> Ordering {
    for item in order {
        let Some(index) = field_index(columns, &item.field) else {
            continue;
        };
        let ordering = compare_values(&a[index], &b[index]).unwrap_or(Ordering::Equal);
        let ordering = if item.direction == SortDirection::Desc {
            ordering.reverse()
        } else {
            ordering
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    Ordering::Equal
}

fn aggregate_value(aggregate: &Aggregate, rows: &[&Vec<Value>], columns: &[String]) -> Value {
    if aggregate.op == AggregateOp::Count {
        return Value::Number(rows.len() as f64);
    }
    let Some(index) = field_index(columns, &aggregate.field) else {
        return Value::Undefined;
    };
    let values = rows.iter().map(|row| &row[index]);
    match aggregate.op {
        AggregateOp::Sum => Value::Number(values.filter_map(number).sum()),
        AggregateOp::Avg => {
            let numbers: Vec<f64> = values.filter_map(number).collect();
            if numbers.is_empty() {
                Value::Undefined
            } else {
                Value::Number(numbers.iter().sum::<f64>() / numbers.len() as f64)
            }
        }
        AggregateOp::Max => values
            .cloned()
            .reduce(|best, value| {
                if compare_values(&value, &best) == Some(Ordering::Greater) {
                    value
                } else {
                    best
                }
            })
            .unwrap_or(Value::Undefined),
        AggregateOp::Min => values
            .cloned()
            .reduce(|best, value| {
                if compare_values(&value, &best) == Some(Ordering::Less) {
                    value
                } else {
                    best
                }
            })
            .unwrap_or(Value::Undefined),
        AggregateOp::Count => unreachable!("handled above"),
    }
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => Some(*n),
        _ => None,
    }
}

/// Stable text key for grouping by arbitrary values.
fn presentation(value: &Value) -> String {
    match value {
        Value::Undefined => String::new(),
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => format!("{}", n),
        Value::String(s) => s.clone(),
        Value::Date(d) => d.clone(),
        Value::Ref(r) => r.to_string(),
        other => format!("{:?}", other),
    }
}

// ---------------------------------------------------------------------------
// Calculated fields
// ---------------------------------------------------------------------------

/// Adds calculated columns to the dataset; later fields see earlier ones.
fn extend(data: &QueryResult, calculated: &[CalculatedField]) -> QueryResult {
    if calculated.is_empty() {
        return data.clone();
    }
    let mut columns = data.columns.clone();
    columns.extend(calculated.iter().map(|field| field.name.clone()));
    let rows = data
        .rows
        .iter()
        .map(|row| {
            let mut values = row.clone();
            let mut known = data.columns.clone();
            for field in calculated {
                let value =
                    eval_expression(&field.expression, &known, &values).unwrap_or(Value::Undefined);
                known.push(field.name.clone());
                values.push(value);
            }
            values
        })
        .collect();
    QueryResult { columns, rows }
}

fn eval_expression(expression: &str, columns: &[String], values: &[Value]) -> Option<Value> {
    let mut parser = ExpressionParser {
        chars: expression.chars().collect(),
        pos: 0,
        columns,
        values,
    };
    let value = parser.parse_or()?;
    parser.skip_ws();
    if parser.pos == parser.chars.len() {
        Some(value)
    } else {
        None
    }
}

struct ExpressionParser<'a> {
    chars: Vec<char>,
    pos: usize,
    columns: &'a [String],
    values: &'a [Value],
}

impl ExpressionParser<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek();
        if ch.is_some() {
            self.pos += 1;
        }
        ch
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(c) if c.is_whitespace()) {
            self.pos += 1;
        }
    }

    /// Peeks a whole word (case-insensitive Russian/English) at the current
    /// position without consuming it.
    fn peek_word(&self, words: &[&str]) -> bool {
        let mut pos = self.pos;
        while matches!(self.chars.get(pos), Some(c) if c.is_whitespace()) {
            pos += 1;
        }
        let start = pos;
        while matches!(self.chars.get(pos), Some(c) if c.is_alphanumeric() || *c == '_') {
            pos += 1;
        }
        if pos == start {
            return false;
        }
        let word: String = self.chars[start..pos].iter().collect();
        let lower = word.to_lowercase();
        words.iter().any(|w| *w == lower)
    }

    fn eat_word(&mut self, words: &[&str]) -> bool {
        if !self.peek_word(words) {
            return false;
        }
        self.skip_ws();
        while matches!(self.peek(), Some(c) if c.is_alphanumeric() || c == '_') {
            self.pos += 1;
        }
        true
    }

    fn parse_or(&mut self) -> Option<Value> {
        let mut left = self.parse_and()?;
        while self.eat_word(&["или", "or"]) {
            let right = self.parse_and()?;
            left = Value::Bool(value_truthy(&left) || value_truthy(&right));
        }
        Some(left)
    }

    fn parse_and(&mut self) -> Option<Value> {
        let mut left = self.parse_not()?;
        while self.eat_word(&["и", "and"]) {
            let right = self.parse_not()?;
            left = Value::Bool(value_truthy(&left) && value_truthy(&right));
        }
        Some(left)
    }

    fn parse_not(&mut self) -> Option<Value> {
        if self.eat_word(&["не", "not"]) {
            let value = self.parse_not()?;
            return Some(Value::Bool(!value_truthy(&value)));
        }
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> Option<Value> {
        let mut left = self.parse_sum()?;
        loop {
            self.skip_ws();
            let op = if self.starts_with("<>") || self.starts_with("!=") {
                self.pos += 2;
                "ne"
            } else if self.starts_with("<=") {
                self.pos += 2;
                "le"
            } else if self.starts_with(">=") {
                self.pos += 2;
                "ge"
            } else if self.starts_with("=") {
                self.pos += 1;
                "eq"
            } else if self.starts_with("<") {
                self.pos += 1;
                "lt"
            } else if self.starts_with(">") {
                self.pos += 1;
                "gt"
            } else {
                break;
            };
            let right = self.parse_sum()?;
            let result = match op {
                "eq" => values_equal_dcs(&left, &right),
                "ne" => !values_equal_dcs(&left, &right),
                "lt" => compare_dcs(&left, &right) == Some(Ordering::Less),
                "gt" => compare_dcs(&left, &right) == Some(Ordering::Greater),
                "le" => matches!(
                    compare_dcs(&left, &right),
                    Some(Ordering::Less | Ordering::Equal)
                ),
                "ge" => matches!(
                    compare_dcs(&left, &right),
                    Some(Ordering::Greater | Ordering::Equal)
                ),
                _ => false,
            };
            left = Value::Bool(result);
        }
        Some(left)
    }

    fn starts_with(&self, text: &str) -> bool {
        let mut pos = self.pos;
        for expected in text.chars() {
            match self.chars.get(pos) {
                Some(c) if *c == expected => pos += 1,
                _ => return false,
            }
        }
        true
    }

    fn parse_sum(&mut self) -> Option<Value> {
        let mut left = self.parse_product()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some('+') => {
                    self.bump();
                    left = add_values(&left, &self.parse_product()?)?;
                }
                Some('-') => {
                    self.bump();
                    left = subtract_values(&left, &self.parse_product()?)?;
                }
                _ => return Some(left),
            }
        }
    }

    fn parse_product(&mut self) -> Option<Value> {
        let mut left = self.parse_unary()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some('*') => {
                    self.bump();
                    let right = self.parse_unary()?;
                    left = Value::Number(as_number(&left)? * as_number(&right)?);
                }
                Some('/') => {
                    self.bump();
                    let right = self.parse_unary()?;
                    let divisor = as_number(&right)?;
                    if divisor == 0.0 {
                        return None;
                    }
                    left = Value::Number(as_number(&left)? / divisor);
                }
                _ => return Some(left),
            }
        }
    }

    fn parse_unary(&mut self) -> Option<Value> {
        self.skip_ws();
        if self.peek() == Some('-') {
            self.bump();
            return Some(Value::Number(-as_number(&self.parse_unary()?)?));
        }
        if self.peek() == Some('+') {
            self.bump();
            return self.parse_unary();
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Option<Value> {
        self.skip_ws();
        match self.peek()? {
            '(' => {
                self.bump();
                let value = self.parse_or()?;
                self.skip_ws();
                if self.bump()? != ')' {
                    return None;
                }
                Some(value)
            }
            '"' => {
                self.bump();
                let mut text = String::new();
                loop {
                    match self.bump()? {
                        '"' if self.peek() == Some('"') => {
                            self.bump();
                            text.push('"');
                        }
                        '"' => break,
                        ch => text.push(ch),
                    }
                }
                Some(Value::String(text))
            }
            ch if ch.is_ascii_digit() || ch == '.' => {
                let mut text = String::new();
                while matches!(self.peek(), Some(c) if c.is_ascii_digit() || c == '.') {
                    text.push(self.bump().expect("peeked"));
                }
                text.parse::<f64>().ok().map(Value::Number)
            }
            ch if ch.is_alphabetic() || ch == '_' => {
                let mut name = String::new();
                while matches!(self.peek(), Some(c) if c.is_alphanumeric() || c == '_') {
                    name.push(self.bump().expect("peeked"));
                }
                let lower = name.to_lowercase();
                match lower.as_str() {
                    "истина" | "true" => return Some(Value::Bool(true)),
                    "ложь" | "false" => return Some(Value::Bool(false)),
                    "неопределено" | "undefined" => return Some(Value::Undefined),
                    "null" => return Some(Value::Null),
                    "выбор" | "case" => return self.parse_case(),
                    _ => {}
                }
                self.skip_ws();
                if self.peek() == Some('(') {
                    self.bump();
                    let mut args = Vec::new();
                    self.skip_ws();
                    if self.peek() != Some(')') {
                        loop {
                            args.push(self.parse_or()?);
                            self.skip_ws();
                            if self.peek() == Some(',') {
                                self.bump();
                                continue;
                            }
                            break;
                        }
                    }
                    self.skip_ws();
                    if self.bump()? != ')' {
                        return None;
                    }
                    return eval_dcs_function(&lower, &args);
                }
                if let Some(index) = field_index(self.columns, &name) {
                    self.values.get(index).cloned()
                } else {
                    Some(Value::Undefined)
                }
            }
            _ => None,
        }
    }

    fn parse_case(&mut self) -> Option<Value> {
        if !self.eat_word(&["когда", "when"]) {
            return None;
        }
        let mut branches: Vec<(bool, Value)> = Vec::new();
        loop {
            let cond = self.parse_or()?;
            if !self.eat_word(&["тогда", "then"]) {
                return None;
            }
            let value = self.parse_or()?;
            branches.push((value_truthy(&cond), value));
            if self.eat_word(&["когда", "when"]) {
                continue;
            }
            break;
        }
        let else_value = if self.eat_word(&["иначе", "else"]) {
            Some(self.parse_or()?)
        } else {
            None
        };
        if !self.eat_word(&["конец", "end"]) {
            return None;
        }
        for (matched, value) in branches {
            if matched {
                return Some(value);
            }
        }
        Some(else_value.unwrap_or(Value::Null))
    }
}

fn value_truthy(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => *n != 0.0,
        Value::String(s) => !s.is_empty(),
        Value::Date(s) => !s.is_empty(),
        Value::Ref(r) => !r.key.is_empty(),
        _ => true,
    }
}

fn compare_dcs(a: &Value, b: &Value) -> Option<Ordering> {
    if matches!(a, Value::Undefined | Value::Null) || matches!(b, Value::Undefined | Value::Null) {
        return None;
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.partial_cmp(y),
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        (Value::Date(x), Value::Date(y)) => Some(x.cmp(y)),
        (Value::Ref(x), Value::Ref(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

fn values_equal_dcs(a: &Value, b: &Value) -> bool {
    a == b || compare_dcs(a, b) == Some(Ordering::Equal)
}

fn dcs_as_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => Some(*n),
        Value::String(s) => s.trim().replace(',', ".").parse::<f64>().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// Functions accepted in calculated-field expressions (`ЕСТЬNULL`,
/// `ПРЕДСТАВЛЕНИЕ`, `ПОДСТРОКА`, string/math helpers).
fn eval_dcs_function(name: &str, args: &[Value]) -> Option<Value> {
    match name {
        "естьnull" | "isnull" | "coalesce" | "nvl" | "естьнулл" => Some(
            args.iter()
                .find(|v| !matches!(v, Value::Undefined | Value::Null))
                .cloned()
                .unwrap_or(Value::Null),
        ),
        "представление" | "presentation" => {
            Some(Value::String(args.first().map(presentation)?))
        }
        "строка" | "string" => Some(Value::String(
            args.first().map(|v| v.to_1c_string())?,
        )),
        "число" | "number" => {
            let n = args.first().and_then(dcs_as_number)?;
            Some(Value::Number(n))
        }
        "подстрока" | "substring" => {
            let text = args.first().map(|v| v.to_1c_string())?;
            let start = args.get(1).and_then(dcs_as_number).unwrap_or(1.0);
            let chars: Vec<char> = text.chars().collect();
            let start_idx = if start < 1.0 {
                0
            } else {
                (start as usize).saturating_sub(1).min(chars.len())
            };
            let result = if let Some(len) = args.get(2).and_then(dcs_as_number) {
                let len = if len <= 0.0 { 0 } else { len as usize };
                let end = start_idx.saturating_add(len).min(chars.len());
                chars[start_idx..end].iter().collect()
            } else {
                chars[start_idx..].iter().collect()
            };
            Some(Value::String(result))
        }
        "длинастроки" | "strlen" | "length" | "длина" => {
            let v = args.first()?;
            Some(Value::Number(v.to_1c_string().chars().count() as f64))
        }
        "врег" | "upper" | "uppercase" => {
            Some(Value::String(args.first()?.to_1c_string().to_uppercase()))
        }
        "нрег" | "lower" | "lowercase" => {
            Some(Value::String(args.first()?.to_1c_string().to_lowercase()))
        }
        "сокрл" | "ltrim" => {
            Some(Value::String(args.first()?.to_1c_string().trim_start().to_string()))
        }
        "сокрп" | "rtrim" => {
            Some(Value::String(args.first()?.to_1c_string().trim_end().to_string()))
        }
        "сокр" | "trim" => {
            Some(Value::String(args.first()?.to_1c_string().trim().to_string()))
        }
        "окр" | "round" => {
            let n = args.first().and_then(dcs_as_number)?;
            let digits = args.get(1).and_then(dcs_as_number).unwrap_or(0.0) as i32;
            let factor = 10f64.powi(digits);
            Some(Value::Number((n * factor).round() / factor))
        }
        "цел" | "int" | "trunc" => {
            let n = args.first().and_then(dcs_as_number)?;
            Some(Value::Number(n.trunc()))
        }
        "абс" | "abs" => {
            let n = args.first().and_then(dcs_as_number)?;
            Some(Value::Number(n.abs()))
        }
        "макс" | "max" | "мин" | "min" => {
            let want_min = matches!(name, "мин" | "min");
            let mut best: Option<Value> = None;
            for value in args {
                if matches!(value, Value::Undefined | Value::Null) {
                    continue;
                }
                match &best {
                    None => best = Some(value.clone()),
                    Some(cur) => {
                        let take = match compare_values(value, cur) {
                            Some(Ordering::Less) => want_min,
                            Some(Ordering::Greater) => !want_min,
                            _ => false,
                        };
                        if take {
                            best = Some(value.clone());
                        }
                    }
                }
            }
            Some(best.unwrap_or(Value::Undefined))
        }
        _ => None,
    }
}

fn add_values(a: &Value, b: &Value) -> Option<Value> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => Some(Value::Number(x + y)),
        (Value::String(x), other) => Some(Value::String(format!("{}{}", x, other.to_1c_string()))),
        (other, Value::String(y)) => Some(Value::String(format!("{}{}", other.to_1c_string(), y))),
        _ => None,
    }
}

fn subtract_values(a: &Value, b: &Value) -> Option<Value> {
    Some(Value::Number(as_number(a)? - as_number(b)?))
}

fn as_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => Some(*n),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Nested groupings
// ---------------------------------------------------------------------------

/// One grouping level of a hierarchical report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupLevel {
    pub fields: Vec<String>,
    pub aggregates: Vec<Aggregate>,
}

impl GroupLevel {
    pub fn new(fields: Vec<String>) -> Self {
        Self {
            fields,
            aggregates: Vec::new(),
        }
    }

    pub fn with_aggregates(mut self, aggregates: Vec<Aggregate>) -> Self {
        self.aggregates = aggregates;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HierarchyRowKind {
    Detail,
    Group,
    Total,
}

/// One row of a hierarchical composition: a detail row, a group header with
/// subtotals, or the grand-total row.
#[derive(Debug, Clone, PartialEq)]
pub struct HierarchyRow {
    pub kind: HierarchyRowKind,
    /// Grouping level (0 for detail and total rows).
    pub level: usize,
    /// Named values: dataset fields for details, group field values and
    /// aggregate aliases for group/total rows.
    pub cells: BTreeMap<String, Value>,
}

/// Hierarchical composition output (groups in pre-order, then their details).
#[derive(Debug, Clone, PartialEq)]
pub struct HierarchyResult {
    pub columns: Vec<String>,
    pub rows: Vec<HierarchyRow>,
}

impl HierarchyResult {
    pub fn column_index(&self, name: &str) -> Option<usize> {
        let wanted = name.to_lowercase();
        self.columns
            .iter()
            .position(|c| c.to_lowercase() == wanted)
    }

    pub fn group_rows(&self) -> impl Iterator<Item = &HierarchyRow> {
        self.rows
            .iter()
            .filter(|row| row.kind == HierarchyRowKind::Group)
    }
}

/// Composes a hierarchical report: for every level, a group header with that
/// level's aggregates followed by its nested groups/details. `include_totals`
/// appends a grand-total row with the first level's aggregates.
pub fn compose_hierarchy(
    data: &QueryResult,
    levels: &[GroupLevel],
    order: &[OrderItem],
    include_totals: bool,
) -> HierarchyResult {
    let records: Vec<&Vec<Value>> = data.rows.iter().collect();
    let mut columns = data.columns.clone();
    for level in levels {
        for aggregate in &level.aggregates {
            if !columns
                .iter()
                .any(|column| column.eq_ignore_ascii_case(&aggregate.alias))
            {
                columns.push(aggregate.alias.clone());
            }
        }
    }

    let mut rows = Vec::new();
    walk_levels(&records, &data.columns, levels, order, 0, &[], &mut rows);

    if include_totals {
        if let Some(first) = levels.first() {
            let mut cells = BTreeMap::new();
            for aggregate in &first.aggregates {
                cells.insert(
                    aggregate.alias.clone(),
                    aggregate_value(aggregate, &records, &data.columns),
                );
            }
            rows.push(HierarchyRow {
                kind: HierarchyRowKind::Total,
                level: 0,
                cells,
            });
        }
    }

    HierarchyResult { columns, rows }
}

fn walk_levels(
    records: &[&Vec<Value>],
    columns: &[String],
    levels: &[GroupLevel],
    order: &[OrderItem],
    level: usize,
    parent: &[(String, Value)],
    out: &mut Vec<HierarchyRow>,
) {
    if level >= levels.len() {
        let mut details: Vec<Vec<Value>> = records.iter().map(|row| (*row).clone()).collect();
        details.sort_by(|a, b| compare_rows(a, b, columns, order));
        for values in details {
            out.push(HierarchyRow {
                kind: HierarchyRowKind::Detail,
                level,
                cells: columns.iter().cloned().zip(values).collect(),
            });
        }
        return;
    }

    let fields: Vec<(String, usize)> = levels[level]
        .fields
        .iter()
        .filter_map(|name| field_index(columns, name).map(|index| (columns[index].clone(), index)))
        .collect();
    let mut groups: BTreeMap<Vec<String>, (Vec<(String, Value)>, Vec<&Vec<Value>>)> = BTreeMap::new();
    for &record in records {
        let mut values = parent.to_vec();
        for (name, index) in &fields {
            values.push((name.clone(), record[*index].clone()));
        }
        let key: Vec<String> = values.iter().map(|(_, value)| presentation(value)).collect();
        groups
            .entry(key)
            .or_insert_with(|| (values, Vec::new()))
            .1
            .push(record);
    }

    for (_, (values, group_records)) in groups {
        let mut cells: BTreeMap<String, Value> = values.iter().cloned().collect();
        for aggregate in &levels[level].aggregates {
            cells.insert(
                aggregate.alias.clone(),
                aggregate_value(aggregate, &group_records, columns),
            );
        }
        out.push(HierarchyRow {
            kind: HierarchyRowKind::Group,
            level,
            cells,
        });
        walk_levels(
            &group_records,
            columns,
            levels,
            order,
            level + 1,
            &values,
            out,
        );
    }
}

// ---------------------------------------------------------------------------
// Data composition schema (СКД) XML model and parser
// ---------------------------------------------------------------------------

/// Kind of a DCS data set decoded from `dataSet xsi:type="…"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataSetKind {
    Query,
    Object,
    Union,
    Other(String),
}

/// One field declared in a DCS data set (`field` element).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataSetField {
    /// Field path used by settings (`dataPath`), e.g. `Номенклатура.Артикул`.
    pub data_path: String,
    /// Query alias (`field`), normally the result column name.
    pub field: String,
    pub title: Option<String>,
    pub dimension: bool,
    pub resource: bool,
}

/// One `dataSet` of a DCS schema. Only a query data set (`DataSetQuery`) can
/// be executed by this engine; other kinds are preserved for inspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataSetDef {
    pub name: String,
    pub kind: DataSetKind,
    pub data_source: String,
    pub object_name: Option<String>,
    pub query: Option<String>,
    pub fields: Vec<DataSetField>,
}

/// `calculatedField` element of a DCS schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalculatedFieldDef {
    pub data_path: String,
    pub expression: String,
}

/// `totalField` (resource aggregate) element of a DCS schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TotalFieldDef {
    pub data_path: String,
    pub expression: String,
}

/// `parameter` element of a DCS schema.
#[derive(Debug, Clone, PartialEq)]
pub struct ParameterDef {
    pub name: String,
    pub title: Option<String>,
    pub default_value: Option<Value>,
    pub value_type: Option<String>,
    pub use_restriction: Option<bool>,
}

/// Parsed `SchemaFile/dataCompositionSchema` document.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DcsSchema {
    pub name: String,
    pub data_sources: Vec<String>,
    pub data_sets: Vec<DataSetDef>,
    pub calculated_fields: Vec<CalculatedFieldDef>,
    pub total_fields: Vec<TotalFieldDef>,
    pub parameters: Vec<ParameterDef>,
    /// Names of the declared `<settingsVariant>` entries, in order. Settings
    /// documents in the resource correspond to them one-to-one by index.
    pub variant_names: Vec<String>,
}

/// Settings decoded from one `<Settings>` variant document, linked to the
/// existing composition [`Settings`] plus the richer grouping levels.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedSettings {
    pub settings: Settings,
    /// Nested grouping levels from `StructureItemGroup`/`StructureItemTable`
    /// (`settings.grouping` holds the first level).
    pub group_levels: Vec<Vec<String>>,
    /// The settings contain an automatic selection item (`SelectedItemAuto`).
    pub selection_auto: bool,
    /// Simple scalar values from `dataParameters` (settings parameter values).
    pub data_parameters: BTreeMap<String, Value>,
}

/// A data composition report: parsed schema plus the raw `<Settings>` XML
/// documents of its variants.
#[derive(Debug, Clone, PartialEq)]
pub struct DcsReport {
    pub guid: String,
    pub name: String,
    pub synonym: String,
    pub schema: DcsSchema,
    pub settings_xml: Vec<String>,
}

/// Error of parsing or executing a data composition schema.
#[derive(Debug, Clone, PartialEq)]
pub enum DcsError {
    /// The XML document is malformed or has no expected root element.
    InvalidXml(String),
    /// The template has no schema XML document at all.
    NoSchema(String),
    /// The schema uses a feature outside the supported execution slice
    /// (no query data set, unknown settings variant, ...).
    Unsupported(String),
    /// The data set query failed in the query engine.
    Query(QueryError),
}

impl fmt::Display for DcsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DcsError::InvalidXml(message) => write!(f, "СКД: некорректный XML: {}", message),
            DcsError::NoSchema(message) => write!(f, "СКД: схема не найдена: {}", message),
            DcsError::Unsupported(message) => write!(f, "СКД: не поддерживается: {}", message),
            DcsError::Query(error) => write!(f, "СКД: ошибка запроса: {}", error),
        }
    }
}

impl std::error::Error for DcsError {}

impl From<QueryError> for DcsError {
    fn from(error: QueryError) -> Self {
        DcsError::Query(error)
    }
}

#[derive(Debug, Clone)]
enum XmlChild {
    Element(XmlNode),
    Text(String),
}

#[derive(Debug, Clone, Default)]
struct XmlNode {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlChild>,
}

impl XmlNode {
    fn local(&self) -> &str {
        self.name.rsplit(':').next().unwrap_or(&self.name)
    }

    fn is(&self, name: &str) -> bool {
        self.local().eq_ignore_ascii_case(name)
    }

    fn child(&self, name: &str) -> Option<&XmlNode> {
        self.children.iter().find_map(|child| match child {
            XmlChild::Element(node) if node.is(name) => Some(node),
            _ => None,
        })
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlNode> + 'a {
        self.children.iter().filter_map(move |child| match child {
            XmlChild::Element(node) if node.is(name) => Some(node),
            _ => None,
        })
    }

    fn attr_local(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(key, _)| {
                key.eq_ignore_ascii_case(name)
                    || key
                        .rsplit(':')
                        .next()
                        .map(|local| local.eq_ignore_ascii_case(name))
                        .unwrap_or(false)
            })
            .map(|(_, value)| value.as_str())
    }

    fn direct_text(&self) -> String {
        let mut out = String::new();
        for child in &self.children {
            if let XmlChild::Text(text) = child {
                out.push_str(text);
            }
        }
        out
    }

    fn all_text(&self) -> String {
        let mut out = String::new();
        for child in &self.children {
            match child {
                XmlChild::Text(text) => out.push_str(text),
                XmlChild::Element(node) => out.push_str(&node.all_text()),
            }
        }
        out
    }

    fn text(&self) -> String {
        self.all_text().trim().to_string()
    }
}

fn decode_xml_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        if let Some(end) = after.find(';').filter(|end| *end <= 12) {
            let entity = &after[1..end];
            let decoded = match entity {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

/// Minimal fail-closed XML reader for DCS schema/settings documents.
fn parse_xml_document(text: &str) -> Result<XmlNode, DcsError> {
    let text = text.trim_start_matches('\u{feff}');
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut stack: Vec<XmlNode> = Vec::new();
    let mut root: Option<XmlNode> = None;
    let invalid = |message: &str| DcsError::InvalidXml(message.to_string());
    while pos < len {
        if bytes[pos] != b'<' {
            let start = pos;
            while pos < len && bytes[pos] != b'<' {
                pos += 1;
            }
            let raw = &text[start..pos];
            if !raw.trim().is_empty() {
                match stack.last_mut() {
                    Some(parent) => parent
                        .children
                        .push(XmlChild::Text(decode_xml_entities(raw))),
                    None if root.is_some() => return Err(invalid("text after root element")),
                    None => return Err(invalid("text before root element")),
                }
            }
            continue;
        }
        if text[pos..].starts_with("<!--") {
            let end = text[pos + 4..]
                .find("-->")
                .ok_or_else(|| invalid("unterminated comment"))?;
            pos = pos + 4 + end + 3;
            continue;
        }
        if text[pos..].starts_with("<![CDATA[") {
            let end = text[pos + 9..]
                .find("]]>")
                .ok_or_else(|| invalid("unterminated CDATA section"))?;
            let content = &text[pos + 9..pos + 9 + end];
            match stack.last_mut() {
                Some(parent) => parent.children.push(XmlChild::Text(content.to_string())),
                None => return Err(invalid("CDATA outside root element")),
            }
            pos = pos + 9 + end + 3;
            continue;
        }
        if text[pos..].starts_with("<?") {
            let end = text[pos + 2..]
                .find("?>")
                .ok_or_else(|| invalid("unterminated processing instruction"))?;
            pos = pos + 2 + end + 2;
            continue;
        }
        if text[pos..].starts_with("<!") {
            let end = text[pos + 2..]
                .find('>')
                .ok_or_else(|| invalid("unterminated declaration"))?;
            pos = pos + 2 + end + 1;
            continue;
        }
        if text[pos..].starts_with("</") {
            let start = pos + 2;
            let end = text[start..]
                .find('>')
                .ok_or_else(|| invalid("unterminated closing tag"))?;
            let name = text[start..start + end].trim();
            let Some(open) = stack.pop() else {
                return Err(invalid("unexpected closing tag"));
            };
            if !open.name.eq_ignore_ascii_case(name) {
                return Err(DcsError::InvalidXml(format!(
                    "mismatched closing tag: expected {}, got {}",
                    open.name, name
                )));
            }
            if let Some(parent) = stack.last_mut() {
                parent.children.push(XmlChild::Element(open));
            } else if root.is_none() {
                root = Some(open);
            } else {
                return Err(invalid("multiple root elements"));
            }
            pos = start + end + 1;
            continue;
        }
        let mut p = pos + 1;
        let name_start = p;
        while p < len
            && !matches!(bytes[p], b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'>')
        {
            p += 1;
        }
        if p == name_start {
            return Err(invalid("empty tag name"));
        }
        let name = text[name_start..p].to_string();
        let mut attrs: Vec<(String, String)> = Vec::new();
        let mut self_closing = false;
        loop {
            while p < len && matches!(bytes[p], b' ' | b'\t' | b'\r' | b'\n') {
                p += 1;
            }
            if p >= len {
                return Err(invalid("unterminated tag"));
            }
            if bytes[p] == b'>' {
                p += 1;
                break;
            }
            if bytes[p] == b'/' {
                if bytes.get(p + 1) != Some(&b'>') {
                    return Err(invalid("malformed self-closing tag"));
                }
                self_closing = true;
                p += 2;
                break;
            }
            let attr_start = p;
            while p < len
                && !matches!(bytes[p], b' ' | b'\t' | b'\r' | b'\n' | b'=' | b'/' | b'>')
            {
                p += 1;
            }
            if p == attr_start {
                return Err(invalid("malformed attribute"));
            }
            let attr_name = text[attr_start..p].to_string();
            while p < len && matches!(bytes[p], b' ' | b'\t' | b'\r' | b'\n') {
                p += 1;
            }
            if p >= len || bytes[p] != b'=' {
                return Err(invalid("attribute without value"));
            }
            p += 1;
            while p < len && matches!(bytes[p], b' ' | b'\t' | b'\r' | b'\n') {
                p += 1;
            }
            if p >= len || (bytes[p] != b'"' && bytes[p] != b'\'') {
                return Err(invalid("unquoted attribute value"));
            }
            let quote = bytes[p];
            p += 1;
            let value_start = p;
            while p < len && bytes[p] != quote {
                p += 1;
            }
            if p >= len {
                return Err(invalid("unterminated attribute value"));
            }
            let value = decode_xml_entities(&text[value_start..p]);
            p += 1;
            attrs.push((attr_name, value));
        }
        let node = XmlNode {
            name,
            attrs,
            children: Vec::new(),
        };
        if self_closing {
            if let Some(parent) = stack.last_mut() {
                parent.children.push(XmlChild::Element(node));
            } else if root.is_none() {
                root = Some(node);
            } else {
                return Err(invalid("multiple root elements"));
            }
        } else {
            stack.push(node);
        }
        pos = p;
    }
    if !stack.is_empty() {
        return Err(invalid("unclosed element"));
    }
    root.ok_or_else(|| invalid("empty XML document"))
}

fn find_first_element<'a>(node: &'a XmlNode, name: &str) -> Option<&'a XmlNode> {
    if node.is(name) {
        return Some(node);
    }
    for child in &node.children {
        if let XmlChild::Element(element) = child {
            if let Some(found) = find_first_element(element, name) {
                return Some(found);
            }
        }
    }
    None
}

fn collect_descendants<'a>(node: &'a XmlNode, name: &str, out: &mut Vec<&'a XmlNode>) {
    for child in &node.children {
        if let XmlChild::Element(element) = child {
            if element.is(name) {
                out.push(element);
            }
            collect_descendants(element, name, out);
        }
    }
}

fn child_text(node: &XmlNode, name: &str) -> Option<String> {
    node.child(name).map(|child| child.text())
}

/// Localized title: either direct string text or a `LocalStringType` list of
/// `item/lang/content` (preferring `ru`, falling back to the first entry).
fn title_text(node: &XmlNode) -> Option<String> {
    let title = node.child("title")?;
    let direct = title.direct_text();
    let direct = direct.trim();
    if !direct.is_empty() {
        return Some(direct.to_string());
    }
    let mut items = Vec::new();
    collect_descendants(title, "item", &mut items);
    let mut first: Option<String> = None;
    let mut ru: Option<String> = None;
    for item in items {
        let lang = item
            .child("lang")
            .map(|node| node.text())
            .unwrap_or_default();
        let content = item
            .child("content")
            .map(|node| node.text())
            .unwrap_or_default();
        if content.trim().is_empty() {
            continue;
        }
        if first.is_none() {
            first = Some(content.clone());
        }
        if lang.trim().eq_ignore_ascii_case("ru") {
            ru = Some(content);
        }
    }
    ru.or(first)
}

fn parse_dcs_date(text: &str) -> Option<String> {
    let text = text.trim();
    let (date, time) = text.split_once('T').unwrap_or((text, "0:0:0"));
    let date_parts: Vec<&str> = date.split('-').collect();
    if date_parts.len() != 3 {
        return None;
    }
    let year: u32 = date_parts[0].parse().ok()?;
    let month: u32 = date_parts[1].parse().ok()?;
    let day: u32 = date_parts[2].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let time = time.split(['.', 'Z', '+']).next().unwrap_or("0:0:0");
    let time_parts: Vec<&str> = time.split(':').collect();
    let hour: u32 = time_parts.first().and_then(|v| v.parse().ok()).unwrap_or(0);
    let minute: u32 = time_parts.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
    let second: u32 = time_parts
        .get(2)
        .and_then(|v| v.parse::<f64>().ok())
        .map(|v| v as u32)
        .unwrap_or(0);
    Some(format!(
        "{:02}.{:02}.{:04} {}:{:02}:{:02}",
        day, month, year, hour, minute, second
    ))
}

/// Decodes a typed scalar XML value (`xsi:type="xs:decimal"` etc.). Complex
/// values (standard periods, value lists, type descriptors) return `None`.
fn parse_typed_value(node: &XmlNode) -> Option<Value> {
    if node
        .attr_local("nil")
        .map(|value| value.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        return Some(Value::Undefined);
    }
    let type_name = node.attr_local("type").unwrap_or("");
    let local_type = type_name.rsplit(':').next().unwrap_or(type_name);
    let text = node.text();
    match local_type.to_ascii_lowercase().as_str() {
        "string" => Some(Value::String(text)),
        "decimal" | "integer" | "int" | "double" | "float" | "number" => text
            .trim()
            .replace(',', ".")
            .parse::<f64>()
            .ok()
            .map(Value::Number),
        "boolean" => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Some(Value::Bool(true)),
            "false" | "0" => Some(Value::Bool(false)),
            _ => None,
        },
        "datetime" | "date" => parse_dcs_date(&text).map(Value::Date),
        "" => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Some(Value::String(String::new()))
            } else if let Ok(number) = trimmed.replace(',', ".").parse::<f64>() {
                Some(Value::Number(number))
            } else if trimmed.eq_ignore_ascii_case("true") {
                Some(Value::Bool(true))
            } else if trimmed.eq_ignore_ascii_case("false") {
                Some(Value::Bool(false))
            } else {
                Some(Value::String(trimmed.to_string()))
            }
        }
        _ => None,
    }
}

/// Parses a raw `<SchemaFile><dataCompositionSchema>…` XML document into a
/// [`DcsSchema`]. Malformed XML or a missing schema root returns
/// [`DcsError::InvalidXml`] (fail-closed, unknown elements are ignored).
pub fn parse_data_composition_schema(xml: &str) -> Result<DcsSchema, DcsError> {
    let root = parse_xml_document(xml)?;
    let schema_node = if root.is("dataCompositionSchema") {
        &root
    } else {
        find_first_element(&root, "dataCompositionSchema").ok_or_else(|| {
            DcsError::InvalidXml("no dataCompositionSchema element".to_string())
        })?
    };
    let mut schema = DcsSchema::default();
    for source in schema_node.children_named("dataSource") {
        if let Some(name) = child_text(source, "name").filter(|name| !name.is_empty()) {
            if !schema.data_sources.iter().any(|existing| existing == &name) {
                schema.data_sources.push(name);
            }
        }
    }
    for data_set in schema_node.children_named("dataSet") {
        let xsi_type = data_set.attr_local("type").unwrap_or("");
        let local_type = xsi_type.rsplit(':').next().unwrap_or(xsi_type);
        let kind = match local_type {
            "DataSetQuery" => DataSetKind::Query,
            "DataSetObject" => DataSetKind::Object,
            "DataSetUnion" => DataSetKind::Union,
            other => DataSetKind::Other(other.to_string()),
        };
        let name = child_text(data_set, "name").unwrap_or_default();
        let data_source = child_text(data_set, "dataSource").unwrap_or_default();
        let object_name = child_text(data_set, "objectName").filter(|name| !name.is_empty());
        let query = child_text(data_set, "query")
            .map(|query| query.trim().to_string())
            .filter(|query| !query.is_empty());
        let mut fields = Vec::new();
        for field in data_set.children_named("field") {
            let data_path = child_text(field, "dataPath").unwrap_or_default();
            let name = child_text(field, "field")
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| data_path.clone());
            if data_path.is_empty() && name.is_empty() {
                continue;
            }
            let mut dimension = false;
            let mut resource = false;
            if let Some(role) = field.child("role") {
                dimension = child_text(role, "dimension")
                    .map(|value| value.eq_ignore_ascii_case("true"))
                    .unwrap_or(false);
                resource = child_text(role, "resource")
                    .map(|value| value.eq_ignore_ascii_case("true"))
                    .unwrap_or(false);
            }
            fields.push(DataSetField {
                data_path,
                field: name,
                title: title_text(field),
                dimension,
                resource,
            });
        }
        schema.data_sets.push(DataSetDef {
            name,
            kind,
            data_source,
            object_name,
            query,
            fields,
        });
    }
    for calc in schema_node.children_named("calculatedField") {
        let data_path = child_text(calc, "dataPath").unwrap_or_default();
        let expression = child_text(calc, "expression").unwrap_or_default();
        if !data_path.is_empty() && !expression.trim().is_empty() {
            schema.calculated_fields.push(CalculatedFieldDef {
                data_path,
                expression,
            });
        }
    }
    for total in schema_node.children_named("totalField") {
        let data_path = child_text(total, "dataPath").unwrap_or_default();
        let expression = child_text(total, "expression").unwrap_or_default();
        if !data_path.is_empty() && !expression.trim().is_empty() {
            schema.total_fields.push(TotalFieldDef {
                data_path,
                expression,
            });
        }
    }
    for parameter in schema_node.children_named("parameter") {
        let Some(name) = child_text(parameter, "name").filter(|name| !name.is_empty()) else {
            continue;
        };
        let default_value = parameter
            .child("value")
            .and_then(parse_typed_value);
        let value_type = parameter.child("valueType").and_then(|value_type| {
            value_type
                .children_named("Type")
                .next()
                .or_else(|| value_type.children_named("TypeId").next())
                .map(|node| node.text())
                .filter(|text| !text.is_empty())
        });
        let use_restriction = child_text(parameter, "useRestriction")
            .map(|value| value.eq_ignore_ascii_case("true"));
        schema.parameters.push(ParameterDef {
            name,
            title: title_text(parameter),
            default_value,
            value_type,
            use_restriction,
        });
    }
    for variant in schema_node.children_named("settingsVariant") {
        let name = child_text(variant, "name").unwrap_or_default();
        if !name.is_empty() {
            schema.variant_names.push(name);
        }
    }
    Ok(schema)
}

#[derive(Debug, Clone, Default)]
struct RawSettings {
    selection: Vec<String>,
    selection_auto: bool,
    filter: Vec<(String, Comparison, Value)>,
    order: Vec<OrderItem>,
    group_levels: Vec<Vec<String>>,
    data_parameters: BTreeMap<String, Value>,
    /// `outputParameters/РасположениеИтогов`: `Some(false)` when totals are
    /// explicitly placed nowhere (`None`), `Some(true)` for other placements.
    show_totals: Option<bool>,
}

fn collect_selection_items(
    node: &XmlNode,
    out: &mut Vec<String>,
    auto: &mut bool,
    depth: usize,
) {
    if depth > 16 {
        return;
    }
    for item in node.children_named("item") {
        let xsi_type = item.attr_local("type").unwrap_or("");
        let local_type = xsi_type.rsplit(':').next().unwrap_or(xsi_type);
        match local_type {
            "SelectedItemField" => {
                if let Some(field) = child_text(item, "field") {
                    let field = field.trim();
                    if !field.is_empty() && !out.iter().any(|existing| existing == field) {
                        out.push(field.to_string());
                    }
                }
            }
            "SelectedItemAuto" => *auto = true,
            "SelectedItemFolder" => collect_selection_items(item, out, auto, depth + 1),
            _ => {}
        }
    }
}

fn parse_filter_items(
    node: &XmlNode,
    out: &mut Vec<(String, Comparison, Value)>,
    depth: usize,
) {
    if depth > 16 {
        return;
    }
    for item in node.children_named("item") {
        let xsi_type = item.attr_local("type").unwrap_or("");
        let local_type = xsi_type.rsplit(':').next().unwrap_or(xsi_type);
        match local_type {
            "FilterItemComparison" => {
                if child_text(item, "use")
                    .map(|value| value.eq_ignore_ascii_case("false"))
                    .unwrap_or(false)
                {
                    continue;
                }
                let Some(left) = item.child("left") else {
                    continue;
                };
                let field = left.text();
                if field.is_empty() {
                    continue;
                }
                let Some(comparison_type) = child_text(item, "comparisonType") else {
                    continue;
                };
                let comparison = match comparison_type.trim().to_ascii_lowercase().as_str() {
                    "equal" => Comparison::Eq,
                    "notequal" => Comparison::Ne,
                    "greater" => Comparison::Gt,
                    "greaterorequal" => Comparison::Ge,
                    "less" => Comparison::Lt,
                    "lessorequal" => Comparison::Le,
                    "contains" => Comparison::Contains,
                    _ => continue,
                };
                let Some(right) = item.child("right") else {
                    continue;
                };
                let Some(value) = parse_typed_value(right) else {
                    continue;
                };
                out.push((field, comparison, value));
            }
            "FilterItemGroup" => {
                if child_text(item, "use")
                    .map(|value| value.eq_ignore_ascii_case("false"))
                    .unwrap_or(false)
                {
                    continue;
                }
                if child_text(item, "groupType")
                    .map(|value| value.eq_ignore_ascii_case("or"))
                    .unwrap_or(false)
                {
                    // The engine's filter list is a conjunction; an OR group
                    // cannot be represented faithfully, so it is skipped.
                    continue;
                }
                if let Some(items) = item.child("items") {
                    parse_filter_items(items, out, depth + 1);
                } else {
                    parse_filter_items(item, out, depth + 1);
                }
            }
            _ => {}
        }
    }
}

fn parse_order_items(node: &XmlNode, out: &mut Vec<OrderItem>) {
    for item in node.children_named("item") {
        let xsi_type = item.attr_local("type").unwrap_or("");
        let local_type = xsi_type.rsplit(':').next().unwrap_or(xsi_type);
        if !local_type.is_empty() && !local_type.eq_ignore_ascii_case("OrderItemField") {
            continue;
        }
        let Some(field) = child_text(item, "field") else {
            continue;
        };
        let field = field.trim();
        if field.is_empty() {
            continue;
        }
        let direction = child_text(item, "orderType")
            .map(|value| {
                if value.trim().eq_ignore_ascii_case("desc") {
                    SortDirection::Desc
                } else {
                    SortDirection::Asc
                }
            })
            .unwrap_or(SortDirection::Asc);
        if !out
            .iter()
            .any(|existing| existing.field == field && existing.direction == direction)
        {
            out.push(OrderItem {
                field: field.to_string(),
                direction,
            });
        }
    }
}

fn parse_group_container(
    node: &XmlNode,
    levels: &mut Vec<Vec<String>>,
    order: &mut Vec<OrderItem>,
    depth: usize,
) {
    if depth > 24 {
        return;
    }
    if child_text(node, "use")
        .map(|value| value.eq_ignore_ascii_case("false"))
        .unwrap_or(false)
    {
        return;
    }
    if let Some(order_node) = node.child("order") {
        parse_order_items(order_node, order);
    }
    let mut fields: Vec<String> = Vec::new();
    if let Some(group_items) = node.child("groupItems") {
        for item in group_items.children_named("item") {
            let xsi_type = item.attr_local("type").unwrap_or("");
            let local_type = xsi_type.rsplit(':').next().unwrap_or(xsi_type);
            if !local_type.is_empty() && !local_type.eq_ignore_ascii_case("GroupItemField") {
                continue;
            }
            let Some(field) = child_text(item, "field") else {
                continue;
            };
            let field = field.trim();
            if !field.is_empty() && !fields.iter().any(|existing| existing == field) {
                fields.push(field.to_string());
            }
        }
    }
    if !fields.is_empty() {
        levels.push(fields);
    }
    for item in node.children_named("item") {
        let xsi_type = item.attr_local("type").unwrap_or("");
        let local_type = xsi_type.rsplit(':').next().unwrap_or(xsi_type);
        if local_type.eq_ignore_ascii_case("StructureItemTable") {
            for row in item.children_named("row") {
                parse_group_container(row, levels, order, depth + 1);
            }
        } else if local_type.eq_ignore_ascii_case("StructureItemGroup")
            || (local_type.is_empty() && item.child("groupItems").is_some())
        {
            parse_group_container(item, levels, order, depth + 1);
        }
    }
    for row in node.children_named("row") {
        parse_group_container(row, levels, order, depth + 1);
    }
}

fn parse_data_parameters(node: &XmlNode, out: &mut BTreeMap<String, Value>) {
    for item in node.children_named("item") {
        let xsi_type = item.attr_local("type").unwrap_or("");
        let local_type = xsi_type.rsplit(':').next().unwrap_or(xsi_type);
        if !local_type.is_empty() && !local_type.eq_ignore_ascii_case("SettingsParameterValue") {
            continue;
        }
        if child_text(item, "use")
            .map(|value| value.eq_ignore_ascii_case("false"))
            .unwrap_or(false)
        {
            continue;
        }
        let Some(name) = child_text(item, "parameter").filter(|name| !name.is_empty()) else {
            continue;
        };
        let Some(value_node) = item.child("value") else {
            continue;
        };
        if let Some(value) = parse_typed_value(value_node) {
            out.insert(name, value);
        }
    }
}

fn parse_totals_placement(node: &XmlNode) -> Option<bool> {
    for item in node.children_named("item") {
        let Some(name) = child_text(item, "parameter") else {
            continue;
        };
        if name.eq_ignore_ascii_case("РасположениеИтогов")
            || name.eq_ignore_ascii_case("РасположениеОбщихИтогов")
        {
            let value = item
                .child("value")
                .map(|value| value.text())
                .unwrap_or_default();
            return Some(!matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "none" | ""
            ));
        }
    }
    None
}

fn parse_raw_settings(settings_node: &XmlNode) -> RawSettings {
    let mut raw = RawSettings::default();
    if let Some(selection) = settings_node.child("selection") {
        collect_selection_items(
            selection,
            &mut raw.selection,
            &mut raw.selection_auto,
            0,
        );
    }
    if let Some(filter) = settings_node.child("filter") {
        parse_filter_items(filter, &mut raw.filter, 0);
    }
    if let Some(order) = settings_node.child("order") {
        parse_order_items(order, &mut raw.order);
    }
    if let Some(parameters) = settings_node.child("dataParameters") {
        parse_data_parameters(parameters, &mut raw.data_parameters);
    }
    if let Some(output) = settings_node.child("outputParameters") {
        raw.show_totals = parse_totals_placement(output);
    }
    for item in settings_node.children_named("item") {
        let xsi_type = item.attr_local("type").unwrap_or("");
        let local_type = xsi_type.rsplit(':').next().unwrap_or(xsi_type);
        if local_type.is_empty()
            || local_type.eq_ignore_ascii_case("StructureItemGroup")
            || local_type.eq_ignore_ascii_case("StructureItemTable")
        {
            parse_group_container(item, &mut raw.group_levels, &mut raw.order, 0);
        }
    }
    let mut selection_items = Vec::new();
    collect_descendants(settings_node, "item", &mut selection_items);
    if selection_items.iter().any(|item| {
        item.attr_local("type")
            .map(|value| {
                value
                    .rsplit(':')
                    .next()
                    .unwrap_or(value)
                    .eq_ignore_ascii_case("SelectedItemAuto")
            })
            .unwrap_or(false)
    }) {
        raw.selection_auto = true;
    }
    raw
}

/// Normalizes a field path (`Поле`, `Набор.Поле`, `Поле.Реквизит`) against
/// the primary data set fields and calculated fields.
fn resolve_dcs_field_path(schema: &DcsSchema, raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let data_set = schema.primary_data_set()?;
    let mut candidates: Vec<String> = vec![raw.to_string()];
    let ds_name = data_set.name.trim();
    if !ds_name.is_empty() {
        let prefix = format!("{}.", ds_name.to_lowercase());
        let lower = raw.to_lowercase();
        if lower.starts_with(&prefix) {
            if let Some(rest) = raw.get(ds_name.len() + 1..) {
                candidates.push(rest.to_string());
            }
        }
    }
    if let Some(dot) = raw.rfind('.') {
        candidates.push(raw[dot + 1..].to_string());
    }
    for candidate in candidates {
        let wanted = candidate.to_lowercase();
        for field in &data_set.fields {
            if field.field.to_lowercase() == wanted
                || (!field.data_path.is_empty() && field.data_path.to_lowercase() == wanted)
            {
                return Some(field.field.clone());
            }
        }
        for calc in &schema.calculated_fields {
            if calc.data_path.to_lowercase() == wanted
                && is_simple_dcs_name(calc.data_path.trim())
            {
                return Some(calc.data_path.trim().to_string());
            }
        }
    }
    None
}

fn is_simple_dcs_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(ch) if ch.is_alphabetic() || ch == '_' => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_alphanumeric() || ch == '_')
}

fn aggregate_from_total_field(schema: &DcsSchema, total: &TotalFieldDef) -> Option<Aggregate> {
    let expression = total.expression.trim();
    let open = expression.find('(')?;
    let close = expression.rfind(')')?;
    if close <= open || !expression[close + 1..].trim().is_empty() {
        return None;
    }
    let function = expression[..open].trim().to_lowercase();
    let mut op = match function.as_str() {
        "сумма" | "sum" => AggregateOp::Sum,
        "количество" | "count" => AggregateOp::Count,
        "максимум" | "max" => AggregateOp::Max,
        "минимум" | "min" => AggregateOp::Min,
        "среднее" | "average" | "avg" => AggregateOp::Avg,
        _ => return None,
    };
    let argument = expression[open + 1..close].trim();
    let numeric_literal = argument.parse::<f64>().is_ok();
    if numeric_literal && op == AggregateOp::Sum {
        // In 1C `Сумма(1)` counts rows of the group.
        op = AggregateOp::Count;
    }
    let field = if op == AggregateOp::Count && (numeric_literal || argument == "*") {
        String::new()
    } else {
        if argument.is_empty() {
            return None;
        }
        resolve_dcs_field_path(schema, argument)?
    };
    let alias = resolve_dcs_field_path(schema, total.data_path.trim())
        .unwrap_or_else(|| total.data_path.trim().to_string());
    if alias.is_empty() {
        return None;
    }
    Some(Aggregate { field, op, alias })
}

impl DcsSchema {
    /// The data set whose query is executed: the first query data set with a
    /// non-empty query, else the first data set with a query, else the first
    /// data set at all.
    pub fn primary_data_set(&self) -> Option<&DataSetDef> {
        self.data_sets
            .iter()
            .find(|set| {
                set.kind == DataSetKind::Query
                    && set.query.as_deref().map(|q| !q.trim().is_empty()).unwrap_or(false)
            })
            .or_else(|| {
                self.data_sets
                    .iter()
                    .find(|set| set.query.as_deref().map(|q| !q.trim().is_empty()).unwrap_or(false))
            })
            .or_else(|| self.data_sets.first())
    }

    /// Default values of schema parameters (those with a simple scalar value).
    pub fn default_parameters(&self) -> BTreeMap<String, Value> {
        let mut out = BTreeMap::new();
        for parameter in &self.parameters {
            if let Some(value) = &parameter.default_value {
                if !matches!(value, Value::Undefined) {
                    out.insert(parameter.name.clone(), value.clone());
                }
            }
        }
        out
    }

    /// Parses a `<Settings>` XML document and links its fields/filters/order/
    /// grouping/aggregates to this schema.
    pub fn parse_settings_xml(&self, xml: &str) -> Result<ParsedSettings, DcsError> {
        let root = parse_xml_document(xml)?;
        let settings_node = if root.is("Settings") {
            &root
        } else {
            find_first_element(&root, "Settings")
                .ok_or_else(|| DcsError::InvalidXml("no Settings element".to_string()))?
        };
        Ok(self.normalize_settings(parse_raw_settings(settings_node)))
    }

    fn normalize_settings(&self, raw: RawSettings) -> ParsedSettings {
        let mut fields: Vec<String> = Vec::new();
        for raw_field in &raw.selection {
            if let Some(field) = resolve_dcs_field_path(self, raw_field) {
                if !fields
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&field))
                {
                    fields.push(field);
                }
            }
        }
        let mut filter: Vec<FilterItem> = Vec::new();
        for (field, comparison, value) in raw.filter {
            if let Some(field) = resolve_dcs_field_path(self, &field) {
                filter.push(FilterItem::new(field, comparison, value));
            }
        }
        let mut order: Vec<OrderItem> = Vec::new();
        for item in raw.order {
            if let Some(field) = resolve_dcs_field_path(self, &item.field) {
                if !order
                    .iter()
                    .any(|existing| existing.field.eq_ignore_ascii_case(&field))
                {
                    order.push(OrderItem {
                        field,
                        direction: item.direction,
                    });
                }
            }
        }
        let mut group_levels: Vec<Vec<String>> = Vec::new();
        for level in &raw.group_levels {
            let mut resolved: Vec<String> = Vec::new();
            for field in level {
                if let Some(field) = resolve_dcs_field_path(self, field) {
                    if !resolved
                        .iter()
                        .any(|existing| existing.eq_ignore_ascii_case(&field))
                    {
                        resolved.push(field);
                    }
                }
            }
            if !resolved.is_empty() {
                group_levels.push(resolved);
            }
        }
        let grouping = group_levels.first().cloned().unwrap_or_default();
        let mut aggregates: Vec<Aggregate> = Vec::new();
        for total in &self.total_fields {
            if let Some(aggregate) = aggregate_from_total_field(self, total) {
                if !aggregates
                    .iter()
                    .any(|existing| existing.alias.eq_ignore_ascii_case(&aggregate.alias))
                {
                    aggregates.push(aggregate);
                }
            }
        }
        let include_totals =
            !grouping.is_empty() && !aggregates.is_empty() && raw.show_totals.unwrap_or(true);
        let calculated_fields: Vec<CalculatedField> = self
            .calculated_fields
            .iter()
            .filter(|calc| {
                let name = calc.data_path.trim();
                is_simple_dcs_name(name) && !calc.expression.trim().is_empty()
            })
            .map(|calc| {
                CalculatedField::new(calc.data_path.trim(), calc.expression.trim())
            })
            .collect();
        let settings = Settings {
            fields,
            filter,
            order,
            grouping,
            aggregates,
            include_totals,
            calculated_fields,
        };
        ParsedSettings {
            settings,
            group_levels,
            selection_auto: raw.selection_auto,
            data_parameters: raw.data_parameters,
        }
    }

    /// Builds the executable composition schema for a settings variant
    /// (`settings_xml = None` uses default settings). Also returns the richer
    /// parsed settings (nested group levels, data parameters).
    pub fn build_composition(
        &self,
        settings_xml: Option<&str>,
        variant: Option<usize>,
    ) -> Result<(CompositionSchema, ParsedSettings), DcsError> {
        let data_set = self.primary_data_set().ok_or_else(|| {
            DcsError::Unsupported("data composition schema has no data set".to_string())
        })?;
        let query = match data_set.query.as_deref() {
            Some(query) if !query.trim().is_empty() => query.trim(),
            _ => {
                return Err(DcsError::Unsupported(format!(
                    "data set «{}» has no query text (kind {:?}); only query data sets can be executed",
                    data_set.name, data_set.kind
                )))
            }
        };
        let parsed = match settings_xml {
            Some(xml) => self.parse_settings_xml(xml)?,
            None => self.normalize_settings(RawSettings::default()),
        };
        let variant_name = variant.and_then(|index| self.variant_names.get(index)).cloned();
        let name = variant_name
            .or_else(|| (!self.name.trim().is_empty()).then(|| self.name.clone()))
            .unwrap_or_else(|| "СКД".to_string());
        let composition = CompositionSchema {
            name,
            data_set: QueryDataSet::new(data_set.name.clone(), query.to_string()),
            settings: parsed.settings.clone(),
        };
        Ok((composition, parsed))
    }
}

impl DcsReport {
    /// Parses a decoded DCS template (raw schema and settings XML).
    pub fn from_template(template: &DcsTemplateDef) -> Result<Self, DcsError> {
        let schema_xml = template.schema_xml.as_deref().ok_or_else(|| {
            DcsError::NoSchema(format!("template «{}» has no schema XML", template.name))
        })?;
        let mut schema = parse_data_composition_schema(schema_xml)?;
        if schema.name.trim().is_empty() {
            schema.name = template.name.clone();
        }
        Ok(Self {
            guid: template.guid.clone(),
            name: template.name.clone(),
            synonym: template.synonym.clone(),
            schema,
            settings_xml: template.settings_xml.clone(),
        })
    }

    pub fn variant_names(&self) -> &[String] {
        &self.schema.variant_names
    }

    pub fn variant_count(&self) -> usize {
        self.settings_xml.len().max(1)
    }

    /// Composition schema of one settings variant (`None` = first variant).
    pub fn composition(
        &self,
        variant: Option<usize>,
    ) -> Result<(CompositionSchema, ParsedSettings), DcsError> {
        let index = variant.unwrap_or(0);
        let settings_xml = if self.settings_xml.is_empty() {
            None
        } else {
            let xml = self.settings_xml.get(index).ok_or_else(|| {
                DcsError::Unsupported(format!(
                    "settings variant {} out of range ({} available)",
                    index,
                    self.settings_xml.len()
                ))
            })?;
            Some(xml.as_str())
        };
        self.schema.build_composition(settings_xml, Some(index))
    }

    /// Runs the data set query on `db` with schema defaults + `params` and
    /// applies the selected variant's selection/filter/order/grouping/aggregates.
    pub fn execute(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
        variant: Option<usize>,
    ) -> Result<CompositionResult, DcsError> {
        let (composition, parsed) = self.composition(variant)?;
        let mut merged = self.schema.default_parameters();
        for (name, value) in &parsed.data_parameters {
            merged.insert(name.clone(), value.clone());
        }
        for (name, value) in params {
            merged.insert(name.clone(), value.clone());
        }
        let data = execute(db, &composition.data_set.query, &merged)?;
        let settings = &composition.settings;
        if parsed.group_levels.len() > 1 {
            let extended = extend(&data, &settings.calculated_fields);
            let rows: Vec<Vec<Value>> = extended
                .rows
                .iter()
                .filter(|row| {
                    settings
                        .filter
                        .iter()
                        .all(|item| matches_filter(row, &extended.columns, item))
                })
                .cloned()
                .collect();
            let filtered = QueryResult {
                columns: extended.columns,
                rows,
            };
            let levels: Vec<GroupLevel> = parsed
                .group_levels
                .iter()
                .map(|fields| {
                    GroupLevel::new(fields.clone()).with_aggregates(settings.aggregates.clone())
                })
                .collect();
            let hierarchy = compose_hierarchy(
                &filtered,
                &levels,
                &settings.order,
                settings.include_totals,
            );
            let columns = hierarchy.columns;
            let rows = hierarchy
                .rows
                .iter()
                .map(|row| {
                    columns
                        .iter()
                        .map(|column| row.cells.get(column).cloned().unwrap_or(Value::Undefined))
                        .collect()
                })
                .collect();
            Ok(CompositionResult { columns, rows })
        } else {
            Ok(compose(&data, settings))
        }
    }
}

impl Configuration {
    /// First data composition schema (СКД) template attached to an object,
    /// parsed into an executable [`DcsReport`].
    pub fn data_composition_schema(&self, object: &str) -> Option<DcsReport> {
        self.data_composition_template(object)
            .and_then(|template| DcsReport::from_template(template).ok())
    }

    /// All parseable data composition schema templates of an object.
    pub fn data_composition_schemas(&self, object: &str) -> Vec<DcsReport> {
        self.data_composition_templates(object)
            .iter()
            .filter_map(|template| DcsReport::from_template(template).ok())
            .collect()
    }

    /// Executes a data composition report of an object. `template_name = None`
    /// selects the first СКД template; `variant = None` selects the first
    /// settings variant.
    pub fn execute_data_composition(
        &self,
        object: &str,
        template_name: Option<&str>,
        db: &Db,
        params: &BTreeMap<String, Value>,
        variant: Option<usize>,
    ) -> Result<CompositionResult, DcsError> {
        let template = match template_name {
            Some(name) => self.data_composition_template_named(object, name),
            None => self.data_composition_template(object),
        }
        .ok_or_else(|| {
            DcsError::Unsupported(format!(
                "object «{}» has no data composition schema{}",
                object,
                template_name
                    .map(|name| format!(" «{}»", name))
                    .unwrap_or_default()
            ))
        })?;
        DcsReport::from_template(template)?.execute(db, params, variant)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::demo::demo_configuration;

    fn data(columns: &[&str], rows: &[&[Value]]) -> QueryResult {
        QueryResult {
            columns: columns.iter().map(|c| c.to_string()).collect(),
            rows: rows.iter().map(|r| r.to_vec()).collect(),
        }
    }

    fn s(value: &str) -> Value {
        Value::String(value.into())
    }

    fn n(value: f64) -> Value {
        Value::Number(value)
    }

    #[test]
    fn detail_rows_select_filter_and_order() {
        let data = data(
            &["Наименование", "Цена"],
            &[&[s("Б"), n(200.0)], &[s("А"), n(100.0)], &[s("В"), n(300.0)]],
        );
        let settings = Settings {
            fields: vec!["Наименование".into(), "Цена".into()],
            filter: vec![FilterItem::new(
                "Цена",
                Comparison::Ge,
                n(200.0),
            )],
            order: vec![OrderItem::desc("Цена")],
            ..Default::default()
        };
        let result = compose(&data, &settings);
        assert_eq!(result.columns, vec!["Наименование", "Цена"]);
        assert_eq!(
            result.rows,
            vec![vec![s("В"), n(300.0)], vec![s("Б"), n(200.0)]]
        );
    }

    #[test]
    fn contains_filter_is_case_insensitive() {
        let data = data(
            &["Наименование"],
            &[&[s("Товар А")], &[s("Услуга")], &[s("товар Б")]],
        );
        let settings = Settings {
            filter: vec![FilterItem::new(
                "наименование",
                Comparison::Contains,
                s("ТОВАР"),
            )],
            order: vec![OrderItem::asc("Наименование")],
            ..Default::default()
        };
        let result = compose(&data, &settings);
        assert_eq!(result.rows, vec![vec![s("Товар А")], vec![s("товар Б")]]);
    }

    #[test]
    fn grouping_aggregates_and_totals() {
        let data = data(
            &["Склад", "Сумма"],
            &[
                &[s("Основной"), n(10.0)],
                &[s("Розница"), n(5.0)],
                &[s("Основной"), n(20.0)],
            ],
        );
        let settings = Settings {
            grouping: vec!["Склад".into()],
            aggregates: vec![
                Aggregate::new("Сумма", AggregateOp::Sum, "СуммаИтог"),
                Aggregate::new("Сумма", AggregateOp::Count, "Количество"),
            ],
            include_totals: true,
            ..Default::default()
        };
        let result = compose(&data, &settings);
        assert_eq!(result.columns, vec!["Склад", "СуммаИтог", "Количество"]);
        assert_eq!(
            result.rows,
            vec![
                vec![s("Основной"), n(30.0), n(2.0)],
                vec![s("Розница"), n(5.0), n(1.0)],
                vec![s(""), n(35.0), n(3.0)],
            ]
        );
        assert_eq!(result.column_index("суммаитог"), Some(1));
        assert_eq!(result.column_index("Нет"), None);
    }

    #[test]
    fn max_min_and_average() {
        let data = data(
            &["Значение"],
            &[&[n(4.0)], &[n(2.0)], &[n(8.0)]],
        );
        let settings = Settings {
            grouping: vec![],
            ..Default::default()
        };
        assert_eq!(compose(&data, &settings).rows.len(), 3);

        let settings = Settings {
            aggregates: vec![
                Aggregate::new("Значение", AggregateOp::Max, "Макс"),
                Aggregate::new("Значение", AggregateOp::Min, "Мин"),
                Aggregate::new("Значение", AggregateOp::Avg, "Сред"),
            ],
            ..Default::default()
        };
        // With aggregates but no grouping, detail output is unchanged.
        let result = compose(&data, &settings);
        assert_eq!(result.columns, vec!["Значение"]);

        let settings = Settings {
            grouping: vec!["Значение".into()],
            aggregates: vec![
                Aggregate::new("Значение", AggregateOp::Max, "Макс"),
                Aggregate::new("Значение", AggregateOp::Min, "Мин"),
                Aggregate::new("Значение", AggregateOp::Avg, "Сред"),
            ],
            ..Default::default()
        };
        let result = compose(&data, &settings);
        assert_eq!(result.rows.len(), 3);
        assert_eq!(result.rows[0], vec![n(2.0), n(2.0), n(2.0), n(2.0)]);
    }

    #[test]
    fn schema_executes_dataset_query() {
        let mut db = Db::new(demo_configuration());
        let item = db
            .create_catalog_item("Номенклатура", "", "Демо-товар")
            .unwrap();
        db.catalog_item_mut("Номенклатура", &item.key)
            .unwrap()
            .attrs
            .insert("Цена".into(), n(100.0));

        let mut schema = CompositionSchema::new(
            "Остатки товаров",
            "ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура",
        );
        schema.settings.fields = vec!["Наименование".into(), "Цена".into()];
        schema.settings.order = vec![OrderItem::asc("Наименование")];

        let result = schema
            .execute(&db, &BTreeMap::new())
            .expect("execute composition schema");
        assert_eq!(result.columns, vec!["Наименование", "Цена"]);
        assert_eq!(result.rows, vec![vec![s("Демо-товар"), n(100.0)]]);

        let mut broken = CompositionSchema::new("Ошибка", "ВЫБРАТЬ НетТакого Поля ИЗ Номенклатура");
        broken.settings = Settings::default();
        assert!(broken.execute(&db, &BTreeMap::new()).is_err());
    }

    #[test]
    fn unknown_filter_field_matches_nothing() {
        let data = data(&["Поле"], &[&[n(1.0)]]);
        let settings = Settings {
            filter: vec![FilterItem::new("Нет", Comparison::Eq, n(1.0))],
            ..Default::default()
        };
        assert!(compose(&data, &settings).rows.is_empty());
    }

    #[test]
    fn calculated_fields_extend_the_dataset() {
        let data = data(
            &["Цена", "Количество"],
            &[&[n(10.0), n(2.0)], &[n(5.0), n(3.0)]],
        );
        let settings = Settings {
            calculated_fields: vec![
                CalculatedField::new("Сумма", "Цена * Количество"),
                CalculatedField::new("Подпись", "\"Итого: \" + Сумма"),
            ],
            filter: vec![FilterItem::new("Сумма", Comparison::Gt, n(10.0))],
            fields: vec!["Подпись".into(), "Сумма".into()],
            ..Default::default()
        };
        let result = compose(&data, &settings);
        assert_eq!(result.columns, vec!["Подпись", "Сумма"]);
        assert_eq!(
            result.rows,
            vec![
                vec![s("Итого: 20"), n(20.0)],
                vec![s("Итого: 15"), n(15.0)],
            ]
        );

        let bad = Settings {
            calculated_fields: vec![
                CalculatedField::new("Плохо", "НетПоля + 1"),
                CalculatedField::new("Деление", "1 / (Цена - Цена)"),
            ],
            ..Default::default()
        };
        let result = compose(&data, &bad);
        assert_eq!(result.columns[2], "Плохо");
        assert_eq!(result.rows[0][2], Value::Undefined);
        assert_eq!(result.rows[0][3], Value::Undefined);
    }

    #[test]
    fn hierarchy_groups_with_subtotals_and_totals() {
        let data = data(
            &["Склад", "Товар", "Сумма"],
            &[
                &[s("Основной"), s("А"), n(10.0)],
                &[s("Розница"), s("Б"), n(5.0)],
                &[s("Основной"), s("В"), n(20.0)],
            ],
        );
        let levels = vec![
            GroupLevel::new(vec!["Склад".into()]).with_aggregates(vec![Aggregate::new(
                "Сумма",
                AggregateOp::Sum,
                "СкладИтог",
            )]),
            GroupLevel::new(vec!["Товар".into()]).with_aggregates(vec![Aggregate::new(
                "Сумма",
                AggregateOp::Sum,
                "ТоварИтог",
            )]),
        ];
        let result = compose_hierarchy(&data, &levels, &[], true);
        assert_eq!(
            result.columns,
            vec!["Склад", "Товар", "Сумма", "СкладИтог", "ТоварИтог"]
        );
        let kinds: Vec<HierarchyRowKind> = result.rows.iter().map(|row| row.kind).collect();
        assert_eq!(
            kinds,
            vec![
                HierarchyRowKind::Group,
                HierarchyRowKind::Group,
                HierarchyRowKind::Detail,
                HierarchyRowKind::Group,
                HierarchyRowKind::Detail,
                HierarchyRowKind::Group,
                HierarchyRowKind::Group,
                HierarchyRowKind::Detail,
                HierarchyRowKind::Total,
            ]
        );
        assert_eq!(result.rows[0].cells["СкладИтог"], n(30.0));
        assert_eq!(result.rows[1].cells["ТоварИтог"], n(10.0));
        assert_eq!(result.rows[2].cells["Товар"], s("А"));
        assert_eq!(result.rows[8].kind, HierarchyRowKind::Total);
        assert_eq!(result.rows[8].cells["СкладИтог"], n(35.0));
        assert_eq!(result.group_rows().count(), 5);
        assert_eq!(result.column_index("товаритог"), Some(4));
    }

    #[test]
    fn calculated_fields_support_functions_case_and_comparisons() {
        let data = data(
            &["Наименование", "Цена", "Количество"],
            &[
                &[s("А"), n(10.0), n(2.0)],
                &[s("Б"), n(5.0), n(4.0)],
                &[s("В"), n(20.0), n(1.0)],
            ],
        );
        let settings = Settings {
            calculated_fields: vec![
                CalculatedField::new(
                    "Категория",
                    "ВЫБОР КОГДА Цена >= 20 ТОГДА \"VIP\" ИНАЧЕ \"Обычная\" КОНЕЦ",
                ),
                CalculatedField::new("Скидка", "Цена * Количество * 0.1"),
                CalculatedField::new("Представление", "\"Товар: \" + ВРЕГ(Наименование)"),
                CalculatedField::new(
                    "Безопасно",
                    "ЕСТЬNULL(НетПоля, 0) + Цена + ДЛИНАСТРОКИ(\"ab\")",
                ),
                CalculatedField::new("Булево", "Количество >= 2 И Цена > 0"),
            ],
            filter: vec![FilterItem::new("Скидка", Comparison::Ge, n(1.0))],
            order: vec![OrderItem::desc("Цена")],
            fields: vec![
                "Наименование".into(),
                "Категория".into(),
                "Представление".into(),
                "Безопасно".into(),
                "Булево".into(),
            ],
            ..Default::default()
        };
        let result = compose(&data, &settings);
        // Скидка: А=2, Б=2, В=2 -> all pass filter; ordered by Цена desc.
        assert_eq!(
            result.rows,
            vec![
                vec![
                    s("В"),
                    s("VIP"),
                    s("Товар: В"),
                    n(22.0),
                    Value::Bool(false),
                ],
                vec![
                    s("А"),
                    s("Обычная"),
                    s("Товар: А"),
                    n(12.0),
                    Value::Bool(true),
                ],
                vec![
                    s("Б"),
                    s("Обычная"),
                    s("Товар: Б"),
                    n(7.0),
                    Value::Bool(true),
                ],
            ]
        );

        // Calculated field can be used in grouping and aggregates.
        let grouped = Settings {
            calculated_fields: vec![CalculatedField::new(
                "Тип",
                "ВЫБОР КОГДА Количество >= 2 ТОГДА \"Много\" ИНАЧЕ \"Мало\" КОНЕЦ",
            )],
            grouping: vec!["Тип".into()],
            aggregates: vec![Aggregate::new("Цена", AggregateOp::Sum, "Сумма")],
            include_totals: true,
            order: vec![OrderItem::asc("Тип")],
            ..Default::default()
        };
        let result = compose(&data, &grouped);
        assert_eq!(
            result.rows,
            vec![
                vec![s("Мало"), n(20.0)],
                vec![s("Много"), n(15.0)],
                vec![s(""), n(35.0)],
            ]
        );

        // Unparseable expressions still degrade to Неопределено.
        let bad = Settings {
            calculated_fields: vec![
                CalculatedField::new("Плохо", "Цена +"),
                CalculatedField::new("Окр", "ОКР(Цена / 3, 2)"),
                CalculatedField::new("Мин", "МИН(Цена, Количество)"),
                CalculatedField::new("Сравнение", "Цена <> Количество"),
            ],
            ..Default::default()
        };
        let result = compose(&data, &bad);
        assert_eq!(result.rows[0][3], Value::Undefined);
        assert_eq!(result.rows[0][4], n(3.33));
        assert_eq!(result.rows[0][5], n(2.0));
        assert_eq!(result.rows[0][6], Value::Bool(true));
    }

    const DCS_SCHEMA_FIXTURE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<SchemaFile xmlns="" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema">
    <dataSource>
      <name>ИсточникДанных1</name>
      <dataSourceType>Local</dataSourceType>
    </dataSource>
    <dataSet xsi:type="DataSetQuery">
      <name>НаборДанных1</name>
      <field xsi:type="DataSetFieldField">
        <dataPath>Наименование</dataPath>
        <field>Наименование</field>
        <title xsi:type="xs:string">Товар</title>
      </field>
      <field xsi:type="DataSetFieldField">
        <dataPath>Цена</dataPath>
        <field>Цена</field>
        <role>
          <resource xmlns="http://v8.1c.ru/8.1/data-composition-system/common">true</resource>
        </role>
      </field>
      <dataSource>ИсточникДанных1</dataSource>
      <query>ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура ГДЕ Цена &gt;= &amp;МинЦена</query>
    </dataSet>
    <calculatedField>
      <dataPath>Сумма</dataPath>
      <expression>Цена * 2</expression>
    </calculatedField>
    <totalField>
      <dataPath>СуммаЦены</dataPath>
      <expression>Сумма(Цена)</expression>
    </totalField>
    <parameter>
      <name>МинЦена</name>
      <title xsi:type="xs:string">Минимальная цена</title>
      <value xsi:type="xs:decimal">50</value>
      <useRestriction>true</useRestriction>
    </parameter>
    <settingsVariant>
      <name xmlns="http://v8.1c.ru/8.1/data-composition-system/settings">Основной</name>
      <presentation xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xsi:type="xs:string">Основной</presentation>
    </settingsVariant>
    <settingsVariant>
      <name xmlns="http://v8.1c.ru/8.1/data-composition-system/settings">Детальный</name>
    </settingsVariant>
  </dataCompositionSchema>
</SchemaFile>"#;

    const DCS_GROUP_SETTINGS_FIXTURE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xmlns:dcscor="http://v8.1c.ru/8.1/data-composition-system/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <selection>
    <item xsi:type="SelectedItemField"><field>Наименование</field></item>
    <item xsi:type="SelectedItemField"><field>Сумма</field></item>
  </selection>
  <filter>
    <item xsi:type="FilterItemComparison">
      <use>false</use>
      <left xsi:type="dcscor:Field">Наименование</left>
      <comparisonType>Equal</comparisonType>
      <right xsi:type="xs:string">Нет</right>
    </item>
    <item xsi:type="FilterItemComparison">
      <left xsi:type="dcscor:Field">Цена</left>
      <comparisonType>GreaterOrEqual</comparisonType>
      <right xsi:type="xs:decimal">80</right>
    </item>
  </filter>
  <dataParameters>
    <dcscor:item xsi:type="SettingsParameterValue">
      <dcscor:parameter>МинЦена</dcscor:parameter>
      <dcscor:value xsi:type="xs:decimal">70</dcscor:value>
    </dcscor:item>
  </dataParameters>
  <order>
    <item xsi:type="OrderItemField"><field>Цена</field><orderType>Desc</orderType></item>
  </order>
  <item xsi:type="StructureItemGroup">
    <groupItems>
      <item xsi:type="GroupItemField"><field>Наименование</field></item>
    </groupItems>
    <order>
      <item xsi:type="OrderItemField"><field>Наименование</field><orderType>Asc</orderType></item>
    </order>
    <selection><item xsi:type="SelectedItemAuto"/></selection>
    <item xsi:type="StructureItemGroup">
      <use>false</use>
      <groupItems>
        <item xsi:type="GroupItemField"><field>Цена</field></item>
      </groupItems>
    </item>
  </item>
</Settings>"#;

    const DCS_DETAIL_SETTINGS_FIXTURE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xmlns:dcscor="http://v8.1c.ru/8.1/data-composition-system/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <selection>
    <item xsi:type="SelectedItemField"><field>Наименование</field></item>
    <item xsi:type="SelectedItemField"><field>Цена</field></item>
  </selection>
  <filter>
    <item xsi:type="FilterItemComparison">
      <left xsi:type="dcscor:Field">Цена</left>
      <comparisonType>GreaterOrEqual</comparisonType>
      <right xsi:type="xs:decimal">80</right>
    </item>
  </filter>
  <order>
    <item xsi:type="OrderItemField"><field>Цена</field><orderType>Desc</orderType></item>
  </order>
</Settings>"#;

    fn dcs_report_fixture() -> DcsReport {
        let template = DcsTemplateDef {
            guid: "eeeeeeee-0000-0000-0000-000000000001".into(),
            name: "ОсновнаяСхемаКомпоновкиДанных".into(),
            synonym: "Основная схема компоновки данных".into(),
            schema_xml: Some(DCS_SCHEMA_FIXTURE.to_string()),
            settings_xml: vec![
                DCS_GROUP_SETTINGS_FIXTURE.to_string(),
                DCS_DETAIL_SETTINGS_FIXTURE.to_string(),
            ],
        };
        DcsReport::from_template(&template).expect("parse DCS fixture")
    }

    #[test]
    fn parses_dcs_schema_xml_and_settings_variants() {
        let report = dcs_report_fixture();
        assert_eq!(report.schema.name, "ОсновнаяСхемаКомпоновкиДанных");
        assert_eq!(report.schema.data_sources, vec!["ИсточникДанных1"]);
        assert_eq!(report.schema.data_sets.len(), 1);
        let data_set = &report.schema.data_sets[0];
        assert_eq!(data_set.kind, DataSetKind::Query);
        assert_eq!(data_set.name, "НаборДанных1");
        assert_eq!(
            data_set.query.as_deref(),
            Some("ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура ГДЕ Цена >= &МинЦена")
        );
        assert_eq!(data_set.fields.len(), 2);
        assert_eq!(data_set.fields[0].title.as_deref(), Some("Товар"));
        assert!(data_set.fields[1].resource);
        assert!(!data_set.fields[1].dimension);
        assert_eq!(
            report.schema.calculated_fields,
            vec![CalculatedFieldDef {
                data_path: "Сумма".into(),
                expression: "Цена * 2".into(),
            }]
        );
        assert_eq!(
            report.schema.total_fields,
            vec![TotalFieldDef {
                data_path: "СуммаЦены".into(),
                expression: "Сумма(Цена)".into(),
            }]
        );
        assert_eq!(report.schema.parameters.len(), 1);
        let parameter = &report.schema.parameters[0];
        assert_eq!(parameter.name, "МинЦена");
        assert_eq!(parameter.title.as_deref(), Some("Минимальная цена"));
        assert_eq!(parameter.default_value, Some(n(50.0)));
        assert_eq!(parameter.use_restriction, Some(true));
        assert_eq!(
            report.schema.variant_names,
            vec!["Основной".to_string(), "Детальный".to_string()]
        );
        assert_eq!(report.variant_count(), 2);
        assert_eq!(report.schema.default_parameters().get("МинЦена"), Some(&n(50.0)));

        // First variant: grouped, filter enabled/inactive, data parameter,
        // order from both the settings root and the group, nested disabled
        // group skipped, aggregate parsed from <totalField>.
        let (composition, parsed) = report.composition(None).expect("group variant");
        assert_eq!(composition.name, "Основной");
        assert_eq!(parsed.settings.fields, vec!["Наименование", "Сумма"]);
        assert_eq!(
            parsed.settings.filter,
            vec![FilterItem::new("Цена", Comparison::Ge, n(80.0))]
        );
        assert_eq!(
            parsed.settings.order,
            vec![
                OrderItem::desc("Цена"),
                OrderItem::asc("Наименование")
            ]
        );
        assert_eq!(parsed.settings.grouping, vec!["Наименование"]);
        assert_eq!(parsed.group_levels, vec![vec!["Наименование".to_string()]]);
        assert_eq!(
            parsed.settings.aggregates,
            vec![Aggregate::new("Цена", AggregateOp::Sum, "СуммаЦены")]
        );
        assert!(parsed.settings.include_totals);
        assert!(parsed.selection_auto);
        assert_eq!(
            parsed.settings.calculated_fields,
            vec![CalculatedField::new("Сумма", "Цена * 2")]
        );
        assert_eq!(parsed.data_parameters.get("МинЦена"), Some(&n(70.0)));

        // Second variant: detail selection/filter/order without grouping.
        let (detail, parsed) = report.composition(Some(1)).expect("detail variant");
        assert_eq!(detail.name, "Детальный");
        assert_eq!(parsed.settings.fields, vec!["Наименование", "Цена"]);
        assert!(parsed.settings.grouping.is_empty());
        assert!(parsed.group_levels.is_empty());
        assert!(!parsed.settings.include_totals);
        assert_eq!(
            parsed.settings.order,
            vec![OrderItem::desc("Цена")]
        );
        assert!(report.composition(Some(2)).is_err());

        // Unknown settings fields are resolved through dataset field paths or
        // skipped; unknown filter fields do not match every row.
        let unknown = DCS_DETAIL_SETTINGS_FIXTURE.replace(
            "<field>Наименование</field>",
            "<field>НаборДанных1.Наименование</field>",
        );
        let mut with_path = report.clone();
        with_path.settings_xml[1] = unknown;
        let (_, parsed) = with_path.composition(Some(1)).unwrap();
        assert_eq!(parsed.settings.fields, vec!["Наименование", "Цена"]);

        // Explicit output parameter «РасположениеИтогов = None» disables the
        // grand-total row.
        let no_totals = DCS_GROUP_SETTINGS_FIXTURE.replace(
            "</Settings>",
            "<outputParameters><dcscor:item xsi:type=\"SettingsParameterValue\"><dcscor:parameter>РасположениеИтогов</dcscor:parameter><dcscor:value xsi:type=\"dcscor:DataCompositionTotalPlacement\">None</dcscor:value></dcscor:item></outputParameters></Settings>",
        );
        let mut without_totals = report.clone();
        without_totals.settings_xml[0] = no_totals;
        let (_, parsed) = without_totals.composition(None).unwrap();
        assert!(!parsed.settings.include_totals);
    }

    #[test]
    fn dcs_schema_executes_query_with_parameters_filters_grouping_and_totals() {
        let report = dcs_report_fixture();
        let mut db = Db::new(demo_configuration());
        for (name, price) in [("Альфа", 100.0), ("Бета", 60.0), ("Гамма", 200.0)] {
            let item = db
                .create_catalog_item("Номенклатура", "", name)
                .unwrap();
            db.catalog_item_mut("Номенклатура", &item.key)
                .unwrap()
                .attrs
                .insert("Цена".into(), n(price));
        }

        // Grouped variant: data parameter МинЦена=70 (from <dataParameters>)
        // overrides schema default 50; filter Цена >= 80; one row per group
        // plus a grand total from Сумма(Цена).
        let result = report
            .execute(&db, &BTreeMap::new(), None)
            .expect("grouped DCS execution");
        assert_eq!(result.columns, vec!["Наименование", "СуммаЦены"]);
        assert_eq!(
            result.rows,
            vec![
                vec![s("Альфа"), n(100.0)],
                vec![s("Гамма"), n(200.0)],
                vec![s(""), n(300.0)],
            ]
        );

        // Detail variant: selection/filter/order, query parameter can be
        // overridden by the caller.
        let result = report
            .execute(&db, &BTreeMap::new(), Some(1))
            .expect("detail DCS execution");
        assert_eq!(result.columns, vec!["Наименование", "Цена"]);
        assert_eq!(
            result.rows,
            vec![
                vec![s("Гамма"), n(200.0)],
                vec![s("Альфа"), n(100.0)],
            ]
        );
        let params = BTreeMap::from([("МинЦена".to_string(), n(150.0))]);
        let result = report
            .execute(&db, &params, Some(1))
            .expect("detail with parameter override");
        assert_eq!(result.rows, vec![vec![s("Гамма"), n(200.0)]]);

        // Non-query data sets and malformed XML fail cleanly.
        let mut object_report = report.clone();
        object_report.schema.data_sets[0].kind = DataSetKind::Object;
        object_report.schema.data_sets[0].query = None;
        let err = object_report
            .execute(&db, &BTreeMap::new(), None)
            .unwrap_err();
        assert!(matches!(err, DcsError::Unsupported(_)), "{:?}", err);

        assert!(matches!(
            parse_data_composition_schema("<SchemaFile><dataCompositionSchema></SchemaFile>"),
            Err(DcsError::InvalidXml(_))
        ));
        let empty = parse_data_composition_schema(
            r#"<SchemaFile><dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema"/></SchemaFile>"#,
        )
        .expect("empty schema");
        assert!(empty.data_sets.is_empty());
        assert!(matches!(
            empty.build_composition(None, None),
            Err(DcsError::Unsupported(_))
        ));
        let mut bad_settings = report.clone();
        bad_settings.settings_xml = vec!["<Settings><selection></Settings>".into()];
        assert!(matches!(
            bad_settings.execute(&db, &BTreeMap::new(), None),
            Err(DcsError::InvalidXml(_))
        ));
    }

    #[test]
    fn dcs_nested_groups_use_hierarchy_composition() {
        let report = dcs_report_fixture();
        let mut nested = report.clone();
        nested.settings_xml = vec![r#"<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <item xsi:type="StructureItemGroup">
    <groupItems><item xsi:type="GroupItemField"><field>Наименование</field></item></groupItems>
    <order><item xsi:type="OrderItemField"><field>Наименование</field><orderType>Asc</orderType></item></order>
    <item xsi:type="StructureItemGroup">
      <groupItems><item xsi:type="GroupItemField"><field>Цена</field></item></groupItems>
      <order><item xsi:type="OrderItemField"><field>Цена</field><orderType>Asc</orderType></item></order>
    </item>
  </item>
</Settings>"#
            .to_string()];
        let mut db = Db::new(demo_configuration());
        for (name, price) in [("Альфа", 100.0), ("Бета", 200.0)] {
            let item = db
                .create_catalog_item("Номенклатура", "", name)
                .unwrap();
            db.catalog_item_mut("Номенклатура", &item.key)
                .unwrap()
                .attrs
                .insert("Цена".into(), n(price));
        }
        let (_, parsed) = nested.composition(None).unwrap();
        assert_eq!(
            parsed.group_levels,
            vec![
                vec!["Наименование".to_string()],
                vec!["Цена".to_string()]
            ]
        );
        let result = nested.execute(&db, &BTreeMap::new(), None).unwrap();
        // Two levels: group header, nested group header and detail per item,
        // then the grand total row.
        assert_eq!(
            result.columns,
            vec!["Наименование", "Цена", "Сумма", "СуммаЦены"]
        );
        assert_eq!(result.rows.len(), 7);
        assert_eq!(result.rows[0][0], s("Альфа"));
        assert_eq!(result.rows[0][3], n(100.0));
        assert_eq!(result.rows[1][1], n(100.0));
        assert_eq!(result.rows[2][0], s("Альфа"));
        assert_eq!(result.rows[3][0], s("Бета"));
        assert_eq!(result.rows[4][1], n(200.0));
        assert_eq!(result.rows[5][0], s("Бета"));
        assert_eq!(result.rows[6][3], n(300.0));
    }

    #[test]
    fn configuration_exposes_and_executes_attached_dcs_schema() {
        let mut config = demo_configuration();
        config.object_extras.insert(
            "ОтчетСКД".into(),
            crate::meta::ObjectExtras {
                dcs_templates: vec![DcsTemplateDef {
                    guid: "eeeeeeee-0000-0000-0000-000000000030".into(),
                    name: "ОсновнаяСхемаКомпоновкиДанных".into(),
                    synonym: "Основная схема компоновки данных".into(),
                    schema_xml: Some(DCS_SCHEMA_FIXTURE.into()),
                    settings_xml: vec![DCS_DETAIL_SETTINGS_FIXTURE.into()],
                }],
                ..Default::default()
            },
        );
        let mut db = Db::new(config);
        let item = db
            .create_catalog_item("Номенклатура", "", "Гамма")
            .unwrap();
        db.catalog_item_mut("Номенклатура", &item.key)
            .unwrap()
            .attrs
            .insert("Цена".into(), n(200.0));

        let report = db
            .config
            .data_composition_schema("ОтчетСКД")
            .expect("attached DCS schema");
        assert_eq!(report.name, "ОсновнаяСхемаКомпоновкиДанных");
        assert_eq!(
            report.variant_names(),
            vec!["Основной".to_string(), "Детальный".to_string()]
        );
        assert!(db.config.data_composition_schema("НетТакогоОтчета").is_none());
        let result = db
            .config
            .execute_data_composition(
                "ОтчетСКД",
                Some("ОсновнаяСхемаКомпоновкиДанных"),
                &db,
                &BTreeMap::new(),
                None,
            )
            .expect("execute attached DCS schema");
        assert_eq!(result.columns, vec!["Наименование", "Цена"]);
        assert_eq!(result.rows, vec![vec![s("Гамма"), n(200.0)]]);
        assert!(matches!(
            db.config.execute_data_composition(
                "НетТакогоОтчета",
                None,
                &db,
                &BTreeMap::new(),
                None
            ),
            Err(DcsError::Unsupported(_))
        ));
    }
}
