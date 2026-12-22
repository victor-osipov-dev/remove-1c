//! Tests for managed-form globals and modeled form objects added in W25-B:
//! `ИмяФормы`, `ЭтаФорма`/`ThisForm`, `Элементы`/`ЭлементыФормы`, `Команды`,
//! `Реквизиты`, `Параметры`, client notifications/questions/idle handlers and
//! the public `Interp` form-context API.

use super::{parse_module, run_module, Interp};
use crate::core::Value;

#[test]
fn default_form_context_runs_without_binding() {
    let res = run_module(
        r#"
        Сообщить("[" + ИмяФормы + "]");
        ЭтаФорма.Заголовок = "Заголовок формы";
        Элементы.ПолеВвода.Видимость = Ложь;
        Элементы.ПолеВвода.Заголовок = "Поле";
        Элементы.ПолеВвода.Доступность = Истина;
        Элементы.ПолеВвода.ТолькоПросмотр = Истина;
        Элементы.ПолеВвода.ПутьКДанным = "Объект.Поле";
        Элементы.ПолеВвода.Значение = 5;
        Сообщить(ЭтаФорма.Заголовок);
        Сообщить(Строка(Элементы.ПолеВвода.Видимость) + "|" + Элементы.ПолеВвода.Заголовок + "|" + Строка(Элементы.ПолеВвода.Значение) + "|" + Элементы.ПолеВвода.ПутьКДанным);
        Сообщить(Строка(Элементы.ПолеВвода.Доступность) + "|" + Строка(Элементы.ПолеВвода.ТолькоПросмотр));
        "#,
    )
    .unwrap();
    assert_eq!(
        res.output,
        vec![
            "[]",
            "Заголовок формы",
            "Нет|Поле|5|Объект.Поле",
            "Да|Да",
        ]
    );
}

#[test]
fn form_name_and_collections_through_public_api() {
    let mut interp = Interp::new();
    interp.set_form_name("ФормаОтчета");
    interp.set_form_title("Отчет");
    interp.set_form_parameter("Период", Value::String("2026".into()));
    interp.set_form_elements(["Поле1".to_string()]);
    interp.set_form_commands(["Команда1".to_string()]);
    interp.set_form_attributes(["Реквизит1".to_string()]);
    assert_eq!(interp.form_name(), "ФормаОтчета");
    assert_eq!(interp.form_title(), "Отчет");
    assert_eq!(
        interp.form_parameter("период"),
        Some(Value::String("2026".into()))
    );

    interp
        .run(
            &parse_module(
                r#"
                Сообщить(ИмяФормы + "|" + ЭтаФорма.Имя + "|" + ЭтаФорма.ИмяФормы);
                Сообщить(ЭтаФорма.Заголовок + "|" + Параметры.Период + "|" + ЭтаФорма.Параметры.Период);
                Команды.Команда1.Заголовок = "Выполнить";
                Команды.Команда1.Доступность = Ложь;
                Реквизиты.Реквизит1.Значение = 7;
                Сообщить(Команды.Команда1.Заголовок + "|" + Строка(Команды.Команда1.Доступность));
                Сообщить(Строка(Реквизиты.Реквизит1.Значение));
                Параметры.Период = "2027";
                Сообщить(Параметры.Период);
                "#,
            )
            .unwrap(),
        )
        .unwrap();

    assert_eq!(
        interp.output,
        vec![
            "ФормаОтчета|ФормаОтчета|ФормаОтчета",
            "Отчет|2026|2026",
            "Выполнить|Нет",
            "7",
            "2027",
        ]
    );
}

#[test]
fn form_collection_add_buttons_and_removal() {
    let res = run_module(
        r#"
        Панель = ЭлементыФормы.Добавить(Тип("КоманднаяПанель"), "КП");
        Панель.Видимость = Ложь;
        Кнопка = Панель.Кнопки.Добавить("Кнопка1");
        Кнопка.Текст = "Копировать";
        Сообщить(Строка(ТипЗнч(Панель) = Тип("КоманднаяПанель")) + "|" + Строка(Панель.Видимость));
        Сообщить(Строка(Панель.Кнопки.Количество()) + "|" + Кнопка.Текст);
        Панель.Кнопки.Удалить(Кнопка);
        Сообщить(Строка(Панель.Кнопки.Количество()) + "|" + Строка(ТипЗнч(Панель.Кнопки.Найти("Кнопка1"))));
        "#,
    )
    .unwrap();
    assert_eq!(
        res.output,
        vec!["Да|Нет", "1|Копировать", "0|Неопределено"]
    );
}

