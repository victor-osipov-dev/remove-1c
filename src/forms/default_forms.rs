//! Auto-generated ("default") forms for metadata objects that have no form
//! defined in the configuration.
//!
//! 1C generates a managed item/list form from the object metadata when the
//! configuration does not declare one. This module models that behaviour on
//! top of the logical [`FormModel`]:
//!
//! * an item form shows the standard fields of the object kind
//!   (`Код`/`Наименование` for catalogs, `Номер`/`Дата`/`Проведен` for
//!   documents), then every object attribute in declaration order, then each
//!   tabular section as a table with its columns;
//! * a list form shows a table with `Код`/`Наименование` (catalog) or
//!   `Дата`/`Номер`/`Проведен` (document) followed by the object attributes;
//! * register forms show the standard register fields (`Период`, `Регистратор`)
//!   followed by dimensions and resources in metadata order (see
//!   [`build_register_list_form`] / [`build_register_record_form`]).
//!
//! [`item_form`] and [`list_form`] are the entry points used by the runtime:
//! they *prefer a configured form* when `MetadataObject::forms` has one of the
//! requested kind and fall back to the generated form otherwise. Only the
//! form's identity (name) is available in this layer; its layout is parsed by
//! [`crate::meta::forms`], so a configured form is modeled as the metadata
//! structure carrying the configured form's name in [`FormModel::title`].

use super::{ElementKind, FormAttribute, FormCommand, FormElement, FormModel};
use super::managed::ConditionalAppearance;
use crate::meta::{Attribute, AttributeRole, FormKind, FormMeta, MetadataObject, ObjectKind, TypeDef};
use std::collections::BTreeMap;

fn form_attribute(name: &str, ty: TypeDef, main: bool) -> FormAttribute {
    FormAttribute {
        name: name.into(),
        ty: Some(ty),
        main,
    }
}

/// Standard fields of the object kind, in 1C display order.
fn standard_attributes(meta: &MetadataObject) -> Vec<FormAttribute> {
    match meta.kind {
        ObjectKind::Catalog => vec![
            form_attribute(
                "Код",
                TypeDef::String {
                    length: meta.number_length.max(1),
                },
                false,
            ),
            form_attribute("Наименование", TypeDef::String { length: 150 }, true),
        ],
        ObjectKind::Document => vec![
            form_attribute(
                "Номер",
                TypeDef::String {
                    length: meta.number_length.max(1),
                },
                false,
            ),
            form_attribute("Дата", TypeDef::Date, false),
            form_attribute("Проведен", TypeDef::Boolean, false),
        ],
        _ => Vec::new(),
    }
}

fn item_commands(meta: &MetadataObject) -> Vec<FormCommand> {
    let mut commands = vec![FormCommand {
        name: "ПровестиИЗакрыть".into(),
        title: "Провести и закрыть".into(),
        action: "post_close".into(),
        enabled_when: None,
    }];
    commands.push(FormCommand {
        name: "Записать".into(),
        title: "Записать".into(),
        action: "write".into(),
        enabled_when: None,
    });
    commands.push(FormCommand {
        name: "Провести".into(),
        title: "Провести".into(),
        action: "post".into(),
        enabled_when: if meta.kind == ObjectKind::Document {
            Some("Проведен = Ложь".into())
        } else {
            None
        },
    });
    commands.push(FormCommand {
        name: "Еще".into(),
        title: "Еще".into(),
        action: "more".into(),
        enabled_when: None,
    });
    commands
}

/// Build the default item form of a metadata object from its structure.
pub fn build_item_form(meta: &MetadataObject) -> FormModel {
    let mut elements = Vec::new();
    if meta.kind == ObjectKind::Document {
        elements.push(FormElement::button(
            "Провести и закрыть",
            "Провести и закрыть",
        ));
    }
    elements.push(FormElement::button("Записать", "Записать"));
    if meta.kind == ObjectKind::Document {
        elements.push(FormElement::button("Провести", "Провести"));
    }
    elements.push(FormElement::button("Еще", "Еще"));

    let mut attributes = standard_attributes(meta);
    for a in &attributes {
        elements.push(FormElement::field(&a.name, &a.name, &a.name));
    }
    for a in &meta.attributes {
        if !attributes.iter().any(|x| x.name == a.name) {
            attributes.push(form_attribute(&a.name, a.ty.clone(), false));
        }
        if !elements.iter().any(|e| e.name == a.name) {
            elements.push(FormElement::field(&a.name, &a.name, &a.synonym));
        }
    }
    for ts in &meta.tabular_sections {
        let mut columns = vec![FormElement::field("N", "N", "N")];
        for a in &ts.attributes {
            columns.push(FormElement::field(&a.name, &a.name, &a.synonym));
        }
        elements.push(FormElement {
            name: ts.name.clone(),
            kind: ElementKind::Table,
            data_path: ts.name.clone(),
            title: ts.synonym.clone(),
            children: columns,
            visible: true,
        });
    }

    FormModel {
        appearance: ConditionalAppearance::default(),
            groups: Vec::new(),
            module_error: None,
        layout_geometry: BTreeMap::new(),
        list_columns: Vec::new(),
        dynamic_list: false,
        object: meta.name.clone(),
        object_kind: meta.kind.clone(),
        kind: FormKind::Item,
        title: meta.synonym.clone(),
        attributes,
        elements,
        commands: item_commands(meta),
        events: BTreeMap::new(),
        command_handlers: BTreeMap::new(),
        module: String::new(),
    }
}

