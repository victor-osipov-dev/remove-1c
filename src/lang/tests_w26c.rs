//! Tests for W26-3: report building BSL objects backed by `query::dcs`:
//! `СхемаКомпоновкиДанных`, `НастройкиКомпоновкиДанных`,
//! `ПроцессорКомпоновкиДанных` (+ selection), `ПостроительОтчета`, the
//! `ПолеКомпоновкиДанных`/`ПараметрКомпоновкиДанных`/`ПараметрВыбора`/
//! `ОписаниеОповещения` descriptors and the DCS appearance applied to
//! `ТабличныйДокумент` HTML output.

use super::{
    run_module, run_module_with_db, run_module_with_db_mut_with_form, FormContext, LangError,
};
use crate::core::{Db, Value};
use crate::meta::demo::demo_configuration;
use crate::meta::{DcsTemplateDef, MetadataObject, ObjectExtras, ObjectKind};
use std::path::{Path, PathBuf};

fn bsl_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .replace('"', "\"\"")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "remove1c_w26c_{}_{}_{}",
            tag,
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const SCHEMA_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<SchemaFile xmlns="" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema">
    <dataSet xsi:type="DataSetQuery">
      <name>НаборДанных1</name>
      <field xsi:type="DataSetFieldField">
        <dataPath>Наименование</dataPath>
        <field>Наименование</field>
      </field>
      <field xsi:type="DataSetFieldField">
        <dataPath>Цена</dataPath>
        <field>Цена</field>
      </field>
      <query>ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура ГДЕ Цена &gt;= &amp;МинЦена УПОРЯДОЧИТЬ ПО Наименование</query>
    </dataSet>
    <totalField>
      <dataPath>СуммаЦены</dataPath>
      <expression>Сумма(Цена)</expression>
    </totalField>
    <parameter>
      <name>МинЦена</name>
      <title xsi:type="xs:string">Минимальная цена</title>
      <value xsi:type="xs:decimal">0</value>
    </parameter>
  </dataCompositionSchema>
</SchemaFile>"#;

const SETTINGS_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Settings xmlns="http://v8.1c.ru/8.1/data-composition-system/settings" xmlns:dcscor="http://v8.1c.ru/8.1/data-composition-system/core" xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <selection>
    <item xsi:type="SelectedItemField"><field>Наименование</field></item>
    <item xsi:type="SelectedItemField"><field>Цена</field></item>
  </selection>
  <appearance>
    <dcscor:item xsi:type="SettingsParameterValue">
      <dcscor:parameter>ЦветФона</dcscor:parameter>
      <dcscor:value xsi:type="xs:string">#F0F0F0</dcscor:value>
    </dcscor:item>
  </appearance>
  <conditionalAppearance>
    <item>
      <use>true</use>
      <selection><item><field>Цена</field></item></selection>
      <filter>
        <item xsi:type="FilterItemComparison">
          <left xsi:type="dcscor:Field">Цена</left>
          <comparisonType>GreaterOrEqual</comparisonType>
          <right xsi:type="xs:decimal">100</right>
        </item>
      </filter>
      <appearance>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>ЦветТекста</dcscor:parameter>
          <dcscor:value xsi:type="v8ui:Color">#FF0000</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>ГоризонтальноеПоложение</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">Right</dcscor:value>
        </dcscor:item>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Формат</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">ЧДЦ=2</dcscor:value>
        </dcscor:item>
      </appearance>
    </item>
    <item>
      <use>true</use>
      <selection><item><field>Наименование</field></item></selection>
      <filter>
        <item xsi:type="FilterItemComparison">
          <left xsi:type="dcscor:Field">Цена</left>
          <comparisonType>Less</comparisonType>
          <right xsi:type="xs:decimal">100</right>
        </item>
      </filter>
      <appearance>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Текст</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">дешево</dcscor:value>
        </dcscor:item>
      </appearance>
    </item>
    <item>
      <use>false</use>
      <selection><item><field>Цена</field></item></selection>
      <filter/>
      <appearance>
        <dcscor:item xsi:type="SettingsParameterValue">
          <dcscor:parameter>Видимость</dcscor:parameter>
          <dcscor:value xsi:type="xs:string">false</dcscor:value>
        </dcscor:item>
      </appearance>
    </item>
  </conditionalAppearance>
