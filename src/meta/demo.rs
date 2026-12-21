//! Modeled metadata of the demo infobase (`InfoBaseClone`), mirroring the
//! screens currently measured in the live original: catalog "Номенклатура",
//! document "Заказы" with tabular section "Товары", report
//! "РасчетСтоимостиЗаказа". Field lengths and extra attributes are modeled
//! until the real configuration is parsed from `CONFIG`/DBSCHEMA.

use super::*;

fn attr(name: &str, synonym: &str, ty: TypeDef) -> Attribute {
    role_attr(name, synonym, ty, AttributeRole::Attribute)
}

fn role_attr(name: &str, synonym: &str, ty: TypeDef, role: AttributeRole) -> Attribute {
    Attribute {
        name: name.into(),
        synonym: synonym.into(),
        ty,
        required: false,
        role,
    }
}

/// Modeled metadata of the periodic information register "КурсыВалют":
/// dimension `Валюта`, resources `Курс` and `Кратность`, standard `Период`.
pub fn demo_information_register() -> MetadataObject {
    MetadataObject {
        name: "КурсыВалют".into(),
        synonym: "Курсы валют".into(),
        kind: ObjectKind::InformationRegister,
        attributes: vec![
            role_attr(
                "Валюта",
                "Валюта",
                TypeDef::String { length: 10 },
                AttributeRole::Dimension,
            ),
            role_attr(
                "Курс",
                "Курс",
                TypeDef::Number {
                    length: 10,
                    precision: 4,
                },
                AttributeRole::Resource,
            ),
            role_attr(
                "Кратность",
                "Кратность",
                TypeDef::Number {
                    length: 10,
                    precision: 0,
                },
                AttributeRole::Resource,
            ),
        ],
        tabular_sections: vec![],
        forms: vec![],
        module: String::new(),
        posting: false,
        number_length: 0,
        number_auto: false,
        periodic: true,
    }
}

pub fn demo_configuration() -> Configuration {
    let catalog = MetadataObject {
        name: "Номенклатура".into(),
        synonym: "Номенклатура".into(),
        kind: ObjectKind::Catalog,
        attributes: vec![
            attr("Наименование", "Наименование", TypeDef::String { length: 150 }),
            attr(
                "Цена",
                "Цена",
                TypeDef::Number {
                    length: 15,
                    precision: 2,
                },
            ),
        ],
        tabular_sections: vec![],
        forms: vec![
            FormMeta {
                name: "ФормаСписка".into(),
                kind: FormKind::List, module: String::new(), layout: None,
            },
            FormMeta {
                name: "ФормаЭлемента".into(),
                kind: FormKind::Item, module: String::new(), layout: None,
            },
        ],
        module: String::new(),
        posting: false,
        number_length: 9,
        number_auto: true,
        periodic: false,
    };

    let document = MetadataObject {
        name: "Заказы".into(),
        synonym: "Заказы".into(),
        kind: ObjectKind::Document,
        attributes: vec![attr(
            "Комментарий",
            "Комментарий",
            TypeDef::String { length: 200 },
        )],
        tabular_sections: vec![TabularSection {
            name: "Товары".into(),
            synonym: "Товары".into(),
            attributes: vec![
                attr(
                    "Номенклатура",
                    "Номенклатура",
                    TypeDef::Ref {
                        object: "Номенклатура".into(),
                    },
                ),
                attr(
                    "Цена",
                    "Цена",
                    TypeDef::Number {
                        length: 15,
                        precision: 2,
                    },
                ),
                attr(
                    "Количество",
                    "Количество",
                    TypeDef::Number {
                        length: 15,
                        precision: 0,
                    },
                ),
                attr(
                    "Скидка",
                    "Скидка",
                    TypeDef::Number {
                        length: 15,
                        precision: 2,
                    },
                ),
                attr(
                    "Сумма",
                    "Сумма",
                    TypeDef::Number {
                        length: 15,
                        precision: 2,
                    },
                ),
            ],
        }],
        forms: vec![
            FormMeta {
                name: "ФормаСписка".into(),
                kind: FormKind::List, module: String::new(), layout: None,
            },
            FormMeta {
                name: "ФормаДокумента".into(),
                kind: FormKind::Item, module: String::new(), layout: None,
            },
        ],
        module: String::new(),
        posting: true,
        number_length: 8,
        number_auto: true,
        periodic: false,
    };

    let register = MetadataObject {
        name: "ОстаткиТоваров".into(),
        synonym: "Остатки товаров".into(),
        kind: ObjectKind::AccumulationRegister,
        attributes: vec![
            attr(
                "Номенклатура",
                "Номенклатура",
                TypeDef::Ref {
                    object: "Номенклатура".into(),
                },
            ),
            attr(
                "Количество",
                "Количество",
                TypeDef::Number {
                    length: 15,
                    precision: 0,
                },
            ),
        ],
        tabular_sections: vec![],
        forms: vec![],
        module: String::new(),
        posting: false,
        number_length: 0,
        number_auto: false,
        periodic: false,
    };

    let report = MetadataObject {
        name: "РасчетСтоимостиЗаказа".into(),
        synonym: "Расчет стоимости заказа".into(),
        kind: ObjectKind::Report,
        attributes: vec![],
        tabular_sections: vec![],
        forms: vec![],
        module: String::new(),
        posting: false,
        number_length: 0,
        number_auto: false,
        periodic: false,
    };

    Configuration {
        name: "Учёт".into(),
        synonym: "Учёт".into(),
        version: "1.0".into(),
        objects: vec![catalog, document, register, report],
        object_tables: Vec::new(),
        subsystems: vec![
            "Номенклатура".into(),
            "Заказы".into(),
            "Журналы документов".into(),
            "Перечисления".into(),
            "Отчеты".into(),
            "РасчетСтоимостиЗаказа".into(),
        ],
        subsystem_defs: Vec::new(),
        metadata_refs: Vec::new(),
        object_extras: Default::default(),
        common_modules: Vec::new(),
        templates: Vec::new(),
    }
}
