//! Integration tests: document object modules (`ПередЗаписью`, `ПриЗаписи`,
//! `ОбработкаПроведения`) executed by `Db` on write and posting.
//!
//! Module sources are synthetic: the real demo infobase has no modules in
//! `CONFIG`, so they are attached with `Db::set_document_module` (extraction
//! from `CONFIG` is a later slice).

use crate::core::{Db, DbError, DocumentObject, PostingRule, TabularRow, Value};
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

/// New `Заказы` document with one `Товары` row per `(количество, цена)` pair
/// and a catalog item to reference from them.
fn doc_with_rows(db: &mut Db, rows: &[(f64, f64)]) -> DocumentObject {
    let nom = db
        .create_catalog_item("Номенклатура", "", "Демо-товар")
        .unwrap();
    let mut doc = db.new_document("Заказы").unwrap();
    doc.date = "15.12.2026 13:19:13".into();
    for (qty, price) in rows {
        let mut row = TabularRow::new();
        row.insert("Номенклатура".into(), Value::Ref(nom.clone()));
        row.insert("Цена".into(), Value::Number(*price));
        row.insert("Количество".into(), Value::Number(*qty));
        row.insert("Скидка".into(), Value::Number(0.0));
        row.insert("Сумма".into(), Value::Number(0.0));
        doc.tabular_rows_mut("Товары").push(row);
    }
    doc
}

#[test]
fn before_write_changes_are_persisted() {
    let mut db = demo_db();
    db.set_document_module(
        "Заказы",
        r#"
        Процедура ПередЗаписью(Отказ)
            ЭтотОбъект.Дата = '20260101120000';
            ЭтотОбъект.Комментарий = "Изменено модулем";
        КонецПроцедуры
        "#,
    );
    let doc = doc_with_rows(&mut db, &[(2.0, 100.0)]);
    let number = db.save_document("Заказы", doc).unwrap();
    assert_eq!(number, "00000001");
    let stored = db.document("Заказы", &number).unwrap();
    assert_eq!(stored.date, "01.01.2026 12:00:00");
    assert_eq!(
        stored.attrs.get("Комментарий"),
        Some(&Value::String("Изменено модулем".into()))
    );
}

#[test]
fn before_write_cancel_leaves_db_unchanged() {
    let mut db = demo_db();
    db.set_document_module(
        "Заказы",
        r#"
        Процедура ПередЗаписью(Отказ)
            Отказ = Истина;
        КонецПроцедуры
        "#,
    );
    let doc = doc_with_rows(&mut db, &[(1.0, 10.0)]);
    let err = db.save_document("Заказы", doc).unwrap_err();
    assert!(matches!(err, DbError::WriteCancelled(_)));
    assert!(db.documents("Заказы").is_empty());

    // A cancelled write does not consume the auto-number counter.
    db.clear_document_module("Заказы");
    let doc = doc_with_rows(&mut db, &[(1.0, 10.0)]);
    assert_eq!(db.save_document("Заказы", doc).unwrap(), "00000001");
}

#[test]
fn on_write_runs_after_persist_cannot_cancel_or_change() {
    let mut db = demo_db();
    db.set_document_module(
        "Заказы",
        r#"
        Процедура ПриЗаписи(Отказ)
            Если ЭтотОбъект.Номер = "" Тогда
                ВызватьИсключение "номер не заполнен";
            КонецЕсли;
            Запрос = Новый Запрос;
            Запрос.Текст = "ВЫБРАТЬ Номер ИЗ Заказы ГДЕ Номер = &Н";
            Запрос.УстановитьПараметр("Н", ЭтотОбъект.Номер);
            Если Запрос.Выполнить().Пустой() Тогда
                ВызватьИсключение "документ ещё не записан";
            КонецЕсли;
            ЭтотОбъект.Комментарий = "ПриЗаписи";
            Отказ = Истина;
        КонецПроцедуры
        "#,
    );
    let mut doc = doc_with_rows(&mut db, &[(1.0, 10.0)]);
    doc.attrs
        .insert("Комментарий".into(), Value::String("До".into()));
    let number = db.save_document("Заказы", doc).unwrap();
    let stored = db.document("Заказы", &number).unwrap();
    // ПриЗаписи saw the persisted object (the query would have raised
    // otherwise), but its changes are not written back and it cannot cancel.
    assert_eq!(
        stored.attrs.get("Комментарий"),
        Some(&Value::String("До".into()))
    );
    assert!(!stored.posted);
}