</Settings>"#;

/// Demo configuration with a `ОтчетСКД` report carrying one DCS template
/// (schema + settings with unconditional/conditional appearance) and
/// `Номенклатура` items with prices.
fn db_with_report() -> Db {
    let mut config = demo_configuration();
    config.objects.push(MetadataObject {
        name: "ОтчетСКД".into(),
        synonym: "Отчёт СКД".into(),
        kind: ObjectKind::Report,
        attributes: Vec::new(),
        tabular_sections: Vec::new(),
        forms: Vec::new(),
        module: String::new(),
        posting: false,
        number_length: 0,
        number_auto: false,
        periodic: false,
    });
    config.object_extras.insert(
        "ОтчетСКД".into(),
        ObjectExtras {
            dcs_templates: vec![DcsTemplateDef {
                guid: "eeeeeeee-0000-0000-0000-0000000000c3".into(),
                name: "ОсновнаяСхемаКомпоновкиДанных".into(),
                synonym: "Основная схема компоновки данных".into(),
                schema_xml: Some(SCHEMA_XML.into()),
                settings_xml: vec![SETTINGS_XML.into()],
            }],
            ..Default::default()
        },
    );
    let mut db = Db::new(config);
    for (name, price) in [("Альфа", 150.0), ("Бета", 60.0), ("Гамма", 200.0)] {
        let item = db.create_catalog_item("Номенклатура", "", name).unwrap();
        db.catalog_item_mut("Номенклатура", &item.key)
            .unwrap()
            .attrs
            .insert("Цена".into(), Value::Number(price));
    }
    db
}

fn err_text_with_db(db: &Db, source: &str) -> String {
    match run_module_with_db(db, source) {
        Ok(res) => panic!("expected runtime error, got output {:?}", res.output),
        Err(error) => error.to_string(),
    }
}

#[test]
fn dcs_schema_from_report_manager_and_processor_selection() {
    let db = db_with_report();
    let source = r#"
    Схема = Отчеты.ОтчетСКД.СхемаКомпоновкиДанных;
    Сообщить(ТипЗнч(Схема));
    Сообщить(Строка(Схема.НаборыДанных.Количество()) + "|" + Схема.НаборыДанных[0].Имя + "|" + Схема.НаборыДанных[0].Запрос);
    Сообщить(Строка(Схема.Параметры.Количество()) + "|" + Схема.Параметры.Найти("МинЦена").Заголовок + "|" + Строка(Схема.Параметры[0].Значение));
    Процессор = Новый ПроцессорКомпоновкиДанных;
    Процессор.Инициализировать(Схема, Новый Структура);
    Выборка = Процессор.Выбрать();
    Пока Выборка.Следующий() Цикл
        Сообщить(Выборка.ТипЗаписи() + "|" + Выборка.Наименование + "|" + Строка(Выборка.Цена) + "|" + Строка(Выборка["Цена"]));
    КонецЦикла;
    Сообщить(Строка(Выборка.Следующий()));
    "#;
    let result = run_module_with_db(&db, source).expect("run DCS processor script");
    assert_eq!(
        result.output,
        vec![
            "СхемаКомпоновкиДанных",
            "1|НаборДанных1|ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура ГДЕ Цена >= &МинЦена УПОРЯДОЧИТЬ ПО Наименование",
            "1|Минимальная цена|0",
            "ДетальнаяЗапись|Альфа|150|150",
            "ДетальнаяЗапись|Бета|60|60",
            "ДетальнаяЗапись|Гамма|200|200",
            "Нет",
        ]
    );
}

