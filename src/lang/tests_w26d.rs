//! Tests for W26-17 real configuration managed-form blockers:
//! `Свойство("Имя", Переменная)` by-reference output, form globals
//! (`Заголовок`, `УникальныйИдентификатор`, `ВладелецФормы`,
//! `УсловноеОформление`, `ДинамическийСписок`), DCS enums, metadata marker
//! methods/collections and `СообщениеПользователю.Сообщить()`.

use super::{parse_module, run_module, FormContext, Interp};
use crate::core::Value;
use crate::meta::ObjectKind;

#[test]
fn property_method_assigns_output_variable_for_structure_and_parameters() {
    let res = run_module(
        r#"
        С = Новый Структура("А, Б", 1, 2);
        Найдено = С.Свойство("Б", Значение);
        Если Найдено Тогда Сообщить("да") Иначе Сообщить("нет") КонецЕсли;
        Сообщить(Строка(Значение));
        Пропуск = С.Свойство("Нет", Другое);
        Если Пропуск Тогда Сообщить("да") Иначе Сообщить("нет") КонецЕсли;
        Если Другое = Неопределено Тогда Сообщить("пусто") КонецЕсли;
        "#,
    )
    .unwrap();
    assert_eq!(res.output, vec!["да", "2", "нет", "пусто"]);

    let mut interp = Interp::new();
    interp.set_form_parameter("Ключ", Value::Number(7.0));
    interp
        .run(
            &parse_module(
                r#"
                Есть = Параметры.Свойство("Ключ", Значение);
                Если Есть Тогда Сообщить("да") Иначе Сообщить("нет") КонецЕсли;
                Сообщить(Строка(Значение));
                "#,
            )
            .unwrap(),
        )
        .unwrap();
    assert_eq!(interp.output, vec!["да", "7"]);
}

#[test]
fn user_message_send_and_form_globals_uuid_title_owner_enum() {
    let mut interp = Interp::new();
    interp.set_form_name("Форма1");
    interp.set_form_title("Старый заголовок");
    interp
        .run(
            &parse_module(
                r#"
                Сообщение = Новый СообщениеПользователю;
                Сообщение.Текст = "Привет";
                Сообщение.Сообщить();
                Сообщить(Заголовок);
                Заголовок = "Новый заголовок";
                Сообщить(Заголовок);
                Сообщить(Строка(УникальныйИдентификатор));
                Если ВладелецФормы = Неопределено Тогда Сообщить("нет владельца") КонецЕсли;
                Если Строка(ВидСравненияКомпоновкиДанных.Равно) = "Равно" Тогда
                    Сообщить("равно")
                Иначе
                    Сообщить("другое: " + Строка(ВидСравненияКомпоновкиДанных.Равно))
                КонецЕсли;
                "#,
            )
            .unwrap(),
        )
        .unwrap();
    assert!(interp.output.iter().any(|m| m == "Привет"));
    assert!(interp.output.iter().any(|m| m == "Старый заголовок"));
    assert!(interp.output.iter().any(|m| m == "Новый заголовок"));
    assert!(interp
        .output
        .iter()
        .any(|m| m == "00000000-0000-4000-8000-000000000000"));
    assert!(interp.output.iter().any(|m| m == "нет владельца"));
    assert!(interp.output.iter().any(|m| m == "равно"));
    assert_eq!(interp.form_title(), "Новый заголовок");
    assert_eq!(
        interp.form_property("Заголовок"),
        Some(Value::String("Новый заголовок".into()))
    );
}

#[test]
fn conditional_appearance_collection_supports_fields_filters_and_appearance() {
    let res = run_module(
        r#"
        УсловноеОформление.Элементы.Очистить();
        Элемент = УсловноеОформление.Элементы.Добавить();
        ПолеЭлемента = Элемент.Поля.Элементы.Добавить();
        ПолеЭлемента.Поле = Новый ПолеКомпоновкиДанных("Список.Поле");
        ОтборЭлемента = Элемент.Отбор.Элементы.Добавить(Тип("ЭлементОтбораКомпоновкиДанных"));
        ОтборЭлемента.ВидСравнения = ВидСравненияКомпоновкиДанных.Равно;
        ОтборЭлемента.ПравоеЗначение = 1;
        Элемент.Оформление.УстановитьЗначениеПараметра("Текст", "Итоги");
        Сообщить(Строка(УсловноеОформление.Элементы.Количество()));
        Сообщить(Строка(Элемент.Поля.Элементы.Количество()));
        Сообщить(Строка(Элемент.Отбор.Элементы.Количество()));
        "#,
    )
    .unwrap();
    assert_eq!(res.output, vec!["1", "1", "1"]);

    let err = run_module(
        "Э = УсловноеОформление.Элементы.Добавить(); Э.Оформление.НеизвестныйМетод();",
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("ОформлениеЭлементаУсловногоОформления.НеизвестныйМетод не поддерживается"),
        "error: {}",
        err
    );
}

