//! Manager modules of metadata objects and remaining platform API coverage:
//! execution of exported routines from manager modules, the new API builtins
//! (string parameter substitution, plural templates, XML/XDTO models, form
//! data conversion and file/dialog stubs).

use super::{run_module, run_module_with_db, LangError};
use crate::core::Db;
use crate::meta::demo::{demo_configuration, demo_information_register};
use crate::meta::ObjectExtras;

fn config_with_managers() -> crate::meta::Configuration {
    let mut config = demo_configuration();
    config.objects.push(demo_information_register());

    let mut catalog = ObjectExtras::default();
    catalog.manager_module = r#"
        Перем Счётчик;
        Функция ПолучитьПодпись(Слово) Экспорт
            Если Счётчик = Неопределено Тогда
                Счётчик = 0;
            КонецЕсли;
            Счётчик = Счётчик + 1;
            Возврат Слово + ":" + Строка(Счётчик);
        КонецФункции
        Функция НеЭкспортная()
            Возврат 1;
        КонецФункции
        Функция СИсключением() Экспорт
            ВызватьИсключение "сбой менеджера";
        КонецФункции
    "#
    .into();
    config.object_extras.insert("Номенклатура".into(), catalog);

    let mut document = ObjectExtras::default();
    document.manager_module = r#"
        Функция Тест() Экспорт
            Возврат "документ-менеджер";
        КонецФункции
    "#
    .into();
    config.object_extras.insert("Заказы".into(), document);

    let mut info = ObjectExtras::default();
    info.manager_module = r#"
        Функция Настройка() Экспорт
            Возврат Новый Структура("Версия", 7);
        КонецФункции
    "#
    .into();
    config.object_extras.insert("КурсыВалют".into(), info);

    let mut accum = ObjectExtras::default();
    accum.manager_module = r#"
        Функция Проверить() Экспорт
            Возврат Истина;
        КонецФункции
    "#
    .into();
    config.object_extras.insert("ОстаткиТоваров".into(), accum);

    let mut report = ObjectExtras::default();
    report.manager_module = r#"
        Функция Версия() Экспорт
            Возврат "2.0";
        КонецФункции
    "#
    .into();
    config.object_extras.insert("РасчетСтоимостиЗаказа".into(), report);
    config
}

