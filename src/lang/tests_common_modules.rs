//! Common module (общий модуль) loading and execution tests.

use super::{
    parse_module, run_module, run_module_with_db, run_module_with_db_mut, DocumentEvent,
    FormEvent, FormEventInput, Interp, LangError,
};
use crate::core::{CatalogItem, Db, DocumentObject, Value};
use crate::meta::demo::demo_configuration;
use crate::meta::{CommonModule, ObjectKind};
use std::collections::BTreeMap;

fn module(name: &str, source: &str) -> CommonModule {
    CommonModule {
        name: name.into(),
        synonym: name.into(),
        server: true,
        module: source.into(),
        ..Default::default()
    }
}

fn db_with(modules: &[(&str, &str)]) -> Db {
    let mut config = demo_configuration();
    config.common_modules = modules
        .iter()
        .map(|(name, source)| module(name, source))
        .collect();
    Db::new(config)
}

#[test]
fn calls_common_module_functions_defaults_and_module_vars() {
    let db = db_with(&[(
        "ОбщегоНазначения",
        r#"
        Перем Счетчик;
        Функция Увеличить(Знач Шаг = 1) Экспорт
            Счетчик = Счетчик + Шаг;
            Возврат Счетчик;
        КонецФункции
        Процедура Сбросить() Экспорт
            Счетчик = 0;
        КонецПроцедуры
        "#,
    )]);
    assert!(db.config.common_module("общегоназначения").is_some());
    let res = run_module_with_db(
        &db,
        r#"
        ОбщегоНазначения.Сбросить();
        Сообщить(ОбщегоНазначения.Увеличить());
        Сообщить(общегоназначения.Увеличить(5));
        ОбщегоНазначения.Сбросить();
        Сообщить(ОбщегоНазначения.Увеличить(2));
        "#,
    )
    .unwrap();
    assert_eq!(res.output, vec!["1", "6", "2"]);
}

#[test]
fn nested_common_module_calls_recursion_and_private_helpers() {
    let db = db_with(&[
        (
            "МодульА",
            r#"
            Функция Вспомогательная(Х)
                Возврат Х + 1;
            КонецФункции
            Функция Факториал(Н) Экспорт
                Если Н <= 1 Тогда
                    Возврат Вспомогательная(0);
                КонецЕсли;
                Возврат Н * Факториал(Н - 1);
            КонецФункции
            Функция ЧерезБ(Н) Экспорт
                Возврат МодульБ.Удвоить(Факториал(Н));
            КонецФункции
            "#,
        ),
        (
            "МодульБ",
            r#"
            Функция Удвоить(Х) Экспорт
                Возврат Х * 2;
            КонецФункции
            "#,
        ),
    ]);
    let res = run_module_with_db(
        &db,
        r#"
        Сообщить(МодульА.Факториал(5));
        Сообщить(МодульА.ЧерезБ(3));
        "#,
    )
    .unwrap();
    assert_eq!(res.output, vec!["120", "12"]);
}

#[test]
fn common_module_errors_are_clear() {
    let db = db_with(&[(
        "Модуль",
        r#"
        Функция Приватная() Экспорт
            Возврат 1;
        КонецФункции
        Функция Секрет()
            Возврат 2;
        КонецФункции
        "#,
    )]);
    let err = run_module_with_db(&db, "Сообщить(Модуль.Секрет());").unwrap_err();
    assert!(
        matches!(err, LangError::Runtime(ref m) if m.contains("не экспортирована")),
        "{:?}",
        err
    );
    let err = run_module_with_db(&db, "Сообщить(Модуль.НетТакой());").unwrap_err();
    assert!(
        matches!(err, LangError::Runtime(ref m) if m.contains("не найдена")),
        "{:?}",
        err
    );
    let err = run_module_with_db(&db, "Сообщить(НетМодуля.Функция());").unwrap_err();
    assert!(
        matches!(err, LangError::Runtime(ref m) if m.contains("общий модуль не найден")),
        "{:?}",
        err
    );
    // Without a DB context a qualified identifier cannot resolve to a module.
    let err = run_module("Сообщить(Модуль.Приватная());").unwrap_err();
    assert!(
        matches!(err, LangError::Runtime(ref m) if m.contains("общий модуль не найден")),
        "{:?}",
        err
    );
}

