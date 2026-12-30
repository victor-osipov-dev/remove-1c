//! Tests for W26-2: managed form context passed from `ObjectForm` into the
//! interpreter (`FormContext`, `run_module_with_db_mut_with_form`), form
//! attributes/parameters/elements/commands, owner object module linking and
//! template lookup bound to the current form object.

use super::{parse_module, run_module_with_db_mut_with_form, FormCommandContext, FormContext, FormElementContext, Interp};
use crate::core::{Db, Value};
use crate::meta::ObjectKind;

fn demo_db() -> Db {
    Db::new(crate::meta::demo::demo_configuration())
}

#[test]
fn form_context_exposes_globals_collections_attributes_and_parameters() {
    let mut db = demo_db();
    let mut context = FormContext::new("ФормаОтчета")
        .with_title("Отчёт продаж")
        .with_object_name("ОтчетПродаж")
        .with_object_kind(ObjectKind::Report);
    context.set_parameter("Период", Value::String("2026".into()));
    context.set_attribute("ВладелецФормы", Value::String("Владелец1".into()));
    context.set_attribute("Отбор", Value::String("старый".into()));
    context.set_attribute("КлючУникальности", Value::String("ключ-1".into()));
    context.set_attribute("XMLНастройки", Value::String("<xml/>".into()));
    context.add_element(FormElementContext {
        name: "Поле1".into(),
        title: "Поле 1".into(),
        kind: "ПолеВвода".into(),
        variant: String::new(),
        data_path: "Отбор".into(),
        visible: true,
        enabled: true,
        read_only: false,
        parent: String::new(),
    });
    context.add_command(FormCommandContext {
        name: "Команда1".into(),
        title: "Выполнить".into(),
        action: "выполнить".into(),
        visible: true,
        enabled: true,
    });

    let source = r#"
    Сообщить(ИмяФормы + "|" + ЭтаФорма.Заголовок + "|" + Параметры.Период);
    Сообщить(ВладелецФормы + "|" + Реквизиты.Отбор.Значение + "|" + КлючУникальности);
    Сообщить(Элементы.Поле1.Заголовок + "|" + Команды.Команда1.Заголовок);
    Отбор = "новый";
    Реквизиты.КлючУникальности.Значение = "ключ-2";
    ЭтаФорма.XMLНастройки = "<xml2/>";
    Параметры.Период = "2027";
    ЭтаФорма.Заголовок = "Новый заголовок";
    Элементы.Поле1.Заголовок = "Поле изменено";
    Элементы.Поле1.Видимость = Ложь;
    Команды.Команда1.Заголовок = "Новая команда";
    "#;
    let outcome = run_module_with_db_mut_with_form(&mut db, source, &context).expect("run");
    assert_eq!(
        outcome.result.output,
        vec![
            "ФормаОтчета|Отчёт продаж|2026",
            "Владелец1|старый|ключ-1",
            "Поле 1|Выполнить",
        ]
    );
    assert_eq!(outcome.context.title, "Новый заголовок");
    assert_eq!(
        outcome.context.parameters.get("Период"),
        Some(&Value::String("2027".into()))
    );
    assert_eq!(
        outcome.context.attributes.get("Отбор"),
        Some(&Value::String("новый".into()))
    );
    assert_eq!(
        outcome.context.attributes.get("КлючУникальности"),
        Some(&Value::String("ключ-2".into()))
    );
    assert_eq!(
        outcome.context.attributes.get("XMLНастройки"),
        Some(&Value::String("<xml2/>".into()))
    );
    let element = outcome
        .context
        .elements
        .iter()
        .find(|e| e.name == "Поле1")
        .expect("element");
    assert_eq!(element.title, "Поле изменено");
    assert!(!element.visible);
    let command = outcome
        .context
        .commands
        .iter()
        .find(|c| c.name == "Команда1")
        .expect("command");
    assert_eq!(command.title, "Новая команда");
}

#[test]
fn object_module_routines_are_callable_and_owner_properties_persist() {
    let mut db = demo_db();
    let object_module = r#"
    Перем Счётчик;
    Функция Привет(Имя) Экспорт
        Если Счётчик = Неопределено Тогда
            Счётчик = 0;
        КонецЕсли;
        Счётчик = Счётчик + 1;
        ЭтотОбъект.Метка = "Привет, " + Имя;
        Возврат "OK:" + Имя + ":" + Строка(Счётчик);
    КонецФункции
    Процедура Сформировать(Команда) Экспорт
        ЭтотОбъект.Вызвано = Истина;
        Сообщить("из объекта");
    КонецПроцедуры
    Функция Скрытая() 
        Возврат 1;
    КонецФункции
    "#;
    let mut context = FormContext::new("ФормаОбработки")
        .with_title("Обработка")
        .with_object_name("ОбработкаТест")
        .with_object_kind(ObjectKind::DataProcessor)
        .with_object_module(object_module);
    context.set_attribute("ОбработкаОбъект", Value::Undefined);

    let source = r#"
    ОбработкаОбъект.Сформировать(Неопределено);
    Сообщить(Привет("Мир"));
    Сообщить(ОтчетОбъект.Метка + "|" + Строка(ЭтотОбъект.Вызвано));
    "#;
    // `ОтчетОбъект` and `ОбработкаОбъект` are aliases of the same modeled
    // owner object.
    let outcome = run_module_with_db_mut_with_form(&mut db, source, &context).expect("run");
    assert_eq!(
        outcome.result.output,
        vec!["из объекта", "OK:Мир:1", "Привет, Мир|Да"]
    );
    assert_eq!(
        outcome.context.object_properties.get("метка"),
        Some(&Value::String("Привет, Мир".into()))
    );
    assert_eq!(
        outcome.context.object_properties.get("вызвано"),
        Some(&Value::Bool(true))
    );

    // Non-exported object-module routines are not callable from the form.
    let err = run_module_with_db_mut_with_form(&mut db, "Скрытая();", &context)
        .expect_err("non-exported routine")
        .to_string();
    assert!(err.contains("не экспортирована"), "{}", err);
}

#[test]
fn interp_apply_form_context_and_snapshot_round_trip() {
    let mut interp = Interp::new();
    let mut context = FormContext::new("Форма1").with_title("Заголовок");
    context.set_parameter("Параметр1", Value::Number(5.0));
    context.set_attribute("Реквизит1", Value::String("значение".into()));
    context.add_element(FormElementContext::new("Поле1"));
    context.add_command(FormCommandContext::new("Команда1"));
    interp.apply_form_context(&context);
    interp
        .run(
            &parse_module(
                r#"
                Сообщить(ИмяФормы + "|" + ЭтаФорма.Заголовок + "|" + Строка(Параметры.Параметр1));
                Сообщить(Реквизит1 + "|" + Реквизиты.Реквизит1.Значение);
                Реквизит1 = "изменено";
                "#,
            )
            .unwrap(),
        )
        .unwrap();
    assert_eq!(
        interp.output,
        vec!["Форма1|Заголовок|5", "значение|значение"]
    );
    let snapshot = interp.form_context_snapshot();
    assert_eq!(snapshot.name, "Форма1");
    assert_eq!(snapshot.title, "Заголовок");
    assert_eq!(
        snapshot.parameters.get("Параметр1"),
        Some(&Value::Number(5.0))
    );
    assert_eq!(
        snapshot.attributes.get("Реквизит1"),
        Some(&Value::String("изменено".into()))
    );
}