/// Build the default list form of a metadata object from its structure.
pub fn build_list_form(meta: &MetadataObject) -> FormModel {
    let mut columns = match meta.kind {
        ObjectKind::Catalog => vec![
            FormElement::field("Код", "Код", "Код"),
            FormElement::field("Наименование", "Наименование", "Наименование"),
        ],
        ObjectKind::Document => vec![
            FormElement::field("Дата", "Дата", "Дата"),
            FormElement::field("Номер", "Номер", "Номер"),
            FormElement::field("Проведен", "Проведен", ""),
        ],
        _ => Vec::new(),
    };
    for a in &meta.attributes {
        if !columns.iter().any(|c| c.name == a.name) {
            columns.push(FormElement::field(&a.name, &a.name, &a.synonym));
        }
    }

    FormModel {
        appearance: ConditionalAppearance::default(),
            groups: Vec::new(),
            module_error: None,
        layout_geometry: BTreeMap::new(),
        list_columns: Vec::new(),
        dynamic_list: false,
        object: meta.name.clone(),
        object_kind: meta.kind.clone(),
        kind: FormKind::List,
        title: meta.synonym.clone(),
        attributes: Vec::new(),
        elements: vec![
            FormElement::button("Создать", "Создать"),
            FormElement::button("Удалить", "Удалить"),
            FormElement::button("Еще", "Еще"),
            FormElement {
                name: "Список".into(),
                kind: ElementKind::Table,
                data_path: meta.name.clone(),
                title: meta.synonym.clone(),
                children: columns,
                visible: true,
            },
        ],
        commands: vec![
            FormCommand {
                name: "Создать".into(),
                title: "Создать".into(),
                action: "create".into(),
                enabled_when: None,
            },
            FormCommand {
                name: "Провести".into(),
                title: "Провести".into(),
                action: "post".into(),
                enabled_when: if meta.kind == ObjectKind::Document {
                    Some("Проведен = Ложь".into())
                } else {
                    None
                },
            },
        ],
        events: BTreeMap::new(),
        command_handlers: BTreeMap::new(),
        module: String::new(),
    }
}

/// True when no item form is defined in the configuration, i.e. the runtime
/// would use the auto-generated default.
pub fn uses_default_item_form(meta: &MetadataObject) -> bool {
    meta.form(FormKind::Item).is_none()
}

/// True when no list form is defined in the configuration.
pub fn uses_default_list_form(meta: &MetadataObject) -> bool {
    meta.form(FormKind::List).is_none()
}

fn names_eq(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
}

fn enrich_element_from_meta(element: &mut FormElement, meta: &MetadataObject) {
    if matches!(
        element.kind,
        ElementKind::Field | ElementKind::Table | ElementKind::CheckBox
    ) {
        // Prefer matching by the element's own name, then by the last segment
        // of its layout data path (`Список.Дата` -> `Дата`).
        let suffix_key = element
            .data_path
            .rsplit('.')
            .next()
            .unwrap_or("")
            .to_string();
        let attr_match = meta
            .attributes
            .iter()
            .find(|a| names_eq(&a.name, &element.name))
            .or_else(|| {
                if suffix_key.is_empty() || suffix_key == element.data_path {
                    None
                } else {
                    meta.attributes.iter().find(|a| names_eq(&a.name, &suffix_key))
                }
            });
        if let Some(attr) = attr_match {
            if !attr.synonym.trim().is_empty() {
                element.title = attr.synonym.clone();
            }
            if names_eq(&attr.name, &element.name)
                || matches!(element.kind, ElementKind::Field | ElementKind::CheckBox)
            {
                element.data_path = attr.name.clone();
            }
        } else if let Some(section) = meta
            .tabular_sections
            .iter()
            .find(|s| names_eq(&s.name, &element.name))
        {
            if !section.synonym.trim().is_empty() {
                element.title = section.synonym.clone();
            }
            element.data_path = section.name.clone();
        } else if let Some(title) = super::standard_column_title(&element.name) {
            if matches!(element.kind, ElementKind::Field | ElementKind::CheckBox)
                && (element.title.trim().is_empty() || element.title == element.name)
            {
                element.title = title.to_string();
            }
        }
    }
    for child in &mut element.children {
        enrich_element_from_meta(child, meta);
    }
}

/// Ties parsed layout elements to the object metadata: fields/tables matching
/// object attributes or tabular sections get their synonym title and data path.
fn enrich_from_meta(model: &mut FormModel, meta: &MetadataObject) {
    for element in &mut model.elements {
        enrich_element_from_meta(element, meta);
    }
    for group in &mut model.groups {
        if group.title.trim().is_empty() {
            group.title = group.name.clone();
        }
        for child in &mut group.children {
            enrich_element_from_meta(child, meta);
        }
        for page in &mut group.pages {
            for child in &mut page.children {
                enrich_element_from_meta(child, meta);
            }
        }
    }
    // Apply the same metadata synonyms to the captured list columns so the
    // header titles reflect the configuration rather than raw field names.
    for column in &mut model.list_columns {
        let field = column
            .key
            .rsplit('.')
            .next()
            .unwrap_or(&column.key)
            .to_string();
        // An explicit layout synonym (different from the raw element/key name)
        // wins; metadata synonyms fill in columns the layout left untitled.
        let explicit_title = !column.title.trim().is_empty()
            && column.title != column.name
            && column.title != column.key;
        if explicit_title {
            continue;
        }
        if let Some(attr) = meta
            .attributes
            .iter()
            .find(|a| names_eq(&a.name, &field) || names_eq(&a.name, &column.name))
        {
            if !attr.synonym.trim().is_empty() {
                column.title = attr.synonym.clone();
            }
        } else if let Some(title) = super::standard_column_title(&field) {
            if column.title.trim().is_empty()
                || column.title == column.name
                || column.title == column.key
            {
                column.title = title.to_string();
            }
        }
    }
}

