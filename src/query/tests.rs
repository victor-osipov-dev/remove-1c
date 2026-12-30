use super::{execute, QueryError};
use crate::core::raw_store::{RawRef, RawTable, RawTableStore, RawValue};
use crate::core::{
    AccountingEntry, Db, DbError, InformationRecord, PostingRule, Ref, RowMap, TabularRow, Value,
};
use crate::lang::run_module_with_db;
use crate::meta::demo::{demo_configuration, demo_information_register};
use crate::meta::{
    Attribute, AttributeRole, MetadataObject, ObjectKind, ObjectTableMapping, TabularTableMapping,
    TypeDef,
};
use std::collections::BTreeMap;

pub(super) fn params(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

pub(super) fn demo_db() -> Db {
    let mut db = Db::new(demo_configuration());
    db.add_posting_rule(PostingRule {
        document: "Заказы".into(),
        tabular_section: "Товары".into(),
        register: "ОстаткиТоваров".into(),
        dim_map: vec![("Номенклатура".into(), "Номенклатура".into())],
        resource_map: vec![("Количество".into(), "Количество".into())],
    });
    let nom1 = db
        .create_catalog_item("Номенклатура", "", "Демо-товар")
        .unwrap();
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000001") {
        item.attrs.insert("Цена".into(), Value::Number(100.0));
    }
    let nom2 = db
        .create_catalog_item("Номенклатура", "", "ДТест-товар")
        .unwrap();
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000002") {
        item.attrs.insert("Цена".into(), Value::Number(250.0));
    }

    let mut doc1 = db.new_document("Заказы").unwrap();
    doc1.date = "31.12.2026 23:00:00".into();
    doc1.attrs
        .insert("Комментарий".into(), Value::String("Первый".into()));
    let mut row = TabularRow::new();
    row.insert("Номенклатура".into(), Value::Ref(nom1.clone()));
    row.insert("Цена".into(), Value::Number(100.0));
    row.insert("Количество".into(), Value::Number(2.0));
    row.insert("Скидка".into(), Value::Number(10.0));
    row.insert("Сумма".into(), Value::Number(180.0));
    doc1.tabular_rows_mut("Товары").push(row);
    let num1 = db.save_document("Заказы", doc1).unwrap();
    db.post_document("Заказы", &num1).unwrap();

    let mut doc2 = db.new_document("Заказы").unwrap();
    doc2.date = "02.01.2027 10:00:00".into();
    doc2.attrs
        .insert("Комментарий".into(), Value::String("Второй".into()));
    let mut r1 = TabularRow::new();
    r1.insert("Номенклатура".into(), Value::Ref(nom1));
    r1.insert("Цена".into(), Value::Number(100.0));
    r1.insert("Количество".into(), Value::Number(2.0));
    r1.insert("Скидка".into(), Value::Number(10.0));
    r1.insert("Сумма".into(), Value::Number(180.0));
    let mut r2 = TabularRow::new();
    r2.insert("Номенклатура".into(), Value::Ref(nom2));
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
fn catalog_select_with_where_and_star() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Код, Наименование, Цена, Ссылка ИЗ Номенклатура ГДЕ Цена >= 200 УПОРЯДОЧИТЬ ПО Код",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Код", "Наименование", "Цена", "Ссылка"]);
    assert_eq!(res.rows.len(), 1);
    assert_eq!(res.rows[0][0], Value::String("000000002".into()));
    assert_eq!(res.rows[0][1], Value::String("ДТест-товар".into()));
    assert_eq!(res.rows[0][2], Value::Number(250.0));
    assert_eq!(
        res.rows[0][3],
        Value::Ref(Ref::new("Номенклатура", "000000002"))
    );
    assert_eq!(res.column_index("цена"), Some(2));

    let star = execute(
        &db,
        "ВЫБРАТЬ * ИЗ Номенклатура ГДЕ Наименование = \"Демо-товар\"",
        &params(&[]),
    )
    .unwrap();
    for name in ["Код", "Наименование", "ПометкаУдаления", "Цена", "Ссылка"] {
        assert!(star.column_index(name).is_some(), "missing {}", name);
    }
    let price_idx = star.column_index("Цена").unwrap();
    assert_eq!(star.rows[0][price_idx], Value::Number(100.0));
    assert_eq!(star.rows.len(), 1);
}

#[test]
fn union_all_distinct_order_and_parameters() {
    let db = demo_db();
    let all = execute(
        &db,
        "ВЫБРАТЬ Наименование КАК Имя ИЗ Номенклатура \
         ОБЪЕДИНИТЬ ВСЕ \
         ВЫБРАТЬ Наименование КАК Имя ИЗ Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(all.columns, vec!["Имя"]);
    assert_eq!(all.rows.len(), 4);

    let distinct = execute(
        &db,
        "ВЫБРАТЬ Наименование КАК Имя ИЗ Номенклатура \
         ОБЪЕДИНИТЬ \
         ВЫБРАТЬ Наименование КАК Имя ИЗ Номенклатура \
         УПОРЯДОЧИТЬ ПО Имя УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(distinct.columns, vec!["Имя"]);
    assert_eq!(distinct.rows.len(), 2);
    assert_eq!(distinct.rows[0][0], Value::String("Демо-товар".into()));
    assert_eq!(distinct.rows[1][0], Value::String("ДТест-товар".into()));

    let with_params = execute(
        &db,
        "ВЫБРАТЬ Цена ИЗ Номенклатура ГДЕ Цена >= &Мин \
         ОБЪЕДИНИТЬ ВСЕ \
         ВЫБРАТЬ Цена ИЗ Номенклатура ГДЕ Цена < &Мин \
         УПОРЯДОЧИТЬ ПО 1",
        &params(&[("Мин", Value::Number(200.0))]),
    )
    .unwrap();
    assert_eq!(
        with_params.rows,
        vec![
            vec![Value::Number(100.0)],
            vec![Value::Number(250.0)],
        ]
    );

    // Parenthesized branches and a mismatched column count.
    let nested = execute(
        &db,
        "(ВЫБРАТЬ Код ИЗ Номенклатура) ОБЪЕДИНИТЬ (ВЫБРАТЬ Код ИЗ Номенклатура)",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(nested.rows.len(), 2);
    let err = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ОБЪЕДИНИТЬ ВЫБРАТЬ Код, Наименование ИЗ Номенклатура",
        &params(&[]),
    )
    .unwrap_err();
    assert!(matches!(err, QueryError::Syntax(_)));
}

#[test]
fn document_order_desc_top_and_date_chronology() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ ПЕРВЫЕ 1 Д.Номер, Д.Дата, Д.Проведен ИЗ Заказы КАК Д УПОРЯДОЧИТЬ ПО Д.Дата УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Номер", "Дата", "Проведен"]);
    assert_eq!(
        res.rows,
        vec![vec![
            Value::String("00000002".into()),
            Value::Date("02.01.2027 10:00:00".into()),
            Value::Bool(false)
        ]]
    );

    // Chronological (not DD.MM.YYYY lexicographic) ascending order.
    let all = execute(
        &db,
        "ВЫБРАТЬ Номер, Дата ИЗ Заказы УПОРЯДОЧИТЬ ПО Дата ВОЗР",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(all.rows.len(), 2);
    assert_eq!(all.rows[0][0], Value::String("00000001".into()));
    assert_eq!(all.rows[1][0], Value::String("00000002".into()));
}

#[test]
fn distinct_and_top_order_of_operations() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ РАЗЛИЧНЫЕ Т.Цена ИЗ Заказы.Товары КАК Т",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![Value::Number(100.0)],
            vec![Value::Number(250.0)]
        ]
    );

    // Pipeline: WHERE -> projection -> DISTINCT -> ORDER BY -> TOP.
    let res = execute(
        &db,
        "ВЫБРАТЬ РАЗЛИЧНЫЕ ПЕРВЫЕ 1 Т.Цена ИЗ Заказы.Товары КАК Т УПОРЯДОЧИТЬ ПО Т.Цена УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.rows, vec![vec![Value::Number(250.0)]]);
}

#[test]
fn aliases_quoted_aliases_and_table_qualification() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Д.Номер КАК \"НомерДок\", Д.Комментарий КАК Комм ИЗ Заказы КАК Д УПОРЯДОЧИТЬ ПО НомерДок",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["НомерДок", "Комм"]);
    assert_eq!(res.rows.len(), 2);
    assert_eq!(res.rows[0][0], Value::String("00000001".into()));
    assert_eq!(res.rows[0][1], Value::String("Первый".into()));
    assert_eq!(res.rows[1][0], Value::String("00000002".into()));
    assert_eq!(res.rows[1][1], Value::String("Второй".into()));

    let by_table = execute(
        &db,
        "ВЫБРАТЬ Заказы.Номер, Заказы.Дата ИЗ Заказы УПОРЯДОЧИТЬ ПО 2 УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(by_table.rows[0][0], Value::String("00000002".into()));
    assert_eq!(by_table.rows[1][0], Value::String("00000001".into()));
}

#[test]
fn parameters_and_arithmetic_precedence() {
    let db = demo_db();
    let p = params(&[
        ("МинЦена", Value::Number(200.0)),
        ("Надбавка", Value::Number(10.0)),
    ]);
    let res = execute(
        &db,
        "ВЫБРАТЬ Наименование, Цена + &Надбавка КАК Итог ИЗ Номенклатура ГДЕ Цена >= &МинЦена",
        &p,
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Наименование", "Итог"]);
    assert_eq!(
        res.rows,
        vec![vec![
            Value::String("ДТест-товар".into()),
            Value::Number(260.0)
        ]]
    );

    let calc = execute(
        &db,
        "ВЫБРАТЬ ПЕРВЫЕ 1 2 + 3 * 4 КАК Результат, (2 + 3) * 4 КАК Другой, -2 + 10 / 2 КАК Третий ИЗ Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        calc.rows,
        vec![vec![
            Value::Number(14.0),
            Value::Number(20.0),
            Value::Number(3.0)
        ]]
    );
}

#[test]
fn tabular_source_computed_columns_and_parent_fields() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Заказы.Номер КАК НомерЗаказа, Т.Номенклатура, Т.Цена * Т.Количество КАК Сумма2 ИЗ Заказы.Товары КАК Т ГДЕ Т.Цена * Т.Количество > 500 УПОРЯДОЧИТЬ ПО Сумма2 УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["НомерЗаказа", "Номенклатура", "Сумма2"]);
    assert_eq!(res.rows.len(), 1);
    assert_eq!(res.rows[0][0], Value::String("00000002".into()));
    assert_eq!(
        res.rows[0][1],
        Value::Ref(Ref::new("Номенклатура", "000000002"))
    );
    assert_eq!(res.rows[0][2], Value::Number(1000.0));

    let p = params(&[(
        "Ном",
        Value::Ref(Ref::new("Номенклатура", "000000002")),
    )]);
    let parent_alias = execute(
        &db,
        "ВЫБРАТЬ Т.Номер, Цена, Количество ИЗ Заказы.Товары КАК Т ГДЕ Т.Номенклатура = &Ном",
        &p,
    )
    .unwrap();
    assert_eq!(parent_alias.rows.len(), 1);
    assert_eq!(parent_alias.rows[0][0], Value::String("00000002".into()));
    assert_eq!(parent_alias.rows[0][1], Value::Number(250.0));
    assert_eq!(parent_alias.rows[0][2], Value::Number(4.0));

    let full_path = execute(
        &db,
        "ВЫБРАТЬ Заказы.Товары.Номенклатура ИЗ Заказы.Товары ГДЕ Заказы.Номер = \"00000001\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(full_path.rows.len(), 1);
    assert_eq!(
        full_path.rows[0][0],
        Value::Ref(Ref::new("Номенклатура", "000000001"))
    );
}

#[test]
fn register_movements_select() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Регистратор, Номенклатура, Количество ИЗ ОстаткиТоваров",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Регистратор", "Номенклатура", "Количество"]);
    assert_eq!(res.rows.len(), 1);
    assert_eq!(
        res.rows[0][0],
        Value::Ref(Ref::new("Заказы", "00000001"))
    );
    assert_eq!(
        res.rows[0][1],
        Value::Ref(Ref::new("Номенклатура", "000000001"))
    );
    assert_eq!(res.rows[0][2], Value::Number(2.0));
}

#[test]
fn direct_accumulation_register_exposes_standard_record_fields() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Период, Регистратор, НомерСтроки, Активность, \
         Номенклатура, Количество ИЗ ОстаткиТоваров",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.columns,
        vec![
            "Период",
            "Регистратор",
            "НомерСтроки",
            "Активность",
            "Номенклатура",
            "Количество"
        ]
    );
    assert_eq!(
        res.rows,
        vec![vec![
            Value::Date("31.12.2026 23:00:00".into()),
            Value::Ref(Ref::new("Заказы", "00000001")),
            Value::Number(1.0),
            Value::Bool(true),
            Value::Ref(Ref::new("Номенклатура", "000000001")),
            Value::Number(2.0),
        ]]
    );

    // SELECT * follows the 1C column order: standard fields, dimensions,
    // resources (verified against 8.3.27 via COM).
    let star = execute(&db, "ВЫБРАТЬ * ИЗ ОстаткиТоваров", &params(&[])).unwrap();
    assert_eq!(
        star.columns,
        vec![
            "Период",
            "Регистратор",
            "НомерСтроки",
            "Активность",
            "ВидДвижения",
            "Номенклатура",
            "Количество"
        ]
    );
}

#[test]
fn query_errors_syntax_table_field_join() {
    let db = demo_db();
    assert!(matches!(
        execute(&db, "ВЫБРАТЬ ИЗ Заказы", &params(&[])),
        Err(QueryError::Syntax(_))
    ));
    assert!(matches!(
        execute(&db, "ВЫБРАТЬ * ИЗ НетТакойТаблицы", &params(&[])),
        Err(QueryError::UnknownTable(_))
    ));
    assert!(matches!(
        execute(&db, "ВЫБРАТЬ * ИЗ Заказы.НетТакойТЧ", &params(&[])),
        Err(QueryError::UnknownTable(_))
    ));
    assert!(matches!(
        execute(&db, "ВЫБРАТЬ НетПоля ИЗ Заказы", &params(&[])),
        Err(QueryError::UnknownField(_))
    ));
    assert!(matches!(
        execute(&db, "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ НетПоля = 1", &params(&[])),
        Err(QueryError::UnknownField(_))
    ));
    // Comma sources are a cross join now, not an error.
    let cross = execute(&db, "ВЫБРАТЬ * ИЗ Заказы, Номенклатура", &params(&[])).unwrap();
    assert_eq!(cross.rows.len(), 4);
    assert!(matches!(
        execute(&db, "ВЫБРАТЬ * ИЗ Заказы КАК Д ЛЕВОЕ СОЕДИНЕНИЕ Номенклатура КАК Н", &params(&[])),
        Err(QueryError::Syntax(_))
    ));
}

#[test]
fn english_keywords_and_distinct() {
    let db = demo_db();
    let res = execute(
        &db,
        "select top 1 d.Номер as Num, d.Дата as Dt from Заказы as d where not d.Проведен and d.Номер <> \"000\" order by Dt desc",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Num", "Dt"]);
    assert_eq!(res.rows.len(), 1);
    assert_eq!(res.rows[0][0], Value::String("00000002".into()));
    assert_eq!(
        res.rows[0][1],
        Value::Date("02.01.2027 10:00:00".into())
    );

    let distinct = execute(
        &db,
        "SELECT DISTINCT T.Цена FROM Заказы.Товары AS T ORDER BY T.Цена ASC",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        distinct.rows,
        vec![
            vec![Value::Number(100.0)],
            vec![Value::Number(250.0)]
        ]
    );
}

#[test]
fn date_literal_comparison_and_selection() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Дата >= '20270101' УПОРЯДОЧИТЬ ПО Номер",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.rows, vec![vec![Value::String("00000002".into())]]);

    let exact = execute(
        &db,
        "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Дата = '20261231230000'",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(exact.rows, vec![vec![Value::String("00000001".into())]]);

    let literal = execute(
        &db,
        "ВЫБРАТЬ ПЕРВЫЕ 1 '20261231230000' КАК Д ИЗ Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        literal.rows[0][0],
        Value::Date("31.12.2026 23:00:00".into())
    );
}

#[test]
fn null_equality_and_undefined_sorts_last() {
    let mut db = demo_db();
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000001") {
        item.attrs.insert("Доп".into(), Value::Undefined);
    }
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000002") {
        item.attrs.insert("Доп".into(), Value::Number(5.0));
    }

    // 1C sorts NULL/Undefined first ascending and last descending.
    for direction in ["ВОЗР", "УБЫВ"] {
        let res = execute(
            &db,
            &format!(
                "ВЫБРАТЬ Код ИЗ Номенклатура УПОРЯДОЧИТЬ ПО Доп {}",
                direction
            ),
            &params(&[]),
        )
        .unwrap();
        if direction == "ВОЗР" {
            assert_eq!(res.rows[0][0], Value::String("000000001".into()));
            assert_eq!(res.rows[1][0], Value::String("000000002".into()));
        } else {
            assert_eq!(res.rows[0][0], Value::String("000000002".into()));
            assert_eq!(res.rows[1][0], Value::String("000000001".into()));
        }
    }

    let null_eq = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ NULL = NULL",
        &params(&[]),
    )
    .unwrap();
    assert!(null_eq.rows.is_empty());

    let null_cmp = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ NULL < 1",
        &params(&[]),
    )
    .unwrap();
    assert!(null_cmp.rows.is_empty());

    let undef_eq = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Доп = Неопределено",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(undef_eq.rows, vec![vec![Value::String("000000001".into())]]);
}

#[test]
fn boolean_logic_and_not() {
    let db = demo_db();
    let posted = execute(
        &db,
        "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Проведен = Истина",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(posted.rows, vec![vec![Value::String("00000001".into())]]);

    let not_posted = execute(
        &db,
        "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ НЕ Проведен",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(not_posted.rows, vec![vec![Value::String("00000002".into())]]);

    let or_res = execute(
        &db,
        "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Проведен ИЛИ Номер = \"00000002\" УПОРЯДОЧИТЬ ПО Номер",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(or_res.rows.len(), 2);
}

#[test]
fn in_list_predicate_with_values_and_params() {
    let db = demo_db();
    let p = params(&[("Second", Value::String("000000002".into()))]);
    let res = execute(
        &db,
        r#"ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код В ("000000001", &Second) УПОРЯДОЧИТЬ ПО Код"#,
        &p,
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![Value::String("000000001".into())],
            vec![Value::String("000000002".into())],
        ]
    );

    let one = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена IN (100)",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(one.rows, vec![vec![Value::String("000000001".into())]]);

    let none = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена В (300, 400)",
        &params(&[]),
    )
    .unwrap();
    assert!(none.rows.is_empty());
}

#[test]
fn between_predicate_numeric_and_date() {
    let db = demo_db();
    let num = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена МЕЖДУ 100 И 200 УПОРЯДОЧИТЬ ПО Код",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(num.rows, vec![vec![Value::String("000000001".into())]]);

    let both = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена BETWEEN 100 AND 250 УПОРЯДОЧИТЬ ПО Код",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(both.rows.len(), 2);

    let date = execute(
        &db,
        "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Дата МЕЖДУ '20270101' И '20270131'",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(date.rows, vec![vec![Value::String("00000002".into())]]);

    let wrong_order = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена МЕЖДУ 250 И 100",
        &params(&[]),
    )
    .unwrap();
    assert!(wrong_order.rows.is_empty());
}

#[test]
fn like_predicate_percent_and_underscore_case_sensitive() {
    let db = demo_db();
    let under = execute(
        &db,
        r#"ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Наименование ПОДОБНО "Д_мо-товар""#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        under.rows,
        vec![vec![Value::String("Демо-товар".into())]]
    );

    let pct = execute(
        &db,
        r#"ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Наименование LIKE "%Тест%" УПОРЯДОЧИТЬ ПО Наименование"#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        pct.rows,
        vec![vec![Value::String("ДТест-товар".into())]]
    );

    // 1C LIKE/ПОДОБНО is case-insensitive.
    let lower = execute(
        &db,
        r#"ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Наименование LIKE "д%" УПОРЯДОЧИТЬ ПО Наименование"#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        lower.rows,
        vec![
            vec![Value::String("ДТест-товар".into())],
            vec![Value::String("Демо-товар".into())],
        ]
    );
}

#[test]
fn is_null_and_is_not_null_predicates() {
    let mut db = demo_db();
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000001") {
        item.attrs.insert("Доп".into(), Value::Null);
    }
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000002") {
        item.attrs.insert("Доп".into(), Value::Number(5.0));
    }

    let null_ru = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Доп ЕСТЬ NULL",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        null_ru.rows,
        vec![vec![Value::String("000000001".into())]]
    );

    let not_null_ru = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Доп ЕСТЬНЕNULL",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        not_null_ru.rows,
        vec![vec![Value::String("000000002".into())]]
    );

    let null_en = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Доп IS NULL",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(null_en.rows, null_ru.rows);

    let not_null_en = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Доп IS NOT NULL",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(not_null_en.rows, not_null_ru.rows);

    let literal_null = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ NULL IS NULL",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(literal_null.rows.len(), 2);
}

#[test]
fn left_join_emits_unmatched_rows_with_undefined_right_fields() {
    let mut db = demo_db();
    let _ = db
        .create_catalog_item("Номенклатура", "", "Неиспользуемый")
        .unwrap();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Н.Код КАК Код, Т.Номер КАК Док, Т.Цена КАК Цена
        ИЗ Номенклатура КАК Н
        ЛЕВОЕ ВНЕШНЕЕ СОЕДИНЕНИЕ Заказы.Товары КАК Т
            ПО Н.Ссылка = Т.Номенклатура
        УПОРЯДОЧИТЬ ПО Код, Док
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Код", "Док", "Цена"]);
    assert_eq!(
        res.rows,
        vec![
            vec![
                Value::String("000000001".into()),
                Value::String("00000001".into()),
                Value::Number(100.0),
            ],
            vec![
                Value::String("000000001".into()),
                Value::String("00000002".into()),
                Value::Number(100.0),
            ],
            vec![
                Value::String("000000002".into()),
                Value::String("00000002".into()),
                Value::Number(250.0),
            ],
            vec![
                Value::String("000000003".into()),
                Value::Null,
                Value::Null,
            ],
        ]
    );

    let english = execute(
        &db,
        r#"
        ВЫБРАТЬ Н.Код
        ИЗ Номенклатура КАК Н
        LEFT JOIN Заказы.Товары КАК Т ON Н.Ссылка = Т.Номенклатура
        ГДЕ Т.Номенклатура ЕСТЬ NULL
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        english.rows,
        vec![vec![Value::String("000000003".into())]]
    );
}

#[test]
fn inner_join_matches_both_sides() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Н.Код, Т.Цена
        ИЗ Номенклатура КАК Н
        INNER JOIN Заказы.Товары КАК Т ON Н.Ссылка = Т.Номенклатура
        УПОРЯДОЧИТЬ ПО Н.Код, Т.Цена
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![Value::String("000000001".into()), Value::Number(100.0)],
            vec![Value::String("000000001".into()), Value::Number(100.0)],
            vec![Value::String("000000002".into()), Value::Number(250.0)],
        ]
    );

    let none = execute(
        &db,
        r#"
        ВЫБРАТЬ Н.Код
        ИЗ Номенклатура КАК Н
        ВНУТРЕННЕЕ СОЕДИНЕНИЕ Заказы КАК Д ПО Н.Код = Д.Номер
        "#,
        &params(&[]),
    )
    .unwrap();
    assert!(none.rows.is_empty());
}

