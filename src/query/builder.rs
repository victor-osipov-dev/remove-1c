//! Programmatic query builder (backend for the configurator's query
//! constructor).
//!
//! [`QueryBuilder`] assembles a 1C query from selected fields, a source,
//! joins, conditions, grouping/having and ordering:
//!
//! ```
//! use remove_1c::query::builder::QueryBuilder;
//!
//! let query = QueryBuilder::new()
//!     .select_field("Товары.Номенклатура")
//!     .select_expr("Товары.Цена * Товары.Количество", "Сумма")
//!     .from("Заказы.Товары", Some("Товары"))
//!     .where_("Товары.Цена > 0")
//!     .order_by("Сумма", true)
//!     .build()
//!     .unwrap();
//! assert!(query.starts_with("ВЫБРАТЬ"));
//! ```
//!
//! Expressions are passed as source text (the builder composes, it does not
//! parse them); [`QueryBuilder::build`] validates that a source is set and
//! returns the query text ready for [`crate::query::execute`].

use super::QueryError;

/// One item of the select list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectField {
    pub expression: String,
    pub alias: Option<String>,
}

impl SelectField {
    pub fn new(expression: impl Into<String>) -> Self {
        Self {
            expression: expression.into(),
            alias: None,
        }
    }

    pub fn with_alias(expression: impl Into<String>, alias: impl Into<String>) -> Self {
        Self {
            expression: expression.into(),
            alias: Some(alias.into()),
        }
    }

    fn render(&self) -> String {
        match &self.alias {
            Some(alias) => format!("{} КАК {}", self.expression, quote_alias(alias)),
            None => self.expression.clone(),
        }
    }
}

/// A query source (table or tabular section) with an optional alias.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub table: String,
    pub alias: Option<String>,
}

impl Source {
    pub fn new(table: impl Into<String>) -> Self {
        Self {
            table: table.into(),
            alias: None,
        }
    }

    pub fn with_alias(table: impl Into<String>, alias: impl Into<String>) -> Self {
        Self {
            table: table.into(),
            alias: Some(alias.into()),
        }
    }

    fn render(&self) -> String {
        match &self.alias {
            Some(alias) => format!("{} КАК {}", self.table, quote_alias(alias)),
            None => self.table.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
}

impl JoinKind {
    fn keyword(self) -> &'static str {
        match self {
            JoinKind::Inner => "ВНУТРЕННЕЕ СОЕДИНЕНИЕ",
            JoinKind::Left => "ЛЕВОЕ СОЕДИНЕНИЕ",
            JoinKind::Right => "ПРАВОЕ СОЕДИНЕНИЕ",
            JoinKind::Full => "ПОЛНОЕ СОЕДИНЕНИЕ",
        }
    }
}

/// One join with its ON condition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Join {
    pub kind: JoinKind,
    pub source: Source,
    pub on: String,
}

/// Ordering clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderBy {
    pub expression: String,
    pub descending: bool,
}

/// Incremental 1C query builder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryBuilder {
    pub distinct: bool,
    pub top: Option<u64>,
    select: Vec<SelectField>,
    source: Option<Source>,
    joins: Vec<Join>,
    conditions: Vec<String>,
    group_by: Vec<String>,
    having: Vec<String>,
    order_by: Vec<OrderBy>,
}

impl QueryBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn distinct(mut self, distinct: bool) -> Self {
        self.distinct = distinct;
        self
    }

    pub fn top(mut self, rows: u64) -> Self {
        self.top = Some(rows);
        self
    }

    pub fn select_field(mut self, expression: impl Into<String>) -> Self {
        self.select.push(SelectField::new(expression));
        self
    }

    pub fn select_expr(
        mut self,
        expression: impl Into<String>,
        alias: impl Into<String>,
    ) -> Self {
        self.select.push(SelectField::with_alias(expression, alias));
        self
    }

    pub fn select_item(mut self, field: SelectField) -> Self {
        self.select.push(field);
        self
    }

    pub fn from(mut self, table: impl Into<String>) -> Self {
        self.source = Some(Source::new(table));
        self
    }

    pub fn from_source(mut self, source: Source) -> Self {
        self.source = Some(source);
        self
    }

    pub fn join(mut self, kind: JoinKind, table: impl Into<String>, on: impl Into<String>) -> Self {
        self.joins.push(Join {
            kind,
            source: Source::new(table),
            on: on.into(),
        });
        self
    }

    pub fn join_source(mut self, kind: JoinKind, source: Source, on: impl Into<String>) -> Self {
        self.joins.push(Join {
            kind,
            source,
            on: on.into(),
        });
        self
    }

    pub fn where_(mut self, condition: impl Into<String>) -> Self {
        self.conditions.push(condition.into());
        self
    }

    pub fn group_by(mut self, expression: impl Into<String>) -> Self {
        self.group_by.push(expression.into());
        self
    }

    pub fn having(mut self, condition: impl Into<String>) -> Self {
        self.having.push(condition.into());
        self
    }

    pub fn order_by(mut self, expression: impl Into<String>, descending: bool) -> Self {
        self.order_by.push(OrderBy {
            expression: expression.into(),
            descending,
        });
        self
    }

    pub fn select_fields(&self) -> &[SelectField] {
        &self.select
    }

    pub fn source(&self) -> Option<&Source> {
        self.source.as_ref()
    }

    pub fn joins(&self) -> &[Join] {
        &self.joins
    }

    pub fn conditions(&self) -> &[String] {
        &self.conditions
    }

    pub fn order_items(&self) -> &[OrderBy] {
        &self.order_by
    }

    /// Renders the query text.
    pub fn build(&self) -> Result<String, QueryError> {
        let source = self.source.as_ref().ok_or_else(|| {
            QueryError::Syntax("источник запроса не задан (вызовите from)".into())
        })?;

        let mut out = String::from("ВЫБРАТЬ");
        if self.distinct {
            out.push_str(" РАЗЛИЧНЫЕ");
        }
        if let Some(top) = self.top {
            out.push_str(&format!(" ПЕРВЫЕ {}", top));
        }
        if self.select.is_empty() {
            out.push_str(" *");
        } else {
            let fields: Vec<String> = self.select.iter().map(SelectField::render).collect();
            out.push(' ');
            out.push_str(&fields.join(", "));
        }

        out.push_str(" ИЗ ");
        out.push_str(&source.render());
        for join in &self.joins {
            out.push(' ');
            out.push_str(join.kind.keyword());
            out.push(' ');
            out.push_str(&join.source.render());
            out.push_str(" ПО ");
            out.push_str(&join.on);
        }

        if !self.conditions.is_empty() {
            out.push_str(" ГДЕ ");
            out.push_str(&self.conditions.join(" И "));
        }
        if !self.group_by.is_empty() {
            out.push_str(" СГРУППИРОВАТЬ ПО ");
            out.push_str(&self.group_by.join(", "));
        }
        if !self.having.is_empty() {
            out.push_str(" ИМЕЮЩИЕ ");
            out.push_str(&self.having.join(" И "));
        }
        if !self.order_by.is_empty() {
            let items: Vec<String> = self
                .order_by
                .iter()
                .map(|item| {
                    if item.descending {
                        format!("{} УБЫВ", item.expression)
                    } else {
                        item.expression.clone()
                    }
                })
                .collect();
            out.push_str(" УПОРЯДОЧИТЬ ПО ");
            out.push_str(&items.join(", "));
        }
        Ok(out)
    }
}