fn apply_configured_layout_with_resolver<F: FnMut(&str) -> Option<String>>(
    model: &mut FormModel,
    meta: &MetadataObject,
    form: &FormMeta,
    resolve: &mut F,
) {
    model.title = form.name.clone();
    model.apply_layout_with_resolver(form, resolve);
    enrich_from_meta(model, meta);
}

/// Configured item form: the metadata structure titled by the form name.
/// Its layout is not available here (see [`crate::meta::forms`]).
fn configured_item_form_with_resolver<F: FnMut(&str) -> Option<String>>(
    meta: &MetadataObject,
    form: &FormMeta,
    resolve: &mut F,
) -> FormModel {
    let mut model = build_item_form(meta);
    apply_configured_layout_with_resolver(&mut model, meta, form, resolve);
    model
}

fn configured_list_form_with_resolver<F: FnMut(&str) -> Option<String>>(
    meta: &MetadataObject,
    form: &FormMeta,
    resolve: &mut F,
) -> FormModel {
    let mut model = build_list_form(meta);
    apply_configured_layout_with_resolver(&mut model, meta, form, resolve);
    model
}

/// Item form for the object: the configured form when the configuration
/// defines one, otherwise the auto-generated default form.
pub fn item_form(meta: &MetadataObject) -> FormModel {
    item_form_with_resolver(meta, |_| None)
}

/// Like [`item_form`], resolving `#<guid>` layout type hints through
/// `resolve(guid_lowercase)` -> metadata object name.
pub fn item_form_with_resolver<F: FnMut(&str) -> Option<String>>(
    meta: &MetadataObject,
    mut resolve: F,
) -> FormModel {
    match meta.form(FormKind::Item) {
        Some(form) => configured_item_form_with_resolver(meta, form, &mut resolve),
        None => build_item_form(meta),
    }
}

/// List form for the object: configured form first, generated default second.
pub fn list_form(meta: &MetadataObject) -> FormModel {
    list_form_with_resolver(meta, |_| None)
}

/// Like [`list_form`], resolving `#<guid>` layout type hints through
/// `resolve(guid_lowercase)` -> metadata object name.
pub fn list_form_with_resolver<F: FnMut(&str) -> Option<String>>(
    meta: &MetadataObject,
    mut resolve: F,
) -> FormModel {
    match meta.form(FormKind::List) {
        Some(form) => configured_list_form_with_resolver(meta, form, &mut resolve),
        None => build_list_form(meta),
    }
}

/// True when no choice form is defined in the configuration.
pub fn uses_default_choice_form(meta: &MetadataObject) -> bool {
    meta.form(FormKind::Choice).is_none()
}

/// Build the default choice form: the object list with choice commands
/// ("Выбрать"/"Отмена") instead of the list action buttons.
pub fn build_choice_form(meta: &MetadataObject) -> FormModel {
    let mut model = build_list_form(meta);
    model.kind = FormKind::Choice;
    model.elements.retain(|e| e.kind != ElementKind::Button);
    model
        .elements
        .insert(0, FormElement::button("Выбрать", "Выбрать"));
    model
        .elements
        .insert(1, FormElement::button("Отмена", "Отмена"));
    model.commands = vec![
        FormCommand {
            name: "Выбрать".into(),
            title: "Выбрать".into(),
            action: "choose".into(),
            enabled_when: None,
        },
        FormCommand {
            name: "Отмена".into(),
            title: "Отмена".into(),
            action: "cancel".into(),
            enabled_when: None,
        },
    ];
    model
}

/// Choice form for the object: the configured form when the configuration
/// defines one, otherwise the auto-generated default choice form.
pub fn choice_form(meta: &MetadataObject) -> FormModel {
    choice_form_with_resolver(meta, |_| None)
}

/// Like [`choice_form`], resolving `#<guid>` layout type hints through
/// `resolve(guid_lowercase)` -> metadata object name.
pub fn choice_form_with_resolver<F: FnMut(&str) -> Option<String>>(
    meta: &MetadataObject,
    mut resolve: F,
) -> FormModel {
    match meta.form(FormKind::Choice) {
        Some(form) => {
            let mut model = build_choice_form(meta);
            apply_configured_layout_with_resolver(&mut model, meta, form, &mut resolve);
            model
        }
        None => build_choice_form(meta),
    }
}

// ---- Registers ------------------------------------------------------------

/// Split register attributes into dimensions and resources, each in metadata
/// declaration order.
///
/// Explicit [`AttributeRole::Dimension`]/[`AttributeRole::Resource`] roles win;
/// when the register specifies neither, a non-numeric attribute is a dimension
/// and a numeric one a resource (the same modeled fallback as `core`/`query`).
fn register_layout(meta: &MetadataObject) -> (Vec<&Attribute>, Vec<&Attribute>) {
    let explicit = meta
        .attributes
        .iter()
        .any(|a| matches!(a.role, AttributeRole::Dimension | AttributeRole::Resource));
    let mut dimensions = Vec::new();
    let mut resources = Vec::new();
    for a in &meta.attributes {
        let is_resource = if explicit {
            a.role == AttributeRole::Resource
        } else {
            matches!(a.ty, TypeDef::Number { .. })
        };
        if is_resource {
            resources.push(a);
        } else {
            dimensions.push(a);
        }
    }
    (dimensions, resources)
}