#[test]
fn calls_manager_module_exported_methods_and_preserves_builtins() {
    let db = Db::new(config_with_managers());
    let out = run_module_with_db(
        &db,
        r#"
        Сообщить(Справочники.Номенклатура.ПолучитьПодпись("а"));
        Сообщить(Справочники.Номенклатура.ПолучитьПодпись("б"));
        Сообщить(Документы.Заказы.Тест());
        Сообщить(РегистрыСведений.КурсыВалют.Настройка().Версия);
        Сообщить(Строка(РегистрыНакопления.ОстаткиТоваров.Проверить()));
        Сообщить(Отчеты.РасчетСтоимостиЗаказа.Версия());
        Сообщить(Отчеты.РасчетСтоимостиЗаказа.Метаданные.Имя);
        Сообщить(Строка(Справочники.Номенклатура.ПустаяСсылка().Пустой()));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(
        out,
        vec![
            "а:1",
            "б:2",
            "документ-менеджер",
            "7",
            "Да",
            "2.0",
            "РасчетСтоимостиЗаказа",
            "Да",
        ]
    );

    // Missing/private manager routines produce clear runtime errors.
    let err = run_module_with_db(&db, "Справочники.Номенклатура.НеЭкспортная();").unwrap_err();
    assert!(
        matches!(err, LangError::Runtime(ref m) if m.contains("не экспортирована")),
        "{:?}",
        err
    );
    let err = run_module_with_db(&db, "Справочники.Номенклатура.НетТакого();").unwrap_err();
    assert!(
        matches!(err, LangError::Runtime(ref m) if m.contains("не найден")),
        "{:?}",
        err
    );
    let err = run_module_with_db(&db, "Документы.Заказы.ПолучитьИсключение();").unwrap_err();
    assert!(
        matches!(err, LangError::Runtime(ref m) if m.contains("не найден")),
        "{:?}",
        err
    );

    // Exceptions raised inside manager module routines propagate and can be
    // caught by the caller like in common modules.
    let out = run_module_with_db(
        &db,
        r#"
        Попытка
            Справочники.Номенклатура.СИсключением();
        Исключение
            Сообщить("поймано:" + ОписаниеОшибки());
        КонецПопытки;
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(out.len(), 1);
    assert!(out[0].contains("поймано:") && out[0].contains("сбой менеджера"));
}

#[test]
fn manager_without_module_reports_clear_error() {
    let mut config = demo_configuration();
    // No manager module for the report in the base demo configuration.
    let _ = &mut config;
    let db = Db::new(config);
    let err = run_module_with_db(&db, "Отчеты.РасчетСтоимостиЗаказа.Нечто();").unwrap_err();
    assert!(
        matches!(err, LangError::Runtime(ref m) if m.contains("нет модуля менеджера") || m.contains("не найден")),
        "{:?}",
        err
    );
}

#[test]
fn parameter_substitution_and_plural_number_templates() {
    let out = run_module(
        r#"
        Сообщить(ПодставитьПараметрыВСтроку("%1 пошел в %2 %%", "Вася", "Зоопарк"));
        П = Новый Массив;
        П.Добавить("A");
        П.Добавить("B");
        Сообщить(ПодставитьПараметрыВСтроку("%2-%1", П));
        Ш = ";%1 день;;%1 дня;%1 дней;%1 дня";
        Сообщить(СтрокаСЧислом(Ш, 1));
        Сообщить(СтрокаСЧислом(Ш, 2));
        Сообщить(СтрокаСЧислом(Ш, 5));
        Сообщить(СтрокаСЧислом(Ш, 21));
        Сообщить(СтрокаСЧислом(Ш, 0));
        Сообщить(СтрокаСЧислом(Ш, 1.5, Неопределено, "ЧДЦ=1"));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(
        out,
        vec![
            "Вася пошел в Зоопарк %",
            "B-A",
            "1 день",
            "2 дня",
            "5 дней",
            "21 день",
            "0 дней",
            "1,5 дня",
        ]
    );
}

#[test]
fn xml_xdto_form_data_and_file_api_models() {
    let out = run_module(
        r#"
        Э = ПрочитатьXML("<root a=""1""><item>Текст</item><item>2</item></root>");
        Сообщить(Э.Имя);
        Сообщить(Э.a);
        Сообщить(Э.item[0].Текст);
        Сообщить(Э.item[1].Текст);

        Д = ЗначениеВДанныеФормы(42);
        Сообщить(Строка(Д.Объект));
        Сообщить(Строка(ДанныеФормыВЗначение(Д)));

        С = Новый Структура("A,B", 1, "x");
        X = СериализаторXDTO.ЗаписатьXDTO(С);
        Y = СериализаторXDTO.ПрочитатьXDTO(X);
        Сообщить(Строка(Y.A) + Y.B);

        Т = ФабрикаXDTO.Тип("urn:test", "МойТип");
        О = ФабрикаXDTO.Создать(Т);
        ЗаполнитьСвойствоХДТО(О, "Код", 7);
        Сообщить(Строка(О.Код));
        О.Код = 8;
        Сообщить(Строка(О.Код));
        Сообщить(Т.ИмяТипа);
        Сообщить(О.Тип().ИмяТипа);
        XML = СериализаторXDTO.ЗаписатьXML(Неопределено, О, "Объект");
        Сообщить(Строка(СтрНайти(XML, "<Код>8</Код>") > 0));

        Сообщить(Строка(ПолучитьОкна().Количество()));
        Сообщить(ЗаписатьДатуJSON(Дата(2026, 12, 20, 15, 30, 45)));
        НачатьПомещениеФайла(Неопределено);
        Сообщить(ТипЗнч(ПолучитьФайл("нет-такого-файла")));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(
        out,
        vec![
            "root",
            "1",
            "Текст",
            "2",
            "42",
            "42",
            "1x",
            "7",
            "8",
            "МойТип",
            "МойТип",
            "Да",
            "0",
            "2026-12-20T15:30:45",
            "Неопределено",
        ]
    );
}

#[test]
fn xdto_global_object_by_type_name_and_serializer_xml_reader() {
    let out = run_module(
        r#"
        О = ОбъектХДТОПоИмениТипа("urn:x", "ТипX");
        О.Значение = 5;
        Сообщить(О.ИмяТипа);
        Сообщить(Строка(ЗначениеСвойстваХДТО(О, "Значение")));
        Э = СериализаторXDTO.ПрочитатьXML("<root><поле>знач</поле></root>");
        Сообщить(Э.поле.Текст);
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(out, vec!["ТипX", "5", "знач"]);
}