#[test]
fn form_elements_actions_indexing_and_iteration() {
    let res = run_module(
        r#"
        Элементы.Поле1.Заголовок = "Первое";
        Элементы.Поле2.Заголовок = "Второе";
        Элементы.Поле1.УстановитьДействие("ПриИзменении", "Поле1ПриИзменении");
        Сообщить(Элементы.Поле1.ПолучитьДействие("ПриИзменении"));
        Элементы.Поле1.УстановитьДействие("ПриИзменении", Неопределено);
        Сообщить(ТипЗнч(Элементы.Поле1.ПолучитьДействие("ПриИзменении")));
        Сообщить(Строка(Элементы.Количество()));
        Сообщить(Элементы["Поле1"].Заголовок + "|" + Элементы.Получить(1).Заголовок);
        Для Каждого Эл Из Элементы Цикл
            Сообщить(Эл.Имя + "=" + Эл.Заголовок);
        КонецЦикла;
        "#,
    )
    .unwrap();
    assert_eq!(
        res.output,
        vec![
            "Поле1ПриИзменении",
            "Неопределено",
            "2",
            "Первое|Второе",
            "Поле1=Первое",
            "Поле2=Второе",
        ]
    );
}

#[test]
fn declared_form_items_report_missing_element_command_and_method() {
    let mut interp = Interp::new();
    interp.set_form_elements(["Поле1".to_string()]);
    interp.set_form_commands(["Команда1".to_string()]);

    let err = interp
        .run(&parse_module("Элементы.НетТакого.Видимость = Ложь;").unwrap())
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("элемент формы не найден: НетТакого"),
        "error: {}",
        err
    );

    let err = interp
        .run(&parse_module("Сообщить(Команды.Другая.Заголовок);").unwrap())
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("команда формы не найден: Другая"),
        "error: {}",
        err
    );

    let err = interp
        .run(&parse_module("Элементы.Поле1.НеизвестныйМетод();").unwrap())
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("метод ЭлементФормы.НеизвестныйМетод не поддерживается"),
        "error: {}",
        err
    );

    // `Найти` returns Неопределено for an absent item instead of failing.
    interp
        .run(
            &parse_module("Сообщить(ТипЗнч(Элементы.Найти(\"Нет\")));").unwrap(),
        )
        .unwrap();
    assert_eq!(interp.output, vec!["Неопределено"]);
}

#[test]
fn parameters_global_and_assignment_of_form_parameters() {
    let res = run_module(
        r#"
        Если Параметры.НетКлюча = Неопределено Тогда
            Сообщить("пусто");
        КонецЕсли;
        ЭтаФорма.Параметры = Новый Структура("А", 3);
        Сообщить(Строка(Параметры.А) + "|" + Строка(ЭтаФорма.Параметры.А));
        Параметры.А = 8;
        Сообщить(Строка(Параметры.А));
        "#,
    )
    .unwrap();
    assert_eq!(res.output, vec!["пусто", "3|3", "8"]);
}

#[test]
fn modeled_client_notifications_question_warning_and_idle_handlers() {
    let mut interp = Interp::new();
    interp
        .run(
            &parse_module(
                r#"
                Оповестить("Обновить", 1);
                ОповеститьОбИзменении(Неопределено);
                ПоказатьПредупреждение(Неопределено, "Внимание");
                Сообщить(Строка(ПоказатьВопрос(Неопределено, РежимДиалогаВопрос.ДаНет) = КодВозвратаДиалога.Да));
                ПодключитьОбработчикОжидания("Опрос", 5, Истина);
                "#,
            )
            .unwrap(),
        )
        .unwrap();

    assert_eq!(interp.output, vec!["Внимание", "Да"]);
    let events: Vec<&str> = interp
        .notifications()
        .iter()
        .map(|n| n.event.as_str())
        .collect();
    assert_eq!(
        events,
        vec![
            "Обновить",
            "ОповеститьОбИзменении",
            "ПоказатьПредупреждение",
        ]
    );
    assert_eq!(interp.notifications()[0].data, Value::Number(1.0));
    assert_eq!(interp.idle_handlers().len(), 1);
    assert_eq!(interp.idle_handlers()[0].procedure, "Опрос");
    assert_eq!(interp.idle_handlers()[0].interval, 5.0);
    assert!(interp.idle_handlers()[0].once);

    interp
        .run(&parse_module("ОтключитьОбработчикОжидания(\"Опрос\");").unwrap())
        .unwrap();
    assert!(interp.idle_handlers().is_empty());
    assert_eq!(interp.output, vec!["Внимание", "Да"]);
}