/// Standard register fields, in 1C display order.
///
/// Accumulation registers always expose `Период`/`Регистратор`; information
/// registers expose `Период` only when the register is periodic. A registrar
/// for information registers subordinate to a registrar is not modeled yet
/// (the metadata has no flag for it).
fn register_standard_fields(meta: &MetadataObject) -> Vec<FormAttribute> {
    match meta.kind {
        ObjectKind::AccumulationRegister => vec![
            form_attribute("Период", TypeDef::Date, false),
            form_attribute("Регистратор", TypeDef::Any, false),
        ],
        ObjectKind::InformationRegister if meta.periodic => {
            vec![form_attribute("Период", TypeDef::Date, false)]
        }
        _ => Vec::new(),
    }
}

fn register_field_title(meta: &MetadataObject, name: &str) -> String {
    meta.attribute(name)
        .map(|a| a.synonym.clone())
        .unwrap_or_else(|| name.to_string())
}

/// All fields of a register form: standard fields, then dimensions, then
/// resources (each group in metadata order, duplicates skipped).
fn register_fields(meta: &MetadataObject) -> Vec<FormAttribute> {
    let mut fields = register_standard_fields(meta);
    let (dimensions, resources) = register_layout(meta);
    for a in dimensions.into_iter().chain(resources) {
        if !fields.iter().any(|f| f.name == a.name) {
            fields.push(form_attribute(&a.name, a.ty.clone(), false));
        }
    }
    fields
}

/// Build the default read-only list form of a register: a single table with
/// `Период`/`Регистратор` (as applicable) followed by dimensions and resources.
/// Rows are the register movements/records stored in `Db`; the form itself has
/// no create/delete commands.
pub fn build_register_list_form(meta: &MetadataObject) -> FormModel {
    let columns = register_fields(meta)
        .iter()
        .map(|f| FormElement::field(&f.name, &f.name, &register_field_title(meta, &f.name)))
        .collect();
    FormModel {
        appearance: ConditionalAppearance::default(),
            groups: Vec::new(),
            module_error: None,
        layout_geometry: BTreeMap::new(),
        list_columns: Vec::new(),
        dynamic_list: false,
        object: meta.name.clone(),
        object_kind: meta.kind.clone(),
        kind: FormKind::List,
        title: meta.synonym.clone(),
        attributes: Vec::new(),
        elements: vec![FormElement {
            name: "Список".into(),
            kind: ElementKind::Table,
            data_path: meta.name.clone(),
            title: meta.synonym.clone(),
            children: columns,
            visible: true,
        }],
        commands: Vec::new(),
        events: BTreeMap::new(),
        command_handlers: BTreeMap::new(),
        module: String::new(),
    }
}

/// Build the default record form of a register: `Период` (and `Регистратор`
/// for accumulation registers) followed by dimension/resource fields.
pub fn build_register_record_form(meta: &MetadataObject) -> FormModel {
    let fields = register_fields(meta);
    let mut elements = vec![
        FormElement::button("Записать и закрыть", "Записать и закрыть"),
        FormElement::button("Записать", "Записать"),
    ];
    for f in &fields {
        elements.push(FormElement::field(
            &f.name,
            &f.name,
            &register_field_title(meta, &f.name),
        ));
    }
    FormModel {
        appearance: ConditionalAppearance::default(),
            groups: Vec::new(),
            module_error: None,
        layout_geometry: BTreeMap::new(),
        list_columns: Vec::new(),
        dynamic_list: false,
        object: meta.name.clone(),
        object_kind: meta.kind.clone(),
        kind: FormKind::Item,
        title: meta.synonym.clone(),
        attributes: fields,
        elements,
        commands: vec![
            FormCommand {
                name: "ЗаписатьИЗакрыть".into(),
                title: "Записать и закрыть".into(),
                action: "write_close".into(),
                enabled_when: None,
            },
            FormCommand {
                name: "Записать".into(),
                title: "Записать".into(),
                action: "write".into(),
                enabled_when: None,
            },
        ],
        events: BTreeMap::new(),
        command_handlers: BTreeMap::new(),
        module: String::new(),
    }
}

/// True when the register has no configured list form.
pub fn uses_default_register_list_form(meta: &MetadataObject) -> bool {
    meta.form(FormKind::List).is_none()
}

/// True when the register has no configured record (item) form.
pub fn uses_default_register_record_form(meta: &MetadataObject) -> bool {
    meta.form(FormKind::Item).is_none()
}

fn configured_register_list_form_with_resolver<F: FnMut(&str) -> Option<String>>(
    meta: &MetadataObject,
    form: &FormMeta,
    resolve: &mut F,
) -> FormModel {
    let mut model = build_register_list_form(meta);
    apply_configured_layout_with_resolver(&mut model, meta, form, resolve);
    model
}

fn configured_register_record_form_with_resolver<F: FnMut(&str) -> Option<String>>(
    meta: &MetadataObject,
    form: &FormMeta,
    resolve: &mut F,
) -> FormModel {
    let mut model = build_register_record_form(meta);
    apply_configured_layout_with_resolver(&mut model, meta, form, resolve);
    model
}

/// List form of a register: configured form first, generated default second.
pub fn register_list_form(meta: &MetadataObject) -> FormModel {
    register_list_form_with_resolver(meta, |_| None)
}