#[test]
fn chained_joins_with_two_joins() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Т.Цена, Н.Наименование
        ИЗ Заказы КАК Д
        ВНУТРЕННЕЕ СОЕДИНЕНИЕ Заказы.Товары КАК Т ПО Д.Номер = Т.Номер
        ЛЕВОЕ СОЕДИНЕНИЕ Номенклатура КАК Н ПО Т.Номенклатура = Н.Ссылка
        УПОРЯДОЧИТЬ ПО Д.Номер, Т.Цена
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![
                Value::String("00000001".into()),
                Value::Number(100.0),
                Value::String("Демо-товар".into()),
            ],
            vec![
                Value::String("00000002".into()),
                Value::Number(100.0),
                Value::String("Демо-товар".into()),
            ],
            vec![
                Value::String("00000002".into()),
                Value::Number(250.0),
                Value::String("ДТест-товар".into()),
            ],
        ]
    );
}

#[test]
fn aggregate_functions_sum_count_max_min_avg() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ
            СУММА(Т.Цена * Т.Количество) КАК Сумма,
            КОЛИЧЕСТВО(*) КАК Всего,
            КОЛИЧЕСТВО(Т.Скидка) КАК Скидки,
            МАКСИМУМ(Т.Цена) КАК Макс,
            МИНИМУМ(Т.Цена) КАК Мин,
            СРЕДНЕЕ(Т.Цена) КАК Среднее
        ИЗ Заказы.Товары КАК Т
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.columns,
        vec!["Сумма", "Всего", "Скидки", "Макс", "Мин", "Среднее"]
    );
    assert_eq!(
        res.rows,
        vec![vec![
            Value::Number(1400.0),
            Value::Number(3.0),
            Value::Number(3.0),
            Value::Number(250.0),
            Value::Number(100.0),
            Value::Number(150.0),
        ]]
    );
}

#[test]
fn aggregate_skips_non_numeric_and_null_and_handles_empty_input() {
    let mut db = demo_db();
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000001") {
        item.attrs.insert("Доп".into(), Value::Undefined);
    }
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000002") {
        item.attrs.insert("Доп".into(), Value::Number(5.0));
    }
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ
            КОЛИЧЕСТВО(Доп) КАК Кол,
            СУММА(Доп) КАК Сум,
            СРЕДНЕЕ(Доп) КАК Ср,
            МАКСИМУМ(Доп) КАК Макс,
            МИНИМУМ(Доп) КАК Мин
        ИЗ Номенклатура
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![vec![
            Value::Number(2.0),
            Value::Number(5.0),
            Value::Number(5.0),
            Value::Number(5.0),
            Value::Number(5.0),
        ]]
    );

    let empty = execute(
        &db,
        r#"
        ВЫБРАТЬ
            КОЛИЧЕСТВО(*) КАК Кол,
            СУММА(Цена) КАК Сум,
            СРЕДНЕЕ(Цена) КАК Ср,
            МАКСИМУМ(Цена) КАК Макс
        ИЗ Номенклатура
        ГДЕ Цена > 1000
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        empty.rows,
        vec![vec![
            Value::Number(0.0),
            Value::Null,
            Value::Null,
            Value::Null,
        ]]
    );
}

#[test]
fn group_by_multiple_groups_and_order() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Номенклатура, КОЛИЧЕСТВО(*) КАК Строк, СУММА(Т.Количество) КАК Кол
        ИЗ Заказы.Товары КАК Т
        СГРУППИРОВАТЬ ПО Т.Номенклатура
        УПОРЯДОЧИТЬ ПО Строк УБЫВ
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000001")),
                Value::Number(2.0),
                Value::Number(4.0),
            ],
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000002")),
                Value::Number(1.0),
                Value::Number(4.0),
            ],
        ]
    );

    let multi = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Номер, Т.Номенклатура, КОЛИЧЕСТВО(*) КАК Строк
        ИЗ Заказы.Товары КАК Т
        СГРУППИРОВАТЬ ПО Т.Номер, Т.Номенклатура
        УПОРЯДОЧИТЬ ПО Т.Номер, Т.Номенклатура
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        multi.rows,
        vec![
            vec![
                Value::String("00000001".into()),
                Value::Ref(Ref::new("Номенклатура", "000000001")),
                Value::Number(1.0),
            ],
            vec![
                Value::String("00000002".into()),
                Value::Ref(Ref::new("Номенклатура", "000000001")),
                Value::Number(1.0),
            ],
            vec![
                Value::String("00000002".into()),
                Value::Ref(Ref::new("Номенклатура", "000000002")),
                Value::Number(1.0),
            ],
        ]
    );
}

#[test]
fn having_filters_groups_by_aggregate_and_alias() {
    let db = demo_db();
    let by_agg = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Номенклатура, КОЛИЧЕСТВО(*) КАК Строк
        ИЗ Заказы.Товары КАК Т
        СГРУППИРОВАТЬ ПО Т.Номенклатура
        ИМЕЮЩИЕ КОЛИЧЕСТВО(*) > 1
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        by_agg.rows,
        vec![vec![
            Value::Ref(Ref::new("Номенклатура", "000000001")),
            Value::Number(2.0),
        ]]
    );

    let by_alias = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Номенклатура, КОЛИЧЕСТВО(*) КАК Строк
        ИЗ Заказы.Товары КАК Т
        GROUP BY Т.Номенклатура
        HAVING Строк >= 2
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(by_alias.rows, by_agg.rows);
}

#[test]
fn aggregate_over_join_grouped_by_document_number() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, КОЛИЧЕСТВО(*) КАК Строк, СУММА(Т.Сумма) КАК Итого
        ИЗ Заказы КАК Д
        ВНУТРЕННЕЕ СОЕДИНЕНИЕ Заказы.Товары КАК Т ПО Д.Номер = Т.Номер
        СГРУППИРОВАТЬ ПО Д.Номер
        УПОРЯДОЧИТЬ ПО Д.Номер
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![
                Value::String("00000001".into()),
                Value::Number(1.0),
                Value::Number(180.0),
            ],
            vec![
                Value::String("00000002".into()),
                Value::Number(2.0),
                Value::Number(1180.0),
            ],
        ]
    );
}

#[test]
fn query_script_via_new_query_with_grouping_still_works() {
    let db = demo_db();
    let res = run_module_with_db(
        &db,
        r#"
        Запрос = Новый Запрос;
        Запрос.Текст = "ВЫБРАТЬ Т.Номер, КОЛИЧЕСТВО(*) КАК Строк ИЗ Заказы.Товары КАК Т СГРУППИРОВАТЬ ПО Т.Номер УПОРЯДОЧИТЬ ПО Т.Номер";
        Выборка = Запрос.Выполнить().Выбрать();
        Пока Выборка.Следующий() Цикл
            Сообщить(Выборка.Номер + " " + Строка(Выборка.Строк));
        КонецЦикла;
        "#,
    )
    .unwrap();
    assert_eq!(res.output, vec!["00000001 1", "00000002 2"]);
}

#[test]
fn not_in_values_and_english_infix() {
    let db = demo_db();
    let ru = execute(
        &db,
        r#"ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код НЕ В ("000000001") УПОРЯДОЧИТЬ ПО Код"#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(ru.rows, vec![vec![Value::String("000000002".into())]]);

    let en = execute(
        &db,
        r#"ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код NOT IN ("000000001") УПОРЯДОЧИТЬ ПО Код"#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(en.rows, ru.rows);

    let none = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена NOT IN (100, 250)",
        &params(&[]),
    )
    .unwrap();
    assert!(none.rows.is_empty());
}

#[test]
fn not_in_with_parameter() {
    let db = demo_db();
    let p = params(&[("Excluded", Value::String("000000001".into()))]);
    let ru = execute(
        &db,
        r#"ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код НЕ В (&Excluded) УПОРЯДОЧИТЬ ПО Код"#,
        &p,
    )
    .unwrap();
    assert_eq!(ru.rows, vec![vec![Value::String("000000002".into())]]);

    let p2 = params(&[
        ("A", Value::String("000000001".into())),
        ("B", Value::String("000000002".into())),
    ]);
    let none = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код NOT IN (&A, &B)",
        &p2,
    )
    .unwrap();
    assert!(none.rows.is_empty());
}

#[test]
fn not_like_patterns() {
    let db = demo_db();
    let ru = execute(
        &db,
        r#"ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Наименование НЕ ПОДОБНО "Д_мо-товар" УПОРЯДОЧИТЬ ПО Наименование"#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        ru.rows,
        vec![vec![Value::String("ДТест-товар".into())]]
    );

    let en = execute(
        &db,
        r#"ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Наименование NOT LIKE "%Тест%" УПОРЯДОЧИТЬ ПО Наименование"#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        en.rows,
        vec![vec![Value::String("Демо-товар".into())]]
    );
}

#[test]
fn not_between_values_and_dates() {
    let db = demo_db();
    let ru = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена НЕ МЕЖДУ 100 И 200",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(ru.rows, vec![vec![Value::String("000000002".into())]]);

    let en = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена NOT BETWEEN 100 AND 250",
        &params(&[]),
    )
    .unwrap();
    assert!(en.rows.is_empty());

    let date = execute(
        &db,
        "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Дата NOT BETWEEN '20270101' И '20270131'",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(date.rows, vec![vec![Value::String("00000001".into())]]);
}

#[test]
fn balance_table_groups_dimensions_and_sums_resources() {
    let mut db = demo_db();
    if let Some(doc) = db.document_mut("Заказы", "00000002") {
        doc.tabular_rows_mut("Товары")[0].insert("Количество".into(), Value::Number(7.0));
    }
    db.post_document("Заказы", "00000002").unwrap();

    let res = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Остатки УПОРЯДОЧИТЬ ПО Количество УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Номенклатура", "Количество"]);
    assert_eq!(
        res.rows,
        vec![
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000001")),
                Value::Number(9.0),
            ],
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000002")),
                Value::Number(4.0),
            ],
        ]
    );

    let star = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ОстаткиТоваров.Остатки",
        &params(&[]),
    )
    .unwrap();
    assert!(star.column_index("Номенклатура").is_some());
    assert!(star.column_index("Количество").is_some());
    assert!(star.column_index("Регистратор").is_none());
}

#[test]
fn balance_table_period_filter_inclusive_and_parameter() {
    let mut db = demo_db();
    db.post_document("Заказы", "00000002").unwrap();

    // '20270101' includes doc 31.12.2026 23:00:00 and excludes 02.01.2027 10:00:00.
    let jan1 = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Остатки('20270101') УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        jan1.rows,
        vec![vec![
            Value::Ref(Ref::new("Номенклатура", "000000001")),
            Value::Number(2.0),
        ]]
    );

    let period_before = params(&[("Период", Value::Date("30.12.2026 0:00:00".into()))]);
    let none = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Остатки(&Период)",
        &period_before,
    )
    .unwrap();
    assert!(none.rows.is_empty());

    let period_after = params(&[("Период", Value::String("02.01.2027 10:00:00".into()))]);
    let all = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ РегистрНакопления.ОстаткиТоваров.Остатки(&Период) УПОРЯДОЧИТЬ ПО Номенклатура",
        &period_after,
    )
    .unwrap();
    assert_eq!(all.rows.len(), 2);
    assert_eq!(all.rows[0][1], Value::Number(4.0));
    assert_eq!(all.rows[1][1], Value::Number(4.0));

    let bad = execute(
        &db,
        "ВЫБРАТЬ Номенклатура ИЗ ОстаткиТоваров.Остатки(20270101)",
        &params(&[]),
    );
    assert!(matches!(bad, Err(QueryError::Unsupported(_))));
}

#[test]
fn balance_table_alias_where_order_and_full_spelling() {
    let mut db = demo_db();
    db.post_document("Заказы", "00000002").unwrap();
    let p = params(&[(
        "Ном",
        Value::Ref(Ref::new("Номенклатура", "000000001")),
    )]);
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ О.Номенклатура, О.Количество КАК Кол
        ИЗ РегистрНакопления.ОстаткиТоваров.Остатки КАК О
        ГДЕ О.Номенклатура = &Ном
        УПОРЯДОЧИТЬ ПО Кол УБЫВ
        "#,
        &p,
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Номенклатура", "Кол"]);
    assert_eq!(
        res.rows,
        vec![vec![
            Value::Ref(Ref::new("Номенклатура", "000000001")),
            Value::Number(4.0),
        ]]
    );

    let all = execute(
        &db,
        r#"
        ВЫБРАТЬ О.Номенклатура, О.Количество КАК Кол
        ИЗ ОстаткиТоваров.Остатки КАК О
        УПОРЯДОЧИТЬ ПО Кол УБЫВ, О.Номенклатура
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(all.rows.len(), 2);
}

#[test]
fn right_join_matched_and_unmatched_rows() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Н.Код
        ИЗ Номенклатура КАК Н
        ПРАВОЕ ВНЕШНЕЕ СОЕДИНЕНИЕ Заказы КАК Д
            ПО Н.Код = "000000002" И Д.Номер = "00000002"
        УПОРЯДОЧИТЬ ПО Д.Номер
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Номер", "Код"]);
    assert_eq!(
        res.rows,
        vec![
            vec![Value::String("00000001".into()), Value::Null],
            vec![
                Value::String("00000002".into()),
                Value::String("000000002".into()),
            ],
        ]
    );
}

#[test]
fn right_join_english_all_unmatched_rows() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Н.Код
        ИЗ Номенклатура КАК Н
        RIGHT OUTER JOIN Заказы КАК Д ON Н.Код = Д.Номер
        УПОРЯДОЧИТЬ ПО Д.Номер
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![Value::String("00000001".into()), Value::Null],
            vec![Value::String("00000002".into()), Value::Null],
        ]
    );
}

#[test]
fn full_join_emits_unmatched_rows_on_both_sides() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Н.Код
        ИЗ Номенклатура КАК Н
        ПОЛНОЕ ВНЕШНЕЕ СОЕДИНЕНИЕ Заказы КАК Д
            ПО Н.Наименование = "Демо-товар" И Д.Номер = "00000001"
        УПОРЯДОЧИТЬ ПО Н.Код
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Номер", "Код"]);
    assert_eq!(
        res.rows,
        vec![
            // unmatched right row (Заказы.00000002, Н.Код = NULL sorts first)
            vec![Value::String("00000002".into()), Value::Null],
            // matched pair
            vec![
                Value::String("00000001".into()),
                Value::String("000000001".into()),
            ],
            // unmatched left row (Номенклатура.000000002)
            vec![Value::Null, Value::String("000000002".into())],
        ]
    );

    // English spelling with FULL JOIN and no OUTER.
    let all = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Н.Код
        ИЗ Номенклатура КАК Н
        FULL JOIN Заказы КАК Д ON Н.Код = Д.Номер
        УПОРЯДОЧИТЬ ПО Д.Номер, Н.Код
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(all.rows.len(), 4);
}

#[test]
fn comma_separated_sources_form_cross_join() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Н.Код, Д.Номер ИЗ Номенклатура КАК Н, Заказы КАК Д УПОРЯДОЧИТЬ ПО Н.Код, Д.Номер",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![
                Value::String("000000001".into()),
                Value::String("00000001".into())
            ],
            vec![
                Value::String("000000001".into()),
                Value::String("00000002".into())
            ],
            vec![
                Value::String("000000002".into()),
                Value::String("00000001".into())
            ],
            vec![
                Value::String("000000002".into()),
                Value::String("00000002".into())
            ],
        ]
    );

    let filtered = execute(
        &db,
        r#"
        ВЫБРАТЬ Н.Код, Д.Номер
        ИЗ Номенклатура КАК Н, Заказы КАК Д
        ГДЕ Н.Код = "000000002" И Д.Номер = "00000002"
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        filtered.rows,
        vec![vec![
            Value::String("000000002".into()),
            Value::String("00000002".into())
        ]]
    );

    // Comma source after an explicit JOIN: cross-join the joined result.
    let chained = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Н.Код
        ИЗ Заказы КАК Д
        ЛЕВОЕ СОЕДИНЕНИЕ Заказы.Товары КАК Т ПО Д.Номер = Т.Номер
        , Номенклатура КАК Н
        ГДЕ Д.Номер = "00000002" И Н.Код = "000000001"
        УПОРЯДОЧИТЬ ПО Д.Номер
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(chained.rows.len(), 2);
}

#[test]
fn negated_predicates_work_in_having_and_on() {
    let db = demo_db();
    let p = params(&[(
        "Ном",
        Value::Ref(Ref::new("Номенклатура", "000000002")),
    )]);
    let having = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Номенклатура, КОЛИЧЕСТВО(*) КАК Строк
        ИЗ Заказы.Товары КАК Т
        СГРУППИРОВАТЬ ПО Т.Номенклатура
        ИМЕЮЩИЕ Т.Номенклатура НЕ В (&Ном)
        "#,
        &p,
    )
    .unwrap();
    assert_eq!(
        having.rows,
        vec![vec![
            Value::Ref(Ref::new("Номенклатура", "000000001")),
            Value::Number(2.0),
        ]]
    );

    let on = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Т.Цена
        ИЗ Заказы КАК Д
        ЛЕВОЕ СОЕДИНЕНИЕ Заказы.Товары КАК Т
            ПО Д.Номер = Т.Номер И Т.Цена НЕ МЕЖДУ 200 И 300
        УПОРЯДОЧИТЬ ПО Д.Номер, Т.Цена
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        on.rows,
        vec![
            vec![Value::String("00000001".into()), Value::Number(100.0)],
            vec![Value::String("00000002".into()), Value::Number(100.0)],
        ]
    );
}

#[test]
fn subquery_in_from_with_filter_and_expression() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Код, Т.Цена * 2 КАК Удвоенная
        ИЗ (ВЫБРАТЬ Код, Цена ИЗ Номенклатура ГДЕ Цена >= 200) КАК Т
        УПОРЯДОЧИТЬ ПО Т.Код
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Код", "Удвоенная"]);
    assert_eq!(
        res.rows,
        vec![vec![
            Value::String("000000002".into()),
            Value::Number(500.0)
        ]]
    );

    // Nested subquery sources.
    let nested = execute(
        &db,
        r#"
        ВЫБРАТЬ В.Код
        ИЗ (ВЫБРАТЬ Т.Код ИЗ (ВЫБРАТЬ Код, Цена ИЗ Номенклатура) КАК Т ГДЕ Т.Цена = 100) КАК В
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(nested.rows, vec![vec![Value::String("000000001".into())]]);
}

#[test]
fn subquery_as_join_source_with_parameter() {
    let db = demo_db();
    let p = params(&[("Мин", Value::Number(200.0))]);
    let res = execute(
        &db,
        r#"
        ВЫБРАТЬ Д.Номер, Т.Цена
        ИЗ Заказы КАК Д
        ЛЕВОЕ СОЕДИНЕНИЕ (
            ВЫБРАТЬ Номер, Цена ИЗ Заказы.Товары ГДЕ Цена >= &Мин
        ) КАК Т ПО Д.Номер = Т.Номер
        УПОРЯДОЧИТЬ ПО Д.Номер
        "#,
        &p,
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![Value::String("00000001".into()), Value::Null],
            vec![
                Value::String("00000002".into()),
                Value::Number(250.0)
            ],
        ]
    );
}

#[test]
fn subquery_in_where_in_and_not_in() {
    let db = demo_db();
    let sql = r#"
        ВЫБРАТЬ Наименование
        ИЗ Номенклатура
        ГДЕ Код В (
            ВЫБРАТЬ Н.Код
            ИЗ Заказы.Товары КАК Т
            ВНУТРЕННЕЕ СОЕДИНЕНИЕ Номенклатура КАК Н
                ПО Т.Номенклатура = Н.Ссылка
            ГДЕ Т.Цена >= 200
        )
        УПОРЯДОЧИТЬ ПО Наименование
    "#;
    let res = execute(&db, sql, &params(&[])).unwrap();
    assert_eq!(
        res.rows,
        vec![vec![Value::String("ДТест-товар".into())]]
    );

    let negated = execute(
        &db,
        r#"
        ВЫБРАТЬ Наименование
        ИЗ Номенклатура
        ГДЕ Наименование НЕ В (
            ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Цена >= 200
        )
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        negated.rows,
        vec![vec![Value::String("Демо-товар".into())]]
    );

    // Empty subquery result: IN is false, NOT IN is true.
    let empty_in = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код В (ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена > 1000)",
        &params(&[]),
    )
    .unwrap();
    assert!(empty_in.rows.is_empty());
    let empty_not_in = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код НЕ В (ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Цена > 1000) УПОРЯДОЧИТЬ ПО Код",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(empty_not_in.rows.len(), 2);
}

#[test]
fn subquery_errors_propagate() {
    let db = demo_db();
    // IN subquery returning more than one column.
    let multi = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура ГДЕ Код В (ВЫБРАТЬ Код, Цена ИЗ Номенклатура)",
        &params(&[]),
    );
    assert!(matches!(multi, Err(QueryError::Syntax(_))));

    // Unknown field inside a FROM subquery.
    let bad_field = execute(
        &db,
        "ВЫБРАТЬ * ИЗ (ВЫБРАТЬ НетПоля ИЗ Номенклатура) КАК Т",
        &params(&[]),
    );
    assert!(matches!(bad_field, Err(QueryError::UnknownField(_))));

    // Unclosed subquery paren.
    let unclosed = execute(&db, "ВЫБРАТЬ * ИЗ (ВЫБРАТЬ Код ИЗ Номенклатура КАК Т", &params(&[]));
    assert!(matches!(unclosed, Err(QueryError::Syntax(_))));
}

