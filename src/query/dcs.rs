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

/// Boolean filter expression tree: settings filters may combine comparisons
/// with `И`/`AND` and nested `ИЛИ`/`OR` groups.
#[derive(Debug, Clone, PartialEq)]
pub enum FilterTree {
    Leaf(FilterItem),
    And(Vec<FilterTree>),
    Or(Vec<FilterTree>),
}

impl FilterTree {
    /// All leaf comparisons in the tree (the flat AND-list equivalent; OR
    /// structure is lost).
    pub fn leaves(&self) -> Vec<FilterItem> {
        let mut out = Vec::new();
        self.flatten_leaves(&mut out);
        out
    }

    fn flatten_leaves(&self, out: &mut Vec<FilterItem>) {
        match self {
            FilterTree::Leaf(item) => out.push(item.clone()),
            FilterTree::And(items) | FilterTree::Or(items) => {
                for item in items {
                    item.flatten_leaves(out);
                }
            }
        }
    }

    fn has_or(&self) -> bool {
        match self {
            FilterTree::Leaf(_) => false,
            FilterTree::And(items) => items.iter().any(FilterTree::has_or),
            FilterTree::Or(_) => true,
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
    /// `Количество(Различные …)` / `COUNT(DISTINCT …)`.
    CountDistinct,
    /// Composite total expression evaluated by
    /// [`Aggregate::expression`] (aggregate calls plus arithmetic/`ВЫБОР`).
    Expression,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aggregate {
    pub field: String,
    pub op: AggregateOp,
    /// Optional expression: the aggregate argument for `Sum`/`Count`/`Max`/
    /// `Min`/`Avg`/`CountDistinct`, or the whole expression for `Expression`.
    pub expression: Option<String>,
    /// Output column name.
    pub alias: String,
}

impl Aggregate {
    pub fn new(field: impl Into<String>, op: AggregateOp, alias: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            op,
            expression: None,
            alias: alias.into(),
        }
    }

    /// Aggregate over an expression evaluated per detail row.
    pub fn over_expression(
        op: AggregateOp,
        expression: impl Into<String>,
        alias: impl Into<String>,
    ) -> Self {
        Self {
            field: String::new(),
            op,
            expression: Some(expression.into()),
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

/// Basic cell appearance settings of a DCS item (unconditional/conditional).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Appearance {
    /// Replacement text (`Текст`).
    pub text: Option<String>,
    /// Foreground color as CSS/hex text when parsed (`ЦветТекста`).
    pub color: Option<String>,
    /// Background color as CSS/hex text when parsed (`ЦветФона`).
    pub background: Option<String>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub hidden: Option<bool>,
    pub horizontal_align: Option<String>,
    pub vertical_align: Option<String>,
    pub format: Option<String>,
}

impl Appearance {
    pub fn is_empty(&self) -> bool {
        self.text.is_none()
            && self.color.is_none()
            && self.background.is_none()
            && self.bold.is_none()
            && self.italic.is_none()
            && self.hidden.is_none()
            && self.horizontal_align.is_none()
            && self.vertical_align.is_none()
            && self.format.is_none()
    }

    /// Overlays every field set in `other` onto `self`: used to combine the
    /// unconditional report appearance with matching conditional rules
    /// (later rules override earlier ones field by field).
    pub fn merge_from(&mut self, other: &Appearance) {
        if other.text.is_some() {
            self.text = other.text.clone();
        }
        if other.color.is_some() {
            self.color = other.color.clone();
        }
        if other.background.is_some() {
            self.background = other.background.clone();
        }
        if other.bold.is_some() {
            self.bold = other.bold;
        }
        if other.italic.is_some() {
            self.italic = other.italic;
        }
        if other.hidden.is_some() {
            self.hidden = other.hidden;
        }
        if other.horizontal_align.is_some() {
            self.horizontal_align = other.horizontal_align.clone();
        }
        if other.vertical_align.is_some() {
            self.vertical_align = other.vertical_align.clone();
        }
        if other.format.is_some() {
            self.format = other.format.clone();
        }
    }
}

/// One conditional appearance rule: a filter over result fields and the
/// appearance applied to the rule's target fields (empty = all fields).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppearanceRule {
    pub fields: Vec<String>,
    pub filter: Option<FilterTree>,
    pub appearance: Appearance,
}

/// Composition settings applied to the dataset result.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    /// Detail field names in output order; empty means every dataset column.
    pub fields: Vec<String>,
    pub filter: Vec<FilterItem>,
    /// Full filter expression with OR groups (`None` = AND of `filter`).
    pub filter_tree: Option<FilterTree>,
    pub order: Vec<OrderItem>,
    /// Grouping fields; empty means detail output.
    pub grouping: Vec<String>,
    /// Aggregates computed per group (and for the grand total).
    pub aggregates: Vec<Aggregate>,
    /// Append a grand-total row after the groups.
    pub include_totals: bool,
    /// Columns computed before filtering/grouping; they can be used everywhere.
    pub calculated_fields: Vec<CalculatedField>,
    /// Parameters visible to calculated-field and total expressions (`&Имя`).
    pub parameters: BTreeMap<String, Value>,
    /// Conditional appearance rules parsed from settings (applied to report
    /// cells by [`resolve_appearance`]).
    pub appearance: Vec<AppearanceRule>,
    /// Unconditional appearance of the whole report.
    pub report_appearance: Appearance,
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

/// Appearance resolved for every cell of a [`CompositionResult`] from the
/// composition [`Settings`].
///
/// The unconditional report appearance is the base of every cell; each
/// conditional rule whose filter matches a result row then overlays its
/// appearance on the rule's target fields (empty target list = every column;
/// later rules win field by field). `hidden = true` on every cell of a row
/// hides the row; on every cell of a column hides the column. A single hidden
/// cell of a visible row/column is blanked by renderers.
///
/// Modeled: rules target result columns by name (resolved case-insensitively
/// against the result columns; unknown names are skipped) and filters are
/// evaluated against the result row values. This is the DCS appearance subset
/// parsed from `<appearance>` / `<conditionalAppearance>` settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppearanceGrid {
    pub columns: Vec<String>,
    /// Merged appearance for each result cell (`cells[row][column]`), in the
    /// same shape as [`CompositionResult::rows`].
    pub cells: Vec<Vec<Appearance>>,
    /// Rows whose every cell is hidden.
    pub hidden_rows: Vec<bool>,
    /// Columns whose every cell is hidden.
    pub hidden_columns: Vec<bool>,
}

impl AppearanceGrid {
    /// Appearance of one result cell (`None` when out of range).
    pub fn cell(&self, row: usize, column: usize) -> Option<&Appearance> {
        self.cells.get(row).and_then(|cells| cells.get(column))
    }

    pub fn is_row_hidden(&self, row: usize) -> bool {
        self.hidden_rows.get(row).copied().unwrap_or(false)
    }

    pub fn is_column_hidden(&self, column: usize) -> bool {
        self.hidden_columns.get(column).copied().unwrap_or(false)
    }

    /// Indices of the columns that are not hidden, in output order.
    pub fn visible_columns(&self) -> Vec<usize> {
        (0..self.columns.len())
            .filter(|&column| !self.is_column_hidden(column))
            .collect()
    }

    /// Indices of the rows that are not hidden, in output order.
    pub fn visible_rows(&self) -> Vec<usize> {
        (0..self.cells.len())
            .filter(|&row| !self.is_row_hidden(row))
            .collect()
    }
}

/// Resolves the per-cell appearance of a composed result from the settings
/// appearance rules (unconditional report appearance plus conditional rules).
///
/// Modeled subset: see [`AppearanceGrid`].
pub fn resolve_appearance(result: &CompositionResult, settings: &Settings) -> AppearanceGrid {
    let row_count = result.rows.len();
    let column_count = result.columns.len();
    let base = if settings.report_appearance.is_empty() {
        Appearance::default()
    } else {
        settings.report_appearance.clone()
    };
    let mut cells = vec![vec![base.clone(); column_count]; row_count];
    for rule in &settings.appearance {
        let targets: Vec<usize> = if rule.fields.is_empty() {
            (0..column_count).collect()
        } else {
            rule.fields
                .iter()
                .filter_map(|field| result.column_index(field))
                .collect()
        };
        if targets.is_empty() {
            continue;
        }
        for (row_index, row) in result.rows.iter().enumerate() {
            let matched = match &rule.filter {
                Some(tree) => matches_filter_tree(row, &result.columns, tree),
                None => true,
            };
            if !matched {
                continue;
            }
            for &column in &targets {
                cells[row_index][column].merge_from(&rule.appearance);
            }
        }
    }
    let hidden_rows: Vec<bool> = (0..row_count)
        .map(|row| column_count > 0 && cells[row].iter().all(|c| c.hidden == Some(true)))
        .collect();
    // Hidden rows do not hide columns: a column is hidden only when every
    // cell of every *visible* row in it is hidden.
    let has_visible_row = hidden_rows.iter().any(|hidden| !hidden);
    let hidden_columns: Vec<bool> = (0..column_count)
        .map(|column| {
            if has_visible_row {
                (0..row_count)
                    .filter(|&row| !hidden_rows[row])
                    .all(|row| cells[row][column].hidden == Some(true))
            } else {
                // Without visible rows only unconditional / unfiltered rules
                // can be decided: evaluate them against an empty column.
                let mut probe = base.clone();
                for rule in &settings.appearance {
                    if rule.filter.is_some() {
                        continue;
                    }
                    let targeted = rule.fields.is_empty()
                        || rule
                            .fields
                            .iter()
                            .any(|field| result.column_index(field) == Some(column));
                    if targeted {
                        probe.merge_from(&rule.appearance);
                    }
                }
                probe.hidden == Some(true)
            }
        })
        .collect();
    AppearanceGrid {
        columns: result.columns.clone(),
        cells,
        hidden_rows,
        hidden_columns,
    }
}

/// A data composition schema: query dataset(s), links and settings. The
/// primary query remains in `data_set` for compatibility; additional query
/// data sets and their `dataSetLink`s are in `extra_data_sets`/`relations`.
#[derive(Debug, Clone, PartialEq)]
pub struct CompositionSchema {
    pub name: String,
    pub data_set: QueryDataSet,
    pub extra_data_sets: Vec<QueryDataSet>,
    pub relations: Vec<DataSetRelationDef>,
    pub settings: Settings,
}

impl CompositionSchema {
    pub fn new(name: impl Into<String>, query: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            data_set: QueryDataSet::new("Набор данных", query),
            extra_data_sets: Vec::new(),
            relations: Vec::new(),
            settings: Settings::default(),
        }
    }

    /// Runs the dataset query (or joined datasets) and composes the report.
    pub fn execute(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
    ) -> Result<CompositionResult, QueryError> {
        let data = if self.extra_data_sets.is_empty() && self.relations.is_empty() {
            let (query, augmented) = prepare_dcs_query(&self.data_set.query, params);
            execute(db, &query, &augmented)?
        } else {
            let mut nodes = Vec::new();
            nodes.push(QuerySetNode {
                name: self.data_set.name.clone(),
                fields: Vec::new(),
                source: QuerySetSource::Query(self.data_set.query.clone()),
            });
            for extra in &self.extra_data_sets {
                nodes.push(QuerySetNode {
                    name: extra.name.clone(),
                    fields: Vec::new(),
                    source: QuerySetSource::Query(extra.query.clone()),
                });
            }
            let component: Vec<usize> = (0..nodes.len()).collect();
            execute_query_set_nodes(db, &nodes, 0, &component, &self.relations, params)
                .map_err(|error| match error {
                    DcsError::Query(query_error) => query_error,
                    other => QueryError::Unsupported(other.to_string()),
                })?
        };
        let mut settings = self.settings.clone();
        for (name, value) in params {
            settings.parameters.insert(name.clone(), value.clone());
        }
        Ok(compose(&data, &settings))
    }
}

/// Applies composition settings to an executed query result.
pub fn compose(data: &QueryResult, settings: &Settings) -> CompositionResult {
    let extended = extend(data, &settings.calculated_fields, &settings.parameters);
    let data = &extended;
    let columns = &data.columns;
    let filtered: Vec<&Vec<Value>> = data
        .rows
        .iter()
        .filter(|row| row_matches_filter(row, columns, settings))
        .collect();

    if settings.grouping.is_empty() {
        return compose_detail(&filtered, columns, settings);
    }
    compose_groups(&filtered, columns, settings)
}

/// Evaluates the settings filter (OR-aware tree or the flat AND list).
pub fn row_matches_filter(row: &[Value], columns: &[String], settings: &Settings) -> bool {
    match &settings.filter_tree {
        Some(tree) => matches_filter_tree(row, columns, tree),
        None => settings
            .filter
            .iter()
            .all(|item| matches_filter(row, columns, item)),
    }
}

fn matches_filter_tree(row: &[Value], columns: &[String], tree: &FilterTree) -> bool {
    match tree {
        FilterTree::Leaf(item) => matches_filter(row, columns, item),
        FilterTree::And(items) => items.iter().all(|t| matches_filter_tree(row, columns, t)),
        FilterTree::Or(items) => items.iter().any(|t| matches_filter_tree(row, columns, t)),
    }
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
            row.push(aggregate_value(
                aggregate,
                &group_rows,
                columns,
                &settings.parameters,
            ));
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
            row.push(aggregate_value(
                aggregate,
                rows,
                columns,
                &settings.parameters,
            ));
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

fn aggregate_value(
    aggregate: &Aggregate,
    rows: &[&Vec<Value>],
    columns: &[String],
    params: &BTreeMap<String, Value>,
) -> Value {
    if aggregate.op == AggregateOp::Expression {
        let expression = aggregate.expression.as_deref().unwrap_or("");
        return eval_total_expression(expression, rows, columns, params)
            .unwrap_or(Value::Undefined);
    }
    if aggregate.op == AggregateOp::Count {
        if let Some(expression) = &aggregate.expression {
            let count = rows
                .iter()
                .filter(|row| {
                    eval_expression(expression, columns, row, params)
                        .map(|value| !matches!(value, Value::Undefined | Value::Null))
                        .unwrap_or(false)
                })
                .count();
            return Value::Number(count as f64);
        }
        if aggregate.field.is_empty() {
            return Value::Number(rows.len() as f64);
        }
        let Some(index) = field_index(columns, &aggregate.field) else {
            return Value::Undefined;
        };
        let count = rows
            .iter()
            .filter(|row| !matches!(row[index], Value::Undefined | Value::Null))
            .count();
        return Value::Number(count as f64);
    }
    if aggregate.op == AggregateOp::CountDistinct {
        let mut distinct: Vec<Value> = Vec::new();
        for row in rows {
            let value = if let Some(expression) = &aggregate.expression {
                match eval_expression(expression, columns, row, params) {
                    Some(value) => value,
                    None => continue,
                }
            } else if let Some(index) = field_index(columns, &aggregate.field) {
                row[index].clone()
            } else {
                continue;
            };
            if matches!(value, Value::Undefined | Value::Null) {
                continue;
            }
            if !distinct.iter().any(|existing| values_equal(existing, &value)) {
                distinct.push(value);
            }
        }
        return Value::Number(distinct.len() as f64);
    }
    if let Some(expression) = &aggregate.expression {
        let values: Vec<Value> = rows
            .iter()
            .filter_map(|row| eval_expression(expression, columns, row, params))
            .collect();
        return aggregate_over_values(aggregate.op, &values);
    }
    let Some(index) = field_index(columns, &aggregate.field) else {
        return Value::Undefined;
    };
    let values: Vec<Value> = rows.iter().map(|row| row[index].clone()).collect();
    aggregate_over_values(aggregate.op, &values)
}

fn aggregate_over_values(op: AggregateOp, values: &[Value]) -> Value {
    let numbers = || values.iter().filter_map(number);
    match op {
        AggregateOp::Sum => Value::Number(numbers().sum()),
        AggregateOp::Avg => {
            let numbers: Vec<f64> = numbers().collect();
            if numbers.is_empty() {
                Value::Undefined
            } else {
                Value::Number(numbers.iter().sum::<f64>() / numbers.len() as f64)
            }
        }
        AggregateOp::Max => values
            .iter()
            .filter(|value| !matches!(value, Value::Undefined | Value::Null))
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
            .iter()
            .filter(|value| !matches!(value, Value::Undefined | Value::Null))
            .cloned()
            .reduce(|best, value| {
                if compare_values(&value, &best) == Some(Ordering::Less) {
                    value
                } else {
                    best
                }
            })
            .unwrap_or(Value::Undefined),
        AggregateOp::Count => Value::Number(
            values
                .iter()
                .filter(|value| !matches!(value, Value::Undefined | Value::Null))
                .count() as f64,
        ),
        AggregateOp::CountDistinct => {
            let mut distinct: Vec<Value> = Vec::new();
            for value in values {
                if matches!(value, Value::Undefined | Value::Null) {
                    continue;
                }
                if !distinct.iter().any(|existing| values_equal(existing, value)) {
                    distinct.push(value.clone());
                }
            }
            Value::Number(distinct.len() as f64)
        }
        AggregateOp::Expression => Value::Undefined,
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
fn extend(
    data: &QueryResult,
    calculated: &[CalculatedField],
    params: &BTreeMap<String, Value>,
) -> QueryResult {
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
                let value = eval_expression(&field.expression, &known, &values, params)
                    .unwrap_or(Value::Undefined);
                known.push(field.name.clone());
                values.push(value);
            }
            values
        })
        .collect();
    QueryResult { columns, rows }
}

fn eval_expression(
    expression: &str,
    columns: &[String],
    values: &[Value],
    params: &BTreeMap<String, Value>,
) -> Option<Value> {
    let mut parser = ExpressionParser {
        chars: expression.chars().collect(),
        pos: 0,
        columns,
        values,
        params,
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
    params: &'a BTreeMap<String, Value>,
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
            '&' => {
                self.bump();
                let mut name = String::new();
                while matches!(self.peek(), Some(c) if c.is_alphanumeric() || c == '_') {
                    name.push(self.bump().expect("peeked"));
                }
                if name.is_empty() {
                    return None;
                }
                Some(
                    lookup_parameter(self.params, &name)
                        .cloned()
                        .unwrap_or(Value::Undefined),
                )
            }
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
                // Qualified field paths such as `НаборДанных1.Поле` or
                // `Поле.Реквизит`.
                while self.peek() == Some('.') {
                    let next = self.chars.get(self.pos + 1).copied();
                    if !matches!(next, Some(c) if c.is_alphanumeric() || c == '_') {
                        break;
                    }
                    name.push(self.bump().expect("peeked"));
                    while matches!(self.peek(), Some(c) if c.is_alphanumeric() || c == '_') {
                        name.push(self.bump().expect("peeked"));
                    }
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
                if let Some(index) = resolve_expression_field(self.columns, &name) {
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

fn lookup_parameter<'a>(params: &'a BTreeMap<String, Value>, name: &str) -> Option<&'a Value> {
    if let Some(value) = params.get(name) {
        return Some(value);
    }
    let wanted = name.to_lowercase();
    params
        .iter()
        .find(|(key, _)| key.to_lowercase() == wanted)
        .map(|(_, value)| value)
}

fn eval_parameter_reference(
    expression: &str,
    params: &BTreeMap<String, Value>,
) -> Option<Value> {
    let trimmed = expression.trim();
    let rest = trimmed.strip_prefix('&')?;
    let mut parts = rest.split('.');
    let name = parts.next()?.trim();
    if name.is_empty() {
        return None;
    }
    let mut value = lookup_parameter(params, name)?.clone();
    for field in parts {
        let field = field.trim();
        if field.is_empty() {
            continue;
        }
        value = match value {
            Value::Structure(map) => structure_lookup(&map, field)?.clone(),
            _ => return None,
        };
    }
    Some(value)
}

fn resolve_expression_field(columns: &[String], name: &str) -> Option<usize> {
    if let Some(index) = field_index(columns, name) {
        return Some(index);
    }
    let tail = name.rsplit('.').next()?;
    let wanted = tail.to_lowercase();
    let mut found: Option<usize> = None;
    for (index, column) in columns.iter().enumerate() {
        if column.to_lowercase() == wanted {
            if found.is_some() {
                return None;
            }
            found = Some(index);
        }
    }
    found
}

fn aggregate_function(name: &str) -> Option<AggregateOp> {
    match name {
        "сумма" | "sum" => Some(AggregateOp::Sum),
        "количество" | "count" => Some(AggregateOp::Count),
        "максимум" | "max" => Some(AggregateOp::Max),
        "минимум" | "min" => Some(AggregateOp::Min),
        "среднее" | "average" | "avg" => Some(AggregateOp::Avg),
        _ => None,
    }
}

fn strip_distinct_prefix(inner: &str) -> (bool, String) {
    let trimmed = inner.trim();
    let mut split = trimmed.splitn(2, |c: char| c.is_whitespace());
    let first = split.next().unwrap_or("");
    let first_lower = first.to_lowercase();
    if first_lower == "различные" || first_lower == "distinct" {
        let rest = split.next().unwrap_or("").trim();
        (true, rest.to_string())
    } else {
        (false, trimmed.to_string())
    }
}

/// Parses `Func(arg)` covering the whole expression, returning the function,
/// its (distinct-stripped) argument and whether DISTINCT was requested.
fn parse_single_aggregate_call(expression: &str) -> Option<(AggregateOp, String, bool)> {
    let chars: Vec<char> = expression.trim().chars().collect();
    if chars.is_empty() || !(chars[0].is_alphabetic() || chars[0] == '_') {
        return None;
    }
    let mut i = 0;
    while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
        i += 1;
    }
    let name: String = chars[..i].iter().collect();
    let op = aggregate_function(&name.to_lowercase())?;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    if chars.get(i) != Some(&'(') {
        return None;
    }
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut close: Option<usize> = None;
    let mut p = i;
    while p < chars.len() {
        let ch = chars[p];
        if let Some(q) = quote {
            if ch == q {
                if q == '"' && p + 1 < chars.len() && chars[p + 1] == q {
                    p += 2;
                    continue;
                }
                quote = None;
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
            if depth == 0 {
                close = Some(p);
                break;
            }
        }
        p += 1;
    }
    let close = close?;
    if chars[close + 1..].iter().any(|c| !c.is_whitespace()) {
        return None;
    }
    let inner: String = chars[i + 1..close].iter().collect();
    let (distinct, arg) = strip_distinct_prefix(&inner);
    Some((op, arg, distinct))
}

struct AggregateCall {
    op: AggregateOp,
    arg: String,
    distinct: bool,
}

/// Replaces aggregate calls inside a composite total expression with
/// synthetic field names (`_Итог0`, `_Итог1`, …).
fn extract_total_expression(expression: &str) -> Option<(String, Vec<AggregateCall>)> {
    let chars: Vec<char> = expression.chars().collect();
    let len = chars.len();
    let mut out = String::new();
    let mut calls: Vec<AggregateCall> = Vec::new();
    let mut i = 0usize;
    while i < len {
        let ch = chars[i];
        if ch == '"' || ch == '\'' {
            let quote = ch;
            out.push(ch);
            i += 1;
            while i < len {
                let c = chars[i];
                out.push(c);
                i += 1;
                if c == quote {
                    if quote == '"' && i < len && chars[i] == quote {
                        out.push(chars[i]);
                        i += 1;
                        continue;
                    }
                    break;
                }
            }
            continue;
        }
        if ch.is_alphabetic() || ch == '_' {
            let start = i;
            while i < len && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let mut j = i;
            while j < len && chars[j].is_whitespace() {
                j += 1;
            }
            if let Some(op) = aggregate_function(&word.to_lowercase()) {
                if chars.get(j) == Some(&'(') {
                    let mut depth = 0usize;
                    let mut quote: Option<char> = None;
                    let mut close: Option<usize> = None;
                    let mut p = j;
                    while p < len {
                        let c = chars[p];
                        if let Some(q) = quote {
                            if c == q {
                                if q == '"' && p + 1 < len && chars[p + 1] == q {
                                    p += 2;
                                    continue;
                                }
                                quote = None;
                            }
                        } else if c == '"' || c == '\'' {
                            quote = Some(c);
                        } else if c == '(' {
                            depth += 1;
                        } else if c == ')' {
                            depth -= 1;
                            if depth == 0 {
                                close = Some(p);
                                break;
                            }
                        }
                        p += 1;
                    }
                    let close = close?;
                    let inner: String = chars[j + 1..close].iter().collect();
                    let (distinct, arg) = strip_distinct_prefix(&inner);
                    let index = calls.len();
                    calls.push(AggregateCall { op, arg, distinct });
                    out.push_str(&format!("_Итог{}", index));
                    i = close + 1;
                    continue;
                }
            }
            out.push_str(&word);
            continue;
        }
        out.push(ch);
        i += 1;
    }
    if calls.is_empty() {
        None
    } else {
        Some((out, calls))
    }
}

fn eval_aggregate_argument(
    op: AggregateOp,
    distinct: bool,
    arg: &str,
    rows: &[&Vec<Value>],
    columns: &[String],
    params: &BTreeMap<String, Value>,
) -> Value {
    let arg = arg.trim();
    if op == AggregateOp::Count && (arg.is_empty() || arg == "*") {
        return Value::Number(rows.len() as f64);
    }
    let mut values: Vec<Value> = Vec::new();
    for row in rows {
        if let Some(value) = eval_expression(arg, columns, row, params) {
            values.push(value);
        }
    }
    if distinct {
        let mut unique: Vec<Value> = Vec::new();
        for value in &values {
            if matches!(value, Value::Undefined | Value::Null) {
                continue;
            }
            if !unique.iter().any(|existing| values_equal(existing, value)) {
                unique.push(value.clone());
            }
        }
        if op == AggregateOp::Count {
            return Value::Number(unique.len() as f64);
        }
        return aggregate_over_values(op, &unique);
    }
    aggregate_over_values(op, &values)
}

fn eval_total_expression(
    expression: &str,
    rows: &[&Vec<Value>],
    columns: &[String],
    params: &BTreeMap<String, Value>,
) -> Option<Value> {
    let (outer, calls) = extract_total_expression(expression)?;
    let mut call_columns = Vec::new();
    let mut call_values = Vec::new();
    for (index, call) in calls.iter().enumerate() {
        call_columns.push(format!("_Итог{}", index));
        call_values.push(eval_aggregate_argument(
            call.op,
            call.distinct,
            &call.arg,
            rows,
            columns,
            params,
        ));
    }
    eval_expression(&outer, &call_columns, &call_values, params)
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
    compose_hierarchy_with_params(
        data,
        levels,
        order,
        include_totals,
        &BTreeMap::new(),
    )
}

fn compose_hierarchy_with_params(
    data: &QueryResult,
    levels: &[GroupLevel],
    order: &[OrderItem],
    include_totals: bool,
    params: &BTreeMap<String, Value>,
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
    walk_levels(&records, &data.columns, levels, order, 0, &[], params, &mut rows);

    if include_totals {
        if let Some(first) = levels.first() {
            let mut cells = BTreeMap::new();
            for aggregate in &first.aggregates {
                cells.insert(
                    aggregate.alias.clone(),
                    aggregate_value(aggregate, &records, &data.columns, params),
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

#[allow(clippy::too_many_arguments)]
fn walk_levels(
    records: &[&Vec<Value>],
    columns: &[String],
    levels: &[GroupLevel],
    order: &[OrderItem],
    level: usize,
    parent: &[(String, Value)],
    params: &BTreeMap<String, Value>,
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
                aggregate_value(aggregate, &group_records, columns, params),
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
            params,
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

/// One `dataSet` of a DCS schema. Query data sets (`DataSetQuery`) and union
/// data sets (`DataSetUnion`, with nested `items`) can be executed; object
/// data sets (`DataSetObject`) are parsed for validation and report a clear
/// unsupported error at execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataSetDef {
    pub name: String,
    pub kind: DataSetKind,
    pub data_source: String,
    pub object_name: Option<String>,
    pub query: Option<String>,
    pub fields: Vec<DataSetField>,
    /// Nested data sets of a `DataSetUnion`.
    pub items: Vec<DataSetDef>,
}

/// Join kind of a link between two data sets. 1C `dataSetLink` elements have
/// no explicit kind; they are treated as left joins by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataSetJoinKind {
    Inner,
    Left,
    Right,
    Full,
}

/// One `dataSetLink` / `dataSetRelation` of a schema, grouped by
/// source/destination data set (multiple links between the same pair form an
/// AND join condition).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataSetRelationDef {
    pub name: String,
    pub source_data_set: String,
    pub destination_data_set: String,
    pub source_expressions: Vec<String>,
    pub destination_expressions: Vec<String>,
    pub join_kind: DataSetJoinKind,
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
    /// Schema expression (`<expression>`), e.g. `&Период.ДатаНачала`.
    pub expression: Option<String>,
    pub value_type: Option<String>,
    pub use_restriction: Option<bool>,
}

/// Parsed `SchemaFile/dataCompositionSchema` document.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DcsSchema {
    pub name: String,
    pub data_sources: Vec<String>,
    /// Types of `data_sources` (`<dataSourceType>`, e.g. `Local`), parallel to
    /// the names. Empty entries mean the type was not declared.
    pub data_source_types: Vec<String>,
    pub data_sets: Vec<DataSetDef>,
    /// Links/relations between data sets (`dataSetLink` / `dataSetRelation`).
    pub relations: Vec<DataSetRelationDef>,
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

/// Default textual representation of a DCS parameter value for UI inputs.
pub fn dcs_parameter_default_text(parameter: &ParameterDef) -> String {
    match &parameter.default_value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => {
            if number.fract() == 0.0 {
                format!("{:.0}", number)
            } else {
                format!("{}", number)
            }
        }
        Some(Value::Bool(value)) => {
            if *value {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        Some(Value::Date(date)) => date.clone(),
        Some(Value::Structure(_)) => String::new(),
        _ => String::new(),
    }
}

/// Converts a simple UI input string into a parameter value using the schema
/// parameter default/type as a hint.
pub fn coerce_dcs_parameter_value(parameter: &ParameterDef, input: &str) -> Value {
    let type_hint = parameter
        .value_type
        .as_deref()
        .unwrap_or("")
        .to_lowercase();
    let trimmed = input.trim();
    let as_number = || trimmed.replace(',', ".").parse::<f64>().ok().map(Value::Number);
    let as_bool = || match trimmed.to_lowercase().as_str() {
        "true" | "1" | "да" | "истина" => Some(Value::Bool(true)),
        "false" | "0" | "нет" | "ложь" => Some(Value::Bool(false)),
        _ => None,
    };
    let as_date = || {
        let text = if trimmed.contains('T') {
            parse_dcs_date(trimmed)
        } else {
            let parts: Vec<&str> = trimmed.split('.').collect();
            if parts.len() == 3 {
                let day: u32 = parts[0].parse().ok()?;
                let month: u32 = parts[1].parse().ok()?;
                let year: u32 = parts[2].parse().ok()?;
                Some(format!(
                    "{:02}.{:02}.{:04} 00:00:00",
                    day, month, year
                ))
            } else {
                parse_dcs_date(trimmed)
            }
        }?;
        Some(Value::Date(text))
    };
    match &parameter.default_value {
        Some(Value::Bool(_)) => as_bool().unwrap_or_else(|| Value::String(input.to_string())),
        Some(Value::Number(_)) => as_number().unwrap_or(Value::Undefined),
        Some(Value::Date(_)) => as_date().unwrap_or_else(|| Value::String(input.to_string())),
        _ => {
            if type_hint.contains("boolean") || type_hint.contains("булево") {
                as_bool().unwrap_or_else(|| Value::String(input.to_string()))
            } else if type_hint.contains("decimal")
                || type_hint.contains("integer")
                || type_hint.contains("double")
                || type_hint.contains("float")
                || type_hint.contains("number")
                || type_hint.contains("число")
            {
                as_number().unwrap_or(Value::Undefined)
            } else if type_hint.contains("datetime")
                || type_hint.contains("date")
                || type_hint.contains("дата")
            {
                as_date().unwrap_or_else(|| Value::String(input.to_string()))
            } else {
                Value::String(input.to_string())
            }
        }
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
        "{:02}.{:02}.{:04} {:02}:{:02}:{:02}",
        day, month, year, hour, minute, second
    ))
}

fn current_date_ymd() -> (i64, u32, u32) {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = seconds.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 30,
    }
}

fn format_dcs_datetime(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> String {
    format!(
        "{:02}.{:02}.{:04} {:02}:{:02}:{:02}",
        day, month, year, hour, minute, second
    )
}

fn add_months(year: i64, month: u32, delta: i64) -> (i64, u32) {
    let total = year * 12 + (month as i64 - 1) + delta;
    let new_year = total.div_euclid(12);
    let new_month = (total.rem_euclid(12) + 1) as u32;
    (new_year, new_month)
}

fn compute_standard_period(variant: &str, start: Option<&str>, end: Option<&str>) -> Option<Value> {
    let variant_lower = variant.trim().to_lowercase();
    let dates: Option<(String, String)> = match variant_lower.as_str() {
        "custom" | "" => {
            let start = start.and_then(parse_dcs_date);
            let end = end.and_then(parse_dcs_date);
            match (start, end) {
                (Some(s), Some(e)) => Some((s, e)),
                _ => None,
            }
        }
        "thisday" | "today" => {
            let (y, m, d) = current_date_ymd();
            Some((
                format_dcs_datetime(y, m, d, 0, 0, 0),
                format_dcs_datetime(y, m, d, 23, 59, 59),
            ))
        }
        "thisweek" | "week" => {
            let (y, m, d) = current_date_ymd();
            let days = days_since_epoch(y, m, d);
            // 1970-01-01 was Thursday; weekday Monday=0.
            let weekday = (days + 3).rem_euclid(7);
            let monday = monday_from_days(days - weekday);
            let sunday = monday_from_days(days - weekday + 6);
            Some((
                format_dcs_datetime(monday.0, monday.1, monday.2, 0, 0, 0),
                format_dcs_datetime(sunday.0, sunday.1, sunday.2, 23, 59, 59),
            ))
        }
        "thismonth" | "month" => {
            let (y, m, _) = current_date_ymd();
            Some((
                format_dcs_datetime(y, m, 1, 0, 0, 0),
                format_dcs_datetime(y, m, days_in_month(y, m), 23, 59, 59),
            ))
        }
        "lastmonth" => {
            let (y, m, _) = current_date_ymd();
            let (py, pm) = add_months(y, m, -1);
            Some((
                format_dcs_datetime(py, pm, 1, 0, 0, 0),
                format_dcs_datetime(py, pm, days_in_month(py, pm), 23, 59, 59),
            ))
        }
        "thisquarter" | "quarter" => {
            let (y, m, _) = current_date_ymd();
            let start_month = ((m - 1) / 3) * 3 + 1;
            let end_month = start_month + 2;
            Some((
                format_dcs_datetime(y, start_month, 1, 0, 0, 0),
                format_dcs_datetime(y, end_month, days_in_month(y, end_month), 23, 59, 59),
            ))
        }
        "thishalfyear" | "halfyear" => {
            let (y, m, _) = current_date_ymd();
            let start_month = if m <= 6 { 1 } else { 7 };
            let end_month = start_month + 5;
            Some((
                format_dcs_datetime(y, start_month, 1, 0, 0, 0),
                format_dcs_datetime(y, end_month, days_in_month(y, end_month), 23, 59, 59),
            ))
        }
        "thisyear" | "year" => {
            let (y, _, _) = current_date_ymd();
            Some((
                format_dcs_datetime(y, 1, 1, 0, 0, 0),
                format_dcs_datetime(y, 12, 31, 23, 59, 59),
            ))
        }
        "lastyear" => {
            let (y, _, _) = current_date_ymd();
            let y = y - 1;
            Some((
                format_dcs_datetime(y, 1, 1, 0, 0, 0),
                format_dcs_datetime(y, 12, 31, 23, 59, 59),
            ))
        }
        _ => None,
    };
    let (start_date, end_date) = dates?;
    let mut map = BTreeMap::new();
    map.insert("variant".to_string(), Value::String(variant.trim().to_string()));
    map.insert("ДатаНачала".to_string(), Value::Date(start_date.clone()));
    map.insert("ДатаОкончания".to_string(), Value::Date(end_date.clone()));
    map.insert("startDate".to_string(), Value::Date(start_date));
    map.insert("endDate".to_string(), Value::Date(end_date));
    Some(Value::Structure(map))
}

fn days_since_epoch(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month as i64 - 3 } else { month as i64 + 9 };
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn monday_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32)
}

fn parse_standard_period(node: &XmlNode) -> Option<Value> {
    let variant = child_text(node, "variant").unwrap_or_default();
    let start = child_text(node, "startDate");
    let end = child_text(node, "endDate");
    compute_standard_period(&variant, start.as_deref(), end.as_deref())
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
        "standardperiod" => parse_standard_period(node),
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

// ---------------------------------------------------------------------------
// DCS query text preprocessing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum DcsGemKind {
    Word(String),
    StringLit,
    Brace(String),
    Symbol(char),
    Space,
}

#[derive(Debug, Clone)]
struct DcsGem {
    kind: DcsGemKind,
    start: usize,
    end: usize,
    depth: usize,
}

fn tokenize_dcs_query(query: &str) -> Vec<DcsGem> {
    let chars: Vec<(usize, char)> = query.char_indices().collect();
    let len = chars.len();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut out = Vec::new();
    while i < len {
        let (start, ch) = chars[i];
        if ch.is_whitespace() {
            let mut j = i + 1;
            while j < len && chars[j].1.is_whitespace() {
                j += 1;
            }
            let end = if j < len { chars[j].0 } else { query.len() };
            out.push(DcsGem {
                kind: DcsGemKind::Space,
                start,
                end,
                depth,
            });
            i = j;
            continue;
        }
        if ch == '/' && i + 1 < len && chars[i + 1].1 == '/' {
            let mut j = i + 2;
            while j < len && chars[j].1 != '\n' {
                j += 1;
            }
            let end = if j < len { chars[j].0 } else { query.len() };
            out.push(DcsGem {
                kind: DcsGemKind::Space,
                start,
                end,
                depth,
            });
            i = j;
            continue;
        }
        if ch == '/' && i + 1 < len && chars[i + 1].1 == '*' {
            let mut j = i + 2;
            while j + 1 < len && !(chars[j].1 == '*' && chars[j + 1].1 == '/') {
                j += 1;
            }
            let j = if j + 1 < len { j + 2 } else { len };
            let end = if j < len { chars[j].0 } else { query.len() };
            out.push(DcsGem {
                kind: DcsGemKind::Space,
                start,
                end,
                depth,
            });
            i = j;
            continue;
        }
        if ch == '"' || ch == '\'' {
            let quote = ch;
            let mut j = i + 1;
            while j < len {
                if chars[j].1 == quote {
                    if quote == '"' && j + 1 < len && chars[j + 1].1 == quote {
                        j += 2;
                        continue;
                    }
                    j += 1;
                    break;
                }
                j += 1;
            }
            let end = if j < len { chars[j].0 } else { query.len() };
            out.push(DcsGem {
                kind: DcsGemKind::StringLit,
                start,
                end,
                depth,
            });
            i = j;
            continue;
        }
        if ch == '{' {
            let mut j = i + 1;
            let mut brace_depth = 1usize;
            let mut quote: Option<char> = None;
            while j < len {
                let c = chars[j].1;
                if let Some(q) = quote {
                    if c == q {
                        if q == '"' && j + 1 < len && chars[j + 1].1 == q {
                            j += 2;
                            continue;
                        }
                        quote = None;
                    }
                } else if c == '"' || c == '\'' {
                    quote = Some(c);
                } else if c == '{' {
                    brace_depth += 1;
                } else if c == '}' {
                    brace_depth -= 1;
                    if brace_depth == 0 {
                        break;
                    }
                }
                j += 1;
            }
            let end = if j < len {
                chars[j].0 + chars[j].1.len_utf8()
            } else {
                query.len()
            };
            let content_start = if i + 1 < len { chars[i + 1].0 } else { query.len() };
            let content_end = if j < len { chars[j].0 } else { query.len() };
            let content = if content_start <= content_end && content_end <= query.len() {
                query[content_start..content_end].to_string()
            } else {
                String::new()
            };
            out.push(DcsGem {
                kind: DcsGemKind::Brace(content),
                start,
                end,
                depth,
            });
            i = if j < len { j + 1 } else { len };
            continue;
        }
        if ch == '(' {
            out.push(DcsGem {
                kind: DcsGemKind::Symbol('('),
                start,
                end: start + 1,
                depth,
            });
            depth += 1;
            i += 1;
            continue;
        }
        if ch == ')' {
            depth = depth.saturating_sub(1);
            out.push(DcsGem {
                kind: DcsGemKind::Symbol(')'),
                start,
                end: start + 1,
                depth,
            });
            i += 1;
            continue;
        }
        if ch.is_alphanumeric() || ch == '_' {
            let mut j = i + 1;
            while j < len && (chars[j].1.is_alphanumeric() || chars[j].1 == '_') {
                j += 1;
            }
            let end = if j < len { chars[j].0 } else { query.len() };
            out.push(DcsGem {
                kind: DcsGemKind::Word(query[start..end].to_string()),
                start,
                end,
                depth,
            });
            i = j;
            continue;
        }
        out.push(DcsGem {
            kind: DcsGemKind::Symbol(ch),
            start,
            end: start + ch.len_utf8(),
            depth,
        });
        i += 1;
    }
    out
}

fn gem_word_eq(gem: &DcsGem, words: &[&str]) -> bool {
    match &gem.kind {
        DcsGemKind::Word(word) => {
            let lower = word.to_lowercase();
            words.iter().any(|w| lower == *w)
        }
        _ => false,
    }
}

struct DcsEdit {
    start: usize,
    end: usize,
    replacement: String,
}

fn split_first_word(text: &str) -> (&str, &str) {
    let trimmed = text.trim_start();
    let end = trimmed
        .char_indices()
        .find(|(_, ch)| !(ch.is_alphanumeric() || *ch == '_'))
        .map(|(index, _)| index)
        .unwrap_or(trimmed.len());
    (&trimmed[..end], &trimmed[end..])
}

fn scan_top_level_chars(text: &str) -> Vec<(usize, char, usize)> {
    // (byte offset, char, parenthesis depth)
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let (pos, ch) = chars[i];
        if let Some(q) = quote {
            out.push((pos, ch, depth));
            if ch == q {
                if q == '"' && i + 1 < chars.len() && chars[i + 1].1 == q {
                    i += 1;
                    out.push((chars[i].0, chars[i].1, depth));
                } else {
                    quote = None;
                }
            }
            i += 1;
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            out.push((pos, ch, depth));
            i += 1;
            continue;
        }
        if ch == '(' {
            out.push((pos, ch, depth));
            depth += 1;
            i += 1;
            continue;
        }
        if ch == ')' {
            depth = depth.saturating_sub(1);
            out.push((pos, ch, depth));
            i += 1;
            continue;
        }
        out.push((pos, ch, depth));
        i += 1;
    }
    out
}

/// Finds a top-level (parenthesis depth 0, outside strings) keyword and
/// returns its byte span.
fn find_top_level_keyword(text: &str, words: &[&str]) -> Option<(usize, usize, String)> {
    let chars = scan_top_level_chars(text);
    let mut i = 0usize;
    while i < chars.len() {
        let (start, ch, depth) = chars[i];
        if depth == 0 && (ch.is_alphabetic() || ch == '_') {
            let mut j = i + 1;
            while j < chars.len() && (chars[j].1.is_alphanumeric() || chars[j].1 == '_') {
                j += 1;
            }
            let end = if j < chars.len() {
                chars[j].0
            } else {
                text.len()
            };
            let word = &text[start..end];
            let lower = word.to_lowercase();
            if words.iter().any(|w| lower == *w) {
                return Some((start, end, word.to_string()));
            }
            i = j;
            continue;
        }
        i += 1;
    }
    None
}

fn split_top_level_list(text: &str) -> Vec<String> {
    let chars = scan_top_level_chars(text);
    let mut out = Vec::new();
    let mut item_start = 0usize;
    for (pos, ch, depth) in chars {
        if depth == 0 && ch == ',' {
            let item = text[item_start..pos].trim();
            if !item.is_empty() {
                out.push(item.to_string());
            }
            item_start = pos + ch.len_utf8();
        }
    }
    let item = text[item_start.min(text.len())..].trim();
    if !item.is_empty() {
        out.push(item.to_string());
    }
    out
}

fn normalize_dcs_query_expr(expr: &str) -> Option<String> {
    let mut trimmed = expr.trim();
    if let Some(stripped) = trimmed.strip_suffix(".*") {
        trimmed = stripped.trim();
    }
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn normalize_dcs_select_item(item: &str) -> Option<(String, String)> {
    let item = item.trim();
    if item.is_empty() || item == "*" {
        return None;
    }
    if let Some((kw_start, kw_end, _)) = find_top_level_keyword(item, &["как", "as"]) {
        let expr_raw = item[..kw_start].trim();
        let alias_raw = item[kw_end..].trim();
        let expr = normalize_dcs_query_expr(expr_raw)?;
        let alias = alias_raw.trim().trim_matches('"').trim();
        if alias.is_empty() {
            return None;
        }
        Some((
            format!("{} КАК {}", expr, alias_raw),
            alias.to_lowercase(),
        ))
    } else {
        let expr = normalize_dcs_query_expr(item)?;
        let last = expr
            .rsplit('.')
            .next()
            .unwrap_or(&expr)
            .trim()
            .trim_matches(|c| c == '(' || c == ')')
            .trim()
            .to_string();
        if last.is_empty() || last.contains(' ') {
            return None;
        }
        Some((expr, last.to_lowercase()))
    }
}

fn is_dcs_condition_item(item: &str) -> bool {
    let chars = scan_top_level_chars(item);
    let mut i = 0usize;
    while i < chars.len() {
        let (start, ch, _) = chars[i];
        if ch == '=' || ch == '<' || ch == '>' {
            return true;
        }
        if ch.is_alphabetic() || ch == '_' {
            let mut j = i + 1;
            while j < chars.len() && (chars[j].1.is_alphanumeric() || chars[j].1 == '_') {
                j += 1;
            }
            let end = if j < chars.len() {
                chars[j].0
            } else {
                item.len()
            };
            let word = item[start..end].to_lowercase();
            if matches!(
                word.as_str(),
                "между"
                    | "between"
                    | "в"
                    | "in"
                    | "подобно"
                    | "like"
                    | "есть"
                    | "is"
                    | "не"
                    | "not"
                    | "и"
                    | "или"
                    | "and"
                    | "or"
                    | "истина"
                    | "ложь"
                    | "true"
                    | "false"
            ) {
                return true;
            }
            i = j;
            continue;
        }
        i += 1;
    }
    false
}

fn find_select_start(gems: &[DcsGem], before_idx: usize, depth: usize) -> Option<usize> {
    let mut i = before_idx;
    while i > 0 {
        i -= 1;
        let gem = &gems[i];
        if gem.depth < depth {
            break;
        }
        if gem.depth == depth {
            if matches!(gem.kind, DcsGemKind::Symbol(';')) {
                break;
            }
            if gem_word_eq(gem, &["выбрать", "select"]) {
                return Some(i);
            }
        }
    }
    None
}

fn select_has_where_before(gems: &[DcsGem], block_idx: usize, depth: usize) -> bool {
    let Some(select_idx) = find_select_start(gems, block_idx, depth) else {
        return false;
    };
    let mut has_where = false;
    for gem in gems.iter().take(block_idx).skip(select_idx + 1) {
        if gem.depth != depth {
            continue;
        }
        if gem_word_eq(gem, &["где", "where"]) {
            has_where = true;
        } else if gem_word_eq(
            gem,
            &[
                "сгруппировать",
                "group",
                "упорядочить",
                "order",
                "итоги",
                "totals",
            ],
        ) {
            has_where = false;
        }
    }
    has_where
}

fn select_clause_stops() -> &'static [&'static str] {
    &[
        "поместить",
        "into",
        "из",
        "from",
        "где",
        "where",
        "сгруппировать",
        "group",
        "упорядочить",
        "order",
        "итоги",
        "totals",
        "объединить",
        "union",
    ]
}

fn find_select_insertion(
    gems: &[DcsGem],
    select_idx: usize,
    block_idx: usize,
    depth: usize,
) -> Option<usize> {
    let stops = select_clause_stops();
    for (i, gem) in gems.iter().enumerate().skip(select_idx + 1) {
        if gem.depth != depth {
            continue;
        }
        if matches!(gem.kind, DcsGemKind::Symbol(';')) {
            return Some(i);
        }
        if gem_word_eq(gem, stops) {
            // Insert before the clause that ends the select list. If the block
            // itself precedes that clause, use the clause; if it follows
            // (e.g. after ПОМЕСТИТЬ), still insert before the first clause.
            let _ = block_idx;
            return Some(i);
        }
    }
    None
}

fn collect_select_aliases(gems: &[DcsGem], select_idx: usize, depth: usize) -> Vec<String> {
    let stops = select_clause_stops();
    let mut list_end = gems.len();
    for (i, gem) in gems.iter().enumerate().skip(select_idx + 1) {
        if gem.depth == depth
            && (matches!(gem.kind, DcsGemKind::Symbol(';')) || gem_word_eq(gem, stops))
        {
            list_end = i;
            break;
        }
    }
    let mut aliases = Vec::new();
    let mut item_start = select_idx + 1;
    let process = |start: usize, end: usize, aliases: &mut Vec<String>| {
        let slice: Vec<&DcsGem> = gems[start..end]
            .iter()
            .filter(|gem| !matches!(gem.kind, DcsGemKind::Space))
            .collect();
        if slice.is_empty() {
            return;
        }
        let mut begin = 0usize;
        while begin < slice.len()
            && gem_word_eq(slice[begin], &["разрешенные", "различные", "allowed", "distinct"])
        {
            begin += 1;
        }
        if begin >= slice.len() {
            return;
        }
        let mut as_pos = None;
        for (i, gem) in slice.iter().enumerate().skip(begin) {
            if gem_word_eq(gem, &["как", "as"]) && gem.depth == depth {
                as_pos = Some(i);
            }
        }
        if let Some(pos) = as_pos {
            if let Some(next) = slice.get(pos + 1) {
                if let DcsGemKind::Word(word) = &next.kind {
                    aliases.push(word.to_lowercase());
                }
            }
            return;
        }
        let last = slice[slice.len() - 1];
        match &last.kind {
            DcsGemKind::Word(word) => {
                let has_call = slice
                    .iter()
                    .any(|gem| matches!(gem.kind, DcsGemKind::Symbol('(')));
                if !has_call && !word.eq_ignore_ascii_case("distinct") {
                    aliases.push(word.to_lowercase());
                }
            }
            _ => {}
        }
    };
    for (i, gem) in gems.iter().enumerate().skip(select_idx + 1).take(list_end.saturating_sub(select_idx + 1)) {
        if gem.depth == depth && matches!(gem.kind, DcsGemKind::Symbol(',')) {
            process(item_start, i, &mut aliases);
            item_start = i + 1;
        }
    }
    process(item_start, list_end, &mut aliases);
    aliases
}

fn is_fully_parenthesized_dcs(text: &str) -> bool {
    let trimmed = text.trim();
    if !trimmed.starts_with('(') || !trimmed.ends_with(')') {
        return false;
    }
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut last_close_start = 0usize;
    let mut chars = trimmed.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                if q == '"' && chars.peek().map(|(_, c)| *c) == Some('"') {
                    chars.next();
                } else {
                    quote = None;
                }
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
            if depth == 0 {
                last_close_start = index;
            }
        }
    }
    depth == 0 && last_close_start == trimmed.len() - 1
}

fn parenthesize_dcs_condition(condition: &str) -> String {
    if is_fully_parenthesized_dcs(condition) {
        condition.trim().to_string()
    } else {
        format!("({})", condition.trim())
    }
}

fn apply_dcs_edits(query: &str, mut edits: Vec<DcsEdit>) -> String {
    if edits.is_empty() {
        return query.to_string();
    }
    edits.sort_by_key(|edit| (edit.start, edit.end));
    let mut out = String::new();
    let mut pos = 0usize;
    let mut i = 0usize;
    while i < edits.len() {
        let start = edits[i].start;
        if start < pos {
            i += 1;
            continue;
        }
        let mut inserts = String::new();
        while i < edits.len() && edits[i].start == start && edits[i].end == start {
            inserts.push_str(&edits[i].replacement);
            i += 1;
        }
        out.push_str(&query[pos..start]);
        out.push_str(&inserts);
        if i < edits.len() && edits[i].start == start {
            out.push_str(&edits[i].replacement);
            pos = edits[i].end;
            i += 1;
        } else {
            pos = start;
        }
    }
    if pos <= query.len() {
        out.push_str(&query[pos..]);
    }
    out
}

/// Removes DCS query-text extension blocks (`{ВЫБРАТЬ ...}`, `{ГДЕ ...}`,
/// `{ЛЕВОЕ СОЕДИНЕНИЕ ...}` ...) without expanding them. Regular `Запрос`
/// objects generated by standard subsystems (e.g. ЗУП/БСП query builders)
/// carry such optional DCS blocks in their text; when the query is executed
/// directly (outside a DCS schema) only the main query text is used, so the
/// optional blocks are dropped.
pub fn strip_query_extensions(query: &str) -> String {
    if !query.contains('{') {
        return query.to_string();
    }
    let gems = tokenize_dcs_query(query);
    let mut out = String::with_capacity(query.len());
    for gem in &gems {
        match &gem.kind {
            DcsGemKind::Brace(content) => {
                let (first, _) = split_first_word(content.trim());
                // DCS user-selection / filtering / ordering / totals extensions
                // are ignored by a plain Query; joins (including nested ones)
                // are part of the executable query text and keep their content.
                let lower = first.to_lowercase();
                let drop = matches!(
                    lower.as_str(),
                    "выбрать"
                        | "select"
                        | "где"
                        | "where"
                        | "упорядочить"
                        | "order"
                        | "итоги"
                        | "totals"
                );
                let join_group = matches!(
                    lower.as_str(),
                    "левое"
                        | "left"
                        | "внутреннее"
                        | "inner"
                        | "правое"
                        | "right"
                        | "полное"
                        | "full"
                        | "соединение"
                        | "join"
                        | "объединить"
                        | "union"
                );
                if drop {
                    out.push(' ');
                } else if join_group {
                    // 1C join group syntax `{ ... }` is part of the query
                    // language and is kept verbatim for the parser (including
                    // nested groups).
                    out.push_str(&query[gem.start..gem.end]);
                } else {
                    out.push_str(&strip_query_extensions(content));
                }
            }
            _ => out.push_str(&query[gem.start..gem.end]),
        }
    }
    out
}

/// Expands DCS query-text extensions (`{ВЫБРАТЬ ...}`, `{ГДЕ ...}`,
/// `{ЛЕВОЕ СОЕДИНЕНИЕ ...}` wrappers, parameter wrappers) into plain 1C
/// query text understood by the query engine.
pub fn preprocess_dcs_query(query: &str) -> String {
    if !query.contains('{') {
        return query.to_string();
    }
    let gems = tokenize_dcs_query(query);
    struct Block {
        gem_idx: usize,
        depth: usize,
        content: String,
    }
    let mut blocks = Vec::new();
    for (idx, gem) in gems.iter().enumerate() {
        if let DcsGemKind::Brace(content) = &gem.kind {
            blocks.push(Block {
                gem_idx: idx,
                depth: gem.depth,
                content: content.clone(),
            });
        }
    }
    if blocks.is_empty() {
        return query.to_string();
    }
    let mut edits = Vec::new();
    for block in &blocks {
        let content = block.content.trim();
        let (keyword, rest) = split_first_word(content);
        let lower = keyword.to_lowercase();
        let gem = &gems[block.gem_idx];
        match lower.as_str() {
            "выбрать" | "select" => {
                let items = split_top_level_list(rest);
                let Some(select_idx) = find_select_start(&gems, block.gem_idx, block.depth) else {
                    edits.push(DcsEdit {
                        start: gem.start,
                        end: gem.end,
                        replacement: String::new(),
                    });
                    continue;
                };
                let existing = collect_select_aliases(&gems, select_idx, block.depth);
                let mut extras: Vec<(String, String)> = Vec::new();
                for item in items {
                    if let Some((sql, alias_key)) = normalize_dcs_select_item(&item) {
                        if existing.iter().any(|alias| alias == &alias_key)
                            || extras.iter().any(|(_, alias)| alias == &alias_key)
                        {
                            continue;
                        }
                        extras.push((sql, alias_key));
                    }
                }
                if !extras.is_empty() {
                    let insertion_idx =
                        find_select_insertion(&gems, select_idx, block.gem_idx, block.depth)
                            .unwrap_or(block.gem_idx);
                    let insert_pos = gems[insertion_idx].start;
                    let text = format!(
                        ", {} ",
                        extras
                            .iter()
                            .map(|(sql, _)| sql.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                    edits.push(DcsEdit {
                        start: insert_pos,
                        end: insert_pos,
                        replacement: text,
                    });
                }
                edits.push(DcsEdit {
                    start: gem.start,
                    end: gem.end,
                    replacement: String::new(),
                });
            }
            "где" | "where" => {
                let items = split_top_level_list(rest);
                let mut conditions = Vec::new();
                for item in items {
                    let item = item.trim();
                    if item.is_empty() {
                        continue;
                    }
                    if find_top_level_keyword(item, &["как", "as"]).is_some() {
                        continue;
                    }
                    if item.contains(".*") {
                        continue;
                    }
                    if is_dcs_condition_item(item) {
                        conditions.push(item.to_string());
                    }
                }
                let replacement = if conditions.is_empty() {
                    String::new()
                } else {
                    let has_where = select_has_where_before(&gems, block.gem_idx, block.depth);
                    let joined = conditions
                        .iter()
                        .map(|condition| parenthesize_dcs_condition(condition))
                        .collect::<Vec<_>>()
                        .join(" И ");
                    if has_where {
                        format!("И {}", joined)
                    } else {
                        format!("ГДЕ {}", joined)
                    }
                };
                edits.push(DcsEdit {
                    start: gem.start,
                    end: gem.end,
                    replacement,
                });
            }
            _ => {
                let trimmed = block.content.trim();
                let (first_word, _) = split_first_word(trimmed);
                let is_join = matches!(
                    first_word.to_lowercase().as_str(),
                    "левое"
                        | "left"
                        | "внутреннее"
                        | "inner"
                        | "правое"
                        | "right"
                        | "полное"
                        | "full"
                        | "соединение"
                        | "join"
                        | "объединить"
                        | "union"
                );
                let replacement = if trimmed.is_empty() {
                    String::new()
                } else if is_join {
                    block.content.clone()
                } else if trimmed.contains(".*")
                    || find_top_level_keyword(trimmed, &["как", "as"]).is_some()
                {
                    // Field-expansion list of a virtual table parameter.
                    String::new()
                } else {
                    block.content.clone()
                };
                edits.push(DcsEdit {
                    start: gem.start,
                    end: gem.end,
                    replacement,
                });
            }
        }
    }
    apply_dcs_edits(query, edits)
}

/// Rewrites `&Параметр.Поле` references into simple synthetic parameters
/// (`&Параметр__Поле`) understood by the query engine.
fn rewrite_dcs_parameter_dots(
    query: &str,
) -> (String, Vec<(String, String, Vec<String>)>) {
    let chars: Vec<(usize, char)> = query.char_indices().collect();
    let len = chars.len();
    let mut out = String::new();
    let mut refs = Vec::new();
    let mut i = 0usize;
    while i < len {
        let (start, ch) = chars[i];
        if ch == '"' || ch == '\'' {
            let quote = ch;
            let mut j = i + 1;
            while j < len {
                if chars[j].1 == quote {
                    if quote == '"' && j + 1 < len && chars[j + 1].1 == quote {
                        j += 2;
                        continue;
                    }
                    j += 1;
                    break;
                }
                j += 1;
            }
            let end = if j < len { chars[j].0 } else { query.len() };
            out.push_str(&query[start..end]);
            i = j;
            continue;
        }
        if ch == '/' && i + 1 < len && chars[i + 1].1 == '/' {
            let mut j = i + 2;
            while j < len && chars[j].1 != '\n' {
                j += 1;
            }
            let end = if j < len { chars[j].0 } else { query.len() };
            out.push_str(&query[start..end]);
            i = j;
            continue;
        }
        if ch == '&'
            && i + 1 < len
            && (chars[i + 1].1.is_alphabetic() || chars[i + 1].1 == '_')
        {
            let mut j = i + 1;
            while j < len && (chars[j].1.is_alphanumeric() || chars[j].1 == '_') {
                j += 1;
            }
            let param_end = if j < len { chars[j].0 } else { query.len() };
            let param = query[chars[i + 1].0..param_end].to_string();
            let mut fields = Vec::new();
            let mut k = j;
            loop {
                if k + 1 < len
                    && chars[k].1 == '.'
                    && (chars[k + 1].1.is_alphabetic() || chars[k + 1].1 == '_')
                {
                    let field_start = chars[k + 1].0;
                    let mut m = k + 1;
                    while m < len && (chars[m].1.is_alphanumeric() || chars[m].1 == '_') {
                        m += 1;
                    }
                    let field_end = if m < len { chars[m].0 } else { query.len() };
                    fields.push(query[field_start..field_end].to_string());
                    k = m;
                } else {
                    break;
                }
            }
            if fields.is_empty() {
                let end = if j < len { chars[j].0 } else { query.len() };
                out.push_str(&query[start..end]);
                i = j;
            } else {
                let synthetic = format!("{}__{}", param, fields.join("__"));
                out.push('&');
                out.push_str(&synthetic);
                refs.push((synthetic, param, fields));
                i = k;
            }
            continue;
        }
        out.push(ch);
        i += 1;
    }
    (out, refs)
}

fn structure_lookup<'a>(map: &'a BTreeMap<String, Value>, name: &str) -> Option<&'a Value> {
    map.get(name).or_else(|| {
        let wanted = name.to_lowercase();
        map.iter()
            .find(|(key, _)| key.to_lowercase() == wanted)
            .map(|(_, value)| value)
    })
}

fn prepare_dcs_query(
    query: &str,
    params: &BTreeMap<String, Value>,
) -> (String, BTreeMap<String, Value>) {
    let expanded = preprocess_dcs_query(query);
    let (rewritten, refs) = rewrite_dcs_parameter_dots(&expanded);
    let mut augmented = params.clone();
    for (synthetic, param, fields) in refs {
        if augmented.contains_key(&synthetic) {
            continue;
        }
        let mut value = lookup_parameter(&augmented, &param).cloned();
        for field in fields {
            value = match value {
                Some(Value::Structure(map)) => structure_lookup(&map, &field).cloned(),
                _ => None,
            };
        }
        if let Some(value) = value {
            augmented.insert(synthetic, value);
        }
    }
    (rewritten, augmented)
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
                schema
                    .data_source_types
                    .push(child_text(source, "dataSourceType").unwrap_or_default());
            }
        }
    }
    for data_set in schema_node.children_named("dataSet") {
        schema.data_sets.push(parse_data_set_node(data_set));
    }
    for link in schema_node.children_named("dataSetLink") {
        let source = child_text(link, "sourceDataSet").unwrap_or_default();
        let destination = child_text(link, "destinationDataSet").unwrap_or_default();
        let source_expression = child_text(link, "sourceExpression").unwrap_or_default();
        let destination_expression = child_text(link, "destinationExpression").unwrap_or_default();
        let source_expression = source_expression.trim().to_string();
        let destination_expression = destination_expression.trim().to_string();
        if source.trim().is_empty()
            || destination.trim().is_empty()
            || source_expression.is_empty()
            || destination_expression.is_empty()
        {
            continue;
        }
        let join_kind = parse_join_kind(
            child_text(link, "joinType")
                .or_else(|| child_text(link, "joinKind"))
                .or_else(|| child_text(link, "relationType"))
                .as_deref(),
        );
        let name = child_text(link, "name").unwrap_or_default();
        add_schema_relation(
            &mut schema.relations,
            name,
            source.trim(),
            destination.trim(),
            source_expression,
            destination_expression,
            join_kind,
        );
    }
    for relation in schema_node.children_named("dataSetRelation") {
        let source = child_text(relation, "parentDataSet")
            .or_else(|| child_text(relation, "sourceDataSet"))
            .unwrap_or_default();
        let destination = child_text(relation, "childDataSet")
            .or_else(|| child_text(relation, "destinationDataSet"))
            .unwrap_or_default();
        let join_kind = parse_join_kind(
            child_text(relation, "joinType")
                .or_else(|| child_text(relation, "joinKind"))
                .as_deref(),
        );
        let name = child_text(relation, "name").unwrap_or_default();
        let mut expressions = Vec::new();
        if let Some(container) = relation.child("expressions") {
            for item in container.children_named("item") {
                let parent_field = child_text(item, "parentField")
                    .or_else(|| child_text(item, "sourceField"))
                    .unwrap_or_default();
                let child_field = child_text(item, "childField")
                    .or_else(|| child_text(item, "destinationField"))
                    .unwrap_or_default();
                let parent_field = parent_field.trim().to_string();
                let child_field = child_field.trim().to_string();
                if !parent_field.is_empty() && !child_field.is_empty() {
                    expressions.push((parent_field, child_field));
                }
            }
        }
        for (parent_field, child_field) in expressions {
            add_schema_relation(
                &mut schema.relations,
                name.clone(),
                source.trim(),
                destination.trim(),
                parent_field,
                child_field,
                join_kind,
            );
        }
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
        let expression = child_text(parameter, "expression")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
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
            expression,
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

fn parse_data_set_node(data_set: &XmlNode) -> DataSetDef {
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
    let mut items = Vec::new();
    for item in data_set.children_named("item") {
        let item_type = item.attr_local("type").unwrap_or("");
        let local = item_type.rsplit(':').next().unwrap_or(item_type);
        if local.starts_with("DataSet") {
            items.push(parse_data_set_node(item));
        }
    }
    DataSetDef {
        name,
        kind,
        data_source,
        object_name,
        query,
        fields,
        items,
    }
}

fn parse_join_kind(text: Option<&str>) -> DataSetJoinKind {
    let value = text.unwrap_or("").trim().to_lowercase();
    match value.as_str() {
        "inner" | "внутреннее" | "innerjoin" => DataSetJoinKind::Inner,
        "right" | "правое" | "rightouter" => DataSetJoinKind::Right,
        "full" | "полное" | "fullouter" => DataSetJoinKind::Full,
        _ => DataSetJoinKind::Left,
    }
}

#[allow(clippy::too_many_arguments)]
fn add_schema_relation(
    relations: &mut Vec<DataSetRelationDef>,
    name: String,
    source: &str,
    destination: &str,
    source_expression: String,
    destination_expression: String,
    join_kind: DataSetJoinKind,
) {
    if let Some(existing) = relations.iter_mut().find(|relation| {
        relation.source_data_set.to_lowercase() == source.to_lowercase()
            && relation.destination_data_set.to_lowercase() == destination.to_lowercase()
    }) {
        existing.source_expressions.push(source_expression);
        existing
            .destination_expressions
            .push(destination_expression);
        if existing.join_kind == DataSetJoinKind::Left && join_kind != DataSetJoinKind::Left {
            existing.join_kind = join_kind;
        }
        if existing.name.is_empty() && !name.is_empty() {
            existing.name = name;
        }
        return;
    }
    relations.push(DataSetRelationDef {
        name,
        source_data_set: source.to_string(),
        destination_data_set: destination.to_string(),
        source_expressions: vec![source_expression],
        destination_expressions: vec![destination_expression],
        join_kind,
    });
}

#[derive(Debug, Clone)]
enum RawFilter {
    Leaf(String, Comparison, Value),
    And(Vec<RawFilter>),
    Or(Vec<RawFilter>),
}

#[derive(Debug, Clone)]
struct RawAppearanceRule {
    fields: Vec<String>,
    filter: Option<RawFilter>,
    appearance: Appearance,
}

#[derive(Debug, Clone, Default)]
struct RawSettings {
    selection: Vec<String>,
    selection_auto: bool,
    filter: Option<RawFilter>,
    order: Vec<OrderItem>,
    group_levels: Vec<Vec<String>>,
    data_parameters: BTreeMap<String, Value>,
    /// `outputParameters/РасположениеИтогов`: `Some(false)` when totals are
    /// explicitly placed nowhere (`None`), `Some(true)` for other placements.
    show_totals: Option<bool>,
    appearance: Vec<RawAppearanceRule>,
    report_appearance: Appearance,
}

fn parse_appearance_node(node: &XmlNode) -> Appearance {
    let mut appearance = Appearance::default();
    for item in node.children_named("item") {
        if child_text(item, "use")
            .map(|value| value.eq_ignore_ascii_case("false"))
            .unwrap_or(false)
        {
            continue;
        }
        let Some(parameter) = child_text(item, "parameter") else {
            continue;
        };
        let Some(value_node) = item.child("value") else {
            continue;
        };
        let text = value_node.text();
        let trimmed = text.trim();
        match parameter.trim().to_lowercase().as_str() {
            "цветфона" | "backgroundcolor" => {
                if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("auto") {
                    appearance.background = Some(trimmed.to_string());
                }
            }
            "цветтекста" | "textcolor" => {
                if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("auto") {
                    appearance.color = Some(trimmed.to_string());
                }
            }
            "текст" | "text" => appearance.text = Some(text.clone()),
            "формат" | "format" => appearance.format = Some(trimmed.to_string()),
            "горизонтальноеположение" | "horizontalalign" => {
                appearance.horizontal_align = Some(trimmed.to_string());
            }
            "вертикальноеположение" | "verticalalign" => {
                appearance.vertical_align = Some(trimmed.to_string());
            }
            "видимость" | "visible" => {
                if trimmed.eq_ignore_ascii_case("false")
                    || trimmed.eq_ignore_ascii_case("ложь")
                {
                    appearance.hidden = Some(true);
                } else if trimmed.eq_ignore_ascii_case("true")
                    || trimmed.eq_ignore_ascii_case("истина")
                {
                    appearance.hidden = Some(false);
                }
            }
            "жирный" | "bold" => {
                if trimmed.eq_ignore_ascii_case("true")
                    || trimmed.eq_ignore_ascii_case("истина")
                {
                    appearance.bold = Some(true);
                } else if trimmed.eq_ignore_ascii_case("false")
                    || trimmed.eq_ignore_ascii_case("ложь")
                {
                    appearance.bold = Some(false);
                }
            }
            "курсив" | "italic" => {
                if trimmed.eq_ignore_ascii_case("true")
                    || trimmed.eq_ignore_ascii_case("истина")
                {
                    appearance.italic = Some(true);
                } else if trimmed.eq_ignore_ascii_case("false")
                    || trimmed.eq_ignore_ascii_case("ложь")
                {
                    appearance.italic = Some(false);
                }
            }
            _ => {}
        }
    }
    appearance
}

fn collect_selection_field_names(node: &XmlNode, out: &mut Vec<String>) {
    let mut fields = Vec::new();
    collect_descendants(node, "field", &mut fields);
    for field in fields {
        let name = field.text();
        let name = name.trim();
        if !name.is_empty()
            && !out
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(name))
        {
            out.push(name.to_string());
        }
    }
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

fn parse_filter_node(item: &XmlNode, depth: usize) -> Option<RawFilter> {
    if depth > 24 {
        return None;
    }
    if child_text(item, "use")
        .map(|value| value.eq_ignore_ascii_case("false"))
        .unwrap_or(false)
    {
        return None;
    }
    let xsi_type = item.attr_local("type").unwrap_or("");
    let local_type = xsi_type.rsplit(':').next().unwrap_or(xsi_type);
    match local_type {
        "FilterItemComparison" => {
            let Some(left) = item.child("left") else {
                return None;
            };
            let field = left.text();
            if field.is_empty() {
                return None;
            }
            let Some(comparison_type) = child_text(item, "comparisonType") else {
                return None;
            };
            let comparison = match comparison_type.trim().to_ascii_lowercase().as_str() {
                "equal" => Comparison::Eq,
                "notequal" => Comparison::Ne,
                "greater" => Comparison::Gt,
                "greaterorequal" => Comparison::Ge,
                "less" => Comparison::Lt,
                "lessorequal" => Comparison::Le,
                "contains" => Comparison::Contains,
                _ => return None,
            };
            let Some(right) = item.child("right") else {
                return None;
            };
            let Some(value) = parse_typed_value(right) else {
                return None;
            };
            Some(RawFilter::Leaf(field, comparison, value))
        }
        "FilterItemGroup" => {
            let is_or = child_text(item, "groupType")
                .map(|value| value.trim().eq_ignore_ascii_case("or"))
                .unwrap_or(false);
            let container = item.child("items").unwrap_or(item);
            let mut children = Vec::new();
            for child in container.children_named("item") {
                if let Some(node) = parse_filter_node(child, depth + 1) {
                    children.push(node);
                }
            }
            if children.is_empty() {
                return None;
            }
            if is_or {
                Some(RawFilter::Or(children))
            } else {
                Some(RawFilter::And(children))
            }
        }
        _ => None,
    }
}

fn parse_filter_items(node: &XmlNode, out: &mut Option<RawFilter>, depth: usize) {
    if depth > 24 {
        return;
    }
    let mut children = Vec::new();
    for item in node.children_named("item") {
        if let Some(child) = parse_filter_node(item, depth + 1) {
            children.push(child);
        }
    }
    if children.is_empty() {
        return;
    }
    let combined = if children.len() == 1 {
        children.into_iter().next().expect("one child")
    } else {
        RawFilter::And(children)
    };
    *out = Some(match out.take() {
        Some(existing) => RawFilter::And(vec![existing, combined]),
        None => combined,
    });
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
    if let Some(appearance) = settings_node.child("appearance") {
        raw.report_appearance = parse_appearance_node(appearance);
    }
    if let Some(conditional) = settings_node.child("conditionalAppearance") {
        for item in conditional.children_named("item") {
            if child_text(item, "use")
                .map(|value| value.eq_ignore_ascii_case("false"))
                .unwrap_or(false)
            {
                continue;
            }
            let appearance = item
                .child("appearance")
                .map(parse_appearance_node)
                .unwrap_or_default();
            if appearance.is_empty() {
                continue;
            }
            let mut fields = Vec::new();
            if let Some(selection) = item.child("selection") {
                collect_selection_field_names(selection, &mut fields);
            }
            let filter = item.child("filter").and_then(|filter| {
                let mut raw_filter = None;
                parse_filter_items(filter, &mut raw_filter, 0);
                raw_filter
            });
            raw.appearance.push(RawAppearanceRule {
                fields,
                filter,
                appearance,
            });
        }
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
/// the component data set fields and calculated fields. For joined data sets
/// ambiguous field names are returned qualified as `Набор.Поле`.
fn resolve_dcs_field_path(schema: &DcsSchema, raw: &str) -> Option<String> {
    schema.resolve_field_path(raw)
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
    let alias = resolve_dcs_field_path(schema, total.data_path.trim())
        .unwrap_or_else(|| total.data_path.trim().to_string());
    if alias.is_empty() {
        return None;
    }
    if let Some((op, argument, distinct)) = parse_single_aggregate_call(expression) {
        let argument = argument.trim();
        let numeric_literal = argument.parse::<f64>().is_ok();
        if distinct {
            if let Some(field) = resolve_dcs_field_path(schema, argument) {
                return Some(Aggregate {
                    field,
                    op: AggregateOp::CountDistinct,
                    expression: None,
                    alias,
                });
            }
            return Some(Aggregate {
                field: String::new(),
                op: if op == AggregateOp::Count {
                    AggregateOp::CountDistinct
                } else {
                    op
                },
                expression: Some(argument.to_string()),
                alias,
            });
        }
        if let Some(field) = resolve_dcs_field_path(schema, argument) {
            // In 1C `Сумма(1)` counts rows of the group.
            let op = if op == AggregateOp::Sum && numeric_literal {
                AggregateOp::Count
            } else {
                op
            };
            if op == AggregateOp::Count && numeric_literal {
                return Some(Aggregate::new("", AggregateOp::Count, alias));
            }
            return Some(Aggregate::new(field, op, alias));
        }
        if op == AggregateOp::Count && (argument.is_empty() || argument == "*") {
            return Some(Aggregate::new("", AggregateOp::Count, alias));
        }
        if argument.is_empty() {
            return None;
        }
        // Aggregate over a row expression (`Сумма(Цена * Количество)`,
        // `Сумма(ВЫБОР ...)`, …).
        return Some(Aggregate {
            field: String::new(),
            op,
            expression: Some(argument.to_string()),
            alias,
        });
    }
    if extract_total_expression(expression).is_some() {
        return Some(Aggregate {
            field: String::new(),
            op: AggregateOp::Expression,
            expression: Some(expression.to_string()),
            alias,
        });
    }
    None
}

#[derive(Debug, Clone)]
enum QuerySetSource {
    Query(String),
    Union(Vec<QuerySetNode>),
    Object(String),
    Other(String),
}

#[derive(Debug, Clone)]
struct QuerySetNode {
    name: String,
    fields: Vec<DataSetField>,
    source: QuerySetSource,
}

fn query_set_node_from_def(def: &DataSetDef) -> QuerySetNode {
    let source = match &def.kind {
        DataSetKind::Query => QuerySetSource::Query(def.query.clone().unwrap_or_default()),
        DataSetKind::Union => QuerySetSource::Union(
            def.items.iter().map(query_set_node_from_def).collect(),
        ),
        DataSetKind::Object => QuerySetSource::Object(
            def.object_name
                .clone()
                .unwrap_or_else(|| def.name.clone()),
        ),
        DataSetKind::Other(kind) => QuerySetSource::Other(kind.clone()),
    };
    QuerySetNode {
        name: def.name.clone(),
        fields: def.fields.clone(),
        source,
    }
}

fn join_key(values: &[Value]) -> Option<String> {
    let mut key = String::new();
    for value in values {
        let part = match value {
            Value::Null | Value::Undefined => return None,
            Value::Bool(b) => format!("b:{}", b),
            Value::Number(n) => format!("n:{}", n),
            Value::String(s) => format!("s:{}", s),
            Value::Date(d) => format!("d:{}", d),
            Value::Ref(r) => format!("r:{}:{}", r.object, r.key),
            other => format!("o:{:?}", other),
        };
        key.push_str(&part);
        key.push('\u{1}');
    }
    Some(key)
}

fn execute_dataset_node_raw(
    db: &Db,
    node: &QuerySetNode,
    params: &BTreeMap<String, Value>,
) -> Result<(Vec<String>, Vec<Vec<Value>>, Vec<DataSetField>), DcsError> {
    match &node.source {
        QuerySetSource::Query(query) => {
            if query.trim().is_empty() {
                return Err(DcsError::Unsupported(format!(
                    "data set «{}» has no query text",
                    node.name
                )));
            }
            let (prepared_query, augmented) = prepare_dcs_query(query, params);
            let result = execute(db, &prepared_query, &augmented)?;
            Ok((result.columns, result.rows, node.fields.clone()))
        }
        QuerySetSource::Union(items) => {
            if items.is_empty() {
                return Err(DcsError::Unsupported(format!(
                    "union data set «{}» has no items",
                    node.name
                )));
            }
            let mut item_results = Vec::new();
            for item in items {
                item_results.push(execute_dataset_node_raw(db, item, params)?);
            }
            let target_columns: Vec<String> = if !node.fields.is_empty() {
                node.fields.iter().map(|field| field.field.clone()).collect()
            } else {
                item_results[0].0.clone()
            };
            let mut rows = Vec::new();
            for (columns, item_rows, _) in &item_results {
                let mut indices = Vec::new();
                for (position, target) in target_columns.iter().enumerate() {
                    let wanted = target.to_lowercase();
                    let found = columns.iter().position(|column| {
                        let col_lower = column.to_lowercase();
                        col_lower == wanted
                            || column
                                .rsplit('.')
                                .next()
                                .map(|tail| tail.to_lowercase() == wanted)
                                .unwrap_or(false)
                    });
                    let index = found.or_else(|| {
                        if position < columns.len() {
                            let tail = target
                                .rsplit('.')
                                .next()
                                .unwrap_or(target)
                                .to_lowercase();
                            columns.iter().position(|column| {
                                column
                                    .rsplit('.')
                                    .next()
                                    .map(|c| c.to_lowercase() == tail)
                                    .unwrap_or(false)
                            })
                        } else {
                            None
                        }
                    });
                    indices.push(index);
                }
                for row in item_rows {
                    let projected: Vec<Value> = indices
                        .iter()
                        .map(|index| {
                            index
                                .and_then(|index| row.get(index).cloned())
                                .unwrap_or(Value::Null)
                        })
                        .collect();
                    rows.push(projected);
                }
            }
            Ok((target_columns, rows, node.fields.clone()))
        }
        QuerySetSource::Object(object_name) => Err(DcsError::Unsupported(format!(
            "data set «{}» is DataSetObject («{}»): object data sources are not supported",
            node.name, object_name
        ))),
        QuerySetSource::Other(kind) => Err(DcsError::Unsupported(format!(
            "data set «{}» has unsupported kind {}",
            node.name, kind
        ))),
    }
}

struct PreparedDataSet {
    fields: Vec<DataSetField>,
    columns: Vec<String>,
    rows: Vec<Vec<Value>>,
}

fn resolve_relation_field_index(prepared: &PreparedDataSet, expression: &str) -> Option<usize> {
    let expression = expression.trim();
    if expression.is_empty() {
        return None;
    }
    let wanted = expression.to_lowercase();
    if let Some(index) = prepared
        .columns
        .iter()
        .position(|column| column.to_lowercase() == wanted)
    {
        return Some(index);
    }
    if let Some(tail) = expression.rsplit('.').next() {
        let tail_lower = tail.to_lowercase();
        if let Some(index) = prepared
            .columns
            .iter()
            .position(|column| column.to_lowercase() == tail_lower)
        {
            return Some(index);
        }
        if let Some(field) = prepared.fields.iter().find(|field| {
            field.field.to_lowercase() == wanted
                || field.data_path.to_lowercase() == wanted
                || field
                    .data_path
                    .rsplit('.')
                    .next()
                    .map(|last| last.to_lowercase() == tail_lower)
                    .unwrap_or(false)
        }) {
            if let Some(index) = prepared
                .columns
                .iter()
                .position(|column| column.to_lowercase() == field.field.to_lowercase())
            {
                return Some(index);
            }
        }
    }
    None
}

fn execute_query_set_nodes(
    db: &Db,
    nodes: &[QuerySetNode],
    primary_index: usize,
    component: &[usize],
    relations: &[DataSetRelationDef],
    params: &BTreeMap<String, Value>,
) -> Result<QueryResult, DcsError> {
    if component.is_empty() || primary_index >= nodes.len() {
        return Err(DcsError::Unsupported(
            "data composition schema has no executable data set".to_string(),
        ));
    }
    let multi = component.len() > 1;
    let mut field_counts: BTreeMap<String, usize> = BTreeMap::new();
    if multi {
        for &index in component {
            for field in &nodes[index].fields {
                *field_counts.entry(field.field.to_lowercase()).or_insert(0) += 1;
            }
        }
    }
    let mut raw_results = Vec::new();
    for &index in component {
        raw_results.push((index, execute_dataset_node_raw(db, &nodes[index], params)?));
    }
    let mut prepared_by_index: BTreeMap<usize, PreparedDataSet> = BTreeMap::new();
    for (index, (columns, rows, fields)) in raw_results {
        let renamed: Vec<String> = if !multi {
            columns
        } else {
            columns
                .iter()
                .map(|column| {
                    let column_lower = column.to_lowercase();
                    let candidate = fields
                        .iter()
                        .find(|field| {
                            field.field.to_lowercase() == column_lower
                                || field.data_path.to_lowercase() == column_lower
                        })
                        .map(|field| field.field.clone())
                        .unwrap_or_else(|| column.clone());
                    let collisions = field_counts
                        .get(&candidate.to_lowercase())
                        .copied()
                        .unwrap_or(0)
                        > 1;
                    if collisions {
                        format!("{}.{}", nodes[index].name, candidate)
                    } else {
                        candidate
                    }
                })
                .collect()
        };
        prepared_by_index.insert(
            index,
            PreparedDataSet {
                fields,
                columns: renamed,
                rows,
            },
        );
    }
    let component_names: Vec<String> = component
        .iter()
        .map(|&index| nodes[index].name.to_lowercase())
        .collect();
    let in_component = |name: &str| component_names.iter().any(|n| n == &name.to_lowercase());
    let mut pending: Vec<&DataSetRelationDef> = Vec::new();
    for relation in relations {
        if in_component(&relation.source_data_set) && in_component(&relation.destination_data_set)
        {
            if relation.source_data_set.to_lowercase()
                == relation.destination_data_set.to_lowercase()
            {
                return Err(DcsError::Unsupported(format!(
                    "data set link connects «{}» to itself; hierarchical self links are not supported",
                    relation.source_data_set
                )));
            }
            pending.push(relation);
        }
    }
    if component.len() == 1 {
        let prepared = prepared_by_index
            .remove(&component[0])
            .ok_or_else(|| DcsError::Unsupported("internal: missing data set".to_string()))?;
        return Ok(QueryResult {
            columns: prepared.columns,
            rows: prepared.rows,
        });
    }
    let find_dataset = |name: &str| -> Option<usize> {
        let wanted = name.to_lowercase();
        component.iter().copied().find(|&index| {
            nodes[index].name.to_lowercase() == wanted
        })
    };
    let primary_dataset = component
        .iter()
        .copied()
        .find(|&index| index == primary_index)
        .unwrap_or(component[0]);
    let mut joined_names = vec![nodes[primary_dataset].name.to_lowercase()];
    let mut offsets: BTreeMap<usize, usize> = BTreeMap::new();
    let primary_prepared = prepared_by_index
        .get(&primary_dataset)
        .ok_or_else(|| DcsError::Unsupported("internal: missing primary data set".to_string()))?;
    let mut columns = primary_prepared.columns.clone();
    let mut rows = primary_prepared.rows.clone();
    offsets.insert(primary_dataset, 0);
    while joined_names.len() < component.len() {
        let next_pos = pending.iter().position(|relation| {
            let source = relation.source_data_set.to_lowercase();
            let destination = relation.destination_data_set.to_lowercase();
            joined_names.iter().any(|name| name == &source)
                && !joined_names.iter().any(|name| name == &destination)
        });
        let Some(pos) = next_pos else {
            let remaining = pending
                .first()
                .map(|relation| {
                    format!(
                        "{} -> {}",
                        relation.source_data_set, relation.destination_data_set
                    )
                })
                .unwrap_or_default();
            return Err(DcsError::Unsupported(format!(
                "data set links cannot be joined (no source data set in the joined result: {})",
                remaining
            )));
        };
        let relation = pending.remove(pos);
        let Some(source_index) = find_dataset(&relation.source_data_set) else {
            return Err(DcsError::Unsupported(format!(
                "data set link references unknown data set «{}»",
                relation.source_data_set
            )));
        };
        let Some(destination_index) = find_dataset(&relation.destination_data_set) else {
            return Err(DcsError::Unsupported(format!(
                "data set link references unknown data set «{}»",
                relation.destination_data_set
            )));
        };
        let source_prepared = prepared_by_index.get(&source_index).ok_or_else(|| {
            DcsError::Unsupported("internal: missing source data set".to_string())
        })?;
        let destination_prepared = prepared_by_index.get(&destination_index).ok_or_else(|| {
            DcsError::Unsupported("internal: missing destination data set".to_string())
        })?;
        if relation.source_expressions.len() != relation.destination_expressions.len()
            || relation.source_expressions.is_empty()
        {
            return Err(DcsError::Unsupported(format!(
                "data set link {} -> {} has no expressions",
                relation.source_data_set, relation.destination_data_set
            )));
        }
        let mut source_positions = Vec::new();
        let mut destination_positions = Vec::new();
        let source_offset = offsets.get(&source_index).copied().unwrap_or(0);
        for (source_expr, destination_expr) in relation
            .source_expressions
            .iter()
            .zip(relation.destination_expressions.iter())
        {
            let Some(local_source) = resolve_relation_field_index(source_prepared, source_expr)
            else {
                return Err(DcsError::Unsupported(format!(
                    "data set link field «{}» not found in data set «{}»",
                    source_expr, relation.source_data_set
                )));
            };
            let Some(local_destination) =
                resolve_relation_field_index(destination_prepared, destination_expr)
            else {
                return Err(DcsError::Unsupported(format!(
                    "data set link field «{}» not found in data set «{}»",
                    destination_expr, relation.destination_data_set
                )));
            };
            source_positions.push(source_offset + local_source);
            destination_positions.push(local_destination);
        }
        let join_kind = relation.join_kind;
        if matches!(join_kind, DataSetJoinKind::Right | DataSetJoinKind::Full) {
            return Err(DcsError::Unsupported(format!(
                "join kind {:?} of data set link {} -> {} is not supported (inner/left only)",
                join_kind, relation.source_data_set, relation.destination_data_set
            )));
        }
        let mut destination_map: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (row_index, row) in destination_prepared.rows.iter().enumerate() {
            let values: Vec<Value> = destination_positions
                .iter()
                .map(|&index| row[index].clone())
                .collect();
            if let Some(key) = join_key(&values) {
                destination_map.entry(key).or_default().push(row_index);
            }
        }
        let destination_width = destination_prepared.columns.len();
        let mut new_rows = Vec::new();
        for row in &rows {
            let values: Vec<Value> = source_positions
                .iter()
                .map(|&index| row[index].clone())
                .collect();
            let matches = join_key(&values)
                .and_then(|key| destination_map.get(&key))
                .cloned()
                .unwrap_or_default();
            if matches.is_empty() {
                if join_kind == DataSetJoinKind::Left {
                    let mut combined = row.clone();
                    combined.extend(std::iter::repeat(Value::Null).take(destination_width));
                    new_rows.push(combined);
                }
            } else {
                for destination_row_index in matches {
                    let mut combined = row.clone();
                    combined.extend(destination_prepared.rows[destination_row_index].iter().cloned());
                    new_rows.push(combined);
                }
            }
        }
        let destination_offset = columns.len();
        columns.extend(destination_prepared.columns.iter().cloned());
        rows = new_rows;
        offsets.insert(destination_index, destination_offset);
        joined_names.push(nodes[destination_index].name.to_lowercase());
    }
    Ok(QueryResult { columns, rows })
}

impl DcsSchema {
    /// Index of the primary data set: the first query data set with a
    /// non-empty query, else the first union data set with items, else the
    /// first data set at all.
    pub fn primary_data_index(&self) -> Option<usize> {
        self.data_sets
            .iter()
            .position(|set| {
                set.kind == DataSetKind::Query
                    && set.query.as_deref().map(|q| !q.trim().is_empty()).unwrap_or(false)
            })
            .or_else(|| {
                self.data_sets.iter().position(|set| {
                    set.kind == DataSetKind::Union && !set.items.is_empty()
                })
            })
            .or_else(|| (!self.data_sets.is_empty()).then_some(0))
    }

    /// The data set whose query is executed (see [`Self::primary_data_index`]).
    pub fn primary_data_set(&self) -> Option<&DataSetDef> {
        self.primary_data_index()
            .and_then(|index| self.data_sets.get(index))
    }

    /// Indices of the data sets connected to the primary data set by
    /// `dataSetLink`s (primary first).
    fn execution_component_indices(&self) -> Vec<usize> {
        let Some(start) = self.primary_data_index() else {
            return Vec::new();
        };
        let mut component = vec![start];
        let mut cursor = 0usize;
        while cursor < component.len() {
            let current = component[cursor];
            cursor += 1;
            let name = self.data_sets[current].name.to_lowercase();
            for relation in &self.relations {
                let source = relation.source_data_set.to_lowercase();
                let destination = relation.destination_data_set.to_lowercase();
                let other = if source == name {
                    Some(destination)
                } else if destination == name {
                    Some(source)
                } else {
                    None
                };
                if let Some(other) = other {
                    if let Some(index) = self
                        .data_sets
                        .iter()
                        .position(|set| set.name.to_lowercase() == other)
                    {
                        if !component.contains(&index) {
                            component.push(index);
                        }
                    }
                }
            }
        }
        component
    }

    /// Output column name of a data set field in the joined result.
    fn output_field_name(
        &self,
        component: &[usize],
        data_set_index: usize,
        field: &DataSetField,
    ) -> String {
        let count = component
            .iter()
            .flat_map(|&index| self.data_sets[index].fields.iter())
            .filter(|candidate| candidate.field.to_lowercase() == field.field.to_lowercase())
            .count();
        if component.len() > 1 && count > 1 {
            format!(
                "{}.{}",
                self.data_sets[data_set_index].name, field.field
            )
        } else {
            field.field.clone()
        }
    }

    fn find_field_in_data_set(
        &self,
        data_set_index: usize,
        candidates: &[String],
    ) -> Option<DataSetField> {
        let data_set = self.data_sets.get(data_set_index)?;
        for candidate in candidates {
            let wanted = candidate.to_lowercase();
            for field in &data_set.fields {
                if field.field.to_lowercase() == wanted
                    || (!field.data_path.is_empty()
                        && field.data_path.to_lowercase() == wanted)
                {
                    return Some(field.clone());
                }
            }
        }
        None
    }

    fn resolve_field_path(&self, raw: &str) -> Option<String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        let component = self.execution_component_indices();
        let lower = raw.to_lowercase();
        let mut candidates: Vec<String> = vec![raw.to_string()];
        if let Some(dot) = raw.rfind('.') {
            candidates.push(raw[dot + 1..].to_string());
        }
        // A dataset-qualified path (`НаборДанных1.Поле`, `Набор.Поле.Реквизит`)
        // is resolved against that data set first.
        for &index in &component {
            let ds = &self.data_sets[index];
            let ds_lower = ds.name.to_lowercase();
            if !ds_lower.is_empty() && lower.starts_with(&(ds_lower.clone() + ".")) {
                let rest: String = raw
                    .chars()
                    .skip(ds.name.chars().count() + 1)
                    .collect();
                let mut ds_candidates = vec![rest.clone()];
                if let Some(dot) = rest.rfind('.') {
                    ds_candidates.push(rest[dot + 1..].to_string());
                }
                if let Some(field) = self.find_field_in_data_set(index, &ds_candidates) {
                    return Some(self.output_field_name(&component, index, &field));
                }
            }
        }
        for candidate in &candidates {
            let wanted = candidate.to_lowercase();
            for &index in &component {
                let data_set = &self.data_sets[index];
                for field in &data_set.fields {
                    if field.field.to_lowercase() == wanted
                        || (!field.data_path.is_empty()
                            && field.data_path.to_lowercase() == wanted)
                    {
                        return Some(self.output_field_name(&component, index, field));
                    }
                }
            }
            for calc in &self.calculated_fields {
                if calc.data_path.to_lowercase() == wanted
                    && is_simple_dcs_name(calc.data_path.trim())
                {
                    return Some(calc.data_path.trim().to_string());
                }
            }
        }
        None
    }

    fn schema_query_set_nodes(&self) -> Vec<QuerySetNode> {
        self.data_sets
            .iter()
            .map(query_set_node_from_def)
            .collect()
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

    /// Evaluates parameter `<expression>` chains (`&Период.ДатаНачала`, …)
    /// into `merged` unless the parameter was supplied by the caller.
    fn resolve_parameter_expressions(
        &self,
        explicit: &BTreeMap<String, Value>,
        merged: &mut BTreeMap<String, Value>,
    ) {
        let is_explicit = |name: &str| {
            explicit
                .keys()
                .any(|key| key.to_lowercase() == name.to_lowercase())
        };
        for _ in 0..=self.parameters.len() {
            let mut changed = false;
            for parameter in &self.parameters {
                let Some(expression) = parameter.expression.as_deref() else {
                    continue;
                };
                if is_explicit(&parameter.name) {
                    continue;
                }
                if let Some(value) = eval_parameter_reference(expression, merged) {
                    let current = lookup_parameter(merged, &parameter.name).cloned();
                    if current.as_ref() != Some(&value) {
                        merged.insert(parameter.name.clone(), value);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    /// Default composition settings of the schema: every schema aggregate and
    /// calculated field, no selection restriction, filter, order or grouping.
    pub fn default_settings(&self) -> Settings {
        self.normalize_settings(RawSettings::default()).settings
    }

    /// Executes the schema data sets on `db` (primary query data set plus
    /// data sets joined to it through `dataSetLink`s) with `params` merged over
    /// schema parameter defaults and applies the ready composition `settings`.
    ///
    /// Mirrors [`DcsReport::execute`] but takes explicit [`Settings`] instead
    /// of a settings-variant XML document; used by the BSL objects
    /// `ПроцессорКомпоновкиДанных` / `ПостроительОтчета`. Modeled: settings
    /// `grouping` is a single grouping level (nested group levels of parsed
    /// settings documents are handled by [`DcsReport::execute`]).
    pub fn execute_with_settings(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
        settings: &Settings,
    ) -> Result<CompositionResult, DcsError> {
        let mut merged = self.default_parameters();
        for (name, value) in &settings.parameters {
            merged.insert(name.clone(), value.clone());
        }
        for (name, value) in params {
            merged.insert(name.clone(), value.clone());
        }
        self.resolve_parameter_expressions(params, &mut merged);
        let Some(primary_index) = self.primary_data_index() else {
            return Err(DcsError::Unsupported(
                "data composition schema has no data set".to_string(),
            ));
        };
        let nodes = self.schema_query_set_nodes();
        let component = self.execution_component_indices();
        let data = execute_query_set_nodes(
            db,
            &nodes,
            primary_index,
            &component,
            &self.relations,
            &merged,
        )?;
        let mut applied = settings.clone();
        applied.parameters = merged;
        Ok(compose(&data, &applied))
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

    fn normalize_filter(&self, raw: &RawFilter) -> Option<FilterTree> {
        match raw {
            RawFilter::Leaf(field, comparison, value) => resolve_dcs_field_path(self, field)
                .map(|field| FilterTree::Leaf(FilterItem::new(field, *comparison, value.clone()))),
            RawFilter::And(items) => {
                let children: Vec<FilterTree> = items
                    .iter()
                    .filter_map(|item| self.normalize_filter(item))
                    .collect();
                match children.len() {
                    0 => None,
                    1 => children.into_iter().next(),
                    _ => Some(FilterTree::And(children)),
                }
            }
            RawFilter::Or(items) => {
                let children: Vec<FilterTree> = items
                    .iter()
                    .filter_map(|item| self.normalize_filter(item))
                    .collect();
                if children.is_empty() {
                    // A group where no comparison could be resolved matches
                    // nothing (fail-closed) rather than everything.
                    Some(FilterTree::Or(Vec::new()))
                } else if children.len() == 1 {
                    children.into_iter().next()
                } else {
                    Some(FilterTree::Or(children))
                }
            }
        }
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
        let mut filter_tree: Option<FilterTree> = None;
        if let Some(raw_filter) = &raw.filter {
            if let Some(tree) = self.normalize_filter(raw_filter) {
                if tree.has_or() {
                    filter_tree = Some(tree);
                } else {
                    let mut leaves = Vec::new();
                    tree.flatten_leaves(&mut leaves);
                    filter = leaves;
                }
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
        let appearance: Vec<AppearanceRule> = raw
            .appearance
            .iter()
            .map(|rule| AppearanceRule {
                fields: rule
                    .fields
                    .iter()
                    .filter_map(|field| resolve_dcs_field_path(self, field))
                    .collect(),
                filter: rule.filter.as_ref().and_then(|filter| self.normalize_filter(filter)),
                appearance: rule.appearance.clone(),
            })
            .collect();
        let settings = Settings {
            fields,
            filter,
            filter_tree,
            order,
            grouping,
            aggregates,
            include_totals,
            calculated_fields,
            parameters: BTreeMap::new(),
            appearance,
            report_appearance: raw.report_appearance,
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
        let query = match data_set.kind {
            DataSetKind::Query => match data_set.query.as_deref() {
                Some(query) if !query.trim().is_empty() => query.trim().to_string(),
                _ => {
                    return Err(DcsError::Unsupported(format!(
                        "data set «{}» has no query text (kind {:?}); only query data sets can be executed",
                        data_set.name, data_set.kind
                    )))
                }
            },
            DataSetKind::Union => {
                fn first_query(items: &[DataSetDef]) -> Option<String> {
                    for item in items {
                        if item.kind == DataSetKind::Query {
                            if let Some(query) = item.query.as_deref() {
                                if !query.trim().is_empty() {
                                    return Some(query.trim().to_string());
                                }
                            }
                        }
                        if item.kind == DataSetKind::Union {
                            if let Some(query) = first_query(&item.items) {
                                return Some(query);
                            }
                        }
                    }
                    None
                }
                if data_set.items.is_empty() {
                    return Err(DcsError::Unsupported(format!(
                        "union data set «{}» has no items",
                        data_set.name
                    )));
                }
                first_query(&data_set.items).unwrap_or_default()
            }
            DataSetKind::Object => {
                let object_name = data_set
                    .object_name
                    .as_deref()
                    .unwrap_or(&data_set.name);
                return Err(DcsError::Unsupported(format!(
                    "data set «{}» is DataSetObject («{}»): object data sources are not supported",
                    data_set.name, object_name
                )))
            }
            DataSetKind::Other(ref kind) => {
                return Err(DcsError::Unsupported(format!(
                    "data set «{}» has unsupported kind {}",
                    data_set.name, kind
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
            data_set: QueryDataSet::new(data_set.name.clone(), query),
            extra_data_sets: Vec::new(),
            relations: Vec::new(),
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
        self.execute_and_settings(db, params, variant)
            .map(|(result, _)| result)
    }

    /// Executes a settings variant and also returns the effective composition
    /// [`Settings`] applied to it (selection, filter, order, grouping,
    /// aggregates, merged parameters and the unconditional/conditional
    /// appearance rules), so callers can resolve the DCS appearance into a
    /// `StyledReportTable`.
    ///
    /// The standard single-level composition goes through
    /// [`DcsSchema::execute_with_settings`]; multi-level grouped variants keep
    /// the hierarchy composition path.
    pub fn execute_and_settings(
        &self,
        db: &Db,
        params: &BTreeMap<String, Value>,
        variant: Option<usize>,
    ) -> Result<(CompositionResult, Settings), DcsError> {
        let (composition, parsed) = self.composition(variant)?;
        let mut merged = self.schema.default_parameters();
        for (name, value) in &parsed.data_parameters {
            merged.insert(name.clone(), value.clone());
        }
        for (name, value) in params {
            merged.insert(name.clone(), value.clone());
        }
        self.schema.resolve_parameter_expressions(params, &mut merged);
        let Some(primary_index) = self.schema.primary_data_index() else {
            return Err(DcsError::Unsupported(
                "data composition schema has no data set".to_string(),
            ));
        };
        let mut settings_owned = composition.settings.clone();
        settings_owned.parameters = merged;
        let settings = &settings_owned;
        if parsed.group_levels.len() > 1 {
            let nodes = self.schema.schema_query_set_nodes();
            let component = self.schema.execution_component_indices();
            let data = execute_query_set_nodes(
                db,
                &nodes,
                primary_index,
                &component,
                &self.schema.relations,
                &settings.parameters,
            )?;
            let extended = extend(&data, &settings.calculated_fields, &settings.parameters);
            let rows: Vec<Vec<Value>> = extended
                .rows
                .iter()
                .filter(|row| row_matches_filter(row, &extended.columns, settings))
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
            let hierarchy = compose_hierarchy_with_params(
                &filtered,
                &levels,
                &settings.order,
                settings.include_totals,
                &settings.parameters,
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
            Ok((CompositionResult { columns, rows }, settings_owned))
        } else {
            let result = self
                .schema
                .execute_with_settings(db, params, settings)?;
            Ok((result, settings_owned))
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

    #[test]
    fn preprocesses_dcs_query_extensions_and_parameter_dots() {
        let query = "ВЫБРАТЬ\n    Наименование,\n    Цена\n{ВЫБРАТЬ\n    Наименование.* КАК Товар,\n    Цена.*}\nИЗ\n    Номенклатура\n{ГДЕ\n    (Цена >= 100),\n    Наименование}";
        let prepared = preprocess_dcs_query(query);
        assert!(!prepared.contains('{'));
        assert!(!prepared.contains('}'));
        assert!(prepared.contains("Наименование КАК Товар"), "{}", prepared);
        assert!(prepared.contains("ГДЕ (Цена >= 100)"), "{}", prepared);
        // A bare field name in {ГДЕ} is a filter placeholder, not a condition.
        assert_eq!(prepared.matches("Наименование").count(), 2, "{}", prepared);
        // The duplicate Цена alias is not added twice.
        assert!(!prepared.contains("Цена КАК Цена"), "{}", prepared);
        assert_eq!(prepared.matches("Цена").count(), 3, "{}", prepared);

        let with_where = "ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Цена > 0 {ГДЕ (Цена <= 150), (Наименование <> \"\")}";
        let prepared = preprocess_dcs_query(with_where);
        assert!(
            prepared.contains("ГДЕ Цена > 0 И (Цена <= 150) И (Наименование <> \"\")"),
            "{}",
            prepared
        );

        let joined = "ВЫБРАТЬ А.П ИЗ А {ЛЕВОЕ СОЕДИНЕНИЕ Б КАК Б ПО (А.П = Б.П)}";
        let prepared = preprocess_dcs_query(joined);
        assert_eq!(
            prepared,
            "ВЫБРАТЬ А.П ИЗ А ЛЕВОЕ СОЕДИНЕНИЕ Б КАК Б ПО (А.П = Б.П)"
        );

        let params = "ВЫБРАТЬ * ИЗ Регистр.Остатки({(&Начало)}, {(&Конец)}, Счет В ({(Счет).* КАК Счет}))";
        let prepared = preprocess_dcs_query(params);
        assert!(prepared.contains("((&Начало))") || prepared.contains("(&Начало)"), "{}", prepared);
        assert!(!prepared.contains('{'), "{}", prepared);
        assert!(!prepared.contains(".*"), "{}", prepared);

        let mut params_map = BTreeMap::new();
        let mut period = BTreeMap::new();
        period.insert("ДатаНачала".to_string(), n(100.0));
        params_map.insert("Период".to_string(), Value::Structure(period));
        let (rewritten, augmented) =
            prepare_dcs_query("ВЫБРАТЬ &Период.ДатаНачала КАК Порог", &params_map);
        assert!(rewritten.contains("&Период__ДатаНачала"), "{}", rewritten);
        assert_eq!(
            lookup_parameter(&augmented, "Период__ДатаНачала"),
            Some(&n(100.0))
        );
    }

    const MULTI_DATASET_SCHEMA: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<SchemaFile xmlns="" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema">
    <dataSet xsi:type="DataSetQuery">
      <name>Набор1</name>
      <field xsi:type="DataSetFieldField"><dataPath>Товар</dataPath><field>Товар</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Цена</dataPath><field>Цена</field></field>
      <query>ВЫБРАТЬ Наименование КАК Товар, Цена ИЗ Номенклатура</query>
    </dataSet>
    <dataSet xsi:type="DataSetQuery">
      <name>Набор2</name>
      <field xsi:type="DataSetFieldField"><dataPath>Товар2</dataPath><field>Товар2</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Удвоенная</dataPath><field>Удвоенная</field></field>
      <query>ВЫБРАТЬ Наименование КАК Товар2, Цена * 2 КАК Удвоенная ИЗ Номенклатура ГДЕ Цена &lt; 150</query>
    </dataSet>
    <dataSetLink>
      <sourceDataSet>Набор1</sourceDataSet>
      <destinationDataSet>Набор2</destinationDataSet>
      <sourceExpression>Товар</sourceExpression>
      <destinationExpression>Товар2</destinationExpression>
    </dataSetLink>
  </dataCompositionSchema>
</SchemaFile>"#;

    const MULTI_SETTINGS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <selection>
    <item xsi:type="SelectedItemField"><field>Товар</field></item>
    <item xsi:type="SelectedItemField"><field>Набор1.Цена</field></item>
    <item xsi:type="SelectedItemField"><field>Удвоенная</field></item>
  </selection>
  <order>
    <item xsi:type="OrderItemField"><field>Товар</field><orderType>Asc</orderType></item>
  </order>
</Settings>"#;

    #[test]
    fn multi_query_datasets_join_left_inner_and_schema_links() {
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
        let template = DcsTemplateDef {
            guid: "eeeeeeee-0000-0000-0000-000000000050".into(),
            name: "СвязиНаборов".into(),
            synonym: "Связи наборов".into(),
            schema_xml: Some(MULTI_DATASET_SCHEMA.to_string()),
            settings_xml: vec![MULTI_SETTINGS.to_string()],
        };
        let report = DcsReport::from_template(&template).expect("parse multi dataset schema");
        assert_eq!(report.schema.data_sets.len(), 2);
        assert_eq!(report.schema.relations.len(), 1);
        let relation = &report.schema.relations[0];
        assert_eq!(relation.source_data_set, "Набор1");
        assert_eq!(relation.destination_data_set, "Набор2");
        assert_eq!(relation.source_expressions, vec!["Товар"]);
        assert_eq!(relation.destination_expressions, vec!["Товар2"]);
        assert_eq!(relation.join_kind, DataSetJoinKind::Left);
        assert_eq!(report.variant_count(), 1);

        // Default 1C dataSetLink is a left join: unmatched destination fields
        // are NULL.
        let result = report.execute(&db, &BTreeMap::new(), None).expect("left join");
        assert_eq!(result.columns, vec!["Товар", "Цена", "Удвоенная"]);
        assert_eq!(
            result.rows,
            vec![
                vec![s("Альфа"), n(100.0), n(200.0)],
                vec![s("Бета"), n(200.0), Value::Null],
            ]
        );

        // Inner join drops the unmatched row.
        let inner_schema = MULTI_DATASET_SCHEMA.replace(
            "<sourceExpression>Товар</sourceExpression>",
            "<joinType>Inner</joinType><sourceExpression>Товар</sourceExpression>",
        );
        let mut inner_template = template.clone();
        inner_template.schema_xml = Some(inner_schema);
        let inner_report = DcsReport::from_template(&inner_template).unwrap();
        assert_eq!(inner_report.schema.relations[0].join_kind, DataSetJoinKind::Inner);
        let result = inner_report
            .execute(&db, &BTreeMap::new(), None)
            .expect("inner join");
        assert_eq!(result.rows, vec![vec![s("Альфа"), n(100.0), n(200.0)]]);

        // Multiple dataSetLink elements between the same pair of data sets are
        // grouped into one relation with several field pairs.
        let composite = MULTI_DATASET_SCHEMA.replace(
            "</dataSetLink>",
            "</dataSetLink><dataSetLink><sourceDataSet>Набор1</sourceDataSet><destinationDataSet>Набор2</destinationDataSet><sourceExpression>Цена</sourceExpression><destinationExpression>Удвоенная</destinationExpression></dataSetLink>",
        );
        let mut composite_template = template.clone();
        composite_template.schema_xml = Some(composite);
        let composite_report = DcsReport::from_template(&composite_template).unwrap();
        assert_eq!(composite_report.schema.relations.len(), 1);
        assert_eq!(composite_report.schema.relations[0].source_expressions.len(), 2);

        // Programmatic CompositionSchema can join additional query data sets too.
        let mut composition = CompositionSchema::new(
            "Программное соединение",
            "ВЫБРАТЬ Наименование КАК Товар, Цена ИЗ Номенклатура",
        );
        composition.extra_data_sets.push(QueryDataSet::new(
            "Доп",
            "ВЫБРАТЬ Наименование КАК Товар2, Цена * 2 КАК Удвоенная ИЗ Номенклатура ГДЕ Цена < 150",
        ));
        composition.relations.push(DataSetRelationDef {
            name: "Связь".into(),
            source_data_set: "Набор данных".into(),
            destination_data_set: "Доп".into(),
            source_expressions: vec!["Товар".into()],
            destination_expressions: vec!["Товар2".into()],
            join_kind: DataSetJoinKind::Inner,
        });
        composition.settings.fields = vec!["Товар".into(), "Удвоенная".into()];
        composition.settings.order = vec![OrderItem::asc("Товар")];
        let result = composition.execute(&db, &BTreeMap::new()).expect("programmatic join");
        assert_eq!(result.columns, vec!["Товар", "Удвоенная"]);
        assert_eq!(result.rows, vec![vec![s("Альфа"), n(200.0)]]);
    }

    #[test]
    fn union_dataset_parses_and_executes_nested_query_items() {
        let schema_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<SchemaFile xmlns="" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema">
    <dataSet xsi:type="DataSetUnion">
      <name>Объединение</name>
      <field xsi:type="DataSetFieldField"><dataPath>Товар</dataPath><field>Товар</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Цена</dataPath><field>Цена</field></field>
      <item xsi:type="DataSetQuery">
        <name>Часть1</name>
        <query>ВЫБРАТЬ Наименование КАК Товар, Цена ИЗ Номенклатура ГДЕ Цена &lt; 150</query>
      </item>
      <item xsi:type="DataSetQuery">
        <name>Часть2</name>
        <query>ВЫБРАТЬ Наименование КАК Товар, Цена ИЗ Номенклатура ГДЕ Цена &gt;= 150</query>
      </item>
    </dataSet>
  </dataCompositionSchema>
</SchemaFile>"#;
        let settings_xml = r#"<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <selection>
    <item xsi:type="SelectedItemField"><field>Товар</field></item>
    <item xsi:type="SelectedItemField"><field>Цена</field></item>
  </selection>
  <order><item xsi:type="OrderItemField"><field>Товар</field><orderType>Asc</orderType></item></order>
</Settings>"#;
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
        let schema = parse_data_composition_schema(schema_xml).unwrap();
        assert_eq!(schema.data_sets[0].kind, DataSetKind::Union);
        assert_eq!(schema.data_sets[0].items.len(), 2);
        assert_eq!(schema.data_sets[0].items[0].name, "Часть1");
        assert_eq!(schema.data_sets[0].items[0].kind, DataSetKind::Query);
        let template = DcsTemplateDef {
            guid: "eeeeeeee-0000-0000-0000-000000000051".into(),
            name: "Объединение".into(),
            synonym: "Объединение".into(),
            schema_xml: Some(schema_xml.into()),
            settings_xml: vec![settings_xml.into()],
        };
        let report = DcsReport::from_template(&template).unwrap();
        let result = report.execute(&db, &BTreeMap::new(), None).expect("union execute");
        assert_eq!(result.columns, vec!["Товар", "Цена"]);
        assert_eq!(
            result.rows,
            vec![vec![s("Альфа"), n(100.0)], vec![s("Бета"), n(200.0)]]
        );
    }

    #[test]
    fn object_dataset_is_parsed_and_reports_clear_unsupported_error() {
        let schema_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<SchemaFile xmlns="" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema">
    <dataSet xsi:type="DataSetObject">
      <name>Объекты</name>
      <field xsi:type="DataSetFieldField"><dataPath>Наименование</dataPath><field>Наименование</field></field>
      <dataSource>ИсточникДанных1</dataSource>
      <objectName>Справочник.Номенклатура</objectName>
    </dataSet>
  </dataCompositionSchema>
</SchemaFile>"#;
        let schema = parse_data_composition_schema(schema_xml).unwrap();
        assert_eq!(schema.data_sets[0].kind, DataSetKind::Object);
        assert_eq!(
            schema.data_sets[0].object_name.as_deref(),
            Some("Справочник.Номенклатура")
        );
        let template = DcsTemplateDef {
            guid: "eeeeeeee-0000-0000-0000-000000000052".into(),
            name: "Объектный".into(),
            synonym: "Объектный".into(),
            schema_xml: Some(schema_xml.into()),
            settings_xml: Vec::new(),
        };
        let report = DcsReport::from_template(&template).unwrap();
        let db = Db::new(demo_configuration());
        let error = report.execute(&db, &BTreeMap::new(), None).unwrap_err();
        assert!(matches!(error, DcsError::Unsupported(_)), "{:?}", error);
        let text = error.to_string();
        assert!(text.contains("DataSetObject"), "{}", text);
        assert!(text.contains("Справочник.Номенклатура"), "{}", text);
    }

    #[test]
    fn or_filter_groups_in_dcs_settings_are_evaluated() {
        let mut db = Db::new(demo_configuration());
        for (name, price) in [("Альфа", 100.0), ("Бета", 200.0), ("Гамма", 150.0)] {
            let item = db
                .create_catalog_item("Номенклатура", "", name)
                .unwrap();
            db.catalog_item_mut("Номенклатура", &item.key)
                .unwrap()
                .attrs
                .insert("Цена".into(), n(price));
        }
        let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xmlns:dcscor="http://v8.1c.ru/8.1/data-composition-system/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <selection>
    <item xsi:type="SelectedItemField"><field>Наименование</field></item>
    <item xsi:type="SelectedItemField"><field>Цена</field></item>
  </selection>
  <filter>
    <item xsi:type="FilterItemComparison">
      <left xsi:type="dcscor:Field">Цена</left>
      <comparisonType>LessOrEqual</comparisonType>
      <right xsi:type="xs:decimal">200</right>
    </item>
    <item xsi:type="FilterItemGroup">
      <groupType>Or</groupType>
      <items>
        <item xsi:type="FilterItemComparison">
          <left xsi:type="dcscor:Field">Наименование</left>
          <comparisonType>Equal</comparisonType>
          <right xsi:type="xs:string">Альфа</right>
        </item>
        <item xsi:type="FilterItemComparison">
          <left xsi:type="dcscor:Field">Цена</left>
          <comparisonType>GreaterOrEqual</comparisonType>
          <right xsi:type="xs:decimal">200</right>
        </item>
      </items>
    </item>
  </filter>
  <order>
    <item xsi:type="OrderItemField"><field>Наименование</field><orderType>Asc</orderType></item>
  </order>
</Settings>"#;
        let mut template = dcs_report_template();
        template.settings_xml = vec![settings_xml.into()];
        let report = DcsReport::from_template(&template).unwrap();
        let (_, parsed) = report.composition(None).unwrap();
        assert!(parsed.settings.filter.is_empty());
        assert!(matches!(
            parsed.settings.filter_tree,
            Some(FilterTree::And(_))
        ));
        let result = report.execute(&db, &BTreeMap::new(), None).expect("OR filter");
        assert_eq!(result.columns, vec!["Наименование", "Цена"]);
        assert_eq!(
            result.rows,
            vec![vec![s("Альфа"), n(100.0)], vec![s("Бета"), n(200.0)]]
        );

        // Nested OR groups with an empty/disabled outer group.
        let data = data(&["Поле"], &[&[n(1.0)], &[n(2.0)], &[n(3.0)]]);
        let settings = Settings {
            filter_tree: Some(FilterTree::Or(vec![
                FilterTree::Leaf(FilterItem::new("Поле", Comparison::Eq, n(1.0))),
                FilterTree::And(vec![
                    FilterTree::Leaf(FilterItem::new("Поле", Comparison::Ge, n(2.0))),
                    FilterTree::Leaf(FilterItem::new("Поле", Comparison::Le, n(2.0))),
                ]),
            ])),
            ..Default::default()
        };
        let result = compose(&data, &settings);
        assert_eq!(result.rows, vec![vec![n(1.0)], vec![n(2.0)]]);
    }

    fn dcs_report_template() -> DcsTemplateDef {
        DcsTemplateDef {
            guid: "eeeeeeee-0000-0000-0000-000000000053".into(),
            name: "ОсновнаяСхемаКомпоновкиДанных".into(),
            synonym: "Основная схема компоновки данных".into(),
            schema_xml: Some(DCS_SCHEMA_FIXTURE.to_string()),
            settings_xml: Vec::new(),
        }
    }

    #[test]
    fn complex_total_fields_parse_and_evaluate() {
        let schema_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<SchemaFile xmlns="" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema">
    <dataSet xsi:type="DataSetQuery">
      <name>Набор</name>
      <field xsi:type="DataSetFieldField"><dataPath>Товар</dataPath><field>Товар</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Цена</dataPath><field>Цена</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Количество</dataPath><field>Количество</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Скидка</dataPath><field>Скидка</field></field>
      <query>ВЫБРАТЬ Товар, Цена, Количество, Скидка ИЗ Заказы.Товары</query>
    </dataSet>
    <totalField><dataPath>СуммаСтрок</dataPath><expression>Сумма(Цена * Количество)</expression></totalField>
    <totalField><dataPath>РазныхТоваров</dataPath><expression>Количество(Различные Товар)</expression></totalField>
    <totalField><dataPath>ЧистыйИтог</dataPath><expression>Сумма(Цена) - Сумма(Скидка)</expression></totalField>
    <totalField><dataPath>КоличествоСтрок</dataPath><expression>Количество(*)</expression></totalField>
    <totalField><dataPath>УсловныйИтог</dataPath><expression>ВЫБОР КОГДА СУММА(Цена) &gt; 100 ТОГДА СУММА(Цена) ИНАЧЕ 0 КОНЕЦ</expression></totalField>
  </dataCompositionSchema>
</SchemaFile>"#;
        let schema = parse_data_composition_schema(schema_xml).unwrap();
        let (_, parsed) = schema.build_composition(None, None).unwrap();
        let aggregates = &parsed.settings.aggregates;
        assert_eq!(aggregates.len(), 5, "{:?}", aggregates);
        assert_eq!(
            aggregates[0],
            Aggregate {
                field: String::new(),
                op: AggregateOp::Sum,
                expression: Some("Цена * Количество".into()),
                alias: "СуммаСтрок".into(),
            }
        );
        assert_eq!(
            aggregates[1],
            Aggregate {
                field: "Товар".into(),
                op: AggregateOp::CountDistinct,
                expression: None,
                alias: "РазныхТоваров".into(),
            }
        );
        assert_eq!(aggregates[2].op, AggregateOp::Expression);
        assert_eq!(
            aggregates[2].expression.as_deref(),
            Some("Сумма(Цена) - Сумма(Скидка)")
        );
        assert_eq!(aggregates[3], Aggregate::new("", AggregateOp::Count, "КоличествоСтрок"));
        assert_eq!(aggregates[4].op, AggregateOp::Expression);

        let data = data(
            &["Товар", "Цена", "Количество", "Скидка"],
            &[
                &[s("X"), n(100.0), n(2.0), n(10.0)],
                &[s("Y"), n(50.0), n(4.0), n(5.0)],
                &[s("X"), n(10.0), n(1.0), n(0.0)],
            ],
        );
        let settings = Settings {
            grouping: vec!["Товар".into()],
            aggregates: vec![
                Aggregate::over_expression(
                    AggregateOp::Sum,
                    "Цена * Количество",
                    "СуммаСтрок",
                ),
                Aggregate::new("Цена", AggregateOp::CountDistinct, "РазныхЦен"),
                Aggregate::over_expression(
                    AggregateOp::Expression,
                    "Сумма(Цена) - Сумма(Скидка)",
                    "Чистый",
                ),
                Aggregate::over_expression(
                    AggregateOp::Expression,
                    "ВЫБОР КОГДА СУММА(Цена) > 100 ТОГДА СУММА(Цена) ИНАЧЕ 0 КОНЕЦ",
                    "Усл",
                ),
                Aggregate::new("Товар", AggregateOp::CountDistinct, "Строк"),
            ],
            include_totals: true,
            order: vec![OrderItem::asc("Товар")],
            ..Default::default()
        };
        let result = compose(&data, &settings);
        assert_eq!(
            result.columns,
            vec!["Товар", "СуммаСтрок", "РазныхЦен", "Чистый", "Усл", "Строк"]
        );
        assert_eq!(
            result.rows,
            vec![
                vec![s("X"), n(210.0), n(2.0), n(100.0), n(110.0), n(1.0)],
                vec![s("Y"), n(200.0), n(1.0), n(45.0), n(0.0), n(1.0)],
                vec![
                    s(""),
                    n(410.0),
                    n(3.0),
                    n(145.0),
                    n(160.0),
                    n(2.0)
                ],
            ]
        );
    }

    #[test]
    fn parameters_expressions_standard_periods_and_calculated_fields() {
        let schema_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<SchemaFile xmlns="" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema">
    <dataSet xsi:type="DataSetQuery">
      <name>Набор</name>
      <field xsi:type="DataSetFieldField"><dataPath>Наименование</dataPath><field>Наименование</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Цена</dataPath><field>Цена</field></field>
      <field xsi:type="DataSetFieldField"><dataPath>Дата</dataPath><field>Дата</field></field>
      <query>ВЫБРАТЬ Наименование, Цена, &amp;Начало КАК Дата ИЗ Номенклатура ГДЕ Цена &gt;= &amp;МинЦена</query>
    </dataSet>
    <parameter>
      <name>Базовый</name>
      <value xsi:type="d5p1:StandardPeriod">
        <d5p1:variant>Custom</d5p1:variant>
        <d5p1:startDate>2020-01-01T00:00:00</d5p1:startDate>
        <d5p1:endDate>2020-12-31T23:59:59</d5p1:endDate>
      </value>
    </parameter>
    <parameter>
      <name>Начало</name>
      <valueType>
        <Type>xs:dateTime</Type>
      </valueType>
      <expression>&amp;Базовый.ДатаНачала</expression>
    </parameter>
    <parameter>
      <name>Порог</name>
      <value xsi:type="xs:decimal">50</value>
    </parameter>
    <parameter>
      <name>МинЦена</name>
      <expression>&amp;Порог</expression>
    </parameter>
  </dataCompositionSchema>
</SchemaFile>"#;
        let schema = parse_data_composition_schema(schema_xml).unwrap();
        assert_eq!(schema.parameters.len(), 4);
        assert_eq!(
            schema.parameters[1].expression.as_deref(),
            Some("&Базовый.ДатаНачала")
        );
        assert!(matches!(
            schema.parameters[0].default_value,
            Some(Value::Structure(_))
        ));
        let settings_xml = r#"<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <selection>
    <item xsi:type="SelectedItemField"><field>Наименование</field></item>
    <item xsi:type="SelectedItemField"><field>Цена</field></item>
    <item xsi:type="SelectedItemField"><field>Дата</field></item>
  </selection>
  <order><item xsi:type="OrderItemField"><field>Наименование</field><orderType>Asc</orderType></item></order>
</Settings>"#;
        let mut template = dcs_report_template();
        template.schema_xml = Some(schema_xml.into());
        template.settings_xml = vec![settings_xml.into()];
        let report = DcsReport::from_template(&template).unwrap();
        let mut db = Db::new(demo_configuration());
        for (name, price) in [("Альфа", 100.0), ("Бета", 30.0), ("Гамма", 60.0)] {
            let item = db
                .create_catalog_item("Номенклатура", "", name)
                .unwrap();
            db.catalog_item_mut("Номенклатура", &item.key)
                .unwrap()
                .attrs
                .insert("Цена".into(), n(price));
        }
        let result = report.execute(&db, &BTreeMap::new(), None).expect("computed params");
        assert_eq!(result.columns, vec!["Наименование", "Цена", "Дата"]);
        assert_eq!(
            result.rows,
            vec![
                vec![
                    s("Альфа"),
                    n(100.0),
                    Value::Date("01.01.2020 00:00:00".into())
                ],
                vec![
                    s("Гамма"),
                    n(60.0),
                    Value::Date("01.01.2020 00:00:00".into())
                ],
            ]
        );
        let override_params = BTreeMap::from([("Порог".to_string(), n(90.0))]);
        let result = report
            .execute(&db, &override_params, None)
            .expect("override threshold");
        assert_eq!(
            result.rows,
            vec![vec![
                s("Альфа"),
                n(100.0),
                Value::Date("01.01.2020 00:00:00".into())
            ]]
        );
        let mut base = BTreeMap::new();
        base.insert(
            "ДатаНачала".to_string(),
            Value::Date("02.02.2022 00:00:00".into()),
        );
        let override_base = BTreeMap::from([("Базовый".to_string(), Value::Structure(base))]);
        let result = report
            .execute(&db, &override_base, None)
            .expect("override base period");
        assert_eq!(result.rows[0][2], Value::Date("02.02.2022 00:00:00".into()));

        // Parameter UI coercion helpers.
        let threshold = &report.schema.parameters[2];
        assert_eq!(dcs_parameter_default_text(threshold), "50");
        assert_eq!(coerce_dcs_parameter_value(threshold, "120"), n(120.0));
        let начало = &report.schema.parameters[1];
        assert_eq!(
            coerce_dcs_parameter_value(начало, "01.02.2022"),
            Value::Date("01.02.2022 00:00:00".into())
        );

        // Calculated fields can reference parameters and qualified dataset paths.
        let data = data(
            &["Набор.Цена", "Количество"],
            &[&[n(10.0), n(1.0)], &[n(5.0), n(2.0)]],
        );
        let settings = Settings {
            calculated_fields: vec![CalculatedField::new(
                "Сумма",
                "&Коэф * Набор.Цена + Количество",
            )],
            parameters: BTreeMap::from([("Коэф".to_string(), n(2.0))]),
            fields: vec!["Сумма".into()],
            ..Default::default()
        };
        let result = compose(&data, &settings);
        assert_eq!(result.columns, vec!["Сумма"]);
        assert_eq!(result.rows, vec![vec![n(21.0)], vec![n(12.0)]]);
    }

    #[test]
    fn parses_settings_unconditional_and_conditional_appearance() {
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
      <selection>
        <item><field>Цена</field></item>
      </selection>
      <filter>
        <item xsi:type="FilterItemComparison">
          <left xsi:type="dcscor:Field">Цена</left>
          <comparisonType>Less</comparisonType>
          <right xsi:type="xs:decimal">100</right>
        </item>
      </filter>
      <appearance>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>ЦветТекста</dcscor:parameter>
          <dcscor:value xsi:type="v8ui:Color">#FF0000</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Текст</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">дешево</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>ГоризонтальноеПоложение</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">Right</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Жирный</dcscor:parameter>
          <dcscor:value xsi:type="xs:boolean">true</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Курсив</dcscor:parameter>
          <dcscor:value xsi:type="xs:boolean">true</dcscor:value>
        </dcscor:item>
      </appearance>
    </item>
    <item>
      <use>false</use>
      <selection><item><field>Наименование</field></item></selection>
      <filter/>
      <appearance>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>ЦветФона</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">#000000</dcscor:value>
        </dcscor:item>
      </appearance>
    </item>
  </conditionalAppearance>
  <selection>
    <item xsi:type="SelectedItemField"><field>Наименование</field></item>
    <item xsi:type="SelectedItemField"><field>Цена</field></item>
  </selection>
</Settings>"#;
        let mut template = dcs_report_template();
        template.settings_xml = vec![settings_xml.into()];
        let report = DcsReport::from_template(&template).unwrap();
        let (_, parsed) = report.composition(None).unwrap();
        assert_eq!(
            parsed.settings.report_appearance.background.as_deref(),
            Some("#F0F0F0")
        );
        assert_eq!(parsed.settings.appearance.len(), 1);
        let rule = &parsed.settings.appearance[0];
        assert_eq!(rule.fields, vec!["Цена"]);
        assert_eq!(rule.appearance.color.as_deref(), Some("#FF0000"));
        assert_eq!(rule.appearance.text.as_deref(), Some("дешево"));
        assert_eq!(rule.appearance.horizontal_align.as_deref(), Some("Right"));
        assert_eq!(rule.appearance.bold, Some(true));
        assert_eq!(rule.appearance.italic, Some(true));
        let Some(FilterTree::Leaf(filter)) = &rule.filter else {
            panic!("expected comparison filter, got {:?}", rule.filter);
        };
        assert_eq!(
            filter,
            &FilterItem::new("Цена", Comparison::Lt, n(100.0))
        );
    }

    #[test]
    fn resolve_appearance_applies_unconditional_and_conditional_rules() {
        let result = CompositionResult {
            columns: vec!["Товар".into(), "Цена".into(), "Сумма".into()],
            rows: vec![
                vec![s("Альфа"), n(150.0), n(300.0)],
                vec![s("Бета"), n(60.0), n(120.0)],
                vec![s("Гамма"), n(200.0), n(400.0)],
            ],
        };
        let settings = Settings {
            report_appearance: Appearance {
                background: Some("#F0F0F0".into()),
                ..Default::default()
            },
            appearance: vec![
                // Rule 1: Цена >= 100 -> red bold right-aligned formatted text.
                AppearanceRule {
                    fields: vec!["Цена".into()],
                    filter: Some(FilterTree::Leaf(FilterItem::new(
                        "Цена",
                        Comparison::Ge,
                        n(100.0),
                    ))),
                    appearance: Appearance {
                        color: Some("#FF0000".into()),
                        bold: Some(true),
                        horizontal_align: Some("Right".into()),
                        format: Some("ЧДЦ=2".into()),
                        ..Default::default()
                    },
                },
                // Rule 2: every column of the "Бета" row is hidden.
                AppearanceRule {
                    fields: Vec::new(),
                    filter: Some(FilterTree::Leaf(FilterItem::new(
                        "Товар",
                        Comparison::Eq,
                        s("Бета"),
                    ))),
                    appearance: Appearance {
                        hidden: Some(true),
                        ..Default::default()
                    },
                },
                // Rule 3: Сумма column hidden unconditionally (no filter).
                AppearanceRule {
                    fields: vec!["Сумма".into()],
                    filter: None,
                    appearance: Appearance {
                        hidden: Some(true),
                        ..Default::default()
                    },
                },
            ],
            ..Default::default()
        };
        let grid = resolve_appearance(&result, &settings);
        assert_eq!(grid.hidden_rows, vec![false, true, false]);
        assert_eq!(grid.hidden_columns, vec![false, false, true]);
        assert_eq!(grid.visible_rows(), vec![0, 2]);
        assert_eq!(grid.visible_columns(), vec![0, 1]);
        // Unconditional background plus the conditional override for Цена.
        let alpha_price = grid.cell(0, 1).unwrap();
        assert_eq!(alpha_price.background.as_deref(), Some("#F0F0F0"));
        assert_eq!(alpha_price.color.as_deref(), Some("#FF0000"));
        assert_eq!(alpha_price.bold, Some(true));
        assert_eq!(alpha_price.horizontal_align.as_deref(), Some("Right"));
        assert_eq!(alpha_price.format.as_deref(), Some("ЧДЦ=2"));
        // Товар column only gets the unconditional appearance.
        let alpha_name = grid.cell(0, 0).unwrap();
        assert_eq!(alpha_name.color, None);
        assert_eq!(alpha_name.background.as_deref(), Some("#F0F0F0"));
        // Бета row: price does not match rule 1; only base + hidden.
        let beta_price = grid.cell(1, 1).unwrap();
        assert_eq!(beta_price.color, None);
        assert_eq!(beta_price.hidden, Some(true));
        // Гамма price matches rule 1 again.
        assert_eq!(grid.cell(2, 1).unwrap().color.as_deref(), Some("#FF0000"));
        // Out-of-range cells are reported as absent.
        assert!(grid.cell(3, 0).is_none());
    }

    #[test]
    fn resolve_appearance_without_rules_is_transparent() {
        let result = CompositionResult {
            columns: vec!["А".into()],
            rows: vec![vec![n(1.0)]],
        };
        let grid = resolve_appearance(&result, &Settings::default());
        assert_eq!(grid.visible_columns(), vec![0]);
        assert_eq!(grid.visible_rows(), vec![0]);
        assert!(grid.cell(0, 0).unwrap().is_empty());
        assert_eq!(grid.hidden_rows, vec![false]);
        assert_eq!(grid.hidden_columns, vec![false]);
        // An unconditional hidden report appearance hides every column/row.
        let hidden = Settings {
            report_appearance: Appearance {
                hidden: Some(true),
                ..Default::default()
            },
            ..Default::default()
        };
        let grid = resolve_appearance(&result, &hidden);
        assert!(grid.is_row_hidden(0));
        assert!(grid.is_column_hidden(0));
        assert!(grid.visible_rows().is_empty());
        assert!(grid.visible_columns().is_empty());
    }

    #[test]
    fn dcs_schema_execute_with_settings_uses_defaults_params_and_ready_settings() {
        let report = dcs_report_fixture();
        let mut db = Db::new(demo_configuration());
        for (name, price) in [("Альфа", 100.0), ("Бета", 60.0), ("Гамма", 200.0)] {
            let item = db.create_catalog_item("Номенклатура", "", name).unwrap();
            db.catalog_item_mut("Номенклатура", &item.key)
                .unwrap()
                .attrs
                .insert("Цена".into(), n(price));
        }
        // Default settings: no selection restriction, schema aggregates and
        // calculated fields, query parameter defaults (МинЦена = 50).
        let defaults = report.schema.default_settings();
        assert!(defaults.fields.is_empty());
        assert!(defaults.aggregates.iter().any(|a| a.alias == "СуммаЦены"));
        assert_eq!(
            defaults.calculated_fields,
            vec![CalculatedField::new("Сумма", "Цена * 2")]
        );
        let result = report
            .schema
            .execute_with_settings(&db, &BTreeMap::new(), &defaults)
            .expect("execute with default settings");
        // The schema's calculated field ("Сумма" = Цена * 2) is appended as a
        // column by default settings; the query parameter default (МинЦена = 50)
        // keeps all three rows.
        assert_eq!(result.columns, vec!["Наименование", "Цена", "Сумма"]);
        assert_eq!(
            result.rows,
            vec![
                vec![s("Альфа"), n(100.0), n(200.0)],
                vec![s("Бета"), n(60.0), n(120.0)],
                vec![s("Гамма"), n(200.0), n(400.0)],
            ]
        );
        // Explicit parameter overrides the schema default.
        let params = BTreeMap::from([("МинЦена".to_string(), n(100.0))]);
        let result = report
            .schema
            .execute_with_settings(&db, &params, &defaults)
            .unwrap();
        assert_eq!(result.rows.len(), 2);
        // Ready settings: selection, filter, grouping, aggregates, totals.
        let settings = Settings {
            fields: vec!["Наименование".into(), "СуммаЦены".into()],
            filter: vec![FilterItem::new("Цена", Comparison::Ge, n(80.0))],
            grouping: vec!["Наименование".into()],
            aggregates: vec![Aggregate::new("Цена", AggregateOp::Sum, "СуммаЦены")],
            include_totals: true,
            calculated_fields: vec![CalculatedField::new("Сумма", "Цена * 2")],
            ..Default::default()
        };
        let result = report
            .schema
            .execute_with_settings(&db, &BTreeMap::new(), &settings)
            .unwrap();
        assert_eq!(result.columns, vec!["Наименование", "СуммаЦены"]);
        assert_eq!(
            result.rows,
            vec![
                vec![s("Альфа"), n(100.0)],
                vec![s("Гамма"), n(200.0)],
                vec![s(""), n(300.0)],
            ]
        );
        // Settings parameters act as data parameters (override schema
        // defaults) and explicit call parameters win over them.
        let mut with_param = settings.clone();
        with_param.parameters.insert("МинЦена".into(), n(150.0));
        let result = report
            .schema
            .execute_with_settings(&db, &BTreeMap::new(), &with_param)
            .unwrap();
        assert_eq!(
            result.rows,
            vec![vec![s("Гамма"), n(200.0)], vec![s(""), n(200.0)]]
        );
        let overridden = report
            .schema
            .execute_with_settings(&db, &params, &with_param)
            .unwrap();
        assert_eq!(
            overridden.rows,
            vec![
                vec![s("Альфа"), n(100.0)],
                vec![s("Гамма"), n(200.0)],
                vec![s(""), n(300.0)],
            ]
        );
        // A schema without data sets fails cleanly instead of panicking.
        let err = DcsSchema::default()
            .execute_with_settings(&db, &BTreeMap::new(), &Settings::default())
            .unwrap_err();
        assert!(matches!(err, DcsError::Unsupported(_)));
    }
}