#[test]
fn dcs_processor_grouping_totals_parameters_and_record_types() {
    let mut db = db_with_report();
    // Second "Альфа" item so the grouping by Наименование aggregates two rows.
    let item = db.create_catalog_item("Номенклатура", "", "Альфа").unwrap();
    db.catalog_item_mut("Номенклатура", &item.key)
        .unwrap()
        .attrs
        .insert("Цена".into(), Value::Number(90.0));

    let source = r#"
    Схема = Отчеты.ОтчетСКД.СхемаКомпоновкиДанных;
    Настройки = Схема.НастройкиПоУмолчанию;
    Настройки.Поля.Очистить();
    Настройки.Группировка.Добавить("Наименование");
    Настройки.Итоги = Истина;
    Параметры = Новый Структура("МинЦена", 50);
    Процессор = Новый ПроцессорКомпоновкиДанных;
    Процессор.Инициализировать(Схема, Параметры, Настройки);
    Выборка = Процессор.Выбрать();
    Пока Выборка.Следующий() Цикл
        Поля = Выборка.Поля;
        Сообщить(Выборка.ТипЗаписи() + "|" + Выборка.Наименование + "|" + Строка(Поля.СуммаЦены));
    КонецЦикла;
    Выборка.Сбросить();
    Сообщить(Строка(Выборка.Следующий()) + "|" + Выборка.ТипЗаписи());
    "#;
    let result = run_module_with_db(&db, source).expect("run grouped DCS");
    assert_eq!(
        result.output,
        vec![
            "Итог|Альфа|240",
            "Итог|Бета|60",
            "Итог|Гамма|200",
            "ОбщийИтог||500",
            "Да|Итог",
        ]
    );

    // The default settings of the schema (no grouping) return detail rows;
    // the parameter override is honored and the selection restarts on each
    // `Выбрать()`.
    let source = r#"
    Схема = Отчеты.ОтчетСКД.СхемаКомпоновкиДанных;
    Параметры = Новый Структура("МинЦена", 100);
    Процессор = Новый ПроцессорКомпоновкиДанных;
    Процессор.Инициализировать(Схема, Параметры);
    Выборка = Процессор.Выбрать();
    Пока Выборка.Следующий() Цикл
        Сообщить(Выборка.ТипЗаписи() + "|" + Выборка.Наименование + "|" + Строка(Выборка.Цена));
    КонецЦикла;
    Сообщить(Строка(Выборка.ПолучитьЗначение("Наименование")));
    "#;
    let err = err_text_with_db(&db, source);
    assert!(
        err.contains("выборка не позиционирована на записи"),
        "error: {}",
        err
    );

    let source = r#"
    Схема = Отчеты.ОтчетСКД.СхемаКомпоновкиДанных;
    Процессор = Новый ПроцессорКомпоновкиДанных;
    Процессор.Инициализировать(Схема, Новый Структура("МинЦена", 50));
    Выборка = Процессор.Выбрать();
    Пока Выборка.Следующий() Цикл
        Сообщить(Выборка.ТипЗаписи() + "|" + Выборка.Наименование + "|" + Строка(Выборка.Цена) + "|" + Строка(Выборка.ПолучитьЗначение("Цена")));
    КонецЦикла;
    "#;
    let result = run_module_with_db(&db, source).expect("run default DCS");
    assert_eq!(
        result.output,
        vec![
            "ДетальнаяЗапись|Альфа|150|150",
            "ДетальнаяЗапись|Альфа|90|90",
            "ДетальнаяЗапись|Бета|60|60",
            "ДетальнаяЗапись|Гамма|200|200",
        ]
    );
}

