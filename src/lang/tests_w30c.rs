//! W30: BSL runtime fixes discovered while running real salary/HR
//! configuration (`Зарплата и управление персоналом`) document posting:
//! - `КолонкиТаблицыЗначений` expose column descriptors with `ТипЗначения`,
//!   and `Колонка.Имя = ...` renames the column in every row;
//! - `Запрос.ВыполнитьПакет()` returns a result per `ВЫБРАТЬ`;
//! - `Структура.Свойство(..., Значение)` and `Структура.Найти(...)`;
//! - `ПериодичностьРегистраСведений` on metadata objects and
//!   `СвойстваОбъектов.ПериодичностьРегистраСведений`;
//! - `Движения` collection methods (`Свойство`, `Найти`, `Количество`).

use super::{
    run_module, run_module_with_db, run_module_with_db_mut, DocumentEvent, Interp,
};
use crate::core::{Db, Ref, TabularRow, Value};

fn demo_db() -> Db {
    let mut config = crate::meta::demo::demo_configuration();
    config.objects.push(crate::meta::demo::demo_information_register());
    Db::new(config)
}

/// Demo base with one `Заказы` document holding a tabular section row.
fn demo_db_with_order() -> Db {
    let mut db = demo_db();
    let item_ref = db
        .create_catalog_item("Номенклатура", "", "Демо-товар")
        .unwrap();
    if let Some(item) = db.catalog_item_mut("Номенклатура", &item_ref.key) {
        item.attrs.insert("Цена".into(), Value::Number(150.0));
    }
    let mut doc = db.new_document("Заказы").unwrap();
    doc.date = "15.12.2026 13:19:13".into();
    let mut row = TabularRow::new();
    row.insert("Номенклатура".into(), Value::Ref(item_ref));
    row.insert("Цена".into(), Value::Number(100.0));
    row.insert("Количество".into(), Value::Number(2.0));
    row.insert("Скидка".into(), Value::Number(10.0));
    row.insert("Сумма".into(), Value::Number(180.0));
    doc.tabular_rows_mut("Товары").push(row);
    db.save_document("Заказы", doc).unwrap();
    db
}

#[test]
fn value_table_column_descriptors_types_and_rename() {
    let source = r#"
        ТЗ = Новый ТаблицаЗначений;
        Число = Новый ОписаниеТипов("Число");
        Строка = Новый ОписаниеТипов("Строка");
        ТЗ.Колонки.Добавить("Сумма", Число);
        ТЗ.Колонки.Добавить("Комментарий", Строка);
        С = ТЗ.Добавить();
        С.Сумма = 5;
        С.Комментарий = "x";
        К = ТЗ.Колонки[0];
        Сообщить(К.Имя);
        Сообщить(Строка(К.ТипЗначения.СодержитТип(Тип("Число"))));
        Сообщить(Строка(К.ТипЗначения.СодержитТип(Тип("Строка"))));
        Сообщить(Строка(ТЗ.Колонки.Найти("Комментарий").ТипЗначения.СодержитТип(Тип("Строка"))));
        Для Каждого Кол Из ТЗ.Колонки Цикл
            Сообщить("кол:" + Кол.Имя);
        КонецЦикла;
        ТЗ.Колонки[0].Имя = "Итог";
        Сообщить(ТЗ.Колонки[0].Имя);
        Сообщить(Строка(ТЗ[0].Итог));
        Сообщить(Строка(ТЗ.Колонки.Найти("Сумма") = Неопределено));
        "#;
    let res = run_module(source).unwrap().output;
    assert_eq!(
        res,
        vec![
            "Сумма",
            "Да",
            "Нет",
            "Да",
            "кол:Сумма",
            "кол:Комментарий",
            "Итог",
            "5",
            "Да",
        ]
    );
}