/// Like [`register_list_form`], resolving `#<guid>` layout type hints through
/// `resolve(guid_lowercase)` -> metadata object name.
pub fn register_list_form_with_resolver<F: FnMut(&str) -> Option<String>>(
    meta: &MetadataObject,
    mut resolve: F,
) -> FormModel {
    match meta.form(FormKind::List) {
        Some(form) => configured_register_list_form_with_resolver(meta, form, &mut resolve),
        None => build_register_list_form(meta),
    }
}

/// Record form of a register: configured form first, generated default second.
pub fn register_record_form(meta: &MetadataObject) -> FormModel {
    register_record_form_with_resolver(meta, |_| None)
}

/// Like [`register_record_form`], resolving `#<guid>` layout type hints
/// through `resolve(guid_lowercase)` -> metadata object name.
pub fn register_record_form_with_resolver<F: FnMut(&str) -> Option<String>>(
    meta: &MetadataObject,
    mut resolve: F,
) -> FormModel {
    match meta.form(FormKind::Item) {
        Some(form) => configured_register_record_form_with_resolver(meta, form, &mut resolve),
        None => build_register_record_form(meta),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::{Attribute, AttributeRole, FormMeta, TabularSection};

    fn attr(name: &str, synonym: &str, ty: TypeDef) -> Attribute {
        Attribute {
            name: name.into(),
            synonym: synonym.into(),
            ty,
            required: false,
            role: AttributeRole::Attribute,
        }
    }

    fn catalog(forms: Vec<FormMeta>) -> MetadataObject {
        MetadataObject {
            name: "Товары".into(),
            synonym: "Товары".into(),
            kind: ObjectKind::Catalog,
            attributes: vec![
                attr("Артикул", "Артикул", TypeDef::String { length: 20 }),
                attr(
                    "Цена",
                    "Цена",
                    TypeDef::Number {
                        length: 10,
                        precision: 2,
                    },
                ),
            ],
            tabular_sections: vec![],
            forms,
            module: String::new(),
            posting: false,
            number_length: 9,
            number_auto: true,
            periodic: false,
        }
    }

    fn document(forms: Vec<FormMeta>) -> MetadataObject {
        MetadataObject {
            name: "Счета".into(),
            synonym: "Счета".into(),
            kind: ObjectKind::Document,
            attributes: vec![attr(
                "Комментарий",
                "Комментарий",
                TypeDef::String { length: 200 },
            )],
            tabular_sections: vec![TabularSection {
                name: "Строки".into(),
                synonym: "Строки".into(),
                attributes: vec![
                    attr(
                        "Товар",
                        "Товар",
                        TypeDef::Ref {
                            object: "Товары".into(),
                        },
                    ),
                    attr(
                        "Сумма",
                        "Сумма",
                        TypeDef::Number {
                            length: 10,
                            precision: 2,
                        },
                    ),
                ],
            }],
            forms,
            module: String::new(),
            posting: true,
            number_length: 8,
            number_auto: true,
            periodic: false,
        }
    }

    #[test]
    fn catalog_item_form_has_standard_and_object_attributes_in_order() {
        let model = build_item_form(&catalog(vec![]));
        let names: Vec<&str> = model.attributes.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["Код", "Наименование", "Артикул", "Цена"]);
        assert!(model.attribute("Наименование").unwrap().main);
        assert_eq!(model.kind, FormKind::Item);
        assert_eq!(model.title, "Товары");
        // Every attribute is also a field element, in declaration order.
        let fields: Vec<&str> = model
            .elements
            .iter()
            .filter(|e| e.kind == ElementKind::Field)
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(
            fields,
            vec!["Код", "Наименование", "Артикул", "Цена"]
        );
        assert!(model.element("Записать").is_some());
    }

    #[test]
    fn document_item_form_has_standard_fields() {
        let model = build_item_form(&document(vec![]));
        for name in ["Номер", "Дата", "Проведен"] {
            assert!(model.attribute(name).is_some(), "missing {}", name);
        }
        assert_eq!(
            model.attribute("Номер").unwrap().ty,
            Some(TypeDef::String { length: 8 })
        );
        assert_eq!(model.attribute("Дата").unwrap().ty, Some(TypeDef::Date));
        assert!(model.element("Провести и закрыть").is_some());
        assert!(model.element("Провести").is_some());
        assert!(model.command("post").is_some());
    }

    #[test]
    fn tabular_section_becomes_table_with_columns() {
        let model = build_item_form(&document(vec![]));
        let table = model.element("Строки").unwrap();
        assert_eq!(table.kind, ElementKind::Table);
        let columns: Vec<&str> = table.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(columns, vec!["N", "Товар", "Сумма"]);
    }

    #[test]
    fn catalog_list_columns_start_with_code_and_name() {
        let model = build_list_form(&catalog(vec![]));
        assert_eq!(model.kind, FormKind::List);
        let table = model.element("Список").unwrap();
        let columns: Vec<&str> = table.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(columns, vec!["Код", "Наименование", "Артикул", "Цена"]);
        assert!(model.command("create").is_some());
    }

    #[test]
    fn document_list_columns_start_with_date_number_posted() {
        let model = build_list_form(&document(vec![]));
        let table = model.element("Список").unwrap();
        let columns: Vec<&str> = table.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            columns,
            vec!["Дата", "Номер", "Проведен", "Комментарий"]
        );
        assert!(model.command("post").unwrap().enabled_when.is_some());
    }

    #[test]
    fn fallback_only_when_no_configured_form() {
        let plain = catalog(vec![]);
        assert!(uses_default_item_form(&plain));
        assert!(uses_default_list_form(&plain));
        assert_eq!(item_form(&plain).title, build_item_form(&plain).title);
        assert_eq!(list_form(&plain).title, build_list_form(&plain).title);

        let configured = catalog(vec![
            FormMeta {
                name: "ФормаЭлемента".into(),
                kind: FormKind::Item, module: String::new(), layout: None,
            },
            FormMeta {
                name: "ФормаСписка".into(),
                kind: FormKind::List, module: String::new(), layout: None,
            },
        ]);
        assert!(!uses_default_item_form(&configured));
        assert!(!uses_default_list_form(&configured));
    }

    #[test]
    fn configured_form_still_wins() {
        let configured = catalog(vec![FormMeta {
            name: "МояФормаЭлемента".into(),
            kind: FormKind::Item, module: String::new(), layout: None,
        }]);
        let model = item_form(&configured);
        assert_eq!(model.title, "МояФормаЭлемента");
        assert_ne!(model.title, build_item_form(&configured).title);
        // Structure still comes from the object metadata.
        assert!(model.attribute("Артикул").is_some());
    }

    #[test]
    fn conditional_appearance_formats_item_form() {
        use crate::forms::managed::{AppearanceCondition, AppearanceFormat, AppearanceItem, Comparison};
        let meta = catalog(vec![]);
        let mut model = build_item_form(&meta);
        model.add_appearance(
            AppearanceItem::new("Правило", "Правило")
                .with_condition(AppearanceCondition::new(
                    "Наименование",
                    Comparison::Contains,
                    crate::core::Value::String("Товар".into()),
                ))
                .with_format(AppearanceFormat {
                    text_color: Some("#FF0000".into()),
                    back_color: Some("#00FF00".into()),
                    title: Some("Товары (особые)".into()),
                    ..Default::default()
                }),
        );
        let mut values = BTreeMap::new();
        values.insert(
            "Наименование".to_string(),
            crate::core::Value::String("Товар А".into()),
        );
        let format = model.appearance_format(&values);
        assert_eq!(format.text_color.as_deref(), Some("#FF0000"));
        assert_eq!(format.back_color.as_deref(), Some("#00FF00"));
        assert_eq!(format.title.as_deref(), Some("Товары (особые)"));
    }

    #[test]
    fn configured_form_attaches_module_without_layout() {
        let configured = catalog(vec![FormMeta {
            name: "МояФормаЭлемента".into(),
            kind: FormKind::Item,
            module: "Процедура ПриОткрытии(Отказ)\nКонецПроцедуры".into(),
            layout: None,
        }]);
        let model = item_form(&configured);
        assert_eq!(model.title, "МояФормаЭлемента");
        assert!(model.module.contains("Процедура ПриОткрытии"));
        assert_eq!(
            model.events.get("ПриОткрытии").map(String::as_str),
            Some("ПриОткрытии")
        );
    }

    #[test]
    fn configured_form_uses_parsed_layout_geometry_and_events() {
        use crate::meta::form_layout::{FormEventBinding, FormLayout, FormLayoutElement};
        let module =
            "Процедура ПриОткрытии(Отказ)\nКонецПроцедуры\nПроцедура КомандаПоиск()\nКонецПроцедуры"
                .to_string();
        let layout = FormLayout {
            elements: vec![FormLayoutElement {
                tag: 29,
                name: "КомандаПоиск".into(),
                ..Default::default()
            }],
            events: vec![FormEventBinding {
                event: "ПриОткрытии".into(),
                handler_guid: "52dbb775-1631-4fd5-8c55-c0f5e0b3b3a4".into(),
                ..Default::default()
            }],
            module: module.clone(),
            ..Default::default()
        };
        let configured = catalog(vec![FormMeta {
            name: "МояФормаЭлемента".into(),
            kind: FormKind::Item,
            module,
            layout: Some(layout),
        }]);
        let model = item_form(&configured);
        assert_eq!(
            model.layout_geometry.get("КомандаПоиск"),
            Some(&(8.0, 8.0, 96.0, 24.0))
        );
        assert!(matches!(
            model.element("КомандаПоиск").map(|e| &e.kind),
            Some(ElementKind::Button)
        ));
        assert_eq!(
            model.command("КомандаПоиск").map(|c| c.name.as_str()),
            Some("КомандаПоиск")
        );
        assert_eq!(
            model.command_handler("КомандаПоиск"),
            Some("КомандаПоиск")
        );
        assert_eq!(
            model.events.get("ПриОткрытии").map(String::as_str),
            Some("ПриОткрытии")
        );
        assert!(model.module.contains("Процедура ПриОткрытии"));
        let rendered = model.render_layout(800.0, 600.0);
        let button = rendered
            .iter()
            .find(|r| r.name == "КомандаПоиск")
            .expect("rendered button");
        assert_eq!(
            (button.x, button.y, button.width, button.height),
            (8.0, 8.0, 96.0, 24.0)
        );
        assert_eq!(button.kind, ElementKind::Button);
    }

    #[test]
    fn configured_form_layout_groups_buttons_and_meta_synonyms() {
        use crate::meta::form_layout::{FormEventBinding, FormLayout, FormLayoutElement};
        let mut meta = catalog(vec![]);
        meta.attributes[0].synonym = "Артикул товара".into();
        let module =
            "Процедура КомандаПроверить(Команда)\nКонецПроцедуры\nПроцедура ПриОткрытии(Отказ)\nКонецПроцедуры"
                .to_string();
        let layout = FormLayout {
            elements: vec![
                FormLayoutElement {
                    tag: 22,
                    name: "ГруппаПолей".into(),
                    ..Default::default()
                },
                FormLayoutElement {
                    tag: 37,
                    name: "Артикул".into(),
                    parent: Some(0),
                    ..Default::default()
                },
                FormLayoutElement {
                    tag: 29,
                    name: "КомандаПроверить".into(),
                    parent: Some(0),
                    ..Default::default()
                },
                FormLayoutElement {
                    tag: 29,
                    name: "CommandWrite".into(),
                    ..Default::default()
                },
            ],
            events: vec![FormEventBinding {
                event: "ПриОткрытии".into(),
                handler_guid: "52dbb775-1631-4fd5-8c55-c0f5e0b3b3a4".into(),
                ..Default::default()
            }],
            module: module.clone(),
            ..Default::default()
        };
        meta.forms.push(FormMeta {
            name: "ФормаЭлемента".into(),
            kind: FormKind::Item,
            module,
            layout: Some(layout),
        });
        let model = item_form(&meta);
        assert_eq!(model.title, "ФормаЭлемента");
        assert_eq!(model.groups.len(), 1);
        assert_eq!(model.element("CommandWrite").unwrap().kind, ElementKind::Button);
        assert_eq!(
            model.command("CommandWrite").unwrap().action,
            "write"
        );
        assert_eq!(
            model.command("CommandWrite").unwrap().title,
            "Записать"
        );
        assert_eq!(
            model.command_handler("КомандаПроверить"),
            Some("КомандаПроверить")
        );
        let field = model.find_element_named("Артикул").unwrap();
        assert_eq!(field.title, "Артикул товара");
        assert_eq!(field.data_path, "Артикул");
        assert_eq!(
            model.events.get("ПриОткрытии").map(String::as_str),
            Some("ПриОткрытии")
        );
        assert!(model.module.contains("КомандаПроверить"));
    }

    #[test]
    fn choice_form_is_generated_and_configured_form_wins() {
        let plain = catalog(vec![]);
        assert!(uses_default_choice_form(&plain));
        let model = choice_form(&plain);
        assert_eq!(model.kind, FormKind::Choice);
        assert!(model.element("Список").is_some());
        assert!(model.command("choose").is_some());
        assert!(model.command("cancel").is_some());
        assert!(!model.elements.iter().any(|e| e.name == "Создать"));

        let configured = catalog(vec![FormMeta {
            name: "ФормаВыбора".into(),
            kind: FormKind::Choice, module: String::new(), layout: None,
        }]);
        assert!(!uses_default_choice_form(&configured));
        assert_eq!(choice_form(&configured).title, "ФормаВыбора");
    }

    fn role_attr(name: &str, ty: TypeDef, role: AttributeRole) -> Attribute {
        Attribute {
            name: name.into(),
            synonym: format!("{} (синоним)", name),
            ty,
            required: false,
            role,
        }
    }

    fn register(
        kind: ObjectKind,
        periodic: bool,
        attributes: Vec<Attribute>,
        forms: Vec<FormMeta>,
    ) -> MetadataObject {
        MetadataObject {
            name: "Регистр".into(),
            synonym: "Регистр".into(),
            kind,
            attributes,
            tabular_sections: vec![],
            forms,
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic,
        }
    }

    fn register_columns(model: &FormModel) -> Vec<&str> {
        model
            .element("Список")
            .unwrap()
            .children
            .iter()
            .map(|c| c.name.as_str())
            .collect()
    }

    #[test]
    fn accumulation_register_list_columns_period_registrar_dims_resources() {
        let meta = register(
            ObjectKind::AccumulationRegister,
            false,
            vec![
                role_attr(
                    "Номенклатура",
                    TypeDef::Ref {
                        object: "Номенклатура".into(),
                    },
                    AttributeRole::Dimension,
                ),
                role_attr(
                    "Количество",
                    TypeDef::Number {
                        length: 15,
                        precision: 0,
                    },
                    AttributeRole::Resource,
                ),
            ],
            vec![],
        );
        let model = build_register_list_form(&meta);
        assert_eq!(model.kind, FormKind::List);
        assert_eq!(
            register_columns(&model),
            vec!["Период", "Регистратор", "Номенклатура", "Количество"]
        );
        // Read-only list: no create/delete/post commands.
        assert!(model.commands.is_empty());
    }

    #[test]
    fn periodic_information_register_list_starts_with_period() {
        let meta = register(
            ObjectKind::InformationRegister,
            true,
            vec![
                role_attr(
                    "Валюта",
                    TypeDef::String { length: 10 },
                    AttributeRole::Dimension,
                ),
                role_attr(
                    "Курс",
                    TypeDef::Number {
                        length: 10,
                        precision: 4,
                    },
                    AttributeRole::Resource,
                ),
                role_attr(
                    "Кратность",
                    TypeDef::Number {
                        length: 10,
                        precision: 0,
                    },
                    AttributeRole::Resource,
                ),
            ],
            vec![],
        );
        let model = build_register_list_form(&meta);
        assert_eq!(
            register_columns(&model),
            vec!["Период", "Валюта", "Курс", "Кратность"]
        );
        let table = model.element("Список").unwrap();
        assert_eq!(table.children[0].name, "Период");
        assert_eq!(table.children[0].title, "Период");
    }

    #[test]
    fn non_periodic_information_register_has_no_period_column() {
        let meta = register(
            ObjectKind::InformationRegister,
            false,
            vec![
                role_attr(
                    "Склад",
                    TypeDef::String { length: 20 },
                    AttributeRole::Dimension,
                ),
                role_attr(
                    "Минимум",
                    TypeDef::Number {
                        length: 15,
                        precision: 2,
                    },
                    AttributeRole::Resource,
                ),
            ],
            vec![],
        );
        let model = build_register_list_form(&meta);
        assert_eq!(register_columns(&model), vec!["Склад", "Минимум"]);
    }

    #[test]
    fn register_attributes_fall_back_to_type_when_roles_are_unspecified() {
        // No explicit Dimension/Resource roles: non-numeric = dimension,
        // numeric = resource, even when the resource is declared first.
        let meta = register(
            ObjectKind::AccumulationRegister,
            false,
            vec![
                attr(
                    "Сумма",
                    "Сумма",
                    TypeDef::Number {
                        length: 15,
                        precision: 2,
                    },
                ),
                attr(
                    "Товар",
                    "Товар",
                    TypeDef::Ref {
                        object: "Номенклатура".into(),
                    },
                ),
            ],
            vec![],
        );
        assert_eq!(
            register_columns(&build_register_list_form(&meta)),
            vec!["Период", "Регистратор", "Товар", "Сумма"]
        );
    }

    #[test]
    fn information_register_record_form_fields_follow_period_dims_resources() {
        let meta = register(
            ObjectKind::InformationRegister,
            true,
            vec![
                role_attr(
                    "Валюта",
                    TypeDef::String { length: 10 },
                    AttributeRole::Dimension,
                ),
                role_attr(
                    "Курс",
                    TypeDef::Number {
                        length: 10,
                        precision: 4,
                    },
                    AttributeRole::Resource,
                ),
            ],
            vec![],
        );
        let model = build_register_record_form(&meta);
        assert_eq!(model.kind, FormKind::Item);
        let names: Vec<&str> = model.attributes.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["Период", "Валюта", "Курс"]);
        let fields: Vec<&str> = model
            .elements
            .iter()
            .filter(|e| e.kind == ElementKind::Field)
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(fields, vec!["Период", "Валюта", "Курс"]);
        assert_eq!(
            model.attribute("Период").unwrap().ty,
            Some(TypeDef::Date)
        );
        assert!(model.command("write").is_some());
        assert!(model.command("write_close").is_some());
    }

    #[test]
    fn non_periodic_record_form_omits_period_but_keeps_fields() {
        let meta = register(
            ObjectKind::InformationRegister,
            false,
            vec![
                role_attr(
                    "Склад",
                    TypeDef::String { length: 20 },
                    AttributeRole::Dimension,
                ),
                role_attr(
                    "Остаток",
                    TypeDef::Number {
                        length: 15,
                        precision: 2,
                    },
                    AttributeRole::Resource,
                ),
            ],
            vec![],
        );
        let model = build_register_record_form(&meta);
        let names: Vec<&str> = model.attributes.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["Склад", "Остаток"]);
        assert!(model.attribute("Период").is_none());
    }

    #[test]
    fn accumulation_register_record_form_has_period_and_registrar() {
        let meta = register(
            ObjectKind::AccumulationRegister,
            false,
            vec![role_attr(
                "Количество",
                TypeDef::Number {
                    length: 15,
                    precision: 0,
                },
                AttributeRole::Resource,
            )],
            vec![],
        );
        let model = build_register_record_form(&meta);
        let names: Vec<&str> = model.attributes.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["Период", "Регистратор", "Количество"]);
    }

    #[test]
    fn configured_register_forms_win_over_generated_ones() {
        let meta = register(
            ObjectKind::InformationRegister,
            true,
            vec![],
            vec![
                FormMeta {
                    name: "МояФормаСписка".into(),
                    kind: FormKind::List, module: String::new(), layout: None,
                },
                FormMeta {
                    name: "МояФормаЗаписи".into(),
                    kind: FormKind::Item, module: String::new(), layout: None,
                },
            ],
        );
        assert!(!uses_default_register_list_form(&meta));
        assert!(!uses_default_register_record_form(&meta));
        assert_eq!(register_list_form(&meta).title, "МояФормаСписка");
        assert_eq!(register_record_form(&meta).title, "МояФормаЗаписи");
        assert_ne!(register_list_form(&meta).title, build_register_list_form(&meta).title);
    }

    #[test]
    fn register_forms_fall_back_to_generated_defaults() {
        let meta = register(ObjectKind::InformationRegister, true, vec![], vec![]);
        assert!(uses_default_register_list_form(&meta));
        assert!(uses_default_register_record_form(&meta));
        assert_eq!(
            register_list_form(&meta).title,
            build_register_list_form(&meta).title
        );
        assert_eq!(
            register_record_form(&meta).title,
            build_register_record_form(&meta).title
        );
    }

    #[test]
    fn empty_register_list_has_only_standard_columns() {
        let accumulation = register(ObjectKind::AccumulationRegister, false, vec![], vec![]);
        assert_eq!(
            register_columns(&build_register_list_form(&accumulation)),
            vec!["Период", "Регистратор"]
        );
        let information = register(ObjectKind::InformationRegister, false, vec![], vec![]);
        assert!(register_columns(&build_register_list_form(&information)).is_empty());
    }
}
