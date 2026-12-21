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
use std::cmp::Ordering;
use std::collections::BTreeMap;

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
}