/// Quotes an alias that is not a plain identifier (`"Сумма заказа"`).
fn quote_alias(alias: &str) -> String {
    let plain = !alias.is_empty()
        && alias
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_')
        && !alias.chars().next().map_or(false, |c| c.is_ascii_digit());
    if plain {
        alias.to_string()
    } else {
        format!("\"{}\"", alias.replace('"', "\"\""))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Db, Value};
    use crate::meta::demo::demo_configuration;

    #[test]
    fn minimal_query_and_missing_source() {
        assert_eq!(
            QueryBuilder::new().from("Номенклатура").build().unwrap(),
            "ВЫБРАТЬ * ИЗ Номенклатура"
        );
        let err = QueryBuilder::new().build().unwrap_err();
        assert_eq!(
            err,
            QueryError::Syntax("источник запроса не задан (вызовите from)".into())
        );
    }

    #[test]
    fn full_query_is_rendered_in_order() {
        let query = QueryBuilder::new()
            .distinct(true)
            .top(10)
            .select_field("Номенклатура.Наименование")
            .select_expr(
                "СУММА(Товары.Количество)",
                "Всего",
            )
            .from_source(Source::with_alias("Заказы", "Заказы"))
            .join(
                JoinKind::Left,
                "Заказы.Товары",
                "Заказы.Номер = Товары.Номер",
            )
            .where_("Заказы.Дата >= &Начало")
            .where_("Заказы.Проведен = ИСТИНА")
            .group_by("Номенклатура.Наименование")
            .having("СУММА(Товары.Количество) > 0")
            .order_by("Всего", true)
            .order_by("Номенклатура.Наименование", false)
            .build()
            .unwrap();
        assert_eq!(
            query,
            "ВЫБРАТЬ РАЗЛИЧНЫЕ ПЕРВЫЕ 10 Номенклатура.Наименование, СУММА(Товары.Количество) КАК Всего \
             ИЗ Заказы КАК Заказы ЛЕВОЕ СОЕДИНЕНИЕ Заказы.Товары ПО Заказы.Номер = Товары.Номер \
             ГДЕ Заказы.Дата >= &Начало И Заказы.Проведен = ИСТИНА \
             СГРУППИРОВАТЬ ПО Номенклатура.Наименование \
             ИМЕЮЩИЕ СУММА(Товары.Количество) > 0 \
             УПОРЯДОЧИТЬ ПО Всего УБЫВ, Номенклатура.Наименование"
        );
    }

    #[test]
    fn aliases_are_quoted_when_needed() {
        assert_eq!(quote_alias("Сумма"), "Сумма");
        assert_eq!(quote_alias("_Поле1"), "_Поле1");
        assert_eq!(quote_alias("Сумма заказа"), "\"Сумма заказа\"");
        assert_eq!(quote_alias("с \"кавычкой\""), "\"с \"\"кавычкой\"\"\"");
        assert_eq!(
            QueryBuilder::new()
                .select_expr("Цена", "Цена с НДС")
                .from("Номенклатура")
                .build()
                .unwrap(),
            "ВЫБРАТЬ Цена КАК \"Цена с НДС\" ИЗ Номенклатура"
        );
    }

    #[test]
    fn built_query_executes() {
        let mut db = Db::new(demo_configuration());
        for (name, price) in [("Дешёвый", 50.0), ("Дорогой", 150.0)] {
            let reference = db.create_catalog_item("Номенклатура", "", name).unwrap();
            db.catalog_item_mut("Номенклатура", &reference.key)
                .unwrap()
                .attrs
                .insert("Цена".into(), Value::Number(price));
        }

        let text = QueryBuilder::new()
            .select_field("Наименование")
            .select_field("Цена")
            .from("Номенклатура")
            .where_("Цена > 100")
            .order_by("Цена", true)
            .build()
            .unwrap();
        let result = crate::query::execute(&db, &text, &std::collections::BTreeMap::new())
            .expect("execute built query");
        assert_eq!(result.rows, vec![vec![Value::String("Дорогой".into()), Value::Number(150.0)]]);
    }
}