#[test]
fn common_module_parse_error_is_reported_at_call() {
    let db = db_with(&[("ПлохойМодуль", "Функция Сломано( Экспорт")]);
    let err = run_module_with_db(&db, "Сообщить(ПлохойМодуль.Сломано());").unwrap_err();
    assert!(
        matches!(err, LangError::Runtime(ref m) if m.contains("ошибка разбора общего модуля")),
        "{:?}",
        err
    );
}

#[test]
fn exceptions_and_error_description_propagate_through_common_modules() {
    let db = db_with(&[(
        "Модуль",
        r#"
        Процедура Упасть(Текст) Экспорт
            ВызватьИсключение Текст;
        КонецПроцедуры
        "#,
    )]);
    let res = run_module_with_db(
        &db,
        r#"
        Попытка
            Модуль.Упасть("сбой в модуле");
        Исключение
            Сообщить(ОписаниеОшибки());
        КонецПопытки;
        "#,
    )
    .unwrap();
    assert_eq!(res.output, vec!["сбой в модуле"]);
}

#[test]
fn common_module_directives_respect_server_context() {
    let db = db_with(&[(
        "Модуль",
        r#"
        &НаСервере
        Функция Серверная() Экспорт
            Возврат 2;
        КонецФункции
        &НаКлиенте
        Функция Клиентская() Экспорт
            Возврат 1;
        КонецФункции
        Функция Плохая() Экспорт
            Возврат Клиентская();
        КонецФункции
        "#,
    )]);
    let res = run_module_with_db(&db, "Сообщить(Модуль.Серверная());").unwrap();
    assert_eq!(res.output, vec!["2"]);
    for source in ["Сообщить(Модуль.Клиентская());", "Сообщить(Модуль.Плохая());"] {
        let err = run_module_with_db(&db, source).unwrap_err();
        assert!(
            matches!(err, LangError::Runtime(ref m) if m.contains("клиентская")),
            "{:?}",
            err
        );
    }
    // From an explicitly client context calling a server routine is allowed
    // and the client context is restored afterwards.
    let module = parse_module("Сообщить(Модуль.Серверная());").unwrap();
    let mut interp = Interp::new();
    interp.set_context(super::ast::RoutineDirective::Client);
    interp.run_with_db(&db, &module).unwrap();
    assert_eq!(interp.output, vec!["2"]);
    assert_eq!(interp.context(), super::ast::RoutineDirective::Client);
}

#[test]
fn document_event_can_call_common_module() {
    let mut db = db_with(&[(
        "ОбщегоНазначения",
        r#"
        Функция Описание() Экспорт
            Возврат "из общего модуля";
        КонецФункции
        "#,
    )]);
    let doc = DocumentObject::default();
    let source = r#"
    Процедура ПередЗаписью(Отказ)
        ЭтотОбъект.Комментарий = ОбщегоНазначения.Описание();
    КонецПроцедуры
    "#;
    let outcome = Interp::run_document_event(
        &mut db,
        "Заказы",
        &doc,
        source,
        DocumentEvent::BeforeWrite,
    )
    .unwrap();
    assert!(!outcome.cancel);
    assert_eq!(
        outcome.document.attrs.get("Комментарий"),
        Some(&Value::String("из общего модуля".into()))
    );
}

#[test]
fn form_event_can_call_common_module() {
    let db = db_with(&[(
        "ОбщегоНазначения",
        r#"
        Функция Суффикс() Экспорт
            Возврат ":общий";
        КонецФункции
        "#,
    )]);
    let input = FormEventInput {
        object_kind: ObjectKind::Catalog,
        object_name: "Номенклатура".into(),
        document: None,
        catalog: Some(CatalogItem {
            code: "000000001".into(),
            description: "Товар".into(),
            attrs: BTreeMap::new(),
            marked: false,
            tabular: BTreeMap::new(),
        }),
        variables: BTreeMap::new(),
    };
    let module = r#"
    &НаСервере
    Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
        Объект.Наименование = Объект.Наименование + ОбщегоНазначения.Суффикс();
    КонецПроцедуры
    "#;
    let outcome = Interp::run_form_event(&db, input, module, FormEvent::CreateAtServer).unwrap();
    assert_eq!(outcome.catalog.unwrap().description, "Товар:общий");
}