#[test]
fn conditional_appearance_filter_group_supports_nested_elements() {
    let res = run_module(
        r#"
        Элемент = УсловноеОформление.Элементы.Добавить();
        Группа = Элемент.Отбор.Элементы.Добавить(Тип("ГруппаЭлементовОтбораКомпоновкиДанных"));
        Группа.Использование = Истина;
        Группа.ТипГруппы = ТипГруппыЭлементовОтбораКомпоновкиДанных.ГруппаИли;
        Отбор = Группа.Элементы.Добавить(Тип("ЭлементОтбораКомпоновкиДанных"));
        Отбор.Использование = Истина;
        Отбор.ВидСравнения = ВидСравненияКомпоновкиДанных.Равно;
        Сообщить(Строка(Элемент.Отбор.Элементы.Количество()));
        "#,
    )
    .unwrap();
    assert_eq!(res.output, vec!["1"]);
}

#[test]
fn replacing_nested_structure_field_detaches_old_alias() {
    let res = run_module(
        r#"
        Парам = Новый Структура;
        Парам.Вставить("Поле", Новый Структура("Имя", "Список"));
        Владелец = Парам.Поле;
        Парам.Поле = "Элемент_Список";
        Сообщить(Владелец.Имя);
        "#,
    )
    .unwrap();
    assert_eq!(res.output, vec!["Список"]);
}

#[test]
fn completed_application_startup_is_modeled_in_application_settings() {
    let res = run_module(
        r#"Сообщить(Строка(ПараметрыПриложения.Получить("СтандартныеПодсистемы.ЗапускПрограммыЗавершен")));"#,
    )
    .unwrap();
    assert_eq!(res.output, vec!["Да"]);
}

#[test]
fn fill_property_values_on_this_object_updates_form_attributes() {
    let mut interp = Interp::new();
    let mut context = FormContext::new("Форма1");
    context.title = "Заголовок формы".into();
    context.object_name = "Обработка1".into();
    context.object_kind = Some(ObjectKind::DataProcessor);
    context.set_attribute("Поле1", Value::Undefined);
    interp.apply_form_context(&context);
    interp
        .run(
            &parse_module(
                r#"
                Источник = Новый Структура("Поле1, Другое", 5, "x");
                ЗаполнитьЗначенияСвойств(ЭтотОбъект, Источник);
                Сообщить(Строка(Поле1));
                "#,
            )
            .unwrap(),
        )
        .unwrap();
    assert_eq!(interp.output, vec!["5"]);
    assert_eq!(interp.form_property("Поле1"), Some(Value::Number(5.0)));
}

#[test]
fn dynamic_list_attribute_parameters_and_filter_items_are_modeled() {
    let mut interp = Interp::new();
    let mut context = FormContext::new("Форма1");
    context.title = "Список".into();
    context.object_name = "Обработка1".into();
    context.object_kind = Some(ObjectKind::DataProcessor);
    let mut list = std::collections::BTreeMap::new();
    list.insert(
        "\u{1}1c_kind".to_string(),
        Value::String("ДинамическийСписок".into()),
    );
    list.insert("\u{1}1c_name".to_string(), Value::String("Список".into()));
    context.set_attribute("Список", Value::Structure(list));
    interp.apply_form_context(&context);
    interp
        .run(
            &parse_module(
                r#"
                Список.Параметры.УстановитьЗначениеПараметра("Организация", "ООО Тест");
                Сообщить(Строка(Список.Параметры.ПолучитьЗначениеПараметра("Организация")));
                Список.Отбор.Элементы.Очистить();
                Элемент = Список.Отбор.Элементы.Добавить();
                Элемент.ЛевоеЗначение = "Организация";
                Сообщить(Строка(Список.Отбор.Элементы.Количество()));
                "#,
            )
            .unwrap(),
        )
        .unwrap();
    assert_eq!(interp.output, vec!["ООО Тест", "1"]);
}