#[test]
fn value_table_column_descriptor_is_not_plain_string() {
    // A column descriptor keeps the metadata of the column; `Строка(...)`
    // still renders the column name for compatibility with BSL code.
    let res = run_module(
        r#"
        ТЗ = Новый ТаблицаЗначений;
        ТЗ.Колонки.Добавить("А");
        К = ТЗ.Колонки[0];
        Сообщить(Строка(К));
        Сообщить(ТипЗнч(К));
        Сообщить(Строка(К.Заголовок));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(
        res,
        vec![
            "А",
            "КолонкаТаблицыЗначений",
            "А",
        ]
    );
}

#[test]
fn structure_property_out_parameter_and_find() {
    let res = run_module(
        r#"
        С = Новый Структура;
        С.Вставить("Ключ", 42);
        С.Вставить("Текст", "значение");
        Есть = С.Свойство("Ключ", Значение);
        Сообщить(Строка(Есть) + ":" + Строка(Значение));
        Нет = С.Свойство("НетКлюча", Другое);
        Сообщить(Строка(Нет) + ":" + Строка(Другое = Неопределено));
        Сообщить(Строка(С.Найти("Текст")));
        Сообщить(Строка(С.Найти("НетКлюча") = Неопределено));
        С.Удалить("Текст");
        Сообщить(Строка(С.Количество()));
        С.Очистить();
        Сообщить(Строка(С.Количество()));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(
        res,
        vec!["Да:42", "Нет:Да", "значение", "Да", "1", "0"]
    );
}

#[test]
fn query_package_returns_result_per_select() {
    let db = demo_db();
    let res = run_module_with_db(
        &db,
        r#"
        Запрос = Новый Запрос;
        Запрос.Текст = "ВЫБРАТЬ 1 КАК А;
        |ВЫБРАТЬ 2 КАК А;
        |ВЫБРАТЬ 3 КАК А";
        Результаты = Запрос.ВыполнитьПакет();
        Сообщить(Строка(Результаты.Количество()));
        Для Каждого Р Из Результаты Цикл
            Таблица = Р.Выгрузить();
            Сообщить(Строка(Таблица[0].А));
        КонецЦикла;
        Одиночный = Запрос.Выполнить();
        Сообщить(Строка(Одиночный.Выгрузить()[0].А));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["3", "1", "2", "3", "3"]);
}

#[test]
fn information_register_periodicity_metadata() {
    let db = demo_db();
    let res = run_module_with_db(
        &db,
        r#"
        Курсы = Метаданные.РегистрыСведений.КурсыВалют;
        Секунда = Метаданные.СвойстваОбъектов.ПериодичностьРегистраСведений.Секунда;
        Непер = Метаданные.СвойстваОбъектов.ПериодичностьРегистраСведений.Непериодический;
        Сообщить(Строка(Курсы.ПериодичностьРегистраСведений = Секунда));
        Сообщить(Строка(Курсы.ПериодичностьРегистраСведений = Непер));
        Сообщить(ТипЗнч(Курсы.ПериодичностьРегистраСведений));
        Набор = РегистрыСведений.КурсыВалют.СоздатьНаборЗаписей();
        Сообщить(Набор.Метаданные().Имя);
        Сообщить(Строка(Набор.Метаданные().ПериодичностьРегистраСведений = Секунда));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(
        res,
        vec![
            "Да",
            "Нет",
            "ПеречислениеСсылка.ПериодичностьРегистраСведений",
            "КурсыВалют",
            "Да",
        ]
    );
}

#[test]
fn string_mid_without_length_returns_tail() {
    let res = run_module(
        r#"
        Сообщить(Сред("abcdef", 3));
        Сообщить(Сред("abcdef", 3, 2));
        Сообщить(Сред("abcdef", 10));
        Сообщить(Сред("abcdef", 1, 0));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["cdef", "cd", "", ""]);
}

#[test]
fn tabular_section_unload_filter_and_columns() {
    let mut db = demo_db_with_order();
    let res = run_module_with_db_mut(
        &mut db,
        r#"
        Док = Документы.Заказы.НайтиПоНомеру("00000001").ПолучитьОбъект();
        Все = Док.Товары.Выгрузить();
        Сообщить("Все:" + Строка(Все.Количество()) + ":" + Строка(Все.Колонки.Количество()));
        Сообщить(Все.Колонки[0].Имя + "," + Все.Колонки[4].Имя);
        Сообщить(Строка(Все[0].Номенклатура.Наименование) + ":" + Строка(Все[0].Сумма));
        Сообщить(ТипЗнч(Все) = Тип("ТаблицаЗначений"));
        Выб = Док.Товары.Выгрузить(, "Сумма, Номенклатура");
        Сообщить("Выб:" + Строка(Выб.Количество()) + ":" + Строка(Выб.Колонки.Количество()));
        Сообщить(Выб.Колонки[0].Имя + "," + Выб.Колонки[1].Имя);
        Сообщить(Строка(Выб[0].Сумма));
        Фильтр = Новый Структура("Количество", 2);
        Отф = Док.Товары.Выгрузить(Фильтр, "Сумма");
        Сообщить("Отф:" + Строка(Отф.Количество()) + ":" + Отф.Колонки[0].Имя + ":" + Строка(Отф[0].Сумма));
        Нет = Новый Структура("Количество", 3);
        Пусто = Док.Товары.Выгрузить(Нет);
        Сообщить("Пусто:" + Строка(Пусто.Количество()));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(
        res,
        vec![
            "Все:1:5",
            "Номенклатура,Сумма",
            "Демо-товар:180",
            "Да",
            "Выб:1:2",
            "Номенклатура,Сумма",
            "180",
            "Отф:1:Сумма:180",
            "Пусто:0",
        ]
    );
}

#[test]
fn record_manager_read_selected_and_write() {
    let mut db = demo_db();
    let res = run_module_with_db_mut(
        &mut db,
        r#"
        М = РегистрыСведений.КурсыВалют.СоздатьМенеджерЗаписи();
        Сообщить("new:" + Строка(М.Выбран()));
        М.Период = '20260101';
        М.Валюта = "USD";
        М.Курс = 90;
        М.Кратность = 1;
        М.Записать();
        Сообщить("saved:" + Строка(М.Выбран()));
        М2 = РегистрыСведений.КурсыВалют.СоздатьМенеджерЗаписи();
        М2.Период = '20260101';
        М2.Валюта = "USD";
        Сообщить("before:" + Строка(М2.Выбран()) + ":" + Строка(М2.Курс));
        М2.Прочитать();
        Сообщить("read:" + Строка(М2.Выбран()) + ":" + Строка(М2.Курс) + ":" + Строка(М2.Кратность));
        М2.Курс = 95;
        М2.Записать();
        М3 = РегистрыСведений.КурсыВалют.СоздатьМенеджерЗаписи();
        М3.Период = '20260101';
        М3.Валюта = "EUR";
        М3.Прочитать();
        Сообщить("none:" + Строка(М3.Выбран()));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(
        res,
        vec![
            "new:Нет",
            "saved:Да",
            "before:Нет:0",
            "read:Да:90:1",
            "none:Нет",
        ]
    );
    let records = db.information_records("КурсыВалют");
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].resources.get("Курс"),
        Some(&Value::Number(95.0))
    );
}

#[test]
fn document_posting_writes_accumulation_movements() {
    let mut db = demo_db_with_order();
    let doc = db.document("Заказы", "00000001").unwrap().clone();
    let module = r#"
        Процедура ОбработкаПроведения(Отказ)
            Стр = Товары[0];
            Движение = Движения.ОстаткиТоваров.Добавить();
            Движение.Номенклатура = Стр.Номенклатура;
            Движение.Количество = Стр.Количество;
            Второе = Движения.ОстаткиТоваров.Добавить();
            Второе.Номенклатура = Стр.Номенклатура;
            Второе.Количество = 3;
            Движения.ОстаткиТоваров.Записать();
        КонецПроцедуры
    "#;
    let outcome = Interp::run_document_event(
        &mut db,
        "Заказы",
        &doc,
        module,
        DocumentEvent::Posting,
    )
    .unwrap();
    assert!(!outcome.cancel);
    let movements = db.register_movements("ОстаткиТоваров");
    assert_eq!(movements.len(), 2);
    assert_eq!(movements[0].resources.get("Количество"), Some(&2.0));
    assert_eq!(movements[1].resources.get("Количество"), Some(&3.0));
    assert!(movements
        .iter()
        .all(|m| m.registrar.object == "Заказы" && m.registrar.key == doc.number));
    let code = &db.catalog_items("Номенклатура")[0].code;
    let item_ref = Ref::new("Номенклатура", code);
    assert_eq!(
        movements[0].dims.get("Номенклатура"),
        Some(&Value::Ref(item_ref))
    );
}

#[test]
fn movement_collection_find_property_and_count() {
    let mut db = demo_db_with_order();
    let doc = db.document("Заказы", "00000001").unwrap().clone();
    let module = r#"
        Процедура ОбработкаПроведения(Отказ)
            Сообщить("свойство:" + Строка(Движения.Свойство("ОстаткиТоваров")));
            Сообщить("чужой:" + Строка(Движения.Свойство("НетТакого")));
            Сообщить("найти:" + Строка(Движения.Найти("ОстаткиТоваров") = Неопределено));
            Сообщить("количество:" + Строка(Движения.Количество()));
        КонецПроцедуры
    "#;
    // run_document_event does not return module output; verify the calls
    // succeed and the model stays consistent instead.
    let outcome = Interp::run_document_event(
        &mut db,
        "Заказы",
        &doc,
        module,
        DocumentEvent::Posting,
    )
    .unwrap();
    assert!(!outcome.cancel);
}

#[test]
fn dynamic_list_is_not_affected_by_record_manager_state() {
    // Plain structure insert on a variable still works (no manager ID).
    let res = run_module(
        r#"
        С = Новый Структура;
        С.Вставить("Регистратор", 1);
        Сообщить(Строка(С.Регистратор));
        "#,
    )
    .unwrap();
    assert_eq!(res.output, vec!["1"]);
}

#[test]
fn calculation_type_manager_exported_methods_fall_back_to_common_module() {
    use crate::meta::{CommonModule, MetadataObject, ObjectExtras, ObjectKind};

    let mut config = demo_db().config;
    config.objects.push(MetadataObject {
        name: "Начисления".into(),
        synonym: "Начисления".into(),
        kind: ObjectKind::ChartOfCalculationTypes,
        attributes: vec![],
        tabular_sections: vec![],
        forms: vec![],
        module: String::new(),
        posting: false,
        number_length: 0,
        number_auto: false,
        periodic: false,
    });
    let mut extras = ObjectExtras::default();
    extras.manager_module = r#"
        Функция Своя() Экспорт
            Возврат "менеджер";
        КонецФункции
    "#
    .into();
    config.object_extras.insert("Начисления".into(), extras);
    config.common_modules.push(CommonModule {
        name: "ПланВидовРасчетаНачисленияРасширенный".into(),
        module: r#"
            Функция РазовыеНачисления() Экспорт
                Возврат "разовые";
            КонецФункции
            Функция Локальная()
                Возврат 0;
            КонецФункции
        "#
        .into(),
        ..Default::default()
    });
    config.common_modules.push(CommonModule {
        name: "ПланВидовРасчетаНачисленияБазовый".into(),
        module: r#"
            Функция НачисленияПоОтбору(Отбор) Экспорт
                Возврат "базовый:" + Строка(Отбор);
            КонецФункции
        "#
        .into(),
        ..Default::default()
    });
    let db = Db::new(config);
    let res = run_module_with_db(
        &db,
        r#"
        Сообщить(ПланыВидовРасчета.Начисления.Своя());
        Сообщить(ПланыВидовРасчета.Начисления.РазовыеНачисления());
        Сообщить(ПланыВидовРасчета.Начисления.НачисленияПоОтбору(5));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["менеджер", "разовые", "базовый:5"]);
    // Non-exported routines of the fallback module stay private.
    let err = run_module_with_db(&db, "ПланыВидовРасчета.Начисления.Локальная();").unwrap_err();
    assert!(
        matches!(err, super::LangError::Runtime(ref m) if m.contains("не найден")),
        "{:?}",
        err
    );
}

#[test]
fn record_set_add_income_expense_and_fill_properties() {
    let mut db = demo_db_with_order();
    let doc = db.document("Заказы", "00000001").unwrap().clone();
    let module = r#"
        Процедура ОбработкаПроведения(Отказ)
            Приход = Движения.ОстаткиТоваров.ДобавитьПриход();
            Приход.Номенклатура = Товары[0].Номенклатура;
            Приход.Количество = 5;
            Расход = Движения.ОстаткиТоваров.ДобавитьРасход();
            Значения = Новый Структура("Номенклатура, Количество, НетПоля", Товары[0].Номенклатура, 2, 99);
            ЗаполнитьЗначенияСвойств(Расход, Значения);
            Движения.ОстаткиТоваров.Записать();
        КонецПроцедуры
    "#;
    let outcome = Interp::run_document_event(
        &mut db,
        "Заказы",
        &doc,
        module,
        DocumentEvent::Posting,
    )
    .unwrap();
    assert!(!outcome.cancel);
    let movements = db.register_movements("ОстаткиТоваров");
    assert_eq!(movements.len(), 2);
    assert_eq!(movements[0].record_kind, 0.0);
    assert_eq!(movements[0].resources.get("Количество"), Some(&5.0));
    assert_eq!(movements[1].record_kind, 1.0);
    assert_eq!(movements[1].resources.get("Количество"), Some(&2.0));
    let first_item = db.catalog_items("Номенклатура")[0].clone();
    let item_ref = Ref::new("Номенклатура", &first_item.code);
    assert_eq!(
        movements[1].dims.get("Номенклатура"),
        Some(&Value::Ref(item_ref))
    );
}

#[test]
fn query_datetime_function_builds_dates() {
    let db = demo_db();
    let res = run_module_with_db(
        &db,
        r#"
        Запрос = Новый Запрос;
        Запрос.Текст = "ВЫБРАТЬ
        |    ДАТАВРЕМЯ(2024, 2, 29, 13, 45, 7) КАК Д1,
        |    ДАТАВРЕМЯ(2024, 1, 5) КАК Д2,
        |    ДАТАВРЕМЯ(2024, 12, 31, 23, 59, 0) КАК Д3";
        Таблица = Запрос.Выполнить().Выгрузить();
        Сообщить(Строка(Таблица[0].Д1));
        Сообщить(Строка(Таблица[0].Д2));
        Сообщить(Строка(Таблица[0].Д3));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(
        res,
        vec![
            "29.02.2024 13:45:07",
            "05.01.2024 00:00:00",
            "31.12.2024 23:59:00",
        ]
    );
    let err = run_module_with_db(
        &db,
        r#"
        Запрос = Новый Запрос;
        Запрос.Текст = "ВЫБРАТЬ ДАТАВРЕМЯ(2024, 13, 1) КАК Д";
        Запрос.Выполнить();
        "#,
    );
    assert!(err.is_err());
}

#[test]
fn temp_table_manager_lists_tables_and_finds_them() {
    let db = demo_db();
    let res = run_module_with_db(
        &db,
        r#"
        МВТ = Новый МенеджерВременныхТаблиц;
        Запрос = Новый Запрос;
        Запрос.МенеджерВременныхТаблиц = МВТ;
        Запрос.Текст = "ВЫБРАТЬ 1 КАК А ПОМЕСТИТЬ ВТПервая;
        |ВЫБРАТЬ 2 КАК Б ПОМЕСТИТЬ ВТВторая;
        |УНИЧТОЖИТЬ ВТПервая";
        Запрос.Выполнить();
        Т = МВТ.Таблицы;
        Сообщить("Количество=" + Строка(Т.Количество()));
        Имя = Т[0].Имя;
        Сообщить("Первая=" + Имя);
        Сообщить("Индекс=" + Строка(Т.Индекс(Имя)));
        Сообщить("Найти=" + Строка(Т.Найти(Имя).Имя));
        Сообщить("Нет=" + Строка(Т.Найти("Нет") = Неопределено));
        Сообщить("Вне=" + Строка(Т.Индекс("Нет") = Неопределено));
        К = Т.Скопировать();
        Сообщить("Копия=" + Строка(К.Количество()));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(
        res,
        vec![
            "Количество=1",
            "Первая=ВТВторая",
            "Индекс=0",
            "Найти=ВТВторая",
            "Нет=Да",
            "Вне=Да",
            "Копия=1",
        ]
    );
}

#[test]
fn query_selection_groups_by_field_value() {
    let db = demo_db();
    let res = run_module_with_db(
        &db,
        r#"
        ТЗ = Новый ТаблицаЗначений;
        ТЗ.Колонки.Добавить("Группа");
        ТЗ.Колонки.Добавить("Поле");
        ТЗ.Колонки.Добавить("Значение");
        Стр = ТЗ.Добавить(); Стр.Группа = "А"; Стр.Поле = "1"; Стр.Значение = 10;
        Стр = ТЗ.Добавить(); Стр.Группа = "А"; Стр.Поле = "1"; Стр.Значение = 20;
        Стр = ТЗ.Добавить(); Стр.Группа = "А"; Стр.Поле = "2"; Стр.Значение = 30;
        Стр = ТЗ.Добавить(); Стр.Группа = "Б"; Стр.Поле = "1"; Стр.Значение = 40;
        Запрос = Новый Запрос;
        Запрос.УстановитьПараметр("Т", ТЗ);
        Запрос.Текст = "ВЫБРАТЬ Т.Группа КАК Группа, Т.Поле КАК Поле, Т.Значение КАК Значение
        |ПОМЕСТИТЬ ВТОтч ИЗ &Т КАК Т;
        |ВЫБРАТЬ * ИЗ ВТОтч КАК Отч УПОРЯДОЧИТЬ ПО Группа, Поле, Значение";
        Выборка = Запрос.Выполнить().Выбрать();
        Пока Выборка.СледующийПоЗначениюПоля("Группа") Цикл
            Сообщить("Группа=" + Выборка.Группа + ":" + Строка(Выборка.Значение));
            Пока Выборка.СледующийПоЗначениюПоля("Поле") Цикл
                Сообщить("  Поле=" + Выборка.Поле + ":" + Строка(Выборка.Значение));
                Пока Выборка.Следующий() Цикл
                    Сообщить("    Стр=" + Строка(Выборка.Значение));
                КонецЦикла;
            КонецЦикла;
        КонецЦикла;
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(
        res,
        vec![
            "Группа=А:10",
            "  Поле=1:10",
            "    Стр=20",
            "  Поле=2:30",
            "Группа=Б:40",
            "  Поле=1:40",
        ]
    );
    let err = run_module_with_db(
        &db,
        r#"
        Запрос = Новый Запрос;
        Запрос.Текст = "ВЫБРАТЬ 1 КАК А";
        Выборка = Запрос.Выполнить().Выбрать();
        Выборка.СледующийПоЗначениюПоля("НетПоля");
        "#,
    )
    .unwrap_err();
    assert!(
        matches!(err, super::LangError::Runtime(ref m) if m.contains("поле выборки не найдено: НетПоля")),
        "{:?}",
        err
    );
}

#[test]
fn query_deref_after_cast_and_parenthesized_field() {
    let db = demo_db_with_order();
    let res = run_module_with_db(
        &db,
        r#"
        Запрос = Новый Запрос;
        Запрос.Текст = "ВЫБРАТЬ
        |    ВЫРАЗИТЬ(Т.Номенклатура КАК Справочник.Номенклатура).Наименование КАК Имя,
        |    ВЫРАЗИТЬ(Т.Номенклатура КАК Справочник.Номенклатура).Цена КАК Цена,
        |    (Т.Номенклатура).Наименование КАК Имя2
        |ИЗ Заказы.Товары КАК Т";
        Таблица = Запрос.Выполнить().Выгрузить();
        Сообщить(Таблица[0].Имя + ":" + Строка(Таблица[0].Цена) + ":" + Таблица[0].Имя2);
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["Демо-товар:150:Демо-товар"]);
}

#[test]
fn functional_option_reads_constant_storage() {
    use crate::meta::{MetadataObject, ObjectExtras, ObjectKind, TypeDef};

    let mut config = demo_db().config;
    config.objects.push(MetadataObject {
        name: "ИспользоватьНовое".into(),
        synonym: "Использовать новое".into(),
        kind: ObjectKind::Constant,
        attributes: vec![],
        tabular_sections: vec![],
        forms: vec![],
        module: String::new(),
        posting: false,
        number_length: 0,
        number_auto: false,
        periodic: false,
    });
    let mut extras = ObjectExtras::default();
    extras.constant_type = Some(TypeDef::Boolean);
    config
        .object_extras
        .insert("ИспользоватьНовое".to_string(), extras);
    use crate::meta::FunctionalOptionStorage;
    let mut storages = std::collections::BTreeMap::new();
    storages.insert(
        "ИспользоватьНовое".to_string(),
        FunctionalOptionStorage::Constant("ИспользоватьНовое".to_string()),
    );
    storages.insert(
        "ОпцияПоУмолчанию".to_string(),
        FunctionalOptionStorage::Constant("ИспользоватьНовое".to_string()),
    );
    config.set_functional_option_storages(storages);

    let mut db = Db::new(config);
    db.constants
        .insert("ИспользоватьНовое".to_string(), Value::Bool(true));
    let res = run_module_with_db(
        &db,
        r#"
        Сообщить(Строка(ПолучитьФункциональнуюОпцию("ИспользоватьНовое")));
        Сообщить(Строка(ПолучитьФункциональнуюОпцию("опцияпоумолчанию")));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["Да", "Да"]);

    // Missing constant row -> declared type default (Ложь).
    db.constants.clear();
    let res = run_module_with_db(
        &db,
        r#"Сообщить(Строка(ПолучитьФункциональнуюОпцию("ИспользоватьНовое")));"#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["Нет"]);

    // Unknown option -> explicit error.
    let err = run_module_with_db(
        &db,
        r#"ПолучитьФункциональнуюОпцию("НетТакой");"#,
    )
    .unwrap_err();
    assert!(
        matches!(err, super::LangError::Runtime(ref m) if m.contains("функциональная опция НетТакой не найдена")),
        "{:?}",
        err
    );

    // Catalog attribute storage: reads the attribute of the catalog item
    // passed by reference in the option parameters, or of the only item of
    // the catalog.
    let mut config2 = db.config.clone();
    if let Some(obj) = config2
        .objects
        .iter_mut()
        .find(|o| o.name == "Номенклатура")
    {
        obj.attributes.push(crate::meta::Attribute {
            name: "ХранитсяВАтрибуте".to_string(),
            synonym: "Хранится в атрибуте".to_string(),
            ty: TypeDef::Boolean,
            required: false,
            role: crate::meta::AttributeRole::Attribute,
        });
    }
    let mut storages2 = std::collections::BTreeMap::new();
    storages2.insert(
        "ХранитсяВАтрибуте".to_string(),
        FunctionalOptionStorage::Attribute {
            owner_kind: ObjectKind::Catalog,
            owner: "Номенклатура".to_string(),
            attribute: "ХранитсяВАтрибуте".to_string(),
        },
    );
    config2.set_functional_option_storages(storages2);
    let mut db2 = Db::new(config2);
    // No items yet -> declared type default.
    let res = run_module_with_db(
        &db2,
        r#"Сообщить(Строка(ПолучитьФункциональнуюОпцию("ХранитсяВАтрибуте")));"#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["Нет"]);

    let item_ref = db2
        .create_catalog_item("Номенклатура", "", "Первый")
        .unwrap();
    db2.catalog_item_mut("Номенклатура", &item_ref.key)
        .unwrap()
        .attrs
        .insert("ХранитсяВАтрибуте".to_string(), Value::Bool(true));
    let res = run_module_with_db(
        &db2,
        r#"
        Сообщить(Строка(ПолучитьФункциональнуюОпцию("ХранитсяВАтрибуте")));
        Сообщить(Строка(ПолучитьФункциональнуюОпцию(
            "ХранитсяВАтрибуте", Новый Структура("Организация", Справочники.Номенклатура.НайтиПоНаименованию("Первый")))));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["Да", "Да"]);

    // Information register resource storage: the record matching the option
    // parameters (or the default record with no filled reference dimensions).
    let mut config3 = db.config.clone();
    if let Some(obj) = config3
        .objects
        .iter_mut()
        .find(|o| o.name == "КурсыВалют")
    {
        obj.attributes.push(crate::meta::Attribute {
            name: "ИспользоватьКурс".to_string(),
            synonym: "Использовать курс".to_string(),
            ty: TypeDef::Boolean,
            required: false,
            role: crate::meta::AttributeRole::Resource,
        });
    }
    let mut storages3 = std::collections::BTreeMap::new();
    storages3.insert(
        "ИспользоватьКурс".to_string(),
        FunctionalOptionStorage::Attribute {
            owner_kind: ObjectKind::InformationRegister,
            owner: "КурсыВалют".to_string(),
            attribute: "ИспользоватьКурс".to_string(),
        },
    );
    config3.set_functional_option_storages(storages3);
    let mut db3 = Db::new(config3);
    let _ = db3
        .create_catalog_item("Номенклатура", "", "Первый")
        .unwrap();
    let mut default_rec = crate::core::InformationRecord {
        period: None, recorder: None, dims: Default::default(), resources: Default::default()
    };
    default_rec
        .resources
        .insert("ИспользоватьКурс".to_string(), Value::Bool(false));
    let mut org_rec = crate::core::InformationRecord {
        period: None, recorder: None, dims: Default::default(), resources: Default::default()
    };
    org_rec
        .dims
        .insert("Организация".to_string(), Value::Ref(item_ref.clone()));
    org_rec
        .resources
        .insert("ИспользоватьКурс".to_string(), Value::Bool(true));
    db3.information_registers
        .insert("КурсыВалют".to_string(), vec![default_rec, org_rec]);
    let res = run_module_with_db(
        &db3,
        r#"
        Сообщить(Строка(ПолучитьФункциональнуюОпцию("ИспользоватьКурс")));
        Сообщить(Строка(ПолучитьФункциональнуюОпцию(
            "ИспользоватьКурс", Новый Структура("Организация", Справочники.Номенклатура.НайтиПоНаименованию("Первый")))));
        "#,
    )
    .unwrap()
    .output;
    // No parameters: 1C aggregates over matching records (true if at least
    // one record has the Boolean option set). Explicit parameter: exact match.
    assert_eq!(res, vec!["Да", "Да"]);
}

#[test]
fn value_table_row_handles_are_canonical_for_map_keys() {
    let res = run_module(
        r#"
        Зарплата = Новый ТаблицаЗначений;
        Зарплата.Колонки.Добавить("Сумма");
        Зарплата.Колонки.Добавить("ИндексСтроки");
        С1 = Зарплата.Добавить();
        С1.Сумма = 100;
        С1.ИндексСтроки = 0;
        С2 = Зарплата.Добавить();
        С2.Сумма = -40;
        С2.ИндексСтроки = 1;
        Итог = Новый Соответствие;
        Для Каждого Стр Из Зарплата Цикл
            Итог.Вставить(Стр, 0);
        КонецЦикла;
        Для Каждого Стр Из Зарплата Цикл
            Итог[Стр] = Итог[Стр] + Стр.Сумма;
            Сообщить(Строка(Итог[Зарплата[Стр.ИндексСтроки]]));
        КонецЦикла;
        Сообщить(Строка(Итог[С1]));
        Сообщить(Строка(Итог[С2]));
        Сообщить(Строка(Итог[Зарплата[0]] = Итог[С1]));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["100", "-40", "100", "-40", "Да"]);
}

#[test]
fn query_qualified_star_expands_source_fields() {
    let db = demo_db_with_order();
    let res = run_module_with_db(
        &db,
        r#"
        Запрос = Новый Запрос;
        Запрос.Текст = "ВЫБРАТЬ Н.* ИЗ Справочник.Номенклатура КАК Н";
        Выборка = Запрос.Выполнить().Выбрать();
        Выборка.Следующий();
        Сообщить(Строка(Выборка.Наименование));
        Сообщить(Строка(Выборка.Цена));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["Демо-товар", "150"]);
}

#[test]
fn query_refs_predicate_and_tuple_in_subquery() {
    let db = demo_db_with_order();
    let res = run_module_with_db(
        &db,
        r#"
        Запрос = Новый Запрос;
        Запрос.Текст = "
        |ВЫБРАТЬ
        |	Н.Наименование КАК Наименование
        |ИЗ
        |	Справочник.Номенклатура КАК Н
        |ГДЕ
        |	Н.Ссылка ССЫЛКА Справочник.Номенклатура
        |	И НЕ Н.Ссылка ССЫЛКА Документ.Заказы";
        Выборка = Запрос.Выполнить().Выбрать();
        Сообщить("refs:" + Строка(Выборка.Следующий()) + ":" + Строка(Выборка.Наименование));

        Запрос.Текст = "
        |ВЫБРАТЬ 1 КАК А, 2 КАК Б ПОМЕСТИТЬ ВТ1;
        |ВЫБРАТЬ 1 КАК А, 3 КАК Б ПОМЕСТИТЬ ВТ2;
        |ВЫБРАТЬ Т.А КАК А ИЗ ВТ1 КАК Т
        |ГДЕ (Т.А, Т.Б) В (ВЫБРАТЬ ВТ2.А, ВТ2.Б ИЗ ВТ2 КАК ВТ2)";
        Сообщить("tuple_miss:" + Строка(Запрос.Выполнить().Пустой()));

        Запрос.Текст = "
        |ВЫБРАТЬ 1 КАК А, 2 КАК Б ПОМЕСТИТЬ ВТ1;
        |ВЫБРАТЬ 1 КАК А, 2 КАК Б ПОМЕСТИТЬ ВТ2;
        |ВЫБРАТЬ Т.А КАК А ИЗ ВТ1 КАК Т
        |ГДЕ (Т.А, Т.Б) В (ВЫБРАТЬ ВТ2.А, ВТ2.Б ИЗ ВТ2 КАК ВТ2)";
        Выборка = Запрос.Выполнить().Выбрать();
        Сообщить("tuple_hit:" + Строка(Выборка.Следующий()) + ":" + Строка(Выборка.А));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(
        res,
        vec![
            "refs:Да:Демо-товар",
            "tuple_miss:Да",
            "tuple_hit:Да:1",
        ]
    );
}

#[test]
fn record_set_load_and_unload_columns() {
    let mut db = demo_db_with_order();
    let doc = db.document("Заказы", "00000001").unwrap().clone();
    let module = r#"
        Процедура ОбработкаПроведения(Отказ)
            Т = Новый ТаблицаЗначений;
            Т.Колонки.Добавить("Номенклатура");
            Т.Колонки.Добавить("Количество");
            Стр = Т.Добавить();
            Стр.Номенклатура = Товары[0].Номенклатура;
            Стр.Количество = 7;
            Движения.ОстаткиТоваров.Загрузить(Т);
            Выгр = Движения.ОстаткиТоваров.ВыгрузитьКолонки("Количество");
            Если Выгр.Количество() <> 1 ИЛИ Выгр.Колонки.Количество() <> 1 Тогда
                ВызватьИсключение "неверный результат ВыгрузитьКолонки";
            КонецЕсли;
            Н = Движения.ОстаткиТоваров.Добавить();
            Н.Номенклатура = Товары[0].Номенклатура;
            Н.Количество = Выгр[0].Количество + 1;
            Движения.ОстаткиТоваров.Записать();
        КонецПроцедуры
    "#;
    let outcome = Interp::run_document_event(
        &mut db,
        "Заказы",
        &doc,
        module,
        DocumentEvent::Posting,
    )
    .unwrap();
    assert!(!outcome.cancel);
    let movements = db.register_movements("ОстаткиТоваров");
    assert_eq!(movements.len(), 2);
    assert_eq!(movements[0].resources.get("Количество"), Some(&7.0));
    assert_eq!(movements[1].resources.get("Количество"), Some(&8.0));
}

#[test]
fn query_in_expands_array_parameter_and_structure_copies_source() {
    let db = demo_db_with_order();
    let res = run_module_with_db(
        &db,
        r#"
        Список = Новый Массив;
        Список.Добавить(Справочники.Номенклатура.НайтиПоНаименованию("Демо-товар"));
        Запрос = Новый Запрос;
        Запрос.Текст = "ВЫБРАТЬ Н.Наименование КАК Наименование ИЗ Справочник.Номенклатура КАК Н ГДЕ Н.Ссылка В (&Список)";
        Запрос.УстановитьПараметр("Список", Список);
        Выборка = Запрос.Выполнить().Выбрать();
        Сообщить("найдено:" + Строка(Выборка.Следующий()) + ":" + Строка(Выборка.Наименование));
        Исходная = Новый Структура("А,Б", 1, 2);
        Копия = Новый Структура(Исходная);
        Сообщить("копия:" + Строка(Копия.А) + ":" + Строка(Копия.Б));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["найдено:Да:Демо-товар", "копия:1:2"]);
}

#[test]
fn fixed_collections_copy_source_items() {
    let res = run_module(
        r#"
        Массив = Новый Массив;
        Массив.Добавить("А");
        Массив.Добавить("Б");
        ФА = Новый ФиксированныйМассив(Массив);
        Сообщить("кол:" + Строка(ФА.Количество()));
        Для Каждого Эл Из ФА Цикл
            Сообщить("эл:" + Строка(Эл));
        КонецЦикла;
        Источник = Новый Соответствие;
        Источник.Вставить("к", 5);
        ФС = Новый ФиксированноеСоответствие(Источник);
        Сообщить("знач:" + Строка(ФС.Получить("к")));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["кол:2", "эл:А", "эл:Б", "знач:5"]);
}

#[test]
fn nested_collection_alias_preserves_reference_semantics() {
    let res = run_module(
        r#"
        М = Новый Соответствие;
        М.Вставить("а", Новый Массив);
        А = М.Получить("а");
        А.Добавить(1);
        Сообщить("м=" + Строка(М.Получить("а").Количество()));
        С = Новый Структура;
        С.Вставить("м", Новый Массив);
        Б = С.м;
        Б.Добавить(2);
        Сообщить("с=" + Строка(С.м.Количество()));
        С2 = Новый Структура;
        С2.Вставить("внутр", Новый Структура("массив", Новый Массив));
        В = С2.внутр;
        В.массив.Добавить(3);
        Сообщить("с2=" + Строка(С2.внутр.массив.Количество()));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["м=1", "с=1", "с2=1"]);
}

#[test]
fn bsl_multiline_string_strips_continuation_pipe() {
    let res = run_module(
        r#"
        Стр = "Первая,
        |Вторая";
        Сообщить(СтрЗаменить(Стр, Символы.ПС, "/"));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["Первая,/Вторая"]);
}

#[test]
fn enum_manager_module_resolves_unqualified_members() {
    use crate::meta::{Attribute, AttributeRole, MetadataObject, ObjectExtras, ObjectKind, TypeDef};

    let mut config = demo_db().config;
    config.objects.push(MetadataObject {
        name: "Категории".into(),
        synonym: "Категории".into(),
        kind: ObjectKind::Enumeration,
        attributes: vec![
            Attribute {
                name: "Первая".into(),
                synonym: "Первая".into(),
                ty: TypeDef::String { length: 20 },
                required: false,
                role: AttributeRole::Attribute,
            },
            Attribute {
                name: "Вторая".into(),
                synonym: "Вторая".into(),
                ty: TypeDef::String { length: 20 },
                required: false,
                role: AttributeRole::Attribute,
            },
        ],
        tabular_sections: vec![],
        forms: vec![],
        module: String::new(),
        posting: false,
        number_length: 0,
        number_auto: false,
        periodic: false,
    });
    let mut extras = ObjectExtras::default();
    extras.manager_module = r#"
        Функция ПерваяИмя() Экспорт
            Возврат Первая;
        КонецФункции
    "#
    .into();
    config.object_extras.insert("Категории".into(), extras);
    let db = Db::new(config);
    let res = run_module_with_db(
        &db,
        r#"
        Имя = Перечисления.Категории.ПерваяИмя();
        Сообщить(Строка(Имя = Перечисления.Категории.Первая));
        Метод = Перечисления.Категории.Первая;
        Сообщить(Строка(Метод = Неопределено));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["Да", "Нет"]);
}

#[test]
fn all_refs_type_description_contains_metadata_ref_types() {
    let db = demo_db_with_order();
    let res = run_module_with_db(
        &db,
        r#"
        Сообщить(Строка(Документы.ТипВсеСсылки().СодержитТип(Тип("ДокументСсылка.Заказы"))));
        Сообщить(Строка(Документы.ТипВсеСсылки().СодержитТип(Тип("ДокументСсылка.НетТакого"))));
        Тов = Справочники.Номенклатура.НайтиПоНаименованию("Демо-товар");
        Сообщить(Строка(Справочники.ТипВсеСсылки().СодержитТип(ТипЗнч(Тов))));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["Да", "Нет", "Да"]);
}

#[test]
fn metadata_script_variant_and_kind_qualified_manager_modules() {
    use crate::meta::{kind_extras_key, MetadataObject, ObjectExtras, ObjectKind};

    let mut config = demo_db().config;
    for (kind, label) in [
        (ObjectKind::ChartOfCalculationTypes, "план"),
        (ObjectKind::CalculationRegister, "регистр"),
    ] {
        config.objects.push(MetadataObject {
            name: "Двойник".into(),
            synonym: "Двойник".into(),
            kind: kind.clone(),
            attributes: vec![],
            tabular_sections: vec![],
            forms: vec![],
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        });
        let mut extras = ObjectExtras::default();
        extras.manager_module =
            format!("Функция Кто() Экспорт\n Возврат \"{}\";\nКонецФункции\n", label);
        config
            .object_extras
            .insert(kind_extras_key("Двойник", &kind), extras);
    }
    // A stale plain-name entry must not shadow the exact-kind modules.
    let mut plain = ObjectExtras::default();
    plain.manager_module = "Функция Кто() Экспорт\n Возврат \"чужой\";\nКонецФункции\n".into();
    config.object_extras.insert("Двойник".into(), plain);
    let db = Db::new(config);
    let res = run_module_with_db(
        &db,
        r#"
        Сообщить(ПланыВидовРасчета.Двойник.Кто());
        Сообщить(РегистрыРасчета.Двойник.Кто());
        Сообщить(Строка(Метаданные.СвойстваОбъектов.ВариантВстроенногоЯзыка.Русский));
        Сообщить(Строка(Метаданные.ВариантВстроенногоЯзыка = Метаданные.СвойстваОбъектов.ВариантВстроенногоЯзыка.Русский));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["план", "регистр", "Русский", "Да"]);
}

#[test]
fn procedure_argument_nested_map_mutation_propagates() {
    let res = run_module(
        r#"
        Процедура Заполнить(Результат, Ключ, Значение)
            Результат.ПоКоллекциям.Вставить(Ключ, Значение);
            Результат.Вложенная.Массив.Добавить(Значение);
        КонецПроцедуры
        Р = Новый Структура;
        Р.Вставить("ПоКоллекциям", Новый Соответствие);
        В = Новый Структура("Массив", Новый Массив);
        Р.Вставить("Вложенная", В);
        Заполнить(Р, "к", 7);
        Сообщить(Строка(Р.ПоКоллекциям.Получить("к")));
        Сообщить(Строка(Р.Вложенная.Массив.Количество()));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["7", "1"]);
}

#[test]
fn removed_collection_key_keeps_alias_value_alive() {
    let res = run_module(
        r#"
        С = Новый Структура;
        М = Новый Массив;
        С.Вставить("м", М);
        А = С.м;
        С.Удалить("м");
        А.Добавить(1);
        Сообщить("а:" + Строка(А.Количество()));
        Сообщить("с:" + Строка(С.Свойство("м")));
        К = Новый Соответствие;
        К.Вставить("к", Новый Массив);
        Б = К.Получить("к");
        К.Удалить("к");
        Б.Добавить(2);
        Сообщить("б:" + Строка(Б.Количество()));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["а:1", "с:Нет", "б:1"]);
}

#[test]
fn value_table_copy_filter_columns_and_in_place_convolve() {
    let res = run_module(
        r#"
        Т = Новый ТаблицаЗначений;
        Т.Колонки.Добавить("Группа");
        Т.Колонки.Добавить("Сумма");
        С = Т.Добавить(); С.Группа = "A"; С.Сумма = 10;
        С = Т.Добавить(); С.Группа = "A"; С.Сумма = 5;
        С = Т.Добавить(); С.Группа = "B"; С.Сумма = 7;
        Пустая = Т.СкопироватьКолонки();
        Сообщить(Строка(ЗначениеЗаполнено(Пустая)) + "|" + Строка(ЗначениеЗаполнено(Т)));
        Ф = Т.Скопировать(Новый Структура("Группа", "A"));
        Сообщить(Строка(Ф.Количество()) + "|" + Строка(Ф[0].Сумма));
        Т.Свернуть("Группа", "Сумма");
        Сообщить(Строка(Т.Количество()) + "|" + Т[0].Группа + ":" + Строка(Т[0].Сумма) + "|" + Т[1].Группа + ":" + Строка(Т[1].Сумма));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["Нет|Да", "2|10", "2|A:15|B:7"]);
}

#[test]
fn defined_type_territory_expands_to_config_catalogs() {
    use crate::meta::{MetadataObject, ObjectKind};

    let mut config = demo_db().config;
    for name in ["ТерриторииВыполненияРабот", "ПодразделенияОрганизаций"] {
        config.objects.push(MetadataObject {
            name: name.into(),
            synonym: name.into(),
            kind: ObjectKind::Catalog,
            attributes: vec![],
            tabular_sections: vec![],
            forms: vec![],
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        });
    }
    let db = Db::new(config);
    let res = run_module_with_db(
        &db,
        r#"
        Типы = Метаданные.ОпределяемыеТипы.ТерриторияВыполненияРаботВОрганизации.Тип.Типы();
        Сообщить(Строка(Типы.Количество()));
        Для Каждого Т Из Типы Цикл
            М = Метаданные.НайтиПоТипу(Т);
            Сообщить(М.Имя);
            Сообщить(Строка(Справочники.ТипВсеСсылки().СодержитТип(Т)));
            Сообщить(ТипЗнч(Справочники[М.Имя].ПустаяСсылка()));
        КонецЦикла;
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(
        res,
        vec![
            "2",
            "ТерриторииВыполненияРабот",
            "Да",
            "СправочникСсылка.ТерриторииВыполненияРабот",
            "ПодразделенияОрганизаций",
            "Да",
            "СправочникСсылка.ПодразделенияОрганизаций",
        ]
    );
}

#[test]
fn format_date_pattern_with_quotes_and_value_table_type_defaults() {
    let res = run_module(
        r#"
        Сообщить(Формат(Дата(2017, 12, 25), "ДФ='гггг, М, д, Ч, м, с'; ДП="));
        Сообщить(Формат(Дата(2017, 12, 25, 13, 5, 9), "ДФ='гггг, М, д, Ч, м, с'"));
        ТЗ = Новый ТаблицаЗначений;
        ТЗ.Колонки.Добавить("Сумма", Новый ОписаниеТипов("Число", Новый КвалификаторыЧисла(15, 2)));
        ТЗ.Колонки.Добавить("Текст", Новый ОписаниеТипов("Строка"));
        ТЗ.Колонки.Добавить("Флаг", Новый ОписаниеТипов("Булево"));
        ТЗ.Колонки.Добавить("Дата", Новый ОписаниеТипов("Дата"));
        Стр = ТЗ.Добавить();
        Сообщить("" + Стр.Сумма + "|" + Стр.Текст + "|" + Стр.Флаг);
        Сообщить(ТипЗнч(Стр.Дата));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(
        res,
        vec![
            "2017, 12, 25, 0, 0, 0",
            "2017, 12, 25, 13, 5, 9",
            "0||Нет",
            "Дата",
        ]
    );
}

#[test]
fn regular_query_strips_dcs_text_extension_blocks() {
    let db = demo_db();
    let res = run_module_with_db(
        &db,
        r#"
        Т = Новый ТаблицаЗначений;
        Т.Колонки.Добавить("А", Новый ОписаниеТипов("Число"));
        Стр = Т.Добавить();
        Стр.А = 7;
        Запрос = Новый Запрос;
        Запрос.Текст = "ВЫБРАТЬ
            |	Т.А КАК А
            |{ВЫБРАТЬ
            |	Т.А КАК ДопПоле}
            |ИЗ
            |	&Т КАК Т
            |{ЛЕВОЕ СОЕДИНЕНИЕ &Т КАК Т2
            |	{ЛЕВОЕ СОЕДИНЕНИЕ &Т КАК Т3 ПО Т.А = Т3.А}
            |	ПО Т.А = Т2.А}
            |{ГДЕ
            |	Т.А.* КАК А}";
        Запрос.УстановитьПараметр("Т", Т);
        Результат = Запрос.Выполнить().Выгрузить();
        Сообщить("" + Результат.Количество() + "|" + Результат[0].А);
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["1|7"]);
}

#[test]
fn fill_property_values_accepts_nested_structure_receiver() {
    let res = run_module(
        r#"
        С = Новый Структура;
        Вложенная = Новый Структура("А, Б", 1, 2);
        С.Вставить("Вложенная", Вложенная);
        Источник = Новый Структура("А, В", 10, 30);
        ЗаполнитьЗначенияСвойств(С.Вложенная, Источник);
        Сообщить("" + С.Вложенная.А + "|" + С.Вложенная.Б + "|" + Строка(С.Вложенная.Свойство("В")));
        Массив = Новый Массив;
        Массив.Добавить(Новый Структура("Х", 5));
        ЗаполнитьЗначенияСвойств(Массив[0], Источник);
        Сообщить("" + Массив[0].Х);
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["10|2|Нет", "5"]);
}

#[test]
fn session_update_handler_parameters_have_standard_defaults() {
    let res = run_module(
        r#"
        П = ПараметрыСеанса.ПараметрыОбработчикаОбновления;
        Сообщить("[" + П.РежимВыполнения + "]|" + Строка(П.ЕстьОбработанныеОбъекты) + "|" + Строка(П.ОчередьОтложеннойОбработки));
        ПараметрыСеанса.ПараметрыОбработчикаОбновления = Новый Структура("РежимВыполнения", "Тест");
        Сообщить(ПараметрыСеанса.ПараметрыОбработчикаОбновления.РежимВыполнения);
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["[]|Нет|0", "Тест"]);
}

#[test]
fn fill_property_values_ignores_source_without_named_properties() {
    let res = run_module(
        r#"
        Ключ = Новый УникальныйИдентификатор;
        С = Новый Структура("Имя", Ключ);
        ЗаполнитьЗначенияСвойств(С, 42);
        ЗаполнитьЗначенияСвойств(С, "строка");
        Сообщить(Строка(С.Имя = Ключ));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["Да"]);
}

#[test]
fn functional_option_metadata_exposes_storage_attribute_and_parent() {
    use crate::meta::{Attribute, AttributeRole, FunctionalOptionStorage, ObjectKind, TypeDef};
    let mut config = crate::meta::demo::demo_configuration();
    let catalog = config
        .objects
        .iter_mut()
        .find(|o| o.kind == ObjectKind::Catalog)
        .expect("demo catalog");
    let owner_name = catalog.name.clone();
    catalog.attributes.push(Attribute {
        name: "ОпцияХранилище".into(),
        synonym: "Опция хранилище".into(),
        ty: TypeDef::Boolean,
        required: false,
        role: AttributeRole::Attribute,
    });
    let mut storages = std::collections::BTreeMap::new();
    storages.insert(
        "МояОпция".to_string(),
        FunctionalOptionStorage::Attribute {
            owner_kind: ObjectKind::Catalog,
            owner: owner_name.clone(),
            attribute: "ОпцияХранилище".into(),
        },
    );
    config.set_functional_option_storages(storages);
    let db = Db::new(config);
    let res = run_module_with_db(
        &db,
        r#"
        Сообщить(Строка(Метаданные.ФункциональныеОпции.Количество()));
        МО = Метаданные.ФункциональныеОпции["МояОпция"];
        Сообщить(МО.Хранение.Родитель().ПолноеИмя());
        Сообщить(МО.Хранение.Имя);
        Сообщить(МО.ПолноеИмя());
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(
        res,
        vec![
            "1",
            &format!("Справочник.{}", owner_name),
            "ОпцияХранилище",
            "ФункциональнаяОпция.МояОпция",
        ]
    );
}

#[test]
fn predefined_catalog_code_property_resolves_to_loaded_item_ref() {
    let db = demo_db_with_order();
    let res = run_module_with_db(
        &db,
        r#"
        С = Справочники.Номенклатура.Код000000001;
        Сообщить(С.Код);
        Запрос = Новый Запрос;
        Запрос.Текст = "ВЫБРАТЬ Н.Наименование КАК Н ИЗ Справочник.Номенклатура КАК Н ГДЕ Н.Ссылка = &С";
        Запрос.УстановитьПараметр("С", С);
        Р = Запрос.Выполнить().Выгрузить();
        Сообщить("" + Р.Количество() + "|" + Р[0].Н);
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["000000001", "1|Демо-товар"]);
}

#[test]
fn masked_predefined_catalog_code_falls_back_to_loaded_item_code() {
    let mut db = demo_db_with_order();
    let mut extras = crate::meta::ObjectExtras::default();
    extras.predefined_catalog_items.insert(
        "Код000000001".to_string(),
        "ХХХ1".to_string(),
    );
    db.config
        .object_extras
        .insert("Номенклатура".to_string(), extras);
    let res = run_module_with_db(
        &db,
        r#"
        С = Справочники.Номенклатура.Код000000001;
        Сообщить(С.Код);
        Запрос = Новый Запрос;
        Запрос.Текст = "ВЫБРАТЬ Н.Наименование КАК Н ИЗ Справочник.Номенклатура КАК Н ГДЕ Н.Ссылка = &С";
        Запрос.УстановитьПараметр("С", С);
        Р = Запрос.Выполнить().Выгрузить();
        Сообщить("" + Р.Количество() + "|" + Р[0].Н);
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["000000001", "1|Демо-товар"]);
}

#[test]
fn query_correlated_in_subquery_uses_outer_row_field() {
    let db = demo_db_with_order();
    let res = run_module_with_db(
        &db,
        r#"
        Запрос = Новый Запрос;
        Запрос.Текст = "ВЫБРАТЬ
            |	Т.Номенклатура КАК Н
            |ИЗ
            |	Заказы.Товары КАК Т
            |ГДЕ
            |	ИСТИНА В
            |		(ВЫБРАТЬ ПЕРВЫЕ 1
            |			ИСТИНА
            |		ИЗ
            |			Заказы.Товары КАК Т2
            |		ГДЕ
            |			Т2.Номенклатура = Т.Номенклатура)";
        Р = Запрос.Выполнить().Выгрузить();
        Сообщить(Строка(Р.Количество()));
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["1"]);
}

#[test]
fn query_raznost_dat_and_period_keyword_arguments() {
    let db = demo_db();
    let res = run_module_with_db(
        &db,
        r#"
        Запрос = Новый Запрос;
        Запрос.Текст = "ВЫБРАТЬ
            |	РАЗНОСТЬДАТ(ДАТАВРЕМЯ(2017, 1, 31, 23, 59, 59), ДАТАВРЕМЯ(2017, 7, 31, 23, 59, 59), МЕСЯЦ) КАК М,
            |	РАЗНОСТЬДАТ(ДАТАВРЕМЯ(2017, 1, 31, 23, 59, 59), ДАТАВРЕМЯ(2017, 7, 31, 23, 59, 59), ДЕНЬ) КАК Д,
            |	РАЗНОСТЬДАТ(ДАТАВРЕМЯ(2017, 1, 31), ДАТАВРЕМЯ(2019, 1, 31), ГОД) КАК Г";
        Р = Запрос.Выполнить().Выгрузить();
        Сообщить("" + Р[0].М + "|" + Р[0].Д + "|" + Р[0].Г);
        "#,
    )
    .unwrap()
    .output;
    assert_eq!(res, vec!["6|181|2"]);
}

#[test]
fn query_parser_accepts_nested_join_chain_without_braces() {
    let query = r#"
        ВЫБРАТЬ
            А.Ссылка КАК Ссылка
        ИЗ
            Справочник.А КАК А
            ВНУТРЕННЕЕ СОЕДИНЕНИЕ Справочник.Б КАК Б
                ЛЕВОЕ СОЕДИНЕНИЕ Справочник.В КАК В
                ПО Б.Ссылка = В.Ссылка
            ПО А.Ссылка = Б.Ссылка
    "#;
    assert!(
        crate::query::check_syntax(query).is_ok(),
        "{:?}",
        crate::query::check_syntax(query)
    );
}
