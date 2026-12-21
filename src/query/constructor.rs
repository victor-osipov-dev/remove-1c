//! Stateful model for the visual query constructor (GUI-independent).
//!
//! The configurator UI edits a [`QueryConstructor`] (source, joins, selected
//! fields, filters, grouping and ordering); [`QueryConstructor::build`]
//! renders the resulting 1C query text through [`QueryBuilder`].

use super::builder::{Join, JoinKind, OrderBy, QueryBuilder, SelectField, Source};
use super::QueryError;

/// Mutable state of one query being designed in the constructor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryConstructor {
    pub distinct: bool,
    pub top: Option<u64>,
    pub from: Option<Source>,
    pub joins: Vec<Join>,
    pub select: Vec<SelectField>,
    pub conditions: Vec<String>,
    pub group_by: Vec<String>,
    pub having: Vec<String>,
    pub order_by: Vec<OrderBy>,
    /// `ОБЪЕДИНИТЬ [ВСЕ]` branches appended after the main query.
    pub unions: Vec<UnionConstructor>,
}

/// One UNION branch of the constructor state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnionConstructor {
    pub all: bool,
    pub query: QueryConstructor,
}

impl QueryConstructor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_distinct(&mut self, distinct: bool) -> &mut Self {
        self.distinct = distinct;
        self
    }

    pub fn set_top(&mut self, rows: u64) -> &mut Self {
        self.top = Some(rows);
        self
    }

    pub fn from(&mut self, table: impl Into<String>) -> &mut Self {
        self.from = Some(Source::new(table));
        self
    }

    pub fn from_alias(&mut self, table: impl Into<String>, alias: impl Into<String>) -> &mut Self {
        self.from = Some(Source::with_alias(table, alias));
        self
    }

    pub fn add_field(&mut self, expression: impl Into<String>) -> &mut Self {
        self.select.push(SelectField::new(expression));
        self
    }

    pub fn add_field_as(
        &mut self,
        expression: impl Into<String>,
        alias: impl Into<String>,
    ) -> &mut Self {
        self.select.push(SelectField::with_alias(expression, alias));
        self
    }

    pub fn add_join(
        &mut self,
        kind: JoinKind,
        table: impl Into<String>,
        on: impl Into<String>,
    ) -> &mut Self {
        self.joins.push(Join {
            kind,
            source: Source::new(table),
            on: on.into(),
        });
        self
    }

    pub fn add_join_alias(
        &mut self,
        kind: JoinKind,
        table: impl Into<String>,
        alias: impl Into<String>,
        on: impl Into<String>,
    ) -> &mut Self {
        self.joins.push(Join {
            kind,
            source: Source::with_alias(table, alias),
            on: on.into(),
        });
        self
    }

    pub fn add_condition(&mut self, condition: impl Into<String>) -> &mut Self {
        self.conditions.push(condition.into());
        self
    }

    pub fn add_group(&mut self, expression: impl Into<String>) -> &mut Self {
        self.group_by.push(expression.into());
        self
    }

    pub fn add_having(&mut self, condition: impl Into<String>) -> &mut Self {
        self.having.push(condition.into());
        self
    }

    pub fn add_order(&mut self, expression: impl Into<String>, descending: bool) -> &mut Self {
        self.order_by.push(OrderBy {
            expression: expression.into(),
            descending,
        });
        self
    }

    /// Appends another constructor as `ОБЪЕДИНИТЬ` (`all=false`) or
    /// `ОБЪЕДИНИТЬ ВСЕ` (`all=true`).
    pub fn add_union(&mut self, query: QueryConstructor, all: bool) -> &mut Self {
        self.unions.push(UnionConstructor { all, query });
        self
    }

    /// Renders the current state into 1C query text.
    pub fn build(&self) -> Result<String, QueryError> {
        let mut builder = QueryBuilder::new().distinct(self.distinct);
        if let Some(top) = self.top {
            builder = builder.top(top);
        }
        for field in &self.select {
            builder = builder.select_item(field.clone());
        }
        let Some(from) = &self.from else {
            return Err(QueryError::Syntax(
                "не выбрана таблица источника запроса".into(),
            ));
        };
        builder = builder.from_source(from.clone());
        for join in &self.joins {
            builder = builder.join_source(join.kind, join.source.clone(), join.on.clone());
        }
        for condition in &self.conditions {
            builder = builder.where_(condition.clone());
        }
        for group in &self.group_by {
            builder = builder.group_by(group.clone());
        }
        for having in &self.having {
            builder = builder.having(having.clone());
        }
        if self.unions.is_empty() {
            for order in &self.order_by {
                builder = builder.order_by(order.expression.clone(), order.descending);
            }
            return builder.build();
        }
        let mut text = builder.build()?;
        for branch in &self.unions {
            text.push_str(if branch.all {
                " ОБЪЕДИНИТЬ ВСЕ "
            } else {
                " ОБЪЕДИНИТЬ "
            });
            text.push_str(&branch.query.build()?);
        }
        if !self.order_by.is_empty() {
            let items: Vec<String> = self
                .order_by
                .iter()
                .map(|order| {
                    if order.descending {
                        format!("{} УБЫВ", order.expression)
                    } else {
                        order.expression.clone()
                    }
                })
                .collect();
            text.push_str(" УПОРЯДОЧИТЬ ПО ");
            text.push_str(&items.join(", "));
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_query_from_constructor_state() {
        let mut q = QueryConstructor::new();
        q.set_distinct(true)
            .set_top(10)
            .from_alias("Справочник.Товары", "Т")
            .add_join_alias(
                JoinKind::Left,
                "Справочник.Склады",
                "С",
                "Т.Склад = С.Ссылка",
            )
            .add_field_as("Т.Наименование", "Товар")
            .add_field_as("СУММА(Т.Количество)", "Количество")
            .add_condition("Т.ПометкаУдаления = ЛОЖЬ")
            .add_group("Т.Наименование")
            .add_having("СУММА(Т.Количество) > 0")
            .add_order("Товар", false);
        let text = q.build().unwrap();
        assert!(text.starts_with("ВЫБРАТЬ РАЗЛИЧНЫЕ ПЕРВЫЕ 10"));
        assert!(text.contains("Т.Наименование КАК Товар"));
        assert!(text.contains("ЛЕВОЕ СОЕДИНЕНИЕ Справочник.Склады КАК С ПО Т.Склад = С.Ссылка"));
        assert!(text.contains("ГДЕ Т.ПометкаУдаления = ЛОЖЬ"));
        assert!(text.contains("СГРУППИРОВАТЬ ПО Т.Наименование"));
        assert!(text.contains("ИМЕЮЩИЕ СУММА(Т.Количество) > 0"));
        assert!(text.contains("УПОРЯДОЧИТЬ ПО Товар"));
    }

    #[test]
    fn constructor_renders_union_branches_and_global_order() {
        let mut currencies = QueryConstructor::new();
        currencies
            .from("Справочник.Валюты")
            .add_field_as("Ссылка", "Элемент")
            .add_field_as("Наименование", "Имя");
        let mut q = QueryConstructor::new();
        q.from("Справочник.Номенклатура")
            .add_field_as("Ссылка", "Элемент")
            .add_field_as("Наименование", "Имя")
            .add_union(currencies, true)
            .add_order("Имя", false);
        let text = q.build().expect("union constructor");
        let union_at = text.find("ОБЪЕДИНИТЬ ВСЕ").expect("UNION ALL");
        let order_at = text.find("УПОРЯДОЧИТЬ ПО").expect("ORDER BY");
        assert!(union_at < order_at);
        assert!(text.contains("Справочник.Валюты"));
        assert!(text.ends_with("УПОРЯДОЧИТЬ ПО Имя"));
    }

    #[test]
    fn requires_a_source_table() {
        let q = QueryConstructor::new();
        assert!(q.build().is_err());
    }
}