#[test]
fn posting_handler_updates_document_and_posts() {
    let mut db = demo_db();
    db.set_document_module(
        "Заказы",
        r#"
        Процедура ОбработкаПроведения(Отказ)
            ЭтотОбъект.Комментарий = "Проведён " + ЭтотОбъект.Номер;
            Для Каждого Стр Из ЭтотОбъект.Товары Цикл
                Стр.Количество = Стр.Количество * 2;
            КонецЦикла;
        КонецПроцедуры
        "#,
    );
    let doc = doc_with_rows(&mut db, &[(2.0, 100.0)]);
    let number = db.save_document("Заказы", doc).unwrap();
    db.post_document("Заказы", &number).unwrap();
    let stored = db.document("Заказы", &number).unwrap();
    assert!(stored.posted);
    assert_eq!(
        stored.attrs.get("Комментарий"),
        Some(&Value::String("Проведён 00000001".into()))
    );
    assert_eq!(
        stored.tabular_rows("Товары")[0].get("Количество"),
        Some(&Value::Number(4.0))
    );
    // Posting rules run after the handler and see its changes.
    assert_eq!(db.register_movements("ОстаткиТоваров").len(), 1);
    assert_eq!(db.register_balance("ОстаткиТоваров").unwrap()[0].1, 4.0);
}

#[test]
fn posting_cancel_keeps_document_unposted() {
    let mut db = demo_db();
    db.set_document_module(
        "Заказы",
        r#"
        Процедура ОбработкаПроведения(Отказ)
            ЭтотОбъект.Комментарий = "не должно сохраниться";
            Отказ = Истина;
        КонецПроцедуры
        "#,
    );
    let mut doc = doc_with_rows(&mut db, &[(2.0, 100.0)]);
    doc.attrs
        .insert("Комментарий".into(), Value::String("Исходный".into()));
    let number = db.save_document("Заказы", doc).unwrap();
    let err = db.post_document("Заказы", &number).unwrap_err();
    assert!(matches!(err, DbError::PostingCancelled(_)));
    let stored = db.document("Заказы", &number).unwrap();
    assert!(!stored.posted);
    // Changes made before Отказ are discarded with the cancelled posting.
    assert_eq!(
        stored.attrs.get("Комментарий"),
        Some(&Value::String("Исходный".into()))
    );
    assert!(db.register_movements("ОстаткиТоваров").is_empty());

    // Posting works normally once the module no longer cancels it.
    db.clear_document_module("Заказы");
    db.post_document("Заказы", &number).unwrap();
    assert!(db.document("Заказы", &number).unwrap().posted);
    assert_eq!(db.register_movements("ОстаткиТоваров").len(), 1);
}

#[test]
fn before_write_iterates_tabular_section_and_accumulates() {
    let mut db = demo_db();
    db.set_document_module(
        "Заказы",
        r#"
        Процедура ПередЗаписью(Отказ)
            Итог = 0;
            Для Каждого СтрТЧ Из ЭтотОбъект.Товары Цикл
                СтрТЧ.Сумма = СтрТЧ.Цена * СтрТЧ.Количество;
                Итог = Итог + СтрТЧ.Сумма;
            КонецЦикла;
            ЭтотОбъект.Комментарий = "Итог: " + Строка(Итог);
        КонецПроцедуры
        "#,
    );
    let doc = doc_with_rows(&mut db, &[(3.0, 150.0), (2.0, 100.0)]);
    let number = db.save_document("Заказы", doc).unwrap();
    let stored = db.document("Заказы", &number).unwrap();
    assert_eq!(
        stored.tabular_rows("Товары")[0].get("Сумма"),
        Some(&Value::Number(450.0))
    );
    assert_eq!(
        stored.tabular_rows("Товары")[1].get("Сумма"),
        Some(&Value::Number(200.0))
    );
    assert_eq!(
        stored.attrs.get("Комментарий"),
        Some(&Value::String("Итог: 650".into()))
    );
}