#[test]
fn turnover_virtual_table_period_bounds() {
    let mut db = demo_db();
    db.post_document("Заказы", "00000002").unwrap();

    let nom1 = Value::Ref(Ref::new("Номенклатура", "000000001"));
    let nom2 = Value::Ref(Ref::new("Номенклатура", "000000002"));

    // No arguments: all movements (doc1 + posted doc2).
    let all = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(all.columns, vec!["Номенклатура", "Количество"]);
    assert_eq!(
        all.rows,
        vec![
            vec![nom1.clone(), Value::Number(4.0)],
            vec![nom2.clone(), Value::Number(4.0)],
        ]
    );

    // Explicit period: only January movements (posted doc2).
    let january = execute(
        &db,
        "ВЫБРАТЬ О.Номенклатура, О.Количество ИЗ РегистрНакопления.ОстаткиТоваров.Обороты('20270101', '20270131') КАК О УПОРЯДОЧИТЬ ПО О.Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        january.rows,
        vec![
            vec![nom1.clone(), Value::Number(2.0)],
            vec![nom2.clone(), Value::Number(4.0)],
        ]
    );

    // Omitted start: only doc1 (31.12.2026 23:00).
    let early = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты(, '20270101')",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(early.rows, vec![vec![nom1.clone(), Value::Number(2.0)]]);

    // Omitted end: only doc2 (02.01.2027 10:00).
    let late = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты('20270101', ) УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        late.rows,
        vec![
            vec![nom1.clone(), Value::Number(2.0)],
            vec![nom2.clone(), Value::Number(4.0)],
        ]
    );

    // Bounds are inclusive to the second.
    let exact = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты('20261231230000', '20261231230000')",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(exact.rows, vec![vec![nom1.clone(), Value::Number(2.0)]]);

    // Reversed bounds yield no rows.
    let reversed = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ОстаткиТоваров.Обороты('20270201', '20270101')",
        &params(&[]),
    )
    .unwrap();
    assert!(reversed.rows.is_empty());

    // English virtual table name and parameter expression.
    let p = params(&[("Начало", Value::String("01.01.2027".into()))]);
    let english = execute(
        &db,
        "ВЫБРАТЬ Количество ИЗ ОстаткиТоваров.Turnovers(&Начало, '20270131') УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    );
    assert!(matches!(english, Err(QueryError::Unsupported(_))));
    let param = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты(&Начало, '20270131') УПОРЯДОЧИТЬ ПО Номенклатура",
        &p,
    )
    .unwrap();
    assert_eq!(
        param.rows,
        vec![
            vec![nom1.clone(), Value::Number(2.0)],
            vec![nom2.clone(), Value::Number(4.0)],
        ]
    );

    // Arity checks (the second argument is the condition, the third is too many).
    let too_many_balance = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ОстаткиТоваров.Остатки('20270101', , 1)",
        &params(&[]),
    );
    assert!(matches!(too_many_balance, Err(QueryError::Unsupported(_))));
    let too_many_turnover = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ОстаткиТоваров.Обороты('20270101', '20270131', \"Месяц\", 0, 0)",
        &params(&[]),
    );
    assert!(matches!(too_many_turnover, Err(QueryError::Unsupported(_))));
}

#[test]
fn turnover_virtual_table_periodicity() {
    let mut db = demo_db();
    db.post_document("Заказы", "00000002").unwrap();

    let nom1 = Value::Ref(Ref::new("Номенклатура", "000000001"));
    let nom2 = Value::Ref(Ref::new("Номенклатура", "000000002"));
    let doc1 = Value::Ref(Ref::new("Заказы", "00000001"));
    let doc2 = Value::Ref(Ref::new("Заказы", "00000002"));

    // Monthly buckets: doc1 (31.12.2026) and doc2 (02.01.2027) fall in
    // different months; Период is the first day of the bucket at 00:00:00.
    let monthly = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты('20261201', '20270131', Месяц) УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(monthly.columns, vec!["Период", "Номенклатура", "Количество"]);
    assert_eq!(
        monthly.rows,
        vec![
            vec![
                Value::Date("01.12.2026 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom2.clone(),
                Value::Number(4.0),
            ],
        ]
    );

    // Quarter and year bucket starts.
    let quarterly = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты('20261001', '20270331', Квартал) УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        quarterly.rows,
        vec![
            vec![
                Value::Date("01.10.2026 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom2.clone(),
                Value::Number(4.0),
            ],
        ]
    );
    let yearly = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты('20260101', '20271231', \"Год\") УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        yearly.rows,
        vec![
            vec![
                Value::Date("01.01.2026 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom2.clone(),
                Value::Number(4.0),
            ],
        ]
    );

    // Daily buckets.
    let daily = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты(, , День) УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        daily.rows,
        vec![
            vec![
                Value::Date("31.12.2026 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("02.01.2027 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("02.01.2027 00:00:00".into()),
                nom2.clone(),
                Value::Number(4.0),
            ],
        ]
    );

    // Weekly buckets start on Monday: 31.12.2026 (Thu) and 02.01.2027 (Sat)
    // share the week starting 28.12.2026, so their amounts are summed.
    let weekly = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты(, , Неделя) УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        weekly.rows,
        vec![
            vec![
                Value::Date("28.12.2026 00:00:00".into()),
                nom1.clone(),
                Value::Number(4.0),
            ],
            vec![
                Value::Date("28.12.2026 00:00:00".into()),
                nom2.clone(),
                Value::Number(4.0),
            ],
        ]
    );

    // English periodicity name and periodicity from a query parameter.
    let p = params(&[("Период", Value::String("Месяц".into()))]);
    let by_param = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты('20261201', '20270131', &Период) УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &p,
    )
    .unwrap();
    assert_eq!(by_param.rows, monthly.rows);
    let english = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, Количество ИЗ ОстаткиТоваров.Turnovers('20261201', '20270131', Month) УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(english.rows, monthly.rows);

    // Periodicity "Регистратор": rows are grouped per registrar and dimension,
    // exposed via the `Регистратор` column instead of `Период`.
    let by_registrar = execute(
        &db,
        "ВЫБРАТЬ Регистратор, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты(, , Регистратор) УПОРЯДОЧИТЬ ПО Номенклатура, Регистратор",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        by_registrar.columns,
        vec!["Регистратор", "Номенклатура", "Количество"]
    );
    assert_eq!(
        by_registrar.rows,
        vec![
            vec![doc1.clone(), nom1.clone(), Value::Number(2.0)],
            vec![doc2.clone(), nom1.clone(), Value::Number(2.0)],
            vec![doc2.clone(), nom2.clone(), Value::Number(4.0)],
        ]
    );

    // `Авто` is modeled as `Регистратор`.
    let auto = execute(
        &db,
        "ВЫБРАТЬ Регистратор, Номенклатура, Количество ИЗ ОстаткиТоваров.Обороты(, , Авто) УПОРЯДОЧИТЬ ПО Номенклатура, Регистратор",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(auto.columns, by_registrar.columns);
    assert_eq!(auto.rows, by_registrar.rows);

    // Unknown periodicity / non-string expression are modeled errors.
    let unknown = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ОстаткиТоваров.Обороты(, , Век)",
        &params(&[]),
    );
    assert!(matches!(unknown, Err(QueryError::Unsupported(_))));
    let numeric = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ОстаткиТоваров.Обороты(, , 123)",
        &params(&[]),
    );
    assert!(matches!(numeric, Err(QueryError::Unsupported(_))));
}

#[test]
fn order_by_complex_expressions_and_select_aliases() {
    let db = demo_db();

    // Order by an expression over an output alias.
    let by_alias_expr = execute(
        &db,
        "ВЫБРАТЬ Код, Цена * 2 КАК Удвоенная ИЗ Номенклатура УПОРЯДОЧИТЬ ПО Удвоенная * -1",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        by_alias_expr.rows,
        vec![
            vec![Value::String("000000002".into()), Value::Number(500.0)],
            vec![Value::String("000000001".into()), Value::Number(200.0)],
        ]
    );

    // Plain source-field arithmetic in ORDER BY with DESC.
    let by_field_expr = execute(
        &db,
        "ВЫБРАТЬ Код, Цена ИЗ Номенклатура УПОРЯДОЧИТЬ ПО Цена + 1000 * (1 - 1) УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        by_field_expr.rows,
        vec![
            vec![Value::String("000000002".into()), Value::Number(250.0)],
            vec![Value::String("000000001".into()), Value::Number(100.0)],
        ]
    );

    // Multiple ORDER BY keys mixing complex expressions and aliases.
    let tabular = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Номер, Т.Цена * Т.Количество КАК Сумма
        ИЗ Заказы.Товары КАК Т
        УПОРЯДОЧИТЬ ПО Сумма + 0, Т.Цена УБЫВ
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        tabular.rows,
        vec![
            vec![Value::String("00000001".into()), Value::Number(200.0)],
            vec![Value::String("00000002".into()), Value::Number(200.0)],
            vec![Value::String("00000002".into()), Value::Number(1000.0)],
        ]
    );

    // An unknown name inside a complex ORDER BY expression is still rejected.
    let bad = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура УПОРЯДОЧИТЬ ПО НетПоля + 1",
        &params(&[]),
    );
    assert!(matches!(bad, Err(QueryError::UnknownField(_))));
}

#[test]
fn order_by_grouped_aggregate_aliases_in_expressions() {
    let db = demo_db();
    let sql = r#"
        ВЫБРАТЬ
            Т.Номенклатура,
            СУММА(Т.Цена * Т.Количество) КАК Стоимость
        ИЗ Заказы.Товары КАК Т
        СГРУППИРОВАТЬ ПО Т.Номенклатура
        УПОРЯДОЧИТЬ ПО Стоимость + 0
    "#;
    let asc = execute(&db, sql, &params(&[])).unwrap();
    assert_eq!(
        asc.rows,
        vec![
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000001")),
                Value::Number(400.0)
            ],
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000002")),
                Value::Number(1000.0)
            ],
        ]
    );

    let desc = execute(
        &db,
        r#"
        ВЫБРАТЬ
            Т.Номенклатура,
            СУММА(Т.Цена * Т.Количество) КАК Стоимость
        ИЗ Заказы.Товары КАК Т
        СГРУППИРОВАТЬ ПО Т.Номенклатура
        УПОРЯДОЧИТЬ ПО -Стоимость
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        desc.rows,
        vec![
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000002")),
                Value::Number(1000.0)
            ],
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000001")),
                Value::Number(400.0)
            ],
        ]
    );

    // Aggregate expression directly inside ORDER BY.
    let by_agg = execute(
        &db,
        r#"
        ВЫБРАТЬ Т.Номенклатура, СУММА(Т.Количество) КАК Кол
        ИЗ Заказы.Товары КАК Т
        СГРУППИРОВАТЬ ПО Т.Номенклатура
        УПОРЯДОЧИТЬ ПО МАКСИМУМ(Т.Цена) УБЫВ, Т.Номенклатура
        "#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        by_agg.rows,
        vec![
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000002")),
                Value::Number(4.0)
            ],
            vec![
                Value::Ref(Ref::new("Номенклатура", "000000001")),
                Value::Number(4.0)
            ],
        ]
    );
}

pub(super) fn db_with_currency_register(periodic: bool) -> Db {
    let mut config = demo_configuration();
    let mut reg = demo_information_register();
    reg.periodic = periodic;
    config.objects.push(reg);
    Db::new(config)
}

pub(super) fn add_rate(
    db: &mut Db,
    period: Option<&str>,
    currency: &str,
    rate: f64,
    multiplicity: f64,
) {
    let mut dims = RowMap::new();
    dims.insert("Валюта".into(), Value::String(currency.into()));
    let mut resources = RowMap::new();
    resources.insert("Курс".into(), Value::Number(rate));
    resources.insert("Кратность".into(), Value::Number(multiplicity));
    db.write_information_record(
        "КурсыВалют",
        InformationRecord {
            recorder: None,
            period: period.map(|s| s.to_string()),
            dims,
            resources,
        },
    )
    .unwrap();
}

#[test]
fn information_register_direct_read_and_replacement() {
    let mut db = db_with_currency_register(true);
    add_rate(&mut db, Some("01.01.2027 00:00:00"), "USD", 70.0, 1.0);
    add_rate(&mut db, Some("10.01.2027 00:00:00"), "USD", 72.0, 1.0);
    add_rate(&mut db, Some("05.01.2027 00:00:00"), "EUR", 80.0, 10.0);
    // Same period + dimensions replaces the existing record.
    add_rate(&mut db, Some("10.01.2027 00:00:00"), "USD", 73.0, 1.0);
    assert_eq!(db.information_records("КурсыВалют").len(), 3);

    let all = execute(
        &db,
        "ВЫБРАТЬ Период, Валюта, Курс, Кратность ИЗ КурсыВалют УПОРЯДОЧИТЬ ПО Валюта, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        all.columns,
        vec![
            "Период".to_string(),
            "Валюта".to_string(),
            "Курс".to_string(),
            "Кратность".to_string()
        ]
    );
    assert_eq!(
        all.rows,
        vec![
            vec![
                Value::Date("05.01.2027 00:00:00".into()),
                Value::String("EUR".into()),
                Value::Number(80.0),
                Value::Number(10.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                Value::String("USD".into()),
                Value::Number(70.0),
                Value::Number(1.0),
            ],
            vec![
                Value::Date("10.01.2027 00:00:00".into()),
                Value::String("USD".into()),
                Value::Number(73.0),
                Value::Number(1.0),
            ],
        ]
    );

    // Prefixed direct reads (`ИнформационныйРегистр.` / `InformationRegister.`).
    let prefixed = execute(
        &db,
        "ВЫБРАТЬ Р.Курс КАК К2 ИЗ ИнформационныйРегистр.КурсыВалют КАК Р ГДЕ Р.Валюта = \"USD\" УПОРЯДОЧИТЬ ПО Р.Период УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        prefixed.rows,
        vec![
            vec![Value::Number(73.0)],
            vec![Value::Number(70.0)],
        ]
    );
    let english = execute(
        &db,
        "ВЫБРАТЬ К.Кратность ИЗ InformationRegister.КурсыВалют КАК К ГДЕ К.Валюта = \"EUR\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(english.rows, vec![vec![Value::Number(10.0)]]);

    // Bare register name also works as a namespace.
    let bare_ns = execute(
        &db,
        "ВЫБРАТЬ КурсыВалют.Курс ИЗ КурсыВалют ГДЕ Валюта = \"EUR\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(bare_ns.rows, vec![vec![Value::Number(80.0)]]);

    // Unknown prefixed names and non-register slices remain unknown tables.
    let unknown_reg = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ИнформационныйРегистр.НетРегистра",
        &params(&[]),
    );
    assert!(matches!(unknown_reg, Err(QueryError::UnknownTable(_))));
    let unknown_slice = execute(
        &db,
        "ВЫБРАТЬ * ИЗ Номенклатура.СрезПоследних",
        &params(&[]),
    );
    assert!(matches!(unknown_slice, Err(QueryError::UnknownTable(_))));

    // Core write errors: missing object / not an information register.
    let missing = db.write_information_record(
        "НетРегистра",
        InformationRecord {
            recorder: None,
            period: None,
            dims: RowMap::new(),
            resources: RowMap::new(),
        },
    );
    assert!(matches!(missing, Err(DbError::ObjectNotFound(_))));
    let not_register = db.write_information_record(
        "Номенклатура",
        InformationRecord {
            recorder: None,
            period: None,
            dims: RowMap::new(),
            resources: RowMap::new(),
        },
    );
    assert!(matches!(not_register, Err(DbError::NotARegister(_))));
}

#[test]
fn information_register_slices_last_first() {
    let mut db = db_with_currency_register(true);
    add_rate(&mut db, Some("01.01.2027 00:00:00"), "USD", 70.0, 1.0);
    add_rate(&mut db, Some("10.01.2027 00:00:00"), "USD", 72.0, 1.0);
    add_rate(&mut db, Some("20.01.2027 00:00:00"), "USD", 75.0, 1.0);
    add_rate(&mut db, Some("05.01.2027 00:00:00"), "EUR", 80.0, 10.0);
    add_rate(&mut db, Some("15.01.2027 00:00:00"), "EUR", 82.0, 10.0);

    // СрезПоследних with an inclusive date bound: latest record <= bound per dimension.
    let last_bound = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс, Период ИЗ КурсыВалют.СрезПоследних('20270112') УПОРЯДОЧИТЬ ПО Валюта",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        last_bound.rows,
        vec![
            vec![
                Value::String("EUR".into()),
                Value::Number(80.0),
                Value::Date("05.01.2027 00:00:00".into()),
            ],
            vec![
                Value::String("USD".into()),
                Value::Number(72.0),
                Value::Date("10.01.2027 00:00:00".into()),
            ],
        ]
    );

    // The bound itself is included (record exactly at the bound).
    let last_exact = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс ИЗ КурсыВалют.СрезПоследних('20270110000000') УПОРЯДОЧИТЬ ПО Валюта",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        last_exact.rows,
        vec![
            vec![Value::String("EUR".into()), Value::Number(80.0)],
            vec![Value::String("USD".into()), Value::Number(72.0)],
        ]
    );

    // Bound before any record -> empty result.
    let last_empty = execute(
        &db,
        "ВЫБРАТЬ * ИЗ КурсыВалют.СрезПоследних('20261231')",
        &params(&[]),
    )
    .unwrap();
    assert!(last_empty.rows.is_empty());

    // No argument: latest record overall per dimension.
    let last_all = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс ИЗ КурсыВалют.СрезПоследних() УПОРЯДОЧИТЬ ПО Валюта",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        last_all.rows,
        vec![
            vec![Value::String("EUR".into()), Value::Number(82.0)],
            vec![Value::String("USD".into()), Value::Number(75.0)],
        ]
    );

    // Bound from a query parameter.
    let last_param = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс ИЗ КурсыВалют.СрезПоследних(&Дата) УПОРЯДОЧИТЬ ПО Валюта",
        &params(&[("Дата", Value::Date("12.01.2027".into()))]),
    )
    .unwrap();
    assert_eq!(
        last_param.rows,
        vec![
            vec![Value::String("EUR".into()), Value::Number(80.0)],
            vec![Value::String("USD".into()), Value::Number(72.0)],
        ]
    );

    // СрезПервых: earliest record >= bound per dimension.
    let first_bound = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс, Период ИЗ КурсыВалют.СрезПервых('20270111') УПОРЯДОЧИТЬ ПО Валюта",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        first_bound.rows,
        vec![
            vec![
                Value::String("EUR".into()),
                Value::Number(82.0),
                Value::Date("15.01.2027 00:00:00".into()),
            ],
            vec![
                Value::String("USD".into()),
                Value::Number(75.0),
                Value::Date("20.01.2027 00:00:00".into()),
            ],
        ]
    );

    // Inclusive lower bound.
    let first_exact = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс ИЗ КурсыВалют.СрезПервых('20270110') УПОРЯДОЧИТЬ ПО Валюта",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        first_exact.rows,
        vec![
            vec![Value::String("EUR".into()), Value::Number(82.0)],
            vec![Value::String("USD".into()), Value::Number(72.0)],
        ]
    );

    // No argument: earliest record overall per dimension.
    let first_all = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс ИЗ КурсыВалют.СрезПервых() УПОРЯДОЧИТЬ ПО Валюта",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        first_all.rows,
        vec![
            vec![Value::String("EUR".into()), Value::Number(80.0)],
            vec![Value::String("USD".into()), Value::Number(70.0)],
        ]
    );

    // Prefixed and English slice names.
    let prefixed = execute(
        &db,
        "ВЫБРАТЬ К.Курс ИЗ ИнформационныйРегистр.КурсыВалют.СрезПоследних('20270112') КАК К ГДЕ К.Валюта = \"USD\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(prefixed.rows, vec![vec![Value::Number(72.0)]]);
    let english = execute(
        &db,
        "ВЫБРАТЬ Курс ИЗ КурсыВалют.SliceLast('20270112') ГДЕ Валюта = \"EUR\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(english.rows, vec![vec![Value::Number(80.0)]]);

    // Too many arguments, numeric periods and invalid dates are modeled errors.
    let too_many = execute(
        &db,
        "ВЫБРАТЬ * ИЗ КурсыВалют.СрезПоследних('20270113', '20270112', '20270111')",
        &params(&[]),
    );
    assert!(matches!(too_many, Err(QueryError::Unsupported(_))));
    let numeric_period = execute(
        &db,
        "ВЫБРАТЬ * ИЗ КурсыВалют.СрезПоследних(20270112)",
        &params(&[]),
    );
    assert!(matches!(numeric_period, Err(QueryError::Unsupported(_))));
    let invalid_period = execute(
        &db,
        "ВЫБРАТЬ * ИЗ КурсыВалют.СрезПоследних(\"не дата\")",
        &params(&[]),
    );
    assert!(matches!(invalid_period, Err(QueryError::Unsupported(_))));
}

#[test]
fn non_periodic_information_register() {
    let mut db = db_with_currency_register(false);
    add_rate(&mut db, Some("01.01.2027 00:00:00"), "USD", 70.0, 1.0);
    // Non-periodic records ignore the supplied period and are keyed by dimensions.
    add_rate(&mut db, Some("10.01.2027 00:00:00"), "USD", 71.0, 1.0);
    add_rate(&mut db, None, "EUR", 80.0, 10.0);
    assert_eq!(db.information_records("КурсыВалют").len(), 2);
    assert!(db
        .information_records("КурсыВалют")
        .iter()
        .all(|r| r.period.is_none()));

    // No standard Период column for non-periodic registers.
    let all = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс, Кратность ИЗ КурсыВалют",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        all.columns,
        vec![
            "Валюта".to_string(),
            "Курс".to_string(),
            "Кратность".to_string()
        ]
    );
    assert_eq!(
        all.rows,
        vec![
            vec![
                Value::String("USD".into()),
                Value::Number(71.0),
                Value::Number(1.0),
            ],
            vec![
                Value::String("EUR".into()),
                Value::Number(80.0),
                Value::Number(10.0),
            ],
        ]
    );
    let period_field = execute(
        &db,
        "ВЫБРАТЬ Период ИЗ КурсыВалют",
        &params(&[]),
    );
    assert!(matches!(period_field, Err(QueryError::UnknownField(_))));

    // Slice without an argument returns records in insertion order.
    let slice = execute(
        &db,
        "ВЫБРАТЬ Валюта, Курс ИЗ КурсыВалют.СрезПоследних",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        slice.rows,
        vec![
            vec![Value::String("USD".into()), Value::Number(71.0)],
            vec![Value::String("EUR".into()), Value::Number(80.0)],
        ]
    );

    // A period argument is not supported for a non-periodic register.
    let with_period = execute(
        &db,
        "ВЫБРАТЬ * ИЗ КурсыВалют.СрезПоследних('20270112')",
        &params(&[]),
    );
    assert!(matches!(with_period, Err(QueryError::Unsupported(_))));

    // Direct source arguments are rejected.
    let direct_args = execute(
        &db,
        "ВЫБРАТЬ * ИЗ КурсыВалют('20270112')",
        &params(&[]),
    );
    assert!(matches!(direct_args, Err(QueryError::Unsupported(_))));
}

pub(super) fn raw_tbl(
    name: &str,
    schema: &str,
    owner: &str,
    fields: &[&str],
    rows: Vec<Vec<RawValue>>,
) -> RawTable {
    RawTable {
        name: name.into(),
        schema_name: schema.into(),
        kind: if owner.is_empty() { "N" } else { "I" }.into(),
        owner: owner.into(),
        fields: fields.iter().map(|f| f.to_string()).collect(),
        field_types: vec![vec!["S".into()]; fields.len()],
        rows,
        prefixes: Vec::new(),
    }
}

pub(super) fn raw_ref(table: &str, id: [u8; 16]) -> RawValue {
    RawValue::Ref(Box::new(RawRef {
        table: table.into(),
        id: id.to_vec(),
    }))
}