#[test]
fn dcs_schema_built_by_script_with_settings_collections() {
    let db = db_with_report();
    let source = r#"
    Схема = Новый СхемаКомпоновкиДанных("СвояСхема");
    Сообщить(Схема.Имя + "|" + Строка(Схема.НаборыДанных.Количество()));
    Набор = Схема.НаборыДанных.Добавить();
    Набор.Имя = "Товары";
    Набор.Запрос = "ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура";
    Сообщить(Набор.Имя + "|" + Строка(Схема.НаборыДанных.Количество()));
    Пар = Схема.Параметры.Добавить("МинЦена", 100);
    Пар.Значение = 100;
    Сообщить(Пар.Имя + "|" + Строка(Пар.Значение) + "|" + Строка(Схема.Параметры.Количество()));
    Для Каждого Н Из Схема.НаборыДанных Цикл
        Сообщить("Набор:" + Н.Имя);
    КонецЦикла;
    Для Каждого ПарамИзСхемы Из Схема.Параметры Цикл
        Сообщить("ИзСхемы:" + ПарамИзСхемы.Имя + "=" + Строка(ПарамИзСхемы.Значение));
    КонецЦикла;
    Настройки = Новый НастройкиКомпоновкиДанных;
    ПолеНаим = Новый ПолеКомпоновкиДанных("Наименование");
    ПолеЦена = Новый ПолеКомпоновкиДанных("Цена");
    Настройки.Поля.Добавить(ПолеНаим);
    Настройки.Поля.Добавить(ПолеЦена);
    Настройки.Порядок.Добавить("Цена Убыв");
    Настройки.Отбор.Вставить(ПолеЦена, 60);
    Сообщить(Строка(Настройки.Отбор.Цена) + "|" + Настройки.Поля[0] + "|" + Настройки.Поля[1] + "|" + Настройки.Порядок[0] + "|" + Строка(Настройки.Итоги));
    Процессор = Новый ПроцессорКомпоновкиДанных;
    Процессор.Инициализировать(Схема, Новый Структура("МинЦена", 50), Настройки);
    Выборка = Процессор.Выбрать();
    Пока Выборка.Следующий() Цикл
        Сообщить(Выборка.Наименование + "=" + Строка(Выборка.Цена));
    КонецЦикла;
    // Only the item with Цена = 60 matches the filter.
    Настройки.Отбор.Очистить();
    Процессор.Инициализировать(Схема, Новый Структура("МинЦена", 50), Настройки);
    Выборка = Процессор.Выбрать();
    Пока Выборка.Следующий() Цикл
        Сообщить(Выборка.Наименование + "=" + Строка(Выборка.Цена));
    КонецЦикла;
    "#;
    let result = run_module_with_db(&db, source).expect("run script-built schema");
    assert_eq!(
        result.output,
        vec![
            "СвояСхема|0",
            "Товары|1",
            "МинЦена|100|1",
            "Набор:Товары",
            "ИзСхемы:МинЦена=100",
            "60|Наименование|Цена|Цена Убыв|Нет",
            "Бета=60",
            "Гамма=200",
            "Альфа=150",
            "Бета=60",
        ]
    );
}

#[test]
fn dcs_processor_selection_returns_value_table_and_copies() {
    let db = db_with_report();
    let source = r#"
    Схема = Отчеты.ОтчетСКД.СхемаКомпоновкиДанных;
    Процессор = Новый ПроцессорКомпоновкиДанных;
    Процессор.Инициализировать(Схема, Новый Структура, Схема.НастройкиПоУмолчанию);
    Таблица = Процессор.ПолучитьТаблицуЗначений();
    Сообщить(ТипЗнч(Таблица) + "|" + Строка(Таблица.Количество()) + "|" + Строка(Таблица.Колонки.Количество()));
    Стр = Таблица[0];
    Сообщить(Стр.Наименование + "|" + Строка(Стр.Цена));
    Копия = Процессор.Скопировать();
    Сообщить(ТипЗнч(Копия));
    "#;
    let result = run_module_with_db(&db, source).expect("run processor value table");
    assert_eq!(
        result.output,
        vec![
            "ТаблицаЗначений|3|2",
            "Альфа|150",
            "ПроцессорКомпоновкиДанных",
        ]
    );
}

