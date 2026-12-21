//! Tests for the standard library additions kept separate from `interp.rs`.

use super::{parse_module, run_module};
use crate::core::Value;

#[test]
fn routine_directives_are_parsed() {
    let module = parse_module(
        "&НаКлиенте\nПроцедура Клиент()\nКонецПроцедуры\n&НаСервереБезКонтекста\nФункция Сервер()\nВозврат 1;\nКонецФункции\nПроцедура Без()\nКонецПроцедуры",
    )
    .expect("parse module");
    assert_eq!(
        module.functions[0].directive,
        Some(super::ast::RoutineDirective::Client)
    );
    assert_eq!(
        module.functions[1].directive,
        Some(super::ast::RoutineDirective::ServerNoContext)
    );
    assert_eq!(module.functions[2].directive, None);
}

#[test]
fn client_call_of_server_routine_switches_and_restores_context() {
    let module = parse_module(
        "&НаКлиенте\nПроцедура Клиент()\n\tСообщить(Сервер());\nКонецПроцедуры\n&НаСервере\nФункция Сервер()\n\tВозврат 42;\nКонецФункции\nКлиент();",
    )
    .expect("parse module");
    let mut interp = super::Interp::new();
    interp.set_context(super::ast::RoutineDirective::Client);
    interp.run(&module).expect("run module");
    assert_eq!(interp.output, vec!["42".to_string()]);
    assert_eq!(
        interp.context(),
        super::ast::RoutineDirective::Client,
        "client context restored after the server call"
    );
}

#[test]
fn server_cannot_call_client_routine() {
    let module = parse_module(
        "&НаСервере\nПроцедура Сервер()\n\tКлиент();\nКонецПроцедуры\n&НаКлиенте\nПроцедура Клиент()\nКонецПроцедуры\nСервер();",
    )
    .expect("parse module");
    let mut interp = super::Interp::new();
    interp.set_context(super::ast::RoutineDirective::Server);
    let err = interp.run(&module).unwrap_err();
    match err {
        super::LangError::Runtime(message) => {
            assert!(message.contains("клиентская"), "{}", message)
        }
        other => panic!("unexpected error: {:?}", other),
    }
}

#[test]
fn xml_serialization_and_number_in_words() {
    let res = run_module(
        r#"С = XMLСтрока("Текст");
        Ч = XMLСтрока(123.5);
        Ц = XMLСтрока(100);
        Б = XMLСтрока(Истина);
        Н = XMLСтрока(Неопределено);
        Д = XMLСтрока(Дата(2026, 12, 16));
        В1 = XMLЗначение("Число", "123.5");
        В2 = XMLЗначение("Булево", "true");
        В3 = XMLЗначение("Строка", "abc");
        В4 = XMLЗначение("Дата", "2026-12-16T18:30:05");
        В5 = XMLЗначение("НетТипа", "x");
        П0 = ЧислоПрописью(0);
        П1 = ЧислоПрописью(1);
        П12 = ЧислоПрописью(12);
        П21 = ЧислоПрописью(21);
        П111 = ЧислоПрописью(111);
        П1002 = ЧислоПрописью(1002);
        ПБольшое = ЧислоПрописью(1234567);
        ПМинус = ЧислоПрописью(-5);
        ПДробь = ЧислоПрописью(42.9);
        "#,
    )
    .expect("run stdlib module");

    assert_eq!(res.globals["с"], Value::String("Текст".into()));
    assert_eq!(res.globals["ч"], Value::String("123.5".into()));
    assert_eq!(res.globals["ц"], Value::String("100".into()));
    assert_eq!(res.globals["б"], Value::String("true".into()));
    assert_eq!(res.globals["н"], Value::String(String::new()));
    assert_eq!(res.globals["д"], Value::String("2026-12-16T00:00:00".into()));
    assert_eq!(res.globals["в1"], Value::Number(123.5));
    assert_eq!(res.globals["в2"], Value::Bool(true));
    assert_eq!(res.globals["в3"], Value::String("abc".into()));
    assert_eq!(res.globals["в4"], Value::Date("16.12.2026 18:30:05".into()));
    assert_eq!(res.globals["в5"], Value::Undefined);
    assert_eq!(res.globals["п0"], Value::String("ноль".into()));
    assert_eq!(res.globals["п1"], Value::String("один".into()));
    assert_eq!(res.globals["п12"], Value::String("двенадцать".into()));
    assert_eq!(res.globals["п21"], Value::String("двадцать один".into()));
    assert_eq!(res.globals["п111"], Value::String("сто одиннадцать".into()));
    assert_eq!(res.globals["п1002"], Value::String("одна тысяча два".into()));
    assert_eq!(
        res.globals["пбольшое"],
        Value::String(
            "один миллион двести тридцать четыре тысячи пятьсот шестьдесят семь".into()
        )
    );
    assert_eq!(res.globals["пминус"], Value::String("минус пять".into()));
    assert_eq!(res.globals["пдробь"], Value::String("сорок два".into()));
}