pub(super) fn raw_db() -> Db {
    let mut db = Db::new(demo_configuration());
    let mut store = RawTableStore::new();
    let nested: Box<[RawValue]> = vec![RawValue::Number(7.0), RawValue::Guid([0xaa; 16])]
        .into_boxed_slice();
    let null_list: Box<[RawValue]> = vec![RawValue::Null, RawValue::Null].into_boxed_slice();
    store.insert(raw_tbl(
        "Reference53",
        "Reference53",
        "",
        &[
            "ID",
            "Code",
            "Description",
            "Amount",
            "Date",
            "Flag",
            "Blob",
            "GuidCol",
            "EmptyCol",
            "Composite",
            "ZeroRef",
        ],
        vec![
            vec![
                raw_ref("Reference53", [0x11; 16]),
                RawValue::String("001".into()),
                RawValue::String("Товар".into()),
                RawValue::Number(10.5),
                RawValue::Date("01.02.2026 10:00:00".into()),
                RawValue::Bool(true),
                RawValue::Bytes(vec![0xde, 0xad].into()),
                RawValue::Guid([0x0a; 16]),
                RawValue::Null,
                RawValue::List(nested),
                RawValue::Ref(Box::new(RawRef {
                    table: "Reference53".into(),
                    id: Vec::new(),
                })),
            ],
            vec![
                raw_ref("Reference53", [0x22; 16]),
                RawValue::String("002".into()),
                RawValue::String("Услуга".into()),
                RawValue::Number(20.0),
                RawValue::Date("02.03.2026 00:00:00".into()),
                RawValue::Bool(false),
                RawValue::Bytes(Vec::new().into()),
                RawValue::Guid([0x0b; 16]),
                RawValue::String("есть".into()),
                RawValue::List(null_list),
                raw_ref("Reference53", [0x33; 16]),
            ],
        ],
    ));
    store.insert(raw_tbl(
        "Document56",
        "Document56",
        "",
        &["ID", "Number", "Amount"],
        vec![
            vec![
                raw_ref("Document56", [0x44; 16]),
                RawValue::String("001".into()),
                RawValue::Number(100.0),
            ],
            vec![
                raw_ref("Document56", [0x55; 16]),
                RawValue::String("002".into()),
                RawValue::Number(50.0),
            ],
        ],
    ));
    store.insert(raw_tbl(
        "InfoRg123",
        "InfoRg123",
        "",
        &["Owner", "Qty", "Note"],
        vec![
            vec![
                raw_ref("Document56", [0x44; 16]),
                RawValue::Number(3.0),
                RawValue::String("a".into()),
            ],
            vec![
                raw_ref("Document56", [0x44; 16]),
                RawValue::Number(4.0),
                RawValue::String("b".into()),
            ],
            vec![
                raw_ref("Document56", [0x55; 16]),
                RawValue::Number(1.5),
                RawValue::String("c".into()),
            ],
        ],
    ));
    let mut vt = raw_tbl(
        "Document56_VT57",
        "VT57",
        "Document56",
        &["LineNo", "Fld59"],
        vec![
            vec![RawValue::Number(1.0), RawValue::String("строка".into())],
            vec![RawValue::Number(2.0), RawValue::String("вторая".into())],
        ],
    );
    vt.prefixes = vec![
        vec![raw_ref("Document56", [0x44; 16]), RawValue::Number(9.0)],
        vec![raw_ref("Document56", [0x55; 16]), RawValue::Number(10.0)],
    ];
    store.insert(vt);
    store.insert(raw_tbl("EmptyTbl", "EmptyTbl", "", &["Code", "Val"], Vec::new()));
    db.set_raw_tables(store);
    db
}