#[test]
fn report_builder_text_query_executes_and_returns_value_table() {
    let db = db_with_report();
    let source = r#"
    Построитель = Новый ПостроительОтчета;
    Построитель.ТекстЗапроса = "ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура ГДЕ Цена >= &МинЦена УПОРЯДОЧИТЬ ПО Наименование";
    Построитель.Параметры.Вставить("МинЦена", 100);
    Сообщить(ТипЗнч(Построитель) + "|" + Построитель.ИсточникДанных + "|" + Строка(Построитель.Параметры.МинЦена));
    Построитель.Выполнить();
    ТЗ = Построитель.ПолучитьТаблицуЗначений();
    Сообщить(ТипЗнч(ТЗ) + "|" + Строка(ТЗ.Количество()) + "|" + Строка(ТЗ.Колонки.Количество()));
    Для Каждого Стр Из ТЗ Цикл
        Сообщить(Стр.Наименование + "=" + Строка(Стр.Цена));
    КонецЦикла;
    Построитель.Параметры.Удалить("МинЦена");
    Построитель.Параметры.Вставить("МинЦена", 0);
    Построитель.Выполнить();
    ТЗ = Построитель.ПолучитьТаблицуЗначений();
    Сообщить(Строка(ТЗ.Количество()));
    Копия = Построитель.Скопировать();
    Сообщить(ТипЗнч(Копия) + "|" + Строка(Копия.ТекстЗапроса = Построитель.ТекстЗапроса));
    "#;
    let result = run_module_with_db(&db, source).expect("run report builder");
    assert_eq!(
        result.output,
        vec![
            "ПостроительОтчета||100",
            "ТаблицаЗначений|2|2",
            "Альфа=150",
            "Гамма=200",
            "3",
            "ПостроительОтчета|Да",
        ]
    );
}

#[test]
fn report_builder_with_schema_outputs_styled_document_and_html_file() {
    let db = db_with_report();
    let dir = TempDir::new("builder_html");
    let html_path = dir.0.join("report.html");
    let source = format!(
        r#"
    Построитель = Новый ПостроительОтчета;
    Построитель.СхемаКомпоновкиДанных = Отчеты.ОтчетСКД.ПолучитьМакет("ОсновнаяСхемаКомпоновкиДанных");
    Сообщить(ТипЗнч(Построитель.СхемаКомпоновкиДанных));
    ТабДок = Новый ТабличныйДокумент;
    Построитель.Вывести(ТабДок);
    Сообщить(ТипЗнч(ТабДок));
    Сообщить(ТабДок.ПолучитьТекст());
    HTML = ТабДок.ПолучитьHTML();
    Сообщить(Строка(СтрНайти(HTML, "color:#FF0000") > 0));
    Сообщить(Строка(СтрНайти(HTML, "background-color:#F0F0F0") > 0));
    Сообщить(Строка(СтрНайти(HTML, "text-align:right") > 0));
    Сообщить(Строка(СтрНайти(HTML, "150.00") > 0));
    Сообщить(Строка(СтрНайти(HTML, "дешево") > 0));
    Сообщить(Строка(СтрНайти(HTML, "<th>Наименование</th><th>Цена</th>") > 0));
    ТабДок.Записать("{}");
    "#,
        bsl_path(&html_path)
    );
    let result = run_module_with_db(&db, &source).expect("run builder with schema");
    assert_eq!(result.output[0], "СхемаКомпоновкиДанных");
    assert_eq!(result.output[1], "ТабличныйДокумент");
    assert_eq!(
        result.output[2],
        "Альфа\t150.00\r\nдешево\t60\r\nГамма\t200.00"
    );
    assert_eq!(
        &result.output[3..],
        &["Да", "Да", "Да", "Да", "Да", "Да"]
    );
    let html = std::fs::read_to_string(&html_path).expect("html written");
    assert!(html.contains("color:#FF0000"), "{}", html);
    assert!(html.contains("background-color:#F0F0F0"));
    assert!(html.contains("дешево"));
    assert!(html.contains("<table>"));
}