#[test]
fn common_module_works_with_read_only_and_mutable_db_runners() {
    let db = db_with(&[(
        "Модуль",
        r#"
        Функция Сумма(А, Б) Экспорт
            Возврат А + Б;
        КонецФункции
        "#,
    )]);
    let res = run_module_with_db(&db, "Сообщить(Модуль.Сумма(2, 3));").unwrap();
    assert_eq!(res.output, vec!["5"]);

    let mut writable = db_with(&[(
        "Модуль",
        r#"
        Процедура СоздатьТовар(Имя) Экспорт
            Эл = Справочники.Номенклатура.СоздатьЭлемент();
            Эл.Наименование = Имя;
            Эл.Записать();
        КонецПроцедуры
        "#,
    )]);
    run_module_with_db_mut(&mut writable, "Модуль.СоздатьТовар(\"Через модуль\");").unwrap();
    assert!(writable
        .catalog_items("Номенклатура")
        .iter()
        .any(|item| item.description == "Через модуль"));
}


#[test]
fn apply_config_merge_keeps_base_and_applies_model_common_modules() {
    use crate::apply_config::{apply_model_merged, apply_to_db};
    use crate::designer::model::ConfigModel;

    let mut base = demo_configuration();
    base.common_modules.push(module("БазовыйМодуль", "Функция Б() Экспорт\nВозврат 1;\nКонецФункции"));
    let mut db = Db::new(base);
    let mut overlay = ConfigModel::new("Проект", "Проект");
    overlay.common_modules.push(module(
        "МодульПроекта",
        "Функция П() Экспорт\nВозврат 2;\nКонецФункции",
    ));
    apply_model_merged(&overlay, &mut db).unwrap();
    assert!(db.common_module("БазовыйМодуль").is_some());
    assert!(db.common_module("МодульПроекта").is_some());

    let mut full_db = Db::new(demo_configuration());
    apply_to_db(&overlay, &mut full_db).unwrap();
    assert!(full_db.common_module("МодульПроекта").is_some());
    let res = run_module_with_db(&full_db, "Сообщить(МодульПроекта.П());").unwrap();
    assert_eq!(res.output, vec!["2"]);
}

#[test]
fn parser_supports_adjacent_string_literals_and_12_digit_dates() {
    let res = run_module(
        r#"
        Сообщить("часть1"
        "часть2");
        Д = '000101010000';
        Сообщить(Строка(Д));
        "#,
    )
    .unwrap();
    assert_eq!(res.output, vec!["часть1часть2", "01.01.0001 00:00:00"]);
}

#[test]
fn common_module_platform_helpers() {
    let db = db_with(&[]);
    let res = run_module_with_db(
        &db,
        r#"
        С = Новый Структура("А, Б", 1, 2);
        Сообщить(Строка(СвойствоСтруктуры(С, "Б")));
        Сообщить(Base64Строка(ПолучитьДвоичныеДанныеИзСтроки("hello")));
        Сообщить(ПолучитьСтрокуИзДвоичныхДанных(ПолучитьДвоичныеДанныеИзBase64Строки("aGVsbG8=")));
        Сообщить(Строка(Вычислить("2 + 3 * 4")));
        JSON = ПрочитатьJSON("{""a"":1,""b"":[true,""x""]}");
        Сообщить(Строка(JSON.a));
        Сообщить(ЗаписатьJSON(JSON));
        Сообщить(Строка(ТекущаяУниверсальнаяДатаВМиллисекундах() > 0));
        Сообщить(Строка(Метаданные.Имя = "Учёт"));
        Сообщить(Строка(ПараметрыСеанса.НекийПараметр = Неопределено));
        Сообщить(Строка(Найти(Новый Массив(1, 2, 3), 2)));
        Сообщить(ЧислоИзШестнадцатеричнойСтроки("FF"));
        "#,
    )
    .unwrap();
    assert_eq!(
        res.output,
        vec![
            "2",
            "aGVsbG8=",
            "hello",
            "14",
            "1",
            "{\"a\":1,\"b\":[true,\"x\"]}",
            "Да",
            "Да",
            "Да",
            "1",
            "255",
        ]
    );
}