#[test]
fn raw_table_select_where_order_limit_types_and_nulls() {
    let db = raw_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Code, Description, Amount, Date, Flag, Blob, GuidCol, EmptyCol, Composite, ZeroRef \
         ИЗ Reference53 ГДЕ Amount >= 20",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.columns,
        vec![
            "Code",
            "Description",
            "Amount",
            "Date",
            "Flag",
            "Blob",
            "GuidCol",
            "EmptyCol",
            "Composite",
            "ZeroRef"
        ]
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>()
    );
    assert_eq!(
        res.rows,
        vec![vec![
            Value::String("002".into()),
            Value::String("Услуга".into()),
            Value::Number(20.0),
            Value::Date("02.03.2026 00:00:00".into()),
            Value::Bool(false),
            Value::String(String::new()),
            Value::String("0b".repeat(16)),
            Value::String("есть".into()),
            Value::Null,
            Value::Ref(Ref::new("Reference53", &"33".repeat(16))),
        ]]
    );

    // References, bytes, GUIDs and composite (generic-reference) lists.
    let first = execute(
        &db,
        "ВЫБРАТЬ ID, Blob, GuidCol, Composite, ZeroRef ИЗ Reference53 ГДЕ Code = \"001\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        first.rows,
        vec![vec![
            Value::Ref(Ref::new("Reference53", &"11".repeat(16))),
            Value::String("dead".into()),
            Value::String("0a".repeat(16)),
            Value::Ref(Ref::new("", &"aa".repeat(16))),
            Value::Undefined,
        ]]
    );

    // NULL and empty-reference cells are matched by IS NULL.
    let nulls = execute(
        &db,
        "ВЫБРАТЬ Code ИЗ Reference53 ГДЕ EmptyCol ЕСТЬ NULL",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(nulls.rows, vec![vec![Value::String("001".into())]]);
    let zero_ref = execute(
        &db,
        "ВЫБРАТЬ Code ИЗ Reference53 ГДЕ ZeroRef ЕСТЬ NULL",
        &params(&[]),
    )
    .unwrap();
    assert!(zero_ref.rows.is_empty());

    // ORDER BY + TOP, aliases and explicit raw prefixes.
    let top = execute(
        &db,
        "ВЫБРАТЬ ПЕРВЫЕ 1 Code ИЗ Reference53 УПОРЯДОЧИТЬ ПО Amount УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(top.rows, vec![vec![Value::String("002".into())]]);

    let aliased = execute(
        &db,
        "ВЫБРАТЬ Т.Code ИЗ raw.Reference53 КАК Т ГДЕ Т.Amount > 15",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(aliased.rows, vec![vec![Value::String("002".into())]]);

    let cyr = execute(
        &db,
        "ВЫБРАТЬ R.Code ИЗ сырые.Reference53 R УПОРЯДОЧИТЬ ПО R.Code",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        cyr.rows,
        vec![
            vec![Value::String("001".into())],
            vec![Value::String("002".into())],
        ]
    );

    let qualified = execute(
        &db,
        "ВЫБРАТЬ Reference53.Code ИЗ Reference53 ГДЕ Reference53.Flag",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(qualified.rows, vec![vec![Value::String("001".into())]]);
}

#[test]
fn raw_table_aggregates_grouping_joins_subqueries_union() {
    let db = raw_db();

    let agg = execute(
        &db,
        "ВЫБРАТЬ КОЛИЧЕСТВО(*) КАК Всего, СУММА(Amount) КАК Сумма, МАКСИМУМ(Amount) КАК Макс, \
         МИНИМУМ(Amount) КАК Мин, СРЕДНЕЕ(Amount) КАК Сред ИЗ Reference53",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        agg.rows,
        vec![vec![
            Value::Number(2.0),
            Value::Number(30.5),
            Value::Number(20.0),
            Value::Number(10.5),
            Value::Number(15.25),
        ]]
    );

    let grouped = execute(
        &db,
        "ВЫБРАТЬ Flag, КОЛИЧЕСТВО(*) КАК Кол ИЗ Reference53 СГРУППИРОВАТЬ ПО Flag",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(grouped.rows.len(), 2);
    assert!(grouped
        .rows
        .contains(&vec![Value::Bool(true), Value::Number(1.0)]));
    assert!(grouped
        .rows
        .contains(&vec![Value::Bool(false), Value::Number(1.0)]));

    let joined = execute(
        &db,
        "ВЫБРАТЬ Д.Number КАК Номер, СУММА(И.Qty) КАК Количество \
         ИЗ Document56 КАК Д ЛЕВОЕ СОЕДИНЕНИЕ InfoRg123 КАК И ПО Д.ID = И.Owner \
         СГРУППИРОВАТЬ ПО Д.Number УПОРЯДОЧИТЬ ПО Д.Number",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        joined.rows,
        vec![
            vec![Value::String("001".into()), Value::Number(7.0)],
            vec![Value::String("002".into()), Value::Number(1.5)],
        ]
    );

    let in_sub = execute(
        &db,
        "ВЫБРАТЬ Number ИЗ Document56 ГДЕ ID В (ВЫБРАТЬ Owner ИЗ InfoRg123 ГДЕ Note = \"c\")",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(in_sub.rows, vec![vec![Value::String("002".into())]]);

    let from_sub = execute(
        &db,
        "ВЫБРАТЬ С.Number ИЗ (ВЫБРАТЬ Number ИЗ Document56 ГДЕ Amount > 60) КАК С",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(from_sub.rows, vec![vec![Value::String("001".into())]]);

    let union = execute(
        &db,
        "ВЫБРАТЬ Code КАК Имя ИЗ Reference53 ОБЪЕДИНИТЬ ВСЕ \
         ВЫБРАТЬ Number КАК Имя ИЗ Document56",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(union.rows.len(), 4);
}

#[test]
fn raw_table_empty_missing_and_subtable_prefixes() {
    let db = raw_db();

    let empty = execute(&db, "ВЫБРАТЬ Code, Val ИЗ EmptyTbl", &params(&[])).unwrap();
    assert_eq!(empty.columns, vec!["Code".to_string(), "Val".to_string()]);
    assert!(empty.rows.is_empty());
    let empty_agg = execute(
        &db,
        "ВЫБРАТЬ КОЛИЧЕСТВО(*) КАК Кол ИЗ EmptyTbl",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(empty_agg.rows, vec![vec![Value::Number(0.0)]]);

    let missing = execute(&db, "ВЫБРАТЬ * ИЗ Reference999", &params(&[]));
    assert!(matches!(missing, Err(QueryError::UnknownTable(ref t)) if t == "Reference999"));
    let missing_raw = execute(&db, "ВЫБРАТЬ * ИЗ raw.Reference999", &params(&[]));
    assert!(matches!(missing_raw, Err(QueryError::UnknownTable(ref t)) if t == "raw.Reference999"));
    let unknown_field = execute(&db, "ВЫБРАТЬ НетПоля ИЗ Reference53", &params(&[]));
    assert!(matches!(unknown_field, Err(QueryError::UnknownField(_))));

    // Sub-table prefixes are exposed as _Prefix1.. and the table is
    // addressable by full name, Owner.VT, short schema name and alias.
    let vt = execute(
        &db,
        "ВЫБРАТЬ LineNo, Fld59, _Prefix1, _Prefix2 ИЗ Document56_VT57 УПОРЯДОЧИТЬ ПО LineNo",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        vt.rows,
        vec![
            vec![
                Value::Number(1.0),
                Value::String("строка".into()),
                Value::Ref(Ref::new("Document56", &"44".repeat(16))),
                Value::Number(9.0),
            ],
            vec![
                Value::Number(2.0),
                Value::String("вторая".into()),
                Value::Ref(Ref::new("Document56", &"55".repeat(16))),
                Value::Number(10.0),
            ],
        ]
    );
    let vt_path = execute(
        &db,
        "ВЫБРАТЬ Т.Fld59 ИЗ Document56.VT57 КАК Т ГДЕ Т._Prefix2 = 10",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(vt_path.rows, vec![vec![Value::String("вторая".into())]]);
    let vt_short = execute(
        &db,
        "ВЫБРАТЬ Document56.VT57.Fld59 ИЗ VT57 ГДЕ LineNo = 1",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(vt_short.rows, vec![vec![Value::String("строка".into())]]);
}

// ---- W16-D: metadata object -> raw table mapping and new virtual tables --

pub(super) fn meta_object(name: &str, kind: ObjectKind, attrs: &[&str]) -> MetadataObject {
    MetadataObject {
        name: name.into(),
        synonym: name.into(),
        kind,
        attributes: attrs
            .iter()
            .map(|a| Attribute {
                name: (*a).into(),
                synonym: (*a).into(),
                ty: TypeDef::String { length: 20 },
                required: false,
                role: AttributeRole::Attribute,
            })
            .collect(),
        tabular_sections: Vec::new(),
        forms: Vec::new(),
        module: String::new(),
        posting: false,
        number_length: 0,
        number_auto: false,
        periodic: false,
    }
}

pub(super) fn object_mapping(object: &str, kind: ObjectKind, table: &str) -> ObjectTableMapping {
    ObjectTableMapping {
        object: object.into(),
        kind,
        table: table.into(),
        id_field: None,
        code_field: None,
        description_field: None,
        marked_field: None,
        number_field: None,
        date_field: None,
        posted_field: None,
        period_field: None,
        recorder_field: None,
        active_field: None,
        action_period: false,
        fields: BTreeMap::new(),
        tabular: Vec::new(),
        change_table: None,
    }
}

pub(super) fn raw_tbl_typed(
    name: &str,
    schema: &str,
    owner: &str,
    fields: &[(&str, &str)],
    rows: Vec<Vec<RawValue>>,
) -> RawTable {
    RawTable {
        name: name.into(),
        schema_name: schema.into(),
        kind: if owner.is_empty() { "N" } else { "I" }.into(),
        owner: owner.into(),
        fields: fields.iter().map(|(n, _)| (*n).to_string()).collect(),
        field_types: fields
            .iter()
            .map(|(_, t)| t.split(',').map(|s| s.to_string()).collect())
            .collect(),
        rows,
        prefixes: Vec::new(),
    }
}

#[test]
fn one_c_kind_prefixes_for_modeled_objects() {
    let db = demo_db();
    let catalog = execute(
        &db,
        "ВЫБРАТЬ Т.Код, Т.Наименование ИЗ Справочник.Номенклатура КАК Т \
         ГДЕ Т.Цена >= 200 УПОРЯДОЧИТЬ ПО Т.Код",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        catalog.rows,
        vec![vec![
            Value::String("000000002".into()),
            Value::String("ДТест-товар".into())
        ]]
    );
    let english = execute(
        &db,
        "ВЫБРАТЬ Catalog.Номенклатура.Наименование ИЗ Catalog.Номенклатура \
         ГДЕ Код = \"000000001\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(english.rows, vec![vec![Value::String("Демо-товар".into())]]);
    let doc = execute(
        &db,
        "ВЫБРАТЬ Документ.Заказы.Номер, Документ.Заказы.Дата ИЗ Документ.Заказы \
         УПОРЯДОЧИТЬ ПО Номер",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(doc.rows.len(), 2);
    assert_eq!(doc.rows[0][0], Value::String("00000001".into()));
    let reg = execute(
        &db,
        "ВЫБРАТЬ Т.Номенклатура, Т.Количество ИЗ РегистрНакопления.ОстаткиТоваров.Остатки \
         КАК Т УПОРЯДОЧИТЬ ПО Т.Количество, Т.Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(reg.rows.len(), 1);
    assert_eq!(reg.rows[0][1], Value::Number(2.0));
    let tab = execute(
        &db,
        "ВЫБРАТЬ Т.Номенклатура, Т.Количество ИЗ Документ.Заказы.Товары КАК Т \
         ГДЕ Т.Номер = \"00000002\" УПОРЯДОЧИТЬ ПО Т.Количество",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(tab.rows.len(), 2);
}

#[test]
fn mapped_objects_fields_prefixes_and_tabular_sections() {
    let mut cfg = demo_configuration();
    cfg.objects.push(meta_object(
        "ПланСчетов1",
        ObjectKind::ChartOfAccounts,
        &["Валютный", "Количественный"],
    ));
    let mut acc = object_mapping("ПланСчетов1", ObjectKind::ChartOfAccounts, "Acc43");
    acc.id_field = Some("ID".into());
    acc.code_field = Some("Code".into());
    acc.description_field = Some("Description".into());
    acc.marked_field = Some("Marked".into());
    acc.fields.insert("Валютный".into(), "Fld100".into());
    acc.fields.insert("Количественный".into(), "Fld101".into());
    acc.change_table = Some("AccChngR43".into());
    cfg.object_tables.push(acc);

    cfg.objects.push(meta_object(
        "Характеристики",
        ObjectKind::ChartOfCharacteristicTypes,
        &["Формулировка"],
    ));
    let mut chrc = object_mapping("Характеристики", ObjectKind::ChartOfCharacteristicTypes, "Chrc1");
    chrc.id_field = Some("ID".into());
    chrc.code_field = Some("Code".into());
    chrc.description_field = Some("Description".into());
    chrc.fields.insert("Формулировка".into(), "Fld200".into());
    chrc.tabular.push(TabularTableMapping {
        section: "Диапазон".into(),
        table: "Chrc1_VT2".into(),
        line_no_field: Some("LineNo3".into()),
        parent_field: None,
        fields: [
            ("ЗначениеДо".to_string(), "Fld201".to_string()),
            ("Подсказка".to_string(), "Fld202".to_string()),
        ]
        .into_iter()
        .collect(),
    });
    cfg.object_tables.push(chrc);

    cfg.objects.push(meta_object("Обмен", ObjectKind::ExchangePlan, &["Адрес"]));
    let mut node = object_mapping("Обмен", ObjectKind::ExchangePlan, "Node1");
    node.id_field = Some("ID".into());
    node.code_field = Some("Code".into());
    node.description_field = Some("Description".into());
    node.fields.insert("Адрес".into(), "Fld300".into());
    cfg.object_tables.push(node);

    // Mapped object whose table is empty/absent in RawTableStore.
    cfg.objects.push(meta_object("ПустойПлан", ObjectKind::ChartOfAccounts, &[]));
    let mut empty = object_mapping("ПустойПлан", ObjectKind::ChartOfAccounts, "Acc999");
    empty.code_field = Some("Code".into());
    empty.description_field = Some("Description".into());
    empty.id_field = Some("ID".into());
    cfg.object_tables.push(empty);

    cfg.objects.push(meta_object("Крит", ObjectKind::FilterCriterion, &[]));

    let mut db = Db::new(cfg);
    let mut store = RawTableStore::new();
    store.insert(raw_tbl_typed(
        "Acc43",
        "Acc43",
        "",
        &[
            ("ID", "R->Acc43"),
            ("Code", "S"),
            ("Description", "S"),
            ("Marked", "L"),
            ("Fld100", "L"),
            ("Fld101", "L"),
            ("Fld999", "S"),
        ],
        vec![
            vec![
                raw_ref("Acc43", [0x41; 16]),
                RawValue::String("41".into()),
                RawValue::String("Товары".into()),
                RawValue::Bool(false),
                RawValue::Bool(true),
                RawValue::Bool(true),
                RawValue::String("raw1".into()),
            ],
            vec![
                raw_ref("Acc43", [0x42; 16]),
                RawValue::String("42".into()),
                RawValue::String("Касса".into()),
                RawValue::Bool(false),
                RawValue::Bool(false),
                RawValue::Bool(true),
                RawValue::String("raw2".into()),
            ],
        ],
    ));
    store.insert(raw_tbl_typed(
        "Chrc1",
        "Chrc1",
        "",
        &[
            ("ID", "R->Chrc1"),
            ("Code", "S"),
            ("Description", "S"),
            ("Fld200", "S"),
        ],
        vec![vec![
            raw_ref("Chrc1", [0xaa; 16]),
            RawValue::String("1".into()),
            RawValue::String("Вопрос".into()),
            RawValue::String("Формулировка1".into()),
        ]],
    ));
    let mut vt = raw_tbl_typed(
        "Chrc1_VT2",
        "VT2",
        "Chrc1",
        &[
            ("LineNo3", "N"),
            ("Fld201", "S"),
            ("Fld202", "S"),
        ],
        vec![
            vec![
                RawValue::Number(1.0),
                RawValue::String("10".into()),
                RawValue::String("Подсказка1".into()),
            ],
            vec![
                RawValue::Number(2.0),
                RawValue::String("20".into()),
                RawValue::String("Подсказка2".into()),
            ],
        ],
    );
    vt.prefixes = vec![
        vec![raw_ref("Chrc1", [0xaa; 16]), RawValue::Number(1.0)],
        vec![raw_ref("Chrc1", [0xaa; 16]), RawValue::Number(2.0)],
    ];
    store.insert(vt);
    store.insert(raw_tbl_typed(
        "Node1",
        "Node1",
        "",
        &[
            ("ID", "R->Node1"),
            ("Code", "S"),
            ("Description", "S"),
            ("SentNo", "N"),
            ("Fld300", "S"),
        ],
        vec![vec![
            raw_ref("Node1", [0x77; 16]),
            RawValue::String("N1".into()),
            RawValue::String("Узел".into()),
            RawValue::Number(5.0),
            RawValue::String("https://example.invalid".into()),
        ]],
    ));
    db.set_raw_tables(store);

    // ChartOfAccounts through its 1C prefix: standard and attribute fields.
    let accounts = execute(
        &db,
        "ВЫБРАТЬ Т.Код, Т.Наименование, Т.Валютный, Т.Количественный, Т.Ссылка, Т.Fld999 \
         ИЗ ПланСчетов.ПланСчетов1 КАК Т ГДЕ Т.Валютный = ИСТИНА",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        accounts.columns,
        vec!["Код", "Наименование", "Валютный", "Количественный", "Ссылка", "Fld999"]
    );
    assert_eq!(
        accounts.rows,
        vec![vec![
            Value::String("41".into()),
            Value::String("Товары".into()),
            Value::Bool(true),
            Value::Bool(true),
            Value::Ref(Ref::new("ПланСчетов1", &"41".repeat(16))),
            Value::String("raw1".into()),
        ]]
    );
    // English prefix + namespace qualification + case-insensitive lookup.
    let english = execute(
        &db,
        "ВЫБРАТЬ ChartOfAccounts.ПланСчетов1.Наименование ИЗ ChartOfAccounts.плансчетов1 \
         ГДЕ Код = \"42\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(english.rows, vec![vec![Value::String("Касса".into())]]);
    // Object mapping must survive the change table being informational only.
    assert_eq!(
        db.config.object_table_of_kind("ПланСчетов1", &ObjectKind::ChartOfAccounts).unwrap().change_table.as_deref(),
        Some("AccChngR43")
    );

    // Tabular section mapped to a raw sub-table, owner prefix exposed as Ссылка.
    let rows = execute(
        &db,
        "ВЫБРАТЬ Т.Ссылка, Т.НомерСтроки, Т.ЗначениеДо, Т.Подсказка \
         ИЗ ПланВидовХарактеристик.Характеристики.Диапазон КАК Т \
         УПОРЯДОЧИТЬ ПО Т.НомерСтроки",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        rows.rows,
        vec![
            vec![
                Value::Ref(Ref::new("Характеристики", &"aa".repeat(16))),
                Value::Number(1.0),
                Value::String("10".into()),
                Value::String("Подсказка1".into()),
            ],
            vec![
                Value::Ref(Ref::new("Характеристики", &"aa".repeat(16))),
                Value::Number(2.0),
                Value::String("20".into()),
                Value::String("Подсказка2".into()),
            ],
        ]
    );
    let short_tab = execute(
        &db,
        "ВЫБРАТЬ ЗначениеДо ИЗ Характеристики.Диапазон ГДЕ НомерСтроки = 1",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(short_tab.rows, vec![vec![Value::String("10".into())]]);

    // ExchangePlan direct query.
    let node_res = execute(
        &db,
        "ВЫБРАТЬ Код, Наименование, Адрес, SentNo ИЗ ПланОбмена.Обмен",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        node_res.rows,
        vec![vec![
            Value::String("N1".into()),
            Value::String("Узел".into()),
            Value::String("https://example.invalid".into()),
            Value::Number(5.0),
        ]]
    );

    // Mapped table absent from RawTableStore -> empty source with mapped columns.
    let empty_res = execute(
        &db,
        "ВЫБРАТЬ Ссылка, Код, Наименование ИЗ ПланСчетов.ПустойПлан",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(empty_res.columns, vec!["Ссылка", "Код", "Наименование"]);
    assert!(empty_res.rows.is_empty());

    // Missing object / table and unmapped kind errors.
    let unknown = execute(&db, "ВЫБРАТЬ * ИЗ ПланСчетов.НетТакого", &params(&[]));
    assert!(matches!(unknown, Err(QueryError::UnknownTable(_))));
    let criterion = execute(&db, "ВЫБРАТЬ * ИЗ КритерийОтбора.Крит", &params(&[]));
    assert!(matches!(criterion, Err(QueryError::UnknownTable(_))));
}

#[test]
fn document_mapped_tabular_section_fallback_when_typed_storage_is_empty() {
    let mut cfg = demo_configuration();
    let mut doc = meta_object("Заказ", ObjectKind::Document, &["Комментарий"]);
    doc.tabular_sections.push(crate::meta::TabularSection {
        name: "Товары".into(),
        synonym: "Товары".into(),
        attributes: vec![Attribute {
            name: "Товар".into(),
            synonym: "Товар".into(),
            ty: TypeDef::String { length: 20 },
            required: false,
            role: AttributeRole::Attribute,
        }],
    });
    cfg.objects.push(doc);
    let mut m = object_mapping("Заказ", ObjectKind::Document, "Document56");
    m.id_field = Some("ID".into());
    m.number_field = Some("Number".into());
    m.date_field = Some("Date_Time".into());
    m.posted_field = Some("Posted".into());
    m.fields.insert("Комментарий".into(), "Fld50".into());
    m.tabular.push(TabularTableMapping {
        section: "Товары".into(),
        table: "Document56_VT57".into(),
        line_no_field: Some("LineNo58".into()),
        parent_field: None,
        fields: [("Товар".to_string(), "Fld59".to_string())]
            .into_iter()
            .collect(),
    });
    cfg.object_tables.push(m);
    let mut db = Db::new(cfg);
    let mut store = RawTableStore::new();
    let mut vt = raw_tbl_typed(
        "Document56_VT57",
        "VT57",
        "Document56",
        &[("LineNo58", "N"), ("Fld59", "S")],
        vec![vec![RawValue::Number(1.0), RawValue::String("Молоко".into())]],
    );
    vt.prefixes = vec![vec![raw_ref("Document56", [0x44; 16]), RawValue::Number(5.0)]];
    store.insert(vt);
    db.set_raw_tables(store);
    let tab = execute(
        &db,
        "ВЫБРАТЬ Т.НомерСтроки, Т.Товар, Т.Ссылка \
         ИЗ Документ.Заказ.Товары КАК Т",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        tab.rows,
        vec![vec![
            Value::Number(1.0),
            Value::String("Молоко".into()),
            Value::Ref(Ref::new("Заказ", &"44".repeat(16))),
        ]]
    );
}

pub(super) fn accounting_db() -> Db {
    let mut cfg = demo_configuration();
    cfg.objects.push(meta_object(
        "БухУчет",
        ObjectKind::AccountingRegister,
        &["Организация", "Валюта", "Сумма", "ВалютнаяСумма"],
    ));
    let mut m = object_mapping("БухУчет", ObjectKind::AccountingRegister, "AccRg30289");
    m.period_field = Some("Period".into());
    m.recorder_field = Some("Recorder".into());
    m.active_field = Some("Active".into());
    m.fields.insert("Организация".into(), "Fld1".into());
    m.fields.insert("Валюта".into(), "Fld2Dt".into());
    m.fields.insert("Сумма".into(), "Fld3".into());
    m.fields.insert("ВалютнаяСумма".into(), "Fld4Dt".into());
    cfg.object_tables.push(m);
    let mut chart = object_mapping("Acc43", ObjectKind::ChartOfAccounts, "Acc43");
    chart.id_field = Some("ID".into());
    chart.code_field = Some("Code".into());
    chart.description_field = Some("Description".into());
    cfg.object_tables.push(chart);
    let mut db = Db::new(cfg);
    let mut store = RawTableStore::new();
    store.insert(raw_tbl_typed(
        "Acc43",
        "Acc43",
        "",
        &[("ID", "R"), ("Code", "S"), ("Description", "S"), ("Kind", "N")],
        vec![
            vec![
                raw_ref("Acc43", [0x41; 16]),
                RawValue::String("41".into()),
                RawValue::String("Активный".into()),
                RawValue::Number(0.0),
            ],
            vec![
                raw_ref("Acc43", [0x60; 16]),
                RawValue::String("60".into()),
                RawValue::String("Активно-пассивный".into()),
                RawValue::Number(2.0),
            ],
            vec![
                raw_ref("Acc43", [0x90; 16]),
                RawValue::String("90".into()),
                RawValue::String("Активно-пассивный 2".into()),
                RawValue::Number(2.0),
            ],
            vec![
                raw_ref("Acc43", [0x51; 16]),
                RawValue::String("51".into()),
                RawValue::String("Пассивный".into()),
                RawValue::Number(1.0),
            ],
        ],
    ));
    let fields = [
        ("Period", "T"),
        ("Recorder", "R->Document56"),
        ("Active", "L"),
        ("AccountDt", "R->Acc43"),
        ("AccountCt", "R->Acc43"),
        ("Fld1", "R->Reference1"),
        ("Fld2Dt", "R->Reference2"),
        ("Fld2Ct", "R->Reference2"),
        ("Fld3", "N"),
        ("Fld4Dt", "N"),
        ("Fld4Ct", "N"),
        ("ValueDt1", "R->Chrc1"),
        ("KindDt1", "R->Chrc1"),
        ("ValueCt1", "R->Chrc1"),
        ("KindCt1", "R->Chrc1"),
    ];
    let row = |date: &str,
               dt: u8,
               ct: u8,
               sum: f64,
               vdt: f64,
               vct: f64,
               sub_dt: Option<[u8; 16]>,
               sub_ct: Option<[u8; 16]>| {
        vec![
            RawValue::Date(date.into()),
            raw_ref("Document56", [0x01; 16]),
            RawValue::Bool(true),
            raw_ref("Acc43", [dt; 16]),
            raw_ref("Acc43", [ct; 16]),
            raw_ref("Reference1", [0x11; 16]),
            raw_ref("Reference2", [0x22; 16]),
            raw_ref("Reference2", [0x22; 16]),
            RawValue::Number(sum),
            RawValue::Number(vdt),
            RawValue::Number(vct),
            sub_dt.map(|id| raw_ref("Chrc1", id)).unwrap_or(RawValue::Null),
            raw_ref("Chrc1", [0x99; 16]),
            sub_ct.map(|id| raw_ref("Chrc1", id)).unwrap_or(RawValue::Null),
            raw_ref("Chrc1", [0x99; 16]),
        ]
    };
    // Two accounts 41/60, three postings; one inactive row must be ignored.
    let mut inactive = row(
        "01.03.2026 00:00:00",
        0x41,
        0x60,
        999.0,
        999.0,
        999.0,
        Some([0xa1; 16]),
        Some([0xb1; 16]),
    );
    inactive[2] = RawValue::Bool(false);
    store.insert(raw_tbl_typed(
        "AccRg30289",
        "AccRg30289",
        "",
        &fields,
        vec![
            row(
                "10.01.2026 00:00:00",
                0x41,
                0x60,
                100.0,
                100.0,
                100.0,
                Some([0xa1; 16]),
                Some([0xb1; 16]),
            ),
            row(
                "05.02.2026 00:00:00",
                0x41,
                0x90,
                50.0,
                50.0,
                0.0,
                Some([0xa1; 16]),
                None,
            ),
            row(
                "15.02.2026 00:00:00",
                0x60,
                0x51,
                30.0,
                0.0,
                30.0,
                Some([0xb1; 16]),
                None,
            ),
            inactive,
        ],
    ));
    db.set_raw_tables(store);
    db
}

#[test]
fn accounting_register_virtual_tables_and_direct_query() {
    let db = accounting_db();
    let acc41 = Value::Ref(Ref::new("Acc43", &"41".repeat(16)));
    let acc60 = Value::Ref(Ref::new("Acc43", &"60".repeat(16)));
    let sub_a = Value::Ref(Ref::new("Chrc1", &"a1".repeat(16)));
    let sub_b = Value::Ref(Ref::new("Chrc1", &"b1".repeat(16)));

    // Direct read by object name through the 1C prefix: attributes under
    // metadata names, standard period/registrar fields, raw fields fallback.
    let direct = execute(
        &db,
        "ВЫБРАТЬ Период, Регистратор, Организация, Валюта, Сумма, ВалютнаяСумма, AccountDt \
         ИЗ РегистрБухгалтерии.БухУчет ГДЕ Активность УПОРЯДОЧИТЬ ПО Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(direct.columns.len(), 7);
    assert_eq!(direct.rows.len(), 3);
    assert_eq!(direct.rows[0][2], Value::Ref(Ref::new("Reference1", &"11".repeat(16))));
    assert_eq!(direct.rows[0][3], Value::Ref(Ref::new("Reference2", &"22".repeat(16))));
    assert_eq!(direct.rows[0][4], Value::Number(100.0));
    assert_eq!(direct.rows[0][5], Value::Number(100.0));
    assert_eq!(direct.rows[0][6], acc41);

    // Остатки(Период): balance = debit - credit up to the period.
    let bal = execute(
        &db,
        "ВЫБРАТЬ Т.Счет, Т.Субконто1, Т.СуммаОстаток, Т.ВалютнаяСуммаОстаток \
         ИЗ РегистрБухгалтерии.БухУчет.Остатки('20260131') КАК Т \
         УПОРЯДОЧИТЬ ПО Т.СуммаОстаток",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        bal.columns,
        vec!["Счет", "Субконто1", "СуммаОстаток", "ВалютнаяСуммаОстаток"]
    );
    assert_eq!(
        bal.rows,
        vec![
            vec![
                acc60.clone(),
                sub_b.clone(),
                Value::Number(-100.0),
                Value::Number(-100.0),
            ],
            vec![
                acc41.clone(),
                sub_a.clone(),
                Value::Number(100.0),
                Value::Number(100.0),
            ],
        ]
    );
    // Unprefixed register object name + virtual table, alias qualified.
    let bal_short = execute(
        &db,
        "ВЫБРАТЬ Остатки.Счет, Остатки.СуммаОстаток ИЗ БухУчет.Остатки('20260131') КАК Остатки \
         ГДЕ Остатки.Счет = &Сч",
        &params(&[("Сч", acc41.clone())]),
    )
    .unwrap();
    assert_eq!(
        bal_short.rows,
        vec![vec![acc41.clone(), Value::Number(100.0)]]
    );

    // Обороты(Начало, Конец): Оборот, ОборотДт, ОборотКт per resource.
    let turn41 = execute(
        &db,
        "ВЫБРАТЬ Т.Счет, Т.СуммаОборот, Т.СуммаОборотДт, Т.СуммаОборотКт, \
         Т.ВалютнаяСуммаОборот, Т.ВалютнаяСуммаОборотДт, Т.ВалютнаяСуммаОборотКт \
         ИЗ AccountingRegister.БухУчет.Обороты('20260101', '20260228') КАК Т \
         ГДЕ Т.Счет = &Сч",
        &params(&[("Сч", acc41.clone())]),
    )
    .unwrap();
    assert_eq!(
        turn41.rows,
        vec![vec![
            acc41.clone(),
            Value::Number(150.0),
            Value::Number(150.0),
            Value::Number(0.0),
            Value::Number(150.0),
            Value::Number(150.0),
            Value::Number(0.0),
        ]]
    );
    let turn60 = execute(
        &db,
        "ВЫБРАТЬ Т.СуммаОборот, Т.СуммаОборотДт, Т.СуммаОборотКт, \
         Т.ВалютнаяСуммаОборот, Т.ВалютнаяСуммаОборотДт, Т.ВалютнаяСуммаОборотКт \
         ИЗ РегистрБухгалтерии.БухУчет.Обороты('20260101', '20260228', Авто, ) КАК Т \
         ГДЕ Т.Счет = &Сч",
        &params(&[("Сч", acc60.clone())]),
    )
    .unwrap();
    assert_eq!(
        turn60.rows,
        vec![vec![
            Value::Number(-70.0),
            Value::Number(30.0),
            Value::Number(100.0),
            Value::Number(-100.0),
            Value::Number(0.0),
            Value::Number(100.0),
        ]]
    );

    // ОстаткиИОбороты(Начало, Конец): start balance, end balance, turnovers.
    let both = execute(
        &db,
        "ВЫБРАТЬ Т.Счет, Т.СуммаОстатокНачало, Т.СуммаОстатокКонец, Т.СуммаОстаток, \
         Т.СуммаОборот, Т.СуммаОборотДт, Т.СуммаОборотКт, \
         Т.ВалютнаяСуммаОстатокНачало, Т.ВалютнаяСуммаОстатокКонец, Т.ВалютнаяСуммаОборот \
         ИЗ РегистрБухгалтерии.БухУчет.ОстаткиИОбороты('20260101', '20260228', Авто, , ) КАК Т \
         ГДЕ Т.Счет = &Сч",
        &params(&[("Сч", acc60.clone())]),
    )
    .unwrap();
    assert_eq!(
        both.rows,
        vec![vec![
            acc60.clone(),
            Value::Number(0.0),
            Value::Number(-70.0),
            Value::Number(-70.0),
            Value::Number(-70.0),
            Value::Number(30.0),
            Value::Number(100.0),
            Value::Number(0.0),
            Value::Number(-100.0),
            Value::Number(-100.0),
        ]]
    );
    let feb = execute(
        &db,
        "ВЫБРАТЬ Т.СуммаОстатокНачало, Т.СуммаОстатокКонец, Т.СуммаОборотДт, Т.СуммаОборотКт \
         ИЗ РегистрБухгалтерии.БухУчет.ОстаткиИОбороты('20260201', '20260228') КАК Т \
         ГДЕ Т.Счет = &Сч",
        &params(&[("Сч", acc60.clone())]),
    )
    .unwrap();
    assert_eq!(
        feb.rows,
        vec![vec![
            Value::Number(-100.0),
            Value::Number(-70.0),
            Value::Number(30.0),
            Value::Number(0.0),
        ]]
    );

    // ОборотыДтКт: correspondence of debit and credit accounts with subconto.
    let dtkt = execute(
        &db,
        "ВЫБРАТЬ Т.СчетДт, Т.СчетКт, Т.СубконтоДт1, Т.СубконтоКт1, \
         Т.СуммаОборотДт, Т.СуммаОборотКт \
         ИЗ РегистрБухгалтерии.БухУчет.ОборотыДтКт('20260101', '20260131') КАК Т",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        dtkt.rows,
        vec![vec![
            acc41.clone(),
            acc60.clone(),
            sub_a.clone(),
            sub_b.clone(),
            Value::Number(100.0),
            Value::Number(100.0),
        ]]
    );
    let unknown_vt = execute(
        &db,
        "ВЫБРАТЬ * ИЗ РегистрБухгалтерии.БухУчет.Неизвестная",
        &params(&[]),
    );
    assert!(matches!(unknown_vt, Err(QueryError::Unsupported(_))));
    // Condition argument filters virtual-table rows.
    let condition = execute(
        &db,
        "ВЫБРАТЬ Счет, СуммаОстаток ИЗ РегистрБухгалтерии.БухУчет.Остатки('20260131', Счет = &Сч)",
        &params(&[("Сч", acc41.clone())]),
    )
    .unwrap();
    assert_eq!(
        condition.rows,
        vec![vec![acc41.clone(), Value::Number(100.0)]]
    );
    let periodicity = execute(
        &db,
        "ВЫБРАТЬ * ИЗ РегистрБухгалтерии.БухУчет.Обороты('20260101', '20260228', Месяц)",
        &params(&[]),
    );
    assert!(matches!(periodicity, Err(QueryError::Unsupported(_))));
}

#[test]
fn typed_accounting_register_direct_query_prefers_typed_rows() {
    let mut db = accounting_db();
    let acc41 = Value::Ref(Ref::new("Acc43", &"41".repeat(16)));
    let acc60 = Value::Ref(Ref::new("Acc43", &"60".repeat(16)));
    let org = Value::Ref(Ref::new("Reference1", &"11".repeat(16)));
    let currency = Value::Ref(Ref::new("Reference2", &"22".repeat(16)));
    let sub = Value::Ref(Ref::new("Chrc1", &"a1".repeat(16)));
    let mut entry = AccountingEntry {
        recorder: Some(Ref::new("Document56", &"01".repeat(16))),
        line_no: 1,
        period: Some("10.01.2026 00:00:00".into()),
        debit_account: acc41.clone(),
        credit_account: acc60.clone(),
        debit_subconto: vec![sub.clone()],
        credit_subconto: Vec::new(),
        ..Default::default()
    };
    entry.dims.insert("Организация".into(), org.clone());
    entry.dims.insert("Валюта".into(), currency.clone());
    entry.resources.insert("Сумма".into(), Value::Number(150.0));
    entry
        .resources
        .insert("ВалютнаяСумма".into(), Value::Number(150.0));
    db.write_accounting_entry("БухУчет", entry).unwrap();

    // Typed rows win over the raw mapped table when both exist.
    let res = execute(
        &db,
        "ВЫБРАТЬ Период, Регистратор, НомерСтроки, СчетДт, СчетКт, Организация, Сумма, СубконтоДт \
         ИЗ РегистрБухгалтерии.БухУчет ГДЕ СчетДт = &Сч",
        &params(&[("Сч", acc41.clone())]),
    )
    .unwrap();
    assert_eq!(
        res.columns,
        vec![
            "Период",
            "Регистратор",
            "НомерСтроки",
            "СчетДт",
            "СчетКт",
            "Организация",
            "Сумма",
            "СубконтоДт"
        ]
    );
    assert_eq!(
        res.rows,
        vec![vec![
            Value::Date("10.01.2026 00:00:00".into()),
            Value::Ref(Ref::new("Document56", &"01".repeat(16))),
            Value::Number(1.0),
            acc41.clone(),
            acc60.clone(),
            org,
            Value::Number(150.0),
            Value::Array(vec![sub]),
        ]]
    );

    // English prefix and alias namespaces resolve the typed fields too.
    let aliased = execute(
        &db,
        "ВЫБРАТЬ Т.Сумма, Т.СчетКт ИЗ AccountingRegister.БухУчет КАК Т",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(aliased.rows, vec![vec![Value::Number(150.0), acc60]]);
}

pub(super) fn calculation_db() -> Db {
    let mut cfg = demo_configuration();
    cfg.objects.push(meta_object(
        "Расчет",
        ObjectKind::CalculationRegister,
        &["Организация", "Сотрудник", "Результат"],
    ));
    let mut m = object_mapping("Расчет", ObjectKind::CalculationRegister, "CRg1");
    m.period_field = Some("Period".into());
    m.recorder_field = Some("Recorder".into());
    m.active_field = Some("Active".into());
    m.fields.insert("Организация".into(), "Fld1".into());
    m.fields.insert("Сотрудник".into(), "Fld2".into());
    m.fields.insert("Результат".into(), "Fld3".into());
    cfg.object_tables.push(m);
    let mut db = Db::new(cfg);
    let mut store = RawTableStore::new();
    store.insert(raw_tbl_typed(
        "CRg1",
        "CRg1",
        "",
        &[
            ("Period", "T"),
            ("Recorder", "R->Document56"),
            ("Active", "L"),
            ("Storno", "L"),
            ("Fld1", "R->Reference1"),
            ("Fld2", "R->Reference2"),
            ("Fld3", "N"),
        ],
        vec![
            vec![
                RawValue::Date("10.01.2026 00:00:00".into()),
                raw_ref("Document56", [0x01; 16]),
                RawValue::Bool(true),
                RawValue::Bool(false),
                raw_ref("Reference1", [0x11; 16]),
                raw_ref("Reference2", [0x21; 16]),
                RawValue::Number(1000.0),
            ],
            vec![
                RawValue::Date("05.02.2026 00:00:00".into()),
                raw_ref("Document56", [0x02; 16]),
                RawValue::Bool(true),
                RawValue::Bool(false),
                raw_ref("Reference1", [0x11; 16]),
                raw_ref("Reference2", [0x21; 16]),
                RawValue::Number(500.0),
            ],
            vec![
                RawValue::Date("10.02.2026 00:00:00".into()),
                raw_ref("Document56", [0x03; 16]),
                RawValue::Bool(true),
                RawValue::Bool(true),
                raw_ref("Reference1", [0x11; 16]),
                raw_ref("Reference2", [0x22; 16]),
                RawValue::Number(100.0),
            ],
            vec![
                RawValue::Date("20.01.2026 00:00:00".into()),
                raw_ref("Document56", [0x04; 16]),
                RawValue::Bool(false),
                RawValue::Bool(false),
                raw_ref("Reference1", [0x11; 16]),
                raw_ref("Reference2", [0x22; 16]),
                RawValue::Number(999.0),
            ],
        ],
    ));
    db.set_raw_tables(store);
    db
}

#[test]
fn calculation_register_virtual_tables() {
    let db = calculation_db();
    let org = Value::Ref(Ref::new("Reference1", &"11".repeat(16)));
    let emp1 = Value::Ref(Ref::new("Reference2", &"21".repeat(16)));
    let emp2 = Value::Ref(Ref::new("Reference2", &"22".repeat(16)));

    let direct = execute(
        &db,
        "ВЫБРАТЬ Период, Регистратор, Организация, Сотрудник, Результат, Активность \
         ИЗ РегистрРасчета.Расчет УПОРЯДОЧИТЬ ПО Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(direct.rows.len(), 4);
    assert_eq!(direct.rows[0][2], org);
    assert_eq!(direct.rows[0][3], emp1);
    assert_eq!(direct.rows[0][4], Value::Number(1000.0));

    let bal = execute(
        &db,
        "ВЫБРАТЬ Т.Организация, Т.Сотрудник, Т.РезультатОстаток \
         ИЗ РегистрРасчета.Расчет.Остатки('20260131') КАК Т",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        bal.rows,
        vec![vec![org.clone(), emp1.clone(), Value::Number(1000.0)]]
    );
    let turn = execute(
        &db,
        "ВЫБРАТЬ Т.Сотрудник, Т.РезультатОборот \
         ИЗ РегистрРасчета.Расчет.Обороты('20260201', '20260228') КАК Т \
         УПОРЯДОЧИТЬ ПО Т.Сотрудник",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        turn.rows,
        vec![
            vec![emp1.clone(), Value::Number(500.0)],
            vec![emp2.clone(), Value::Number(-100.0)],
        ]
    );
    let both = execute(
        &db,
        "ВЫБРАТЬ Т.Сотрудник, Т.РезультатОстатокНачало, Т.РезультатОстатокКонец, \
         Т.РезультатОстаток, Т.РезультатОборот \
         ИЗ РегистрРасчета.Расчет.ОстаткиИОбороты('20260201', '20260228') КАК Т \
         УПОРЯДОЧИТЬ ПО Т.Сотрудник",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        both.rows,
        vec![
            vec![
                emp1.clone(),
                Value::Number(1000.0),
                Value::Number(1500.0),
                Value::Number(1500.0),
                Value::Number(500.0),
            ],
            vec![
                emp2.clone(),
                Value::Number(0.0),
                Value::Number(-100.0),
                Value::Number(-100.0),
                Value::Number(-100.0),
            ],
        ]
    );
    // ДанныеГрафика is now modeled (returns schedule data rows); other
    // unsupported/unknown calculation virtual tables remain explicit errors.
    let q = "ВЫБРАТЬ * ИЗ РегистрРасчета.Расчет.ДанныеГрафика".to_string();
    let dg = execute(&db, &q, &params(&[])).unwrap();
    assert!(dg.columns.iter().any(|c| c == "НомерСтроки"));
    for vt in ["БазовыеДанные", "Несуществующая"] {
        let q = format!("ВЫБРАТЬ * ИЗ РегистрРасчета.Расчет.{}", vt);
        assert!(matches!(
            execute(&db, &q, &params(&[])),
            Err(QueryError::Unsupported(_))
        ));
    }
    // ФактическийПериодДействия is modeled from the typed calculation
    // register records and applies its condition argument.
    let mut with_records = calculation_db();
    let doc = Ref::new("Document56", &"01".repeat(16));
    let org_ref = Value::Ref(Ref::new("Reference1", &"11".repeat(16)));
    let emp_ref = Value::Ref(Ref::new("Reference2", &"21".repeat(16)));
    let mut first = crate::core::db::CalculationRecord {
        recorder: Some(doc.clone()),
        line_no: 1,
        period: Some("31.01.2026 00:00:00".into()),
        calc_kind: Value::Ref(Ref::new("Расчет", "1")),
        active: true,
        storno: false,
        action_period: Some("01.01.2026 00:00:00".into()),
        action_period_from: Some("01.01.2026 00:00:00".into()),
        action_period_till: Some("31.01.2026 00:00:00".into()),
        base_period_from: None,
        base_period_till: None,
        dims: crate::core::RowMap::new(),
        resources: crate::core::RowMap::new(),
    };
    first.dims.insert("Организация".into(), org_ref.clone());
    first.dims.insert("Сотрудник".into(), emp_ref.clone());
    first.resources.insert("Результат".into(), Value::Number(1000.0));
    let mut second = first.clone();
    second.line_no = 2;
    second.active = false;
    with_records
        .calculation_registers
        .entry("Расчет".into())
        .or_default()
        .extend([first, second]);
    let fpd = execute(
        &with_records,
        "ВЫБРАТЬ Т.Регистратор, Т.Сотрудник, Т.ПериодДействияНачало, \
         Т.ПериодДействияКонец, Т.ПериодРегистрации, Т.Результат \
         ИЗ РегистрРасчета.Расчет.ФактическийПериодДействия( \
             Сотрудник = &Сотрудник И Сторно = ЛОЖЬ) КАК Т",
        &params(&[("Сотрудник", emp_ref.clone())]),
    )
    .unwrap();
    assert_eq!(fpd.rows.len(), 1);
    assert_eq!(
        fpd.rows[0],
        vec![
            Value::Ref(doc),
            emp_ref,
            Value::Date("01.01.2026 00:00:00".into()),
            Value::Date("31.01.2026 00:00:00".into()),
            Value::Date("31.01.2026 00:00:00".into()),
            Value::Number(1000.0),
        ]
    );
}

#[test]
fn sequence_direct_and_boundaries_virtual_table() {
    let mut cfg = demo_configuration();
    cfg.objects.push(meta_object("Посл", ObjectKind::Sequence, &["Организация"]));
    let mut m = object_mapping("Посл", ObjectKind::Sequence, "Seq1");
    m.period_field = Some("Period".into());
    m.recorder_field = Some("Recorder".into());
    m.fields.insert("Организация".into(), "Fld10".into());
    cfg.object_tables.push(m);
    let mut db = Db::new(cfg);
    let mut store = RawTableStore::new();
    store.insert(raw_tbl_typed(
        "Seq1",
        "Seq1",
        "",
        &[
            ("Period", "T"),
            ("Recorder", "R->Document56"),
            ("Fld10", "R->Reference1"),
        ],
        vec![
            vec![
                RawValue::Date("10.01.2026 00:00:00".into()),
                raw_ref("Document56", [0x01; 16]),
                raw_ref("Reference1", [0x11; 16]),
            ],
            vec![
                RawValue::Date("20.02.2026 00:00:00".into()),
                raw_ref("Document56", [0x02; 16]),
                raw_ref("Reference1", [0x12; 16]),
            ],
        ],
    ));
    db.set_raw_tables(store);
    let org1 = Value::Ref(Ref::new("Reference1", &"11".repeat(16)));
    let org2 = Value::Ref(Ref::new("Reference1", &"12".repeat(16)));

    let direct = execute(
        &db,
        "ВЫБРАТЬ Период, Регистратор, Организация FROM Последовательность.Посл \
         УПОРЯДОЧИТЬ ПО Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(direct.rows.len(), 2);
    assert_eq!(direct.rows[0][2], org1);
    assert_eq!(direct.rows[1][2], org2);
    assert_eq!(
        direct.rows[0][0],
        Value::Date("10.01.2026 00:00:00".into())
    );

    let bounds = execute(
        &db,
        "ВЫБРАТЬ Т.Период, Т.Организация \
         ИЗ Последовательность.Посл.ГраницыПоследовательности('20260131') КАК Т",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(bounds.rows.len(), 1);
    assert_eq!(bounds.rows[0][1], org1);
    let unknown = execute(
        &db,
        "ВЫБРАТЬ * ИЗ Последовательность.Посл.НетТакой",
        &params(&[]),
    );
    assert!(matches!(unknown, Err(QueryError::Unsupported(_))));
}

#[test]
fn query_lexer_accepts_pipe_continuation_comments_and_multiline() {
    let db = demo_db();
    let query = "ВЫБРАТЬ\n\
|  Код,\n\
|  Наименование, // строчный комментарий\n\
|\n\
|  /* блочный\n\
|     комментарий */ Цена\n\
|ИЗ\n\
|  Справочник.Номенклатура КАК Н\n\
|ГДЕ\n\
|  Н.Цена >= &Мин\n\
|УПОРЯДОЧИТЬ ПО\n\
|  Код";
    let res = execute(&db, query, &params(&[("Мин", Value::Number(200.0))])).unwrap();
    assert_eq!(res.columns, vec!["Код", "Наименование", "Цена"]);
    assert_eq!(
        res.rows,
        vec![vec![
            Value::String("000000002".into()),
            Value::String("ДТест-товар".into()),
            Value::Number(250.0),
        ]]
    );
    // `|` inside a string literal stays part of the string.
    let with_pipe = execute(
        &db,
        "ВЫБРАТЬ ПЕРВЫЕ 1 \"а|б\" КАК Строка ИЗ Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(with_pipe.rows, vec![vec![Value::String("а|б".into())]]);
    // Same query on a single line with stray `|` separators.
    let inline = execute(
        &db,
        "ВЫБРАТЬ | Наименование | ИЗ | Номенклатура | ГДЕ | Цена = 100",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(inline.rows, vec![vec![Value::String("Демо-товар".into())]]);
    assert!(super::check_syntax(query).is_ok());
}

#[test]
fn case_expressions_in_select_where_group_having_and_order() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ
            Наименование,
            ВЫБОР КОГДА Цена >= 200 ТОГДА \"Дорого\" ИНАЧЕ \"Доступно\" КОНЕЦ КАК Категория,
            ВЫБОР Код КОГДА \"000000001\" ТОГДА 1 КОГДА \"000000002\" ТОГДА 2 ИНАЧЕ 0 КОНЕЦ КАК Номер
         ИЗ Номенклатура
         УПОРЯДОЧИТЬ ПО Номер",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![
                Value::String("Демо-товар".into()),
                Value::String("Доступно".into()),
                Value::Number(1.0),
            ],
            vec![
                Value::String("ДТест-товар".into()),
                Value::String("Дорого".into()),
                Value::Number(2.0),
            ],
        ]
    );

    // CASE in WHERE (searched and simple forms) and without ELSE (NULL).
    let where_res = execute(
        &db,
        "ВЫБРАТЬ Наименование ИЗ Номенклатура
         ГДЕ ВЫБОР КОГДА Цена > 150 ТОГДА Истина ИНАЧЕ Ложь КОНЕЦ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        where_res.rows,
        vec![vec![Value::String("ДТест-товар".into())]]
    );
    let no_else = execute(
        &db,
        "ВЫБРАТЬ ПЕРВЫЕ 1 ВЫБОР КОГДА Цена > 1000 ТОГДА 1 КОНЕЦ КАК Флаг ИЗ Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(no_else.rows, vec![vec![Value::Null]]);

    // CASE in GROUP BY/HAVING/ORDER BY with aggregates.
    let grouped = execute(
        &db,
        "ВЫБРАТЬ
            ВЫБОР КОГДА Цена >= 200 ТОГДА \"Дорогие\" ИНАЧЕ \"Обычные\" КОНЕЦ КАК Группа,
            КОЛИЧЕСТВО(*) КАК Кол,
            СУММА(Цена) КАК Сумма
         ИЗ Номенклатура
         СГРУППИРОВАТЬ ПО ВЫБОР КОГДА Цена >= 200 ТОГДА \"Дорогие\" ИНАЧЕ \"Обычные\" КОНЕЦ
         ИМЕЮЩИЕ ВЫБОР КОГДА КОЛИЧЕСТВО(*) > 0 ТОГДА Истина ИНАЧЕ Ложь КОНЕЦ
         УПОРЯДОЧИТЬ ПО ВЫБОР КОГДА КОЛИЧЕСТВО(*) > 0 ТОГДА Группа ИНАЧЕ \"\" КОНЕЦ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        grouped.rows,
        vec![
            vec![
                Value::String("Дорогие".into()),
                Value::Number(1.0),
                Value::Number(250.0),
            ],
            vec![
                Value::String("Обычные".into()),
                Value::Number(1.0),
                Value::Number(100.0),
            ],
        ]
    );

    // English CASE syntax.
    let en = execute(
        &db,
        "SELECT CASE WHEN Цена < 200 THEN \"low\" ELSE \"high\" END AS Bucket FROM Номенклатура ORDER BY Цена",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        en.rows,
        vec![
            vec![Value::String("low".into())],
            vec![Value::String("high".into())],
        ]
    );
}

#[test]
fn query_functions_isnull_case_cast_value_and_string_helpers() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ ПЕРВЫЕ 1
            ЕСТЬNULL(NULL, 5) КАК А,
            ISNULL(&Пусто, \"fallback\") КАК Б,
            COALESCE(NULL, NULL, 7) КАК В,
            ПОДСТРОКА(\"Привет, мир\", 1, 6) КАК Г,
            ПОДСТРОКА(\"Привет\", 8) КАК Д,
            ДЛИНАСТРОКИ(\"abc\") КАК Е,
            ВРЕГ(\"abc\") КАК Ж,
            НРЕГ(\"ABC\") КАК З,
            ПРЕДСТАВЛЕНИЕ(123) КАК И,
            ТИПЗНАЧЕНИЯ(123) КАК Й,
            ТИПЗНАЧЕНИЯ(Справочник.Номенклатура) КАК К,
            ТИПЗНАЧЕНИЯ(\"abc\") КАК Л,
            ВЫРАЗИТЬ(123 КАК СТРОКА(10)) КАК М,
            ЗНАЧЕНИЕ(Справочник.Номенклатура.ПустаяСсылка) КАК Н,
            ОКР(2.346, 2) КАК О,
            ЦЕЛ(2.9) КАК П,
            МАКС(1, 5, 3) КАК Р,
            МИН(1, 5, 3) КАК С,
            СТРОКА(10) КАК Т,
            ЧИСЛО(\"42\") КАК У,
            СТРЗАМЕНИТЬ(\"а-б-а\", \"а\", \"x\") КАК Ф,
            СТРНАЙТИ(\"привет\", \"вет\") КАК Х
         ИЗ Номенклатура",
        &params(&[("Пусто", Value::Null)]),
    )
    .unwrap();
    assert_eq!(
        res.rows[0],
        vec![
            Value::Number(5.0),
            Value::String("fallback".into()),
            Value::Number(7.0),
            Value::String("Привет".into()),
            Value::String(String::new()),
            Value::Number(3.0),
            Value::String("ABC".into()),
            Value::String("abc".into()),
            Value::String("123".into()),
            Value::String("Число".into()),
            Value::String("Справочник.Номенклатура".into()),
            Value::String("Строка".into()),
            Value::String("123".into()),
            Value::Ref(Ref::new("Номенклатура", "")),
            Value::Number(2.35),
            Value::Number(2.0),
            Value::Number(5.0),
            Value::Number(1.0),
            Value::String("10".into()),
            Value::Number(42.0),
            Value::String("x-б-x".into()),
            Value::Number(4.0),
        ]
    );

    // Aggregate inside ЕСТЬNULL over an empty selection group.
    let empty_agg = execute(
        &db,
        "ВЫБРАТЬ ЕСТЬNULL(СУММА(Цена), 0) КАК Итог ИЗ Заказы.Товары ГДЕ Ложь",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(empty_agg.rows, vec![vec![Value::Number(0.0)]]);

    // DISTINCT aggregates (КОЛИЧЕСТВО(РАЗЛИЧНЫЕ ...)/COUNT(DISTINCT ...)).
    let distinct = execute(
        &db,
        "ВЫБРАТЬ
            КОЛИЧЕСТВО(*) КАК Всего,
            КОЛИЧЕСТВО(РАЗЛИЧНЫЕ 1) КАК Один,
            COUNT(DISTINCT Цена) КАК Цены,
            СУММА(РАЗЛИЧНЫЕ 1) КАК Сумма
         ИЗ Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        distinct.rows,
        vec![vec![
            Value::Number(2.0),
            Value::Number(1.0),
            Value::Number(2.0),
            Value::Number(1.0),
        ]]
    );

    // Unknown function is an explicit execution error, not a panic.
    let unknown_fn = execute(
        &db,
        "ВЫБРАТЬ НЕСУЩЕСТВУЮЩАЯФУНКЦИЯ(Цена) ИЗ Номенклатура",
        &params(&[]),
    );
    assert!(matches!(unknown_fn, Err(QueryError::Unsupported(_))));
}

#[test]
fn query_package_temp_tables_destroy_union_and_indexing() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Код, Наименование, Цена
         ПОМЕСТИТЬ ВТ_Товары
         ИЗ Справочник.Номенклатура
         ГДЕ Цена >= 100;
         ВЫБРАТЬ Т.Наименование, Т.Цена
         ИЗ ВТ_Товары КАК Т
         ГДЕ Т.Цена > 100
         УПОРЯДОЧИТЬ ПО Т.Цена УБЫВ;",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Наименование", "Цена"]);
    assert_eq!(
        res.rows,
        vec![vec![
            Value::String("ДТест-товар".into()),
            Value::Number(250.0),
        ]]
    );
    assert!(matches!(
        execute(
            &db,
            "ВЫБРАТЬ * ИЗ ВТ_Товары",
            &params(&[])
        ),
        Err(QueryError::UnknownTable(_))
    ));

    // A single ПОМЕСТИТЬ statement yields one row with the placed row count.
    let placed = execute(
        &db,
        "ВЫБРАТЬ Наименование ПОМЕСТИТЬ ВТ_Количество ИЗ Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(placed.columns, vec!["Количество"]);
    assert_eq!(placed.rows, vec![vec![Value::Number(2.0)]]);

    // Temp table feeds UNION and is filtered by its own alias.
    let union = execute(
        &db,
        "ВЫБРАТЬ Наименование ПОМЕСТИТЬ ВТ1 ИЗ Номенклатура ГДЕ Цена < 200;
         ВЫБРАТЬ Наименование ИЗ ВТ1
         ОБЪЕДИНИТЬ ВСЕ
         ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Цена >= 200
         УПОРЯДОЧИТЬ ПО Наименование",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        union.rows,
        vec![
            vec![Value::String("ДТест-товар".into())],
            vec![Value::String("Демо-товар".into())],
        ]
    );

    // УНИЧТОЖИТЬ removes the temp table.
    let destroyed = execute(
        &db,
        "ВЫБРАТЬ Наименование ПОМЕСТИТЬ ВТ2 ИЗ Номенклатура;
         УНИЧТОЖИТЬ ВТ2;
         ВЫБРАТЬ * ИЗ ВТ2",
        &params(&[]),
    );
    assert!(matches!(destroyed, Err(QueryError::UnknownTable(_))));

    // Select modifiers, totals and index clauses are accepted.
    let extras = execute(
        &db,
        "ВЫБРАТЬ РАЗРЕШЕННЫЕ РАЗЛИЧНЫЕ ПЕРВЫЕ 5
            Наименование, Цена
         ИЗ Номенклатура
         ИТОГИ
            СУММА(Цена)
         ПО
            ОБЩИЕ,
            Наименование ИЕРАРХИЯ
         ИНДЕКСИРОВАТЬ ПО
            Наименование,
            Цена
         УПОРЯДОЧИТЬ ПО Наименование",
        &params(&[]),
    )
    .unwrap();
    // 2 detail rows + overall total + 2 group subtotals.
    assert_eq!(extras.rows.len(), 5);
    assert_eq!(extras.columns, vec!["Наименование", "Цена"]);
    assert_eq!(extras.rows[0], vec![Value::Null, Value::Number(350.0)]);
    assert!(super::check_syntax(
        "ВЫБРАТЬ Наименование ПОМЕСТИТЬ ВТ ИЗ Номенклатура; ВЫБРАТЬ * ИЗ ВТ; УНИЧТОЖИТЬ ВТ"
    )
    .is_ok());
}

#[test]
fn query_param_table_source_from_array_of_structures() {
    let db = demo_db();
    let mut row1 = BTreeMap::new();
    row1.insert("Поле".to_string(), Value::String("a".into()));
    row1.insert("Число".to_string(), Value::Number(2.0));
    let mut row2 = BTreeMap::new();
    row2.insert("Поле".to_string(), Value::String("b".into()));
    row2.insert("Число".to_string(), Value::Number(5.0));
    let params = params(&[(
        "ТЗ",
        Value::Array(vec![
            Value::Structure(row1),
            Value::Structure(row2),
        ]),
    )]);
    let res = execute(
        &db,
        "ВЫБРАТЬ Т.Поле, Т.Число ИЗ &ТЗ КАК Т ГДЕ Т.Число > 1 УПОРЯДОЧИТЬ ПО Т.Число",
        &params,
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![Value::String("a".into()), Value::Number(2.0)],
            vec![Value::String("b".into()), Value::Number(5.0)],
        ]
    );
    // Missing table parameter is an explicit error.
    assert!(matches!(
        execute(&db, "ВЫБРАТЬ * ИЗ &Нет", &BTreeMap::new()),
        Err(QueryError::Unsupported(_))
    ));
}

/// Table descriptor used by the BSL runtime for `ТаблицаЗначений` query
/// parameters (marker keys shared with `lang/interp.rs`).
fn param_table_descriptor(
    columns: &[&str],
    rows: Vec<BTreeMap<String, Value>>,
) -> Value {
    let mut descriptor = BTreeMap::new();
    descriptor.insert("\u{1}1c_query_table".into(), Value::Bool(true));
    descriptor.insert(
        "\u{1}1c_query_columns".into(),
        Value::Array(
            columns
                .iter()
                .map(|c| Value::String((*c).to_string()))
                .collect(),
        ),
    );
    descriptor.insert(
        "\u{1}1c_query_rows".into(),
        Value::Array(rows.into_iter().map(Value::Structure).collect()),
    );
    Value::Structure(descriptor)
}

#[test]
fn query_param_empty_table_descriptor_keeps_columns() {
    let db = demo_db();
    let p = params(&[(
        "ТаблицаДанных",
        param_table_descriptor(&["Поле", "Число"], Vec::new()),
    )]);

    // SELECT/WHERE/ORDER resolves the declared columns and yields zero rows.
    let res = execute(
        &db,
        "ВЫБРАТЬ Т.Поле КАК Поле, Т.Число КАК Число ИЗ &ТаблицаДанных КАК Т \
         ГДЕ Т.Число > 0 УПОРЯДОЧИТЬ ПО Т.Поле",
        &p,
    )
    .unwrap();
    assert_eq!(res.columns, vec!["Поле", "Число"]);
    assert!(res.rows.is_empty());

    // SELECT * exposes the declared columns.
    let star = execute(&db, "ВЫБРАТЬ * ИЗ &ТаблицаДанных КАК Т", &p).unwrap();
    assert_eq!(star.columns, vec!["Поле", "Число"]);
    assert!(star.rows.is_empty());

    // GROUP BY / aggregates over the empty table yield no rows.
    let grouped = execute(
        &db,
        "ВЫБРАТЬ Т.Поле, КОЛИЧЕСТВО(*) КАК Кол ИЗ &ТаблицаДанных КАК Т \
         СГРУППИРОВАТЬ ПО Т.Поле",
        &p,
    )
    .unwrap();
    assert_eq!(grouped.columns, vec!["Поле", "Кол"]);
    assert!(grouped.rows.is_empty());

    // JOIN: the empty right side keeps its schema, so the left table rows
    // survive with NULL right fields instead of failing field resolution.
    let joined = execute(
        &db,
        "ВЫБРАТЬ Н.Код, Т.Поле, Т.Число \
         ИЗ Справочник.Номенклатура КАК Н \
         ЛЕВОЕ СОЕДИНЕНИЕ &ТаблицаДанных КАК Т ПО Н.Код = Т.Поле \
         УПОРЯДОЧИТЬ ПО Н.Код",
        &p,
    )
    .unwrap();
    assert_eq!(joined.columns, vec!["Код", "Поле", "Число"]);
    assert_eq!(
        joined.rows,
        vec![
            vec![
                Value::String("000000001".into()),
                Value::Null,
                Value::Null
            ],
            vec![
                Value::String("000000002".into()),
                Value::Null,
                Value::Null
            ],
        ]
    );

    // An empty table without declared columns still fails on unknown fields
    // and produces no rows for SELECT *.
    let no_cols = params(&[("Т", param_table_descriptor(&[], Vec::new()))]);
    assert!(matches!(
        execute(&db, "ВЫБРАТЬ Т.Поле ИЗ &Т КАК Т", &no_cols),
        Err(QueryError::UnknownField(_))
    ));
    let empty_star = execute(&db, "ВЫБРАТЬ * ИЗ &Т КАК Т", &no_cols).unwrap();
    assert!(empty_star.columns.is_empty());
    assert!(empty_star.rows.is_empty());
}

#[test]
fn query_param_table_descriptor_preserves_rows_and_types() {
    let db = demo_db();
    let nom1 = Value::Ref(Ref::new("Номенклатура", "000000001"));
    let mut r1 = BTreeMap::new();
    r1.insert("Поле".to_string(), Value::String("000000001".into()));
    r1.insert("Число".to_string(), Value::Number(2.0));
    r1.insert("Флаг".to_string(), Value::Bool(true));
    r1.insert("Товар".to_string(), nom1.clone());
    let mut r2 = BTreeMap::new();
    r2.insert("Поле".to_string(), Value::String("000000002".into()));
    r2.insert("Число".to_string(), Value::Number(5.0));
    r2.insert("Флаг".to_string(), Value::Bool(false));
    r2.insert("Товар".to_string(), nom1.clone());
    let p = params(&[(
        "ТаблицаДанных",
        param_table_descriptor(
            &["Поле", "Число", "Флаг", "Товар"],
            vec![r2.clone(), r1.clone()],
        ),
    )]);

    let res = execute(
        &db,
        "ВЫБРАТЬ Т.Поле, Т.Число, Т.Флаг, Т.Товар ИЗ &ТаблицаДанных КАК Т \
         ГДЕ Т.Число > 1 УПОРЯДОЧИТЬ ПО Т.Число",
        &p,
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![
                Value::String("000000001".into()),
                Value::Number(2.0),
                Value::Bool(true),
                nom1.clone(),
            ],
            vec![
                Value::String("000000002".into()),
                Value::Number(5.0),
                Value::Bool(false),
                nom1.clone(),
            ],
        ]
    );

    let joined = execute(
        &db,
        "ВЫБРАТЬ Н.Наименование, Т.Число \
         ИЗ Справочник.Номенклатура КАК Н \
         ВНУТРЕННЕЕ СОЕДИНЕНИЕ &ТаблицаДанных КАК Т ПО Н.Код = Т.Поле \
         УПОРЯДОЧИТЬ ПО Т.Число",
        &p,
    )
    .unwrap();
    assert_eq!(
        joined.rows,
        vec![
            vec![Value::String("Демо-товар".into()), Value::Number(2.0)],
            vec![Value::String("ДТест-товар".into()), Value::Number(5.0)],
        ]
    );

    // Row keys not listed as declared columns are still exposed.
    let extra = params(&[(
        "Т",
        param_table_descriptor(&["Поле"], vec![r1]),
    )]);
    let res = execute(&db, "ВЫБРАТЬ Т.Поле, Т.Число ИЗ &Т КАК Т", &extra).unwrap();
    assert_eq!(
        res.rows,
        vec![vec![
            Value::String("000000001".into()),
            Value::Number(2.0)
        ]]
    );
}

#[test]
fn virtual_table_condition_arguments_and_accounting_subconto() {
    let mut db = demo_db();
    db.post_document("Заказы", "00000002").unwrap();
    let nom1 = Value::Ref(Ref::new("Номенклатура", "000000001"));

    // Accumulation register balance condition (second argument).
    let bal = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество
         ИЗ ОстаткиТоваров.Остатки('20270131', Номенклатура = &Н)
         УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[("Н", nom1.clone())]),
    )
    .unwrap();
    assert_eq!(bal.rows, vec![vec![nom1.clone(), Value::Number(4.0)]]);

    // Turnover condition (fourth argument after periodicity).
    let turn = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, Количество
         ИЗ ОстаткиТоваров.Обороты('20261201', '20270131', Месяц, Номенклатура = &Н)
         УПОРЯДОЧИТЬ ПО Период",
        &params(&[("Н", nom1.clone())]),
    )
    .unwrap();
    assert_eq!(
        turn.rows,
        vec![
            vec![
                Value::Date("01.12.2026 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
        ]
    );
    // Trailing empty condition argument is allowed.
    let empty_cond = execute(
        &db,
        "ВЫБРАТЬ Количество ИЗ ОстаткиТоваров.Остатки('20270131', ) УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(empty_cond.rows.len(), 2);

    // Information register slice condition (second argument).
    let mut idb = db_with_currency_register(true);
    add_rate(&mut idb, Some("10.01.2027 00:00:00"), "USD", 72.0, 1.0);
    add_rate(&mut idb, Some("05.01.2027 00:00:00"), "EUR", 80.0, 10.0);
    let usd = execute(
        &idb,
        "ВЫБРАТЬ Валюта, Курс ИЗ КурсыВалют.СрезПоследних('20270112', Валюта = \"USD\")",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        usd.rows,
        vec![vec![Value::String("USD".into()), Value::Number(72.0)]]
    );

    // Accounting: ДвиженияССубконто and condition arguments (4th/5th).
    let adb = accounting_db();
    let acc41 = Value::Ref(Ref::new("Acc43", &"41".repeat(16)));
    let acc60 = Value::Ref(Ref::new("Acc43", &"60".repeat(16)));
    let sub_a = Value::Ref(Ref::new("Chrc1", &"a1".repeat(16)));
    let movements = execute(
        &adb,
        "ВЫБРАТЬ Счет, Субконто1, СуммаОборот, СуммаОборотДт, СуммаОборотКт, \
         ВалютнаяСуммаОборотДт, ВалютнаяСуммаОборотКт \
         ИЗ РегистрБухгалтерии.БухУчет.ДвиженияССубконто('20260101', '20260228', , Счет = &Сч) КАК Т",
        &params(&[("Сч", acc41.clone())]),
    )
    .unwrap();
    assert_eq!(
        movements.rows,
        vec![vec![
            acc41.clone(),
            sub_a,
            Value::Number(150.0),
            Value::Number(150.0),
            Value::Number(0.0),
            Value::Number(150.0),
            Value::Number(0.0),
        ]]
    );
    let turn_cond = execute(
        &adb,
        "ВЫБРАТЬ Счет, СуммаОборот
         ИЗ РегистрБухгалтерии.БухУчет.Обороты('20260101', '20260228', Авто, Счет = &Сч) КАК Т",
        &params(&[("Сч", acc60.clone())]),
    )
    .unwrap();
    assert_eq!(
        turn_cond.rows,
        vec![vec![acc60.clone(), Value::Number(-70.0)]]
    );
    let both_cond = execute(
        &adb,
        "ВЫБРАТЬ Счет, СуммаОстатокКонец, СуммаОборот
         ИЗ РегистрБухгалтерии.БухУчет.ОстаткиИОбороты('20260101', '20260228', Авто, , Счет = &Сч) КАК Т",
        &params(&[("Сч", acc60.clone())]),
    )
    .unwrap();
    assert_eq!(
        both_cond.rows,
        vec![vec![
            acc60.clone(),
            Value::Number(-70.0),
            Value::Number(-70.0)
        ]]
    );
    // All virtual-table arguments omitted/spaces: parser and executor accept.
    let all_empty = execute(
        &adb,
        "ВЫБРАТЬ КОЛИЧЕСТВО(*) КАК К
         ИЗ РегистрБухгалтерии.БухУчет.ОстаткиИОбороты( , , , , ) КАК Т",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(all_empty.rows, vec![vec![Value::Number(4.0)]]);
}

#[test]
fn dotted_reference_fields_on_typed_documents_and_tabular_sections() {
    let db = demo_db();
    let tab = execute(
        &db,
        "ВЫБРАТЬ Т.Номенклатура.Код КАК Код, Т.Номенклатура.Наименование КАК Товар, \
                Т.Номенклатура.Цена КАК Цена \
         ИЗ Документ.Заказы.Товары КАК Т \
         УПОРЯДОЧИТЬ ПО Код, Цена",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(tab.columns, vec!["Код", "Товар", "Цена"]);
    assert_eq!(
        tab.rows,
        vec![
            vec![
                Value::String("000000001".into()),
                Value::String("Демо-товар".into()),
                Value::Number(100.0),
            ],
            vec![
                Value::String("000000001".into()),
                Value::String("Демо-товар".into()),
                Value::Number(100.0),
            ],
            vec![
                Value::String("000000002".into()),
                Value::String("ДТест-товар".into()),
                Value::Number(250.0),
            ],
        ]
    );
    let plain = execute(
        &db,
        "ВЫБРАТЬ Номенклатура.Наименование КАК Имя ИЗ Номенклатура \
         ГДЕ Номенклатура.Цена >= 200",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(plain.rows, vec![vec![Value::String("ДТест-товар".into())]]);
}

#[test]
fn mapped_register_standard_names_and_dotted_raw_references() {
    let mut cfg = demo_configuration();

    cfg.objects
        .push(meta_object("Основной", ObjectKind::ChartOfAccounts, &[]));
    let mut acc = object_mapping("Основной", ObjectKind::ChartOfAccounts, "Acc49");
    acc.id_field = Some("ID".into());
    acc.code_field = Some("Code".into());
    acc.description_field = Some("Description".into());
    cfg.object_tables.push(acc);

    cfg.objects
        .push(meta_object("ОсновныеНачисления", ObjectKind::ChartOfCalculationTypes, &[]));
    let mut ckind = object_mapping(
        "ОсновныеНачисления",
        ObjectKind::ChartOfCalculationTypes,
        "CKinds62",
    );
    ckind.id_field = Some("ID".into());
    ckind.code_field = Some("Code".into());
    ckind.description_field = Some("Description".into());
    cfg.object_tables.push(ckind);

    cfg.objects
        .push(meta_object("Управленческий", ObjectKind::AccountingRegister, &["Количество"]));
    let mut ar = object_mapping("Управленческий", ObjectKind::AccountingRegister, "AccRg135");
    ar.period_field = Some("Period".into());
    ar.recorder_field = Some("Recorder".into());
    ar.active_field = Some("Active".into());
    ar.fields.insert("Количество".into(), "Fld137Dt".into());
    ar.fields.insert("Сумма".into(), "Fld136".into());
    cfg.object_tables.push(ar);

    cfg.objects.push(meta_object(
        "НачисленияСотрудникам",
        ObjectKind::Document,
        &[],
    ));
    let mut doc = object_mapping("НачисленияСотрудникам", ObjectKind::Document, "Document57");
    doc.id_field = Some("ID".into());
    doc.number_field = Some("Number".into());
    doc.date_field = Some("Date_Time".into());
    doc.posted_field = Some("Posted".into());
    doc.marked_field = Some("Marked".into());
    cfg.object_tables.push(doc);

    cfg.objects
        .push(meta_object("Начисления", ObjectKind::CalculationRegister, &["Результат"]));
    let mut cr = object_mapping("Начисления", ObjectKind::CalculationRegister, "CRg152");
    cr.period_field = Some("Period".into());
    cr.recorder_field = Some("Recorder".into());
    cr.active_field = Some("Active".into());
    cr.fields.insert("Результат".into(), "Fld154".into());
    cfg.object_tables.push(cr);

    let mut db = Db::new(cfg);
    let mut store = RawTableStore::new();
    store.insert(raw_tbl_typed(
        "Acc49",
        "Acc49",
        "",
        &[("ID", "R"), ("Code", "S"), ("Description", "S")],
        vec![
            vec![
                raw_ref("Acc49", [0xaa; 16]),
                RawValue::String("41".into()),
                RawValue::String("Товары".into()),
            ],
            vec![
                raw_ref("Acc49", [0xbb; 16]),
                RawValue::String("60".into()),
                RawValue::String("Расчёты".into()),
            ],
        ],
    ));
    store.insert(raw_tbl_typed(
        "CKinds62",
        "CKinds62",
        "",
        &[("ID", "R"), ("Code", "S"), ("Description", "S")],
        vec![vec![
            raw_ref("CKinds62", [0xcc; 16]),
            RawValue::String("1".into()),
            RawValue::String("Оклад".into()),
        ]],
    ));
    store.insert(raw_tbl_typed(
        "AccRg135",
        "AccRg135",
        "",
        &[
            ("Period", "T"),
            ("Recorder", "R"),
            ("LineNo", "N"),
            ("Active", "L"),
            ("AccountDt", "R"),
            ("AccountCt", "R"),
            ("Fld136", "N"),
            ("Fld137Dt", "N"),
            ("Fld137Ct", "N"),
            ("ValueDt1", "R"),
            ("KindDt1", "R"),
            ("ValueCt1", "R"),
            ("KindCt1", "R"),
        ],
        vec![vec![
            RawValue::Date("18.04.2023 19:28:33".into()),
            raw_ref("Document56", [0x01; 16]),
            RawValue::Number(1.0),
            RawValue::Bool(true),
            raw_ref("Acc49", [0xaa; 16]),
            raw_ref("Acc49", [0xbb; 16]),
            RawValue::Number(6000.0),
            RawValue::Number(2.0),
            RawValue::Null,
            raw_ref("Acc49", [0xaa; 16]),
            RawValue::Null,
            RawValue::Null,
            RawValue::Null,
        ]],
    ));
    store.insert(raw_tbl_typed(
        "Document57",
        "Document57",
        "",
        &[
            ("ID", "R"),
            ("Number", "S"),
            ("Date_Time", "T"),
            ("Posted", "L"),
            ("Marked", "L"),
        ],
        vec![vec![
            raw_ref("Document57", [0x02; 16]),
            RawValue::String("2".into()),
            RawValue::Date("01.03.2023 0:00:00".into()),
            RawValue::Bool(true),
            RawValue::Bool(false),
        ]],
    ));
    store.insert(raw_tbl_typed(
        "CRg152",
        "CRg152",
        "",
        &[
            ("Period", "T"),
            ("Recorder", "R"),
            ("LineNo", "N"),
            ("Active", "L"),
            ("CalcKind", "R"),
            ("ActionPeriod", "T"),
            ("APDateFrom", "T"),
            ("APDateTill", "T"),
            ("BPDateFrom", "T"),
            ("BPDateTill", "T"),
            ("Storno", "L"),
            ("Fld153", "R"),
            ("Fld154", "N"),
        ],
        vec![vec![
            RawValue::Date("01.03.2023 0:00:00".into()),
            RawValue::Guid([0x02; 16]),
            RawValue::Number(1.0),
            RawValue::Bool(true),
            raw_ref("CKinds62", [0xcc; 16]),
            RawValue::Date("01.03.2023 0:00:00".into()),
            RawValue::Date("01.03.2023 0:00:00".into()),
            RawValue::Date("31.03.2023 23:59:59".into()),
            RawValue::Date("01.03.2023 0:00:00".into()),
            RawValue::Date("31.03.2023 23:59:59".into()),
            RawValue::Bool(false),
            raw_ref("Reference36", [0x03; 16]),
            RawValue::Number(20000.0),
        ]],
    ));
    db.set_raw_tables(store);

    let acc = execute(
        &db,
        "ВЫБРАТЬ НомерСтроки, СчетДт.Код КАК Дебет, СчетДт.Наименование КАК ДебетНаим, \
                СчетКт.Код КАК Кредит, СубконтоДт1, Сумма, Количество \
         ИЗ РегистрБухгалтерии.Управленческий",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        acc.columns,
        vec![
            "НомерСтроки",
            "Дебет",
            "ДебетНаим",
            "Кредит",
            "СубконтоДт1",
            "Сумма",
            "Количество"
        ]
    );
    assert_eq!(
        acc.rows,
        vec![vec![
            Value::Number(1.0),
            Value::String("41".into()),
            Value::String("Товары".into()),
            Value::String("60".into()),
            Value::Ref(Ref::new("Основной", &"aa".repeat(16))),
            Value::Number(6000.0),
            Value::Number(2.0),
        ]]
    );
    // Backwards-compatible raw schema aliases keep working.
    let raw_alias = execute(
        &db,
        "ВЫБРАТЬ LineNo, AccountDt КАК Счет ИЗ РегистрБухгалтерии.Управленческий",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(raw_alias.columns, vec!["НомерСтроки", "Счет"]);
    assert_eq!(
        raw_alias.rows[0][1],
        Value::Ref(Ref::new("Основной", &"aa".repeat(16)))
    );

    let calc = execute(
        &db,
        "ВЫБРАТЬ НомерСтроки, Регистратор, ВидРасчета.Код КАК КодВида, \
                ВидРасчета.Наименование КАК Вид, ПериодДействияНачало, Сторно, Результат \
         ИЗ РегистрРасчета.Начисления",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        calc.columns,
        vec![
            "НомерСтроки",
            "Регистратор",
            "КодВида",
            "Вид",
            "ПериодДействияНачало",
            "Сторно",
            "Результат"
        ]
    );
    assert_eq!(
        calc.rows,
        vec![vec![
            Value::Number(1.0),
            Value::Ref(Ref::new("НачисленияСотрудникам", "2")),
            Value::String("1".into()),
            Value::String("Оклад".into()),
            Value::Date("01.03.2023 0:00:00".into()),
            Value::Bool(false),
            Value::Number(20000.0),
        ]]
    );
}

#[test]
fn like_is_case_insensitive_for_cyrillic() {
    let db = demo_db();
    let res = execute(
        &db,
        r#"ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Наименование ПОДОБНО "ДЕМО-ТОВАР""#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![vec![Value::String("Демо-товар".into())]]
    );
    let reverse = execute(
        &db,
        r#"ВЫБРАТЬ Наименование ИЗ Номенклатура ГДЕ Наименование LIKE "дтест%""#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(reverse.rows.len(), 1);
}

#[test]
fn presentation_resolves_catalog_document_enum_and_null() {
    let db = demo_db();
    let catalog = execute(
        &db,
        r#"ВЫБРАТЬ ПРЕДСТАВЛЕНИЕ(Ссылка) КАК П ИЗ Справочник.Номенклатура ГДЕ Код = "000000001""#,
        &params(&[]),
    )
    .unwrap();
    assert_eq!(catalog.rows, vec![vec![Value::String("Демо-товар".into())]]);

    let doc = execute(
        &db,
        "ВЫБРАТЬ ПРЕДСТАВЛЕНИЕ(Ссылка) КАК П ИЗ Документ.Заказы ГДЕ Номер = \"00000001\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        doc.rows,
        vec![vec![Value::String(
            "Заказы 00000001 от 31.12.2026 23:00:00".into()
        )]]
    );

    let literals = execute(
        &db,
        "ВЫБРАТЬ ПРЕДСТАВЛЕНИЕ(NULL) КАК Н, ПРЕДСТАВЛЕНИЕ(Неопределено) КАК У, \
         ПРЕДСТАВЛЕНИЕ(ЗНАЧЕНИЕ(Справочник.Номенклатура.ПустаяСсылка)) КАК П",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        literals.rows,
        vec![vec![
            Value::Null,
            Value::String(String::new()),
            Value::String(String::new())
        ]]
    );
}

#[test]
fn select_without_from_and_sql_null_semantics() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ 1 КАК Х, Неопределено = Неопределено КАК У, NULL = NULL КАК Н, \
         NULL <> NULL КАК НН, ЕСТЬNULL(Неопределено, 5) = Неопределено КАК Е, \
         NULL = Неопределено КАК НУ, NULL <> Неопределено КАК ННУ, \
         NULL = 1 КАК Н1, 1 = NULL КАК Н2, NULL < 1 КАК Н3, NULL <= NULL КАК Н4",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![vec![
            Value::Number(1.0),
            Value::Bool(true),
            Value::Null,
            Value::Null,
            Value::Bool(true),
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
        ]]
    );
    let cond = execute(
        &db,
        "ВЫБРАТЬ 1 КАК Х ГДЕ NULL ЕСТЬ NULL И НЕ (Неопределено ЕСТЬ NULL)",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(cond.rows, vec![vec![Value::Number(1.0)]]);
    let undef = execute(
        &db,
        "ВЫБРАТЬ 1 КАК Х ГДЕ Неопределено ЕСТЬ NULL",
        &params(&[]),
    )
    .unwrap();
    assert!(undef.rows.is_empty());
    let coalesce = execute(
        &db,
        "ВЫБРАТЬ ЕСТЬNULL(NULL, 5) КАК А, ЕСТЬNULL(Неопределено, 5) КАК Б",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        coalesce.rows,
        vec![vec![Value::Number(5.0), Value::Undefined]]
    );

    // Three-valued logic: unknown is NULL, definite false stays Bool(false).
    let logic = execute(
        &db,
        "ВЫБРАТЬ NULL И ИСТИНА КАК И1, NULL И ЛОЖЬ КАК И2, \
         NULL ИЛИ ЛОЖЬ КАК И3, NULL ИЛИ ИСТИНА КАК И4, НЕ NULL КАК И5, \
         НЕ (NULL = 1) КАК И6, NULL ЕСТЬ NULL КАК И7, \
         NULL ЕСТЬ НЕ NULL КАК И8, NULL И NULL КАК И9, NULL ИЛИ NULL КАК И10",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        logic.rows,
        vec![vec![
            Value::Null,
            Value::Bool(false),
            Value::Null,
            Value::Bool(true),
            Value::Null,
            Value::Null,
            Value::Bool(true),
            Value::Bool(false),
            Value::Null,
            Value::Null,
        ]]
    );

    // WHERE only passes definite true predicates.
    for (query, expected_rows) in [
        ("ВЫБРАТЬ 1 КАК Х ГДЕ NULL", 0usize),
        ("ВЫБРАТЬ 1 КАК Х ГДЕ NULL = NULL", 0),
        ("ВЫБРАТЬ 1 КАК Х ГДЕ НЕ (NULL = 1)", 0),
        ("ВЫБРАТЬ 1 КАК Х ГДЕ NULL И ЛОЖЬ", 0),
        ("ВЫБРАТЬ 1 КАК Х ГДЕ NULL ИЛИ ЛОЖЬ", 0),
        ("ВЫБРАТЬ 1 КАК Х ГДЕ NULL ИЛИ ИСТИНА", 1),
        ("ВЫБРАТЬ 1 КАК Х ГДЕ NULL ЕСТЬ NULL", 1),
    ] {
        let res = execute(&db, query, &params(&[])).unwrap();
        assert_eq!(res.rows.len(), expected_rows, "query: {}", query);
    }

    // NULL propagates through arithmetic and unary minus.
    let arith = execute(
        &db,
        "ВЫБРАТЬ NULL + 1 КАК А1, 1 + NULL КАК А2, NULL - 1 КАК А3, \
         NULL * 2 КАК А4, NULL / 2 КАК А5, 2 / NULL КАК А6, \
         NULL / 0 КАК А7, -NULL КАК А8",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(arith.rows, vec![vec![Value::Null; 8]]);

    // NULL in IN/BETWEEN/LIKE/CASE follows 1C's rules.
    let predicates = execute(
        &db,
        "ВЫБРАТЬ NULL В (1, 2) КАК В1, NULL В (NULL) КАК В2, \
         1 В (NULL) КАК В3, 2 В (1, NULL) КАК В4, 1 В (1, NULL) КАК В5, \
         NULL В (ВЫБРАТЬ 1 КАК П) КАК В6, 1 В (ВЫБРАТЬ NULL КАК П) КАК В7, \
         NULL МЕЖДУ 1 И 2 КАК М1, 1 МЕЖДУ NULL И 2 КАК М2, \
         2 МЕЖДУ NULL И 2 КАК М3, 1 МЕЖДУ 2 И NULL КАК М4, \
         3 МЕЖДУ NULL И 2 КАК М5, \"abc\" ПОДОБНО NULL КАК П1, \
         NULL ПОДОБНО \"%\" КАК П2, \
         ВЫБОР КОГДА NULL = 1 ТОГДА 1 ИНАЧЕ 2 КОНЕЦ КАК К1, \
         ВЫБОР NULL КОГДА NULL ТОГДА 1 ИНАЧЕ 2 КОНЕЦ КАК К2, \
         ВЫБОР КОГДА NULL ИЛИ ИСТИНА ТОГДА 1 ИНАЧЕ 2 КОНЕЦ КАК К3, \
         ВЫБОР КОГДА NULL И ЛОЖЬ ТОГДА 1 ИНАЧЕ 2 КОНЕЦ КАК К4, \
         ЕСТЬNULL(NULL = 1, 5) КАК К5",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        predicates.rows,
        vec![vec![
            Value::Null,
            Value::Null,
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(false),
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Bool(false),
            Value::Bool(false),
            Value::Null,
            Value::Null,
            Value::Number(2.0),
            Value::Number(2.0),
            Value::Number(1.0),
            Value::Number(2.0),
            Value::Number(5.0),
        ]]
    );

    // `Неопределено` is not NULL, compares equal to itself and orders before
    // all other non-NULL values.
    let undefined = execute(
        &db,
        "ВЫБРАТЬ Неопределено < Неопределено КАК У1, Неопределено <= Неопределено КАК У2, \
         Неопределено < 1 КАК У3, 1 < Неопределено КАК У4, \
         1 > Неопределено КАК У5, Неопределено = 1 КАК У6, \
         Неопределено <> 1 КАК У7, Неопределено = NULL КАК У8",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        undefined.rows,
        vec![vec![
            Value::Bool(false),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(true),
            Value::Null,
        ]]
    );

    // Presentation/string helpers and NULL: ПРЕДСТАВЛЕНИЕ(NULL) is NULL,
    // while СТРОКА(NULL) is an empty string and ПОДСТРОКА propagates NULL.
    let strings = execute(
        &db,
        "ВЫБРАТЬ ПРЕДСТАВЛЕНИЕ(NULL) КАК П0, \
         ПРЕДСТАВЛЕНИЕ(ЕСТЬNULL(NULL, \"x\")) КАК П1, \
         СТРОКА(NULL) КАК С0, ПОДСТРОКА(NULL, 1, 2) КАК С1",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        strings.rows,
        vec![vec![
            Value::Null,
            Value::String("x".into()),
            Value::String(String::new()),
            Value::Null,
        ]]
    );

    // COUNT counts Undefined as a value but ignores SQL NULL.
    let counts = execute(
        &db,
        "ВЫБРАТЬ КОЛИЧЕСТВО(Неопределено) КАК КУ, КОЛИЧЕСТВО(NULL) КАК КН ИЗ Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        counts.rows,
        vec![vec![Value::Number(2.0), Value::Number(0.0)]]
    );
}

#[test]
fn null_in_joins_grouping_having_and_ordering() {
    let mut db = demo_db();
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000001") {
        item.attrs.insert("Доп".into(), Value::Null);
    }
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000002") {
        item.attrs.insert("Доп".into(), Value::Number(5.0));
    }

    // NULL keys never satisfy JOIN ON equality (NULL = NULL is unknown).
    let join = execute(
        &db,
        "ВЫБРАТЬ А.X КАК X, Б.Y КАК Y \
         ИЗ (ВЫБРАТЬ NULL КАК X ОБЪЕДИНИТЬ ВСЕ ВЫБРАТЬ 1 КАК X) КАК А \
         ЛЕВОЕ ВНЕШНЕЕ СОЕДИНЕНИЕ \
           (ВЫБРАТЬ NULL КАК X, 10 КАК Y ОБЪЕДИНИТЬ ВСЕ ВЫБРАТЬ 1 КАК X, 20 КАК Y) КАК Б \
           ПО А.X = Б.X \
         УПОРЯДОЧИТЬ ПО А.X",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        join.rows,
        vec![
            vec![Value::Null, Value::Null],
            vec![Value::Number(1.0), Value::Number(20.0)],
        ]
    );

    // NULL sorts first ascending and last descending.
    let asc = execute(
        &db,
        "ВЫБРАТЬ Т.X КАК X \
         ИЗ (ВЫБРАТЬ NULL КАК X ОБЪЕДИНИТЬ ВСЕ ВЫБРАТЬ 1 КАК X ОБЪЕДИНИТЬ ВСЕ ВЫБРАТЬ NULL КАК X) КАК Т \
         УПОРЯДОЧИТЬ ПО Т.X ВОЗР",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        asc.rows,
        vec![
            vec![Value::Null],
            vec![Value::Null],
            vec![Value::Number(1.0)],
        ]
    );
    let desc = execute(
        &db,
        "ВЫБРАТЬ Т.X КАК X \
         ИЗ (ВЫБРАТЬ NULL КАК X ОБЪЕДИНИТЬ ВСЕ ВЫБРАТЬ 1 КАК X) КАК Т \
         УПОРЯДОЧИТЬ ПО Т.X УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        desc.rows,
        vec![vec![Value::Number(1.0)], vec![Value::Null]]
    );

    // GROUP BY groups NULLs together; HAVING keeps only definite true.
    let grouped = execute(
        &db,
        "ВЫБРАТЬ Доп, КОЛИЧЕСТВО(*) КАК К \
         ИЗ Номенклатура СГРУППИРОВАТЬ ПО Доп УПОРЯДОЧИТЬ ПО Доп",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        grouped.rows,
        vec![
            vec![Value::Null, Value::Number(1.0)],
            vec![Value::Number(5.0), Value::Number(1.0)],
        ]
    );
    let having_true = execute(
        &db,
        "ВЫБРАТЬ Доп, КОЛИЧЕСТВО(*) КАК К ИЗ Номенклатура \
         СГРУППИРОВАТЬ ПО Доп ИМЕЮЩИЕ Доп ЕСТЬ NULL",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        having_true.rows,
        vec![vec![Value::Null, Value::Number(1.0)]]
    );
    let having_unknown = execute(
        &db,
        "ВЫБРАТЬ Доп, КОЛИЧЕСТВО(*) КАК К ИЗ Номенклатура \
         СГРУППИРОВАТЬ ПО Доп ИМЕЮЩИЕ NULL = NULL",
        &params(&[]),
    )
    .unwrap();
    assert!(having_unknown.rows.is_empty());
}

#[test]
fn date_part_functions_and_add_date_with_period_keyword() {
    let db = demo_db();
    let parts = execute(
        &db,
        "ВЫБРАТЬ ГОД(Дата) КАК Г, МЕСЯЦ(Дата) КАК М, ДЕНЬ(Дата) КАК Д, \
         ЧАС(Дата) КАК Ч, МИНУТА(Дата) КАК МИ, СЕКУНДА(Дата) КАК С, \
         ДЕНЬГОДА(Дата) КАК ДГ, КВАРТАЛ(Дата) КАК КВ \
         ИЗ Документ.Заказы ГДЕ Номер = \"00000001\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        parts.rows,
        vec![vec![
            Value::Number(2026.0),
            Value::Number(12.0),
            Value::Number(31.0),
            Value::Number(23.0),
            Value::Number(0.0),
            Value::Number(0.0),
            Value::Number(365.0),
            Value::Number(4.0),
        ]]
    );
    let add = execute(
        &db,
        "ВЫБРАТЬ ДОБАВИТЬКДАТЕ(Дата, ДЕНЬ, 10) КАК Д10, \
         ДОБАВИТЬКДАТЕ(Дата, МЕСЯЦ, 1) КАК М1, \
         ДОБАВИТЬКДАТЕ(Дата, ГОД, 1) КАК Г1, \
         ДОБАВИТЬКДАТЕ(Дата, ЧАС, 2) КАК Ч2 \
         ИЗ Документ.Заказы ГДЕ Номер = \"00000001\"",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        add.rows,
        vec![vec![
            Value::Date("10.01.2027 23:00:00".into()),
            Value::Date("31.01.2027 23:00:00".into()),
            Value::Date("31.12.2027 23:00:00".into()),
            Value::Date("01.01.2027 01:00:00".into()),
        ]]
    );
    let clamp = execute(
        &db,
        "ВЫБРАТЬ ДОБАВИТЬКДАТЕ('20240131', МЕСЯЦ, 1) КАК Д",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        clamp.rows,
        vec![vec![Value::Date("29.02.2024 00:00:00".into())]]
    );
}

#[test]
fn empty_aggregates_return_null_and_min_max_aliases_are_aggregates() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ СУММА(Цена) КАК С, СРЕДНЕЕ(Цена) КАК СР, МИН(Цена) КАК МН, \
         МАКС(Цена) КАК МКС, КОЛИЧЕСТВО(Цена) КАК К, КОЛИЧЕСТВО(*) КАК ВСЕГО \
         ИЗ Номенклатура ГДЕ Ложь",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![vec![
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Number(0.0),
            Value::Number(0.0),
        ]]
    );
    // One-argument МИН/МАКС are aggregate aliases; multi-argument forms stay
    // scalar functions.
    let scalar = execute(
        &db,
        "ВЫБРАТЬ МИН(1, 5, 3) КАК МН, МАКС(1, 5, 3) КАК МКС",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        scalar.rows,
        vec![vec![Value::Number(1.0), Value::Number(5.0)]]
    );
}

#[test]
fn enumeration_table_has_reference_and_order_columns() {
    let mut cfg = demo_configuration();
    cfg.objects.push(meta_object(
        "ВидыТуров",
        ObjectKind::Enumeration,
        &[],
    ));
    let mut db = Db::new(cfg);
    db.enumerations.insert(
        "ВидыТуров".into(),
        vec![
            Value::Ref(Ref::new("ВидыТуров", "Чужие")),
            Value::Ref(Ref::new("ВидыТуров", "Собственные")),
        ],
    );
    let res = execute(
        &db,
        "ВЫБРАТЬ ПРЕДСТАВЛЕНИЕ(Ссылка) КАК П, Порядок ИЗ Перечисление.ВидыТуров УПОРЯДОЧИТЬ ПО Порядок",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![Value::String("Чужие".into()), Value::Number(0.0)],
            vec![Value::String("Собственные".into()), Value::Number(1.0)],
        ]
    );
    let value = execute(
        &db,
        "ВЫБРАТЬ ПРЕДСТАВЛЕНИЕ(ЗНАЧЕНИЕ(Перечисление.ВидыТуров.Чужие)) КАК П, \
         ЗНАЧЕНИЕ(Перечисление.ВидыТуров.Чужие) = Ссылка КАК Р \
         ИЗ Перечисление.ВидыТуров ГДЕ Порядок = 0",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        value.rows,
        vec![vec![Value::String("Чужие".into()), Value::Bool(true)]]
    );
}

#[test]
fn document_tabular_section_exposes_row_number() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ НомерСтроки, Номенклатура.Код КАК Код \
         ИЗ Документ.Заказы.Товары УПОРЯДОЧИТЬ ПО НомерСтроки, Код",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(res.columns, vec!["НомерСтроки", "Код"]);
    assert_eq!(
        res.rows,
        vec![
            vec![Value::Number(1.0), Value::String("000000001".into())],
            vec![Value::Number(1.0), Value::String("000000001".into())],
            vec![Value::Number(2.0), Value::String("000000002".into())],
        ]
    );
}

#[test]
fn totals_emit_overall_group_and_detail_rows_like_linear_selection() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Проведен, Номер ИЗ Заказы \
         ИТОГИ КОЛИЧЕСТВО(Номер) ПО ОБЩИЕ, Проведен",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![Value::Null, Value::Number(2.0)],
            vec![Value::Bool(true), Value::Number(1.0)],
            vec![
                Value::Bool(true),
                Value::String("00000001".into())
            ],
            vec![Value::Bool(false), Value::Number(1.0)],
            vec![
                Value::Bool(false),
                Value::String("00000002".into())
            ],
        ]
    );
}

#[test]
fn accounting_virtual_tables_real_field_names_and_net_turnover() {
    let db = accounting_db();
    let acc60 = Value::Ref(Ref::new("Acc43", &"60".repeat(16)));
    let bal = execute(
        &db,
        "ВЫБРАТЬ Т.Счет, Т.СуммаОстаток, Т.СуммаОстатокДт, Т.СуммаОстатокКт \
         ИЗ РегистрБухгалтерии.БухУчет.Остатки('20260131') КАК Т \
         ГДЕ Т.Счет = &Сч",
        &params(&[("Сч", acc60.clone())]),
    )
    .unwrap();
    assert_eq!(
        bal.rows,
        vec![vec![
            acc60.clone(),
            Value::Number(-100.0),
            Value::Number(0.0),
            Value::Number(100.0)
        ]]
    );
    let both = execute(
        &db,
        "ВЫБРАТЬ Т.Счет, Т.СуммаНачальныйОстаток, Т.СуммаКонечныйОстаток, \
         Т.СуммаКонечныйОстатокДт, Т.СуммаКонечныйОстатокКт, Т.СуммаОборот, \
         Т.СуммаОборотДт, Т.СуммаОборотКт \
         ИЗ РегистрБухгалтерии.БухУчет.ОстаткиИОбороты('20260101', '20260228', Авто, , ) КАК Т \
         ГДЕ Т.Счет = &Сч",
        &params(&[("Сч", acc60.clone())]),
    )
    .unwrap();
    assert_eq!(
        both.rows,
        vec![vec![
            acc60.clone(),
            Value::Number(0.0),
            Value::Number(-70.0),
            Value::Number(0.0),
            Value::Number(70.0),
            Value::Number(-70.0),
            Value::Number(30.0),
            Value::Number(100.0),
        ]]
    );
}

#[test]
fn accounting_virtual_table_rolls_up_unselected_subconto() {
    let db = accounting_db();
    // Selecting no dimensions totals all rows into a single balance row.
    let total = execute(
        &db,
        "ВЫБРАТЬ Т.СуммаКонечныйОстаток \
         ИЗ РегистрБухгалтерии.БухУчет.ОстаткиИОбороты('20260101', '20260228') КАК Т",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(total.rows, vec![vec![Value::Number(0.0)]]);
    // Selecting dimensions keeps the detail rows.
    let detail = execute(
        &db,
        "ВЫБРАТЬ Т.Счет, Т.Субконто1, Т.СуммаКонечныйОстаток \
         ИЗ РегистрБухгалтерии.БухУчет.ОстаткиИОбороты('20260101', '20260228') КАК Т",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(detail.rows.len(), 4);
}

#[test]
fn accumulation_register_expense_movements_affect_virtual_tables() {
    use crate::core::Movement;
    let mut db = demo_db();
    let nom1 = Value::Ref(Ref::new("Номенклатура", "000000001"));
    let mut doc = db.new_document("Заказы").unwrap();
    doc.date = "05.01.2027 12:00:00".into();
    let number = db.save_document("Заказы", doc).unwrap();
    // record_kind = 1 is `_RecordKind` "расход": subtracts from balances and
    // reported as the expense component of turnover.
    db.registers
        .get_mut("ОстаткиТоваров")
        .unwrap()
        .push(Movement {
            registrar: Ref::new("Заказы", &number),
            dims: RowMap::from([("Номенклатура".into(), nom1.clone())]),
            resources: RowMap::from([("Количество".into(), 5.0)]),
            record_kind: 1.0,
        });

    let bal = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Остатки УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        bal.rows,
        vec![vec![nom1.clone(), Value::Number(-3.0)]]
    );

    let turn = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество КАК Нетто, КоличествоОборот КАК Оборот, \
         КоличествоПриход КАК Приход, КоличествоРасход КАК Расход \
         ИЗ ОстаткиТоваров.Обороты УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        turn.rows,
        vec![vec![
            nom1.clone(),
            Value::Number(-3.0),
            Value::Number(-3.0),
            Value::Number(2.0),
            Value::Number(5.0),
        ]]
    );

    let both = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, КоличествоНачальныйОстаток, КоличествоКонечныйОстаток, \
         КоличествоПриход, КоличествоРасход, КоличествоОборот \
         ИЗ ОстаткиТоваров.ОстаткиИОбороты('20270101', '20270131') \
         УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        both.rows,
        vec![vec![
            nom1,
            Value::Number(2.0),
            Value::Number(-3.0),
            Value::Number(0.0),
            Value::Number(5.0),
            Value::Number(-5.0),
        ]]
    );
}

#[test]
fn typed_reference_attributes_distinguish_null_and_empty_reference() {
    let mut db = demo_db();
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000001") {
        item.attrs.insert("Вид".into(), Value::Null);
    }
    if let Some(item) = db.catalog_item_mut("Номенклатура", "000000002") {
        item.attrs
            .insert("Вид".into(), Value::Ref(Ref::new("Виды", "")));
    }
    let res = execute(
        &db,
        "ВЫБРАТЬ Код, Вид, Вид ЕСТЬ NULL КАК Н, Вид = Неопределено КАК У, \
         ЕСТЬNULL(Вид, \"нет\") КАК Е \
         ИЗ Номенклатура УПОРЯДОЧИТЬ ПО Код",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            vec![
                Value::String("000000001".into()),
                Value::Null,
                Value::Bool(true),
                Value::Null,
                Value::String("нет".into()),
            ],
            vec![
                Value::String("000000002".into()),
                Value::Ref(Ref::new("Виды", "")),
                Value::Bool(false),
                Value::Bool(false),
                Value::Ref(Ref::new("Виды", "")),
            ],
        ]
    );
}

#[test]
fn value_ref_resolves_chart_item_and_direct_object_empty_ref() {
    let mut cfg = demo_configuration();
    cfg.objects.push(meta_object(
        "Начисления",
        ObjectKind::ChartOfCalculationTypes,
        &[],
    ));
    let mut db = Db::new(cfg);
    db.chart_of_calculation_types
        .entry("Начисления".to_string())
        .or_default()
        .push(crate::core::db::ObjectItem {
            code: "ОКЛ  ".to_string(),
            description: "Оплата по окладу".to_string(),
            marked: false,
            attrs: Default::default(),
            tabular: Default::default(),
        });
    let res = execute(
        &db,
        "ВЫБРАТЬ ЗНАЧЕНИЕ(ПланВидовРасчета.Начисления.ОКЛ) КАК В, \
         ЗНАЧЕНИЕ(Начисления.ОКЛ) КАК В2, \
         ЗНАЧЕНИЕ(Номенклатура.ПустаяСсылка) КАК Н",
        &params(&[]),
    )
    .unwrap();
    let expected = Value::Ref(Ref::new("Начисления", "ОКЛ  "));
    assert_eq!(
        res.rows,
        vec![vec![
            expected.clone(),
            expected,
            Value::Ref(Ref::new("Номенклатура", "")),
        ]]
    );
}

#[test]
fn accounting_balance_respects_chart_account_kind() {
    let mut db = accounting_db();
    let acc41 = Value::Ref(Ref::new("Acc43", &"41".repeat(16)));
    let acc51 = Value::Ref(Ref::new("Acc43", &"51".repeat(16)));
    // Add a credit to active account 41 making its net balance negative, and
    // query passive account 51 whose balance is negative too (credit only).
    let row = vec![
        RawValue::Date("20.02.2026 00:00:00".into()),
        raw_ref("Document56", [0x01; 16]),
        RawValue::Bool(true),
        RawValue::Null,
        raw_ref("Acc43", [0x41; 16]),
        raw_ref("Reference1", [0x11; 16]),
        raw_ref("Reference2", [0x22; 16]),
        raw_ref("Reference2", [0x22; 16]),
        RawValue::Number(300.0),
        RawValue::Number(300.0),
        RawValue::Number(300.0),
        RawValue::Null,
        RawValue::Null,
        RawValue::Null,
        RawValue::Null,
    ];
    db.raw_tables_mut()
        .table_mut("AccRg30289")
        .unwrap()
        .rows
        .push(row);

    let bal = execute(
        &db,
        "ВЫБРАТЬ Т.Счет, Т.СуммаОстаток, Т.СуммаОстатокДт, Т.СуммаОстатокКт \
         ИЗ РегистрБухгалтерии.БухУчет.Остатки() КАК Т \
         ГДЕ Т.Счет = &Сч",
        &params(&[("Сч", acc41.clone())]),
    )
    .unwrap();
    // Active account: negative balance stays in the debit column.
    assert_eq!(
        bal.rows,
        vec![vec![
            acc41,
            Value::Number(-150.0),
            Value::Number(-150.0),
            Value::Number(0.0),
        ]]
    );

    let passive = execute(
        &db,
        "ВЫБРАТЬ Т.Счет, Т.СуммаОстаток, Т.СуммаОстатокДт, Т.СуммаОстатокКт \
         ИЗ РегистрБухгалтерии.БухУчет.Остатки() КАК Т \
         ГДЕ Т.Счет = &Сч",
        &params(&[("Сч", acc51.clone())]),
    )
    .unwrap();
    // Passive account: the signed balance stays in the credit column.
    assert_eq!(
        passive.rows,
        vec![vec![
            acc51,
            Value::Number(-30.0),
            Value::Number(0.0),
            Value::Number(-30.0),
        ]]
    );
}

#[test]
fn catalog_tabular_section_source_and_nested_tabular_field_aggregate() {
    let mut config = demo_configuration();
    let obj = config
        .objects
        .iter_mut()
        .find(|o| o.name == "Номенклатура")
        .unwrap();
    obj.tabular_sections
        .push(crate::meta::TabularSection {
            name: "Параметры".into(),
            synonym: String::new(),
            attributes: vec![Attribute {
                name: "ИмяПараметра".into(),
                synonym: String::new(),
                ty: TypeDef::String { length: 50 },
                required: false,
                role: AttributeRole::Attribute,
            }],
        });
    let mut db = Db::new(config);
    let item_ref = db
        .create_catalog_item("Номенклатура", "", "Товар с параметрами")
        .unwrap();
    if let Some(item) = db.catalog_item_mut("Номенклатура", &item_ref.key) {
        let mut row = TabularRow::new();
        row.insert("ИмяПараметра".into(), Value::String("П1".into()));
        item.tabular_rows_mut("Параметры").push(row);
    }
    let direct = execute(
        &db,
        "ВЫБРАТЬ ИмяПараметра ИЗ Справочник.Номенклатура.Параметры",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(direct.rows, vec![vec![Value::String("П1".into())]]);
    let aggregate = execute(
        &db,
        "ВЫБРАТЬ КОЛИЧЕСТВО(Н.Параметры.ИмяПараметра) КАК Всего \
         ИЗ Справочник.Номенклатура КАК Н",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(aggregate.rows, vec![vec![Value::Number(1.0)]]);
}

#[test]
fn ref_type_operator_matches_reference_kind_and_object() {
    let db = demo_db();
    // Every tabular row's `Номенклатура` is a catalog reference.
    let rows = execute(
        &db,
        "ВЫБРАТЬ Т.Номенклатура КАК Н ИЗ Заказы.Товары КАК Т \
         ГДЕ Т.Номенклатура ССЫЛКА Справочник.Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(rows.rows.len(), 3);
    // Whole-kind form (`Справочник`) matches as well.
    let kind_only = execute(
        &db,
        "ВЫБРАТЬ КОЛИЧЕСТВО(*) КАК К ИЗ Заказы.Товары КАК Т \
         ГДЕ Т.Номенклатура ССЫЛКА Справочник",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(kind_only.rows, vec![vec![Value::Number(3.0)]]);
    // A different object/kind, negation and a non-reference value.
    let none = execute(
        &db,
        "ВЫБРАТЬ Т.Номенклатура КАК Н ИЗ Заказы.Товары КАК Т \
         ГДЕ Т.Номенклатура ССЫЛКА Документ.Заказы",
        &params(&[]),
    )
    .unwrap();
    assert!(none.rows.is_empty());
    let negated = execute(
        &db,
        "ВЫБРАТЬ КОЛИЧЕСТВО(*) КАК К ИЗ Заказы.Товары КАК Т \
         ГДЕ НЕ Т.Номенклатура ССЫЛКА Документ.Заказы",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(negated.rows, vec![vec![Value::Number(3.0)]]);
    let scalar = execute(
        &db,
        "ВЫБРАТЬ ВЫБОР КОГДА 1 ССЫЛКА Справочник.Номенклатура ТОГДА \"да\" ИНАЧЕ \"нет\" КОНЕЦ КАК Р",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(scalar.rows, vec![vec![Value::String("нет".into())]]);
    // NULL never matches.
    let null = execute(
        &db,
        "ВЫБРАТЬ ВЫБОР КОГДА NULL ССЫЛКА Справочник.Номенклатура ТОГДА 1 ИНАЧЕ 0 КОНЕЦ КАК Р",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(null.rows, vec![vec![Value::Number(0.0)]]);
}