#[test]
fn report_builder_settings_collection_mutation_and_order() {
    let db = db_with_report();
    let source = r#"
    Построитель = Новый ПостроительОтчета;
    Построитель.ТекстЗапроса = "ВЫБРАТЬ Наименование, Цена ИЗ Номенклатура";
    Построитель.Настройки.Поля.Добавить("Наименование");
    Построитель.Настройки.Поля.Добавить("Цена");
    Построитель.Настройки.Порядок.Добавить("Цена Убыв");
    Сообщить(Построитель.Настройки.Порядок[0] + "|" + Строка(Построитель.Настройки.Поля.Количество()) + "|" + Строка(Построитель.Настройки.Итоги));
    ТЗ = Построитель.ПолучитьТаблицуЗначений();
    Для Каждого Стр Из ТЗ Цикл
        Сообщить(Стр.Наименование + "=" + Строка(Стр.Цена));
    КонецЦикла;
    "#;
    let result = run_module_with_db(&db, source).expect("run builder settings");
    assert_eq!(
        result.output,
        vec![
            "Цена Убыв|2|Нет",
            "Гамма=200",
            "Альфа=150",
            "Бета=60",
        ]
    );
}

#[test]
fn report_builder_schema_from_object_module_getlayout_builtin() {
    let mut db = db_with_report();
    let context = FormContext::new("ФормаОтчета")
        .with_title("Отчёт")
        .with_object_name("ОтчетСКД")
        .with_object_kind(ObjectKind::Report);
    let source = r#"
    Схема = ПолучитьМакет("ОсновнаяСхемаКомпоновкиДанных");
    Сообщить(ТипЗнч(Схема) + "|" + Схема.Имя + "|" + Строка(Схема.НаборыДанных.Количество()));
    Схема2 = ОтчетОбъект.ПолучитьМакет("ОсновнаяСхемаКомпоновкиДанных");
    Сообщить(ТипЗнч(Схема2));
    "#;
    let outcome =
        run_module_with_db_mut_with_form(&mut db, source, &context).expect("run object module");
    assert_eq!(
        outcome.result.output,
        vec![
            "СхемаКомпоновкиДанных|ОсновнаяСхемаКомпоновкиДанных|1",
            "СхемаКомпоновкиДанных",
        ]
    );
}

#[test]
fn dcs_descriptors_properties_assignment_and_errors() {
    let result = run_module(
        r#"
        Поле = Новый ПолеКомпоновкиДанных("Набор.Наименование");
        Поле.Заголовок = "Товар";
        Поле.Видимость = Ложь;
        Сообщить(Поле.ПутьКДанным + "|" + Поле.Имя + "|" + Поле.Заголовок + "|" + Строка(Поле.Видимость));
        Пар = Новый ПараметрКомпоновкиДанных("МинЦена", 100);
        Пар.Значение = 150;
        Сообщить(Пар.Имя + "|" + Строка(Пар.Значение) + "|" + Пар.Заголовок);
        Выбор = Новый ПараметрВыбора("Отбор.Цена", 60);
        Сообщить(Выбор.Имя + "|" + Строка(Выбор.Значение));
        О = Новый ОписаниеОповещения("Обработка", Неопределено);
        Сообщить(Строка(О.ПараметрыОповещения = Неопределено));
        О.ДополнительныеПараметры = 5;
        Сообщить(Строка(О.ДополнительныеПараметры));
        "#,
    )
    .unwrap();
    assert_eq!(
        result.output,
        vec![
            "Набор.Наименование|Наименование|Товар|Нет",
            "МинЦена|150|МинЦена",
            "Отбор.Цена|60",
            "Да",
            "5",
        ]
    );
    for source in [
        "П = Новый ПолеКомпоновкиДанных(\"x\"); П.НетМетода();",
        "П = Новый ПараметрКомпоновкиДанных(\"x\"); П.НетМетода();",
        "П = Новый ПараметрВыбора; П.НетМетода();",
        "О = Новый ОписаниеОповещения(\"x\", Неопределено); О.НетМетода();",
    ] {
        let err: LangError = run_module(source).unwrap_err();
        assert!(
            err.to_string().contains("не поддерживается"),
            "source: {} error: {}",
            source,
            err
        );
    }
}