#[test]
fn handler_error_propagates_with_handler_name() {
    let mut db = demo_db();
    db.set_document_module(
        "Заказы",
        r#"
        Процедура ПередЗаписью(Отказ)
            ВызватьИсключение "boom";
        КонецПроцедуры
        "#,
    );
    let doc = doc_with_rows(&mut db, &[(1.0, 1.0)]);
    let err = db.save_document("Заказы", doc).unwrap_err();
    match err {
        DbError::Module(msg) => {
            assert!(msg.contains("ПередЗаписью"), "handler name missing: {}", msg);
            assert!(msg.contains("boom"), "cause missing: {}", msg);
        }
        other => panic!("expected a module error, got {:?}", other),
    }
    assert!(db.documents("Заказы").is_empty());
}

#[test]
fn module_parse_error_includes_handler_and_line() {
    let mut db = demo_db();
    db.set_document_module(
        "Заказы",
        "Процедура ПередЗаписью(Отказ)\n    Если Тогда\n    КонецЕсли;\nКонецПроцедуры",
    );
    let doc = doc_with_rows(&mut db, &[(1.0, 1.0)]);
    let err = db.save_document("Заказы", doc).unwrap_err();
    let DbError::Module(msg) = err else {
        panic!("expected a module error");
    };
    assert!(msg.contains("ПередЗаписью"), "handler name missing: {}", msg);
    assert!(msg.contains("line 2"), "line info missing: {}", msg);
}

#[test]
fn no_module_keeps_plain_write_and_post() {
    let mut db = demo_db();
    assert!(db.document_module("Заказы").is_none());
    let doc = doc_with_rows(&mut db, &[(2.0, 100.0)]);
    let number = db.save_document("Заказы", doc).unwrap();
    db.post_document("Заказы", &number).unwrap();
    assert!(db.document("Заказы", &number).unwrap().posted);
    assert_eq!(db.register_movements("ОстаткиТоваров").len(), 1);

    // An empty source counts as no module attached.
    db.set_document_module("Заказы", "   ");
    assert_eq!(db.document_module("Заказы"), Some("   "));
    let doc2 = doc_with_rows(&mut db, &[(1.0, 50.0)]);
    assert_eq!(db.save_document("Заказы", doc2).unwrap(), "00000002");

    db.clear_document_module("Заказы");
    assert!(db.document_module("Заказы").is_none());
}

#[test]
fn english_handler_and_parameter_names() {
    let mut db = demo_db();
    db.set_document_module(
        "Заказы",
        r#"
        Procedure BeforeWrite(Cancel)
            ThisObject.Комментарий = "EN";
            Cancel = True;
        EndProcedure
        "#,
    );
    let doc = doc_with_rows(&mut db, &[(1.0, 1.0)]);
    let err = db.save_document("Заказы", doc).unwrap_err();
    assert!(matches!(err, DbError::WriteCancelled(_)));

    db.set_document_module(
        "Заказы",
        r#"
        Procedure BeforeWrite(Cancel)
            ThisObject.Комментарий = "EN";
        EndProcedure
        "#,
    );
    let doc = doc_with_rows(&mut db, &[(1.0, 1.0)]);
    let number = db.save_document("Заказы", doc).unwrap();
    assert_eq!(
        db.document("Заказы", &number)
            .unwrap()
            .attrs
            .get("Комментарий"),
        Some(&Value::String("EN".into()))
    );
}