#[test]
fn await_expressions_and_async_marker() {
    let module = parse_module(
        "Асинх Функция Данные()\n\tВозврат Ждать 2 + 3;\nКонецФункции\nПроцедура Обычная()\nКонецПроцедуры",
    )
    .expect("parse module");
    assert!(module.functions[0].is_async);
    assert!(!module.functions[1].is_async);
    assert!(matches!(
        module.functions[0].body[0],
        super::ast::Stmt::Located(_, _)
    ));

    let result = run_module(
        "Асинх Функция Данные()\n\tВозврат Ждать 2 + 3;\nКонецФункции\nРезультат = Данные();",
    )
    .expect("run module");
    assert_eq!(result.globals["результат"], Value::Number(5.0));

    let result = run_module(
        "Функция Значение()\n\tВозврат 7;\nКонецФункции\nРезультат = Ждать Значение();",
    )
    .expect("run module");
    assert_eq!(result.globals["результат"], Value::Number(7.0));
}

#[test]
fn trace_records_statements_lines_and_locals() {
    let trace = super::trace_module(
        "А = 1;\nПроцедура Удвоить(Значение)\n\tРезультат = Значение * 2;\n\tВозврат Результат;\nКонецПроцедуры\nБ = Удвоить(А);",
    )
    .expect("trace module");

    assert!(!trace.is_empty());
    assert_eq!(trace.entries[0].line, 1);
    assert_eq!(trace.entries[0].routine, None);
    assert_eq!(trace.entries[0].depth, 0);

    let inside: Vec<&super::TraceEntry> = trace
        .entries
        .iter()
        .filter(|e| e.routine.as_deref() == Some("Удвоить"))
        .collect();
    assert!(inside.len() >= 2, "{:?}", trace);
    assert_eq!(inside[0].depth, 1);
    assert_eq!(
        inside[0].locals.get("значение"),
        Some(&Value::Number(1.0))
    );

    assert_eq!(trace.lines().first(), Some(&1));
    assert!(trace.lines().contains(&6));
    assert!(!trace.at_line(3).is_empty());
    assert!(trace.at_line(99).is_empty());
    assert!(trace.entry(0).is_some());
    assert!(trace.entry(10_000).is_none());
}

#[test]
fn string_utility_functions() {
    let res = run_module(
        r#"Стр = "первая" + Символ(10) + "вторая" + Символ(10) + "третья";
        Строка2 = СтрПолучитьСтроку(Стр, 2);
        Строка0 = СтрПолучитьСтроку(Стр, 0);
        Строка9 = СтрПолучитьСтроку(Стр, 9);
        Кол = СтрЧислоВхождений("абаба", "аб");
        КолПусто = СтрЧислоВхождений("абаба", "");
        Нач = СтрНачинаетсяС("Товар", "Тов");
        НачНет = СтрНачинаетсяС("Товар", "вар");
        Кон = СтрЗаканчиваетсяНа("Товар", "вар");
        КонНет = СтрЗаканчиваетсяНа("Товар", "Тов");
        Пусто = ПустаяСтрока("   ");
        НеПусто = ПустаяСтрока(" x ");
        Буква = Символ(65);
        НетБуквы = Символ(1114112);
        "#,
    )
    .expect("run stdlib module");

    assert_eq!(res.globals["строка2"], Value::String("вторая".into()));
    assert_eq!(res.globals["строка0"], Value::String(String::new()));
    assert_eq!(res.globals["строка9"], Value::String(String::new()));
    assert_eq!(res.globals["кол"], Value::Number(2.0));
    assert_eq!(res.globals["колпусто"], Value::Number(0.0));
    assert_eq!(res.globals["нач"], Value::Bool(true));
    assert_eq!(res.globals["начнет"], Value::Bool(false));
    assert_eq!(res.globals["кон"], Value::Bool(true));
    assert_eq!(res.globals["коннет"], Value::Bool(false));
    assert_eq!(res.globals["пусто"], Value::Bool(true));
    assert_eq!(res.globals["непусто"], Value::Bool(false));
    assert_eq!(res.globals["буква"], Value::String("A".into()));
    assert_eq!(res.globals["нетбуквы"], Value::String(String::new()));
}