#[test]
fn dcs_objects_without_db_or_initialization_fail_cleanly() {
    // No DB context: reading a report schema / executing requires a database.
    let err = run_module("Схема = Отчеты.ОтчетСКД.СхемаКомпоновкиДанных;").unwrap_err().to_string();
    assert!(
        err.contains("нет контекста базы данных")
            || err.contains("не найден")
            || err.contains("нет схемы компоновки данных"),
        "error: {}",
        err
    );

    let db = db_with_report();
    // Processor not initialized.
    let err = err_text_with_db(
        &db,
        "Процессор = Новый ПроцессорКомпоновкиДанных; В = Процессор.Выбрать();",
    );
    assert!(err.contains("не инициализирован"), "error: {}", err);
    let err = err_text_with_db(
        &db,
        "Процессор = Новый ПроцессорКомпоновкиДанных; Процессор.Инициализировать(Новый Структура);",
    );
    assert!(err.contains("не передана СхемаКомпоновкиДанных"), "error: {}", err);

    // Builder without query text or schema.
    let err = err_text_with_db(
        &db,
        "Построитель = Новый ПостроительОтчета; Построитель.Выполнить();",
    );
    assert!(
        err.contains("не заданы ТекстЗапроса или СхемаКомпоновкиДанных"),
        "error: {}",
        err
    );
    let err = err_text_with_db(
        &db,
        "Построитель = Новый ПостроительОтчета; ТабДок = Новый ТабличныйДокумент; Построитель.Вывести(ТабДок);",
    );
    assert!(
        err.contains("не заданы ТекстЗапроса или СхемаКомпоновкиДанных"),
        "error: {}",
        err
    );

    // Unknown methods and properties report clear errors.
    let err = err_text_with_db(&db, "Схема = Новый СхемаКомпоновкиДанных; Схема.НетМетода();");
    assert!(
        err.contains("метод СхемаКомпоновкиДанных.НетМетода не поддерживается"),
        "error: {}",
        err
    );
    let err = err_text_with_db(
        &db,
        "Построитель = Новый ПостроительОтчета; Построитель.НетМетода();",
    );
    assert!(
        err.contains("метод ПостроительОтчета.НетМетода не поддерживается"),
        "error: {}",
        err
    );
    let err = err_text_with_db(
        &db,
        "Процессор = Новый ПроцессорКомпоновкиДанных; Процессор.НетМетода();",
    );
    assert!(
        err.contains("метод ПроцессорКомпоновкиДанных.НетМетода не поддерживается"),
        "error: {}",
        err
    );

    // Report without a DCS template fails clearly.
    let err = err_text_with_db(&db, "Схема = Отчеты.РасчетСтоимостиЗаказа.СхемаКомпоновкиДанных;");
    assert!(
        err.contains("нет схемы компоновки данных"),
        "error: {}",
        err
    );
    // Assigning a non-schema value to the builder's schema property.
    let err = err_text_with_db(
        &db,
        "Построитель = Новый ПостроительОтчета; Построитель.СхемаКомпоновкиДанных = 42;",
    );
    assert!(err.contains("ожидалась СхемаКомпоновкиДанных"), "error: {}", err);
}

#[test]
fn dcs_processor_unknown_method_and_selection_errors() {
    let db = db_with_report();
    let err = err_text_with_db(
        &db,
        r#"
        Схема = Отчеты.ОтчетСКД.СхемаКомпоновкиДанных;
        Процессор = Новый ПроцессорКомпоновкиДанных;
        Процессор.Инициализировать(Схема);
        Выборка = Процессор.Выбрать();
        Сообщить(Выборка.Наименование);
        "#,
    );
    assert!(
        err.contains("выборка не позиционирована на записи"),
        "error: {}",
        err
    );
    let err = err_text_with_db(
        &db,
        r#"
        Схема = Отчеты.ОтчетСКД.СхемаКомпоновкиДанных;
        Процессор = Новый ПроцессорКомпоновкиДанных;
        Процессор.Инициализировать(Схема);
        Выборка = Процессор.Выбрать();
        Выборка.Следующий();
        Сообщить(Выборка.НетТакогоПоля);
        "#,
    );
    assert!(err.contains("у выборки нет поля НетТакогоПоля"), "error: {}", err);
}
