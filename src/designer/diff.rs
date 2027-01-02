//! Difference between an editable [`ConfigModel`] and a configuration (or a
//! runtime [`Db`]), shown before a project is applied.
//!
//! "Apply" means replacing the target configuration with
//! [`ConfigModel::to_configuration`]. [`diff_model_against_configuration`]
//! compares a model with a [`meta::Configuration`], and
//! [`diff_model_against_db`] additionally looks at the posting rules of a
//! [`Db`]. The result is a [`ConfigDiff`] with one [`DiffEntry`] per change,
//! a short Russian [`ConfigDiff::summary`] for a dialog, and
//! [`ConfigDiff::has_destructive_changes`] for the confirmation prompt.
//!
//! # Scope
//!
//! The model represents catalogs, documents, accumulation registers and
//! information registers, so only those object kinds are compared. Reports and
//! other objects of the current configuration are left out of the diff: the
//! model does not manage them, and reporting them as removed would be
//! misleading. Registers are compared by name like other objects; their
//! dimensions and resources are compared through the flattened attribute list,
//! and an accumulation register's Balances/Turnovers kind is not represented in
//! [`meta::MetadataObject`] so a change of it is not reported. Tabular columns
//! are named `<section>.<column>` (the same convention as
//! [`crate::core::migration`]);
//! attributes of the object itself use the bare attribute name.
//!
//! Object identity is the object name: an object whose kind changed is
//! reported in `changed_objects` (not as a removed + added pair). Attributes
//! are compared by name, then type and required flag. Modules and forms are
//! compared by presence (module empty vs non-empty, form name and kind), not by
//! their text.
//!
//! A posting rule is counted as dropped only when its document exists in both
//! configurations (so a rule of a document being removed is already covered
//! by `removed_objects`), its register still exists in the database, and the
//! model no longer has the rule's tabular section or one of its mapped source
//! columns.

use super::model::ConfigModel;
use crate::core::Db;
use crate::meta::{self, ObjectKind};

/// One changed object, attribute or property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffEntry {
    /// Object name.
    pub object: String,
    /// Attribute or tabular column (`<section>.<column>`); `None` for
    /// object-level changes.
    pub attribute: Option<String>,
    /// Human-readable description of the change (Russian).
    pub detail: String,
}

impl DiffEntry {
    fn object(object: &str, detail: impl Into<String>) -> Self {
        DiffEntry {
            object: object.to_string(),
            attribute: None,
            detail: detail.into(),
        }
    }

    fn attribute(object: &str, attribute: &str, detail: impl Into<String>) -> Self {
        DiffEntry {
            object: object.to_string(),
            attribute: Some(attribute.to_string()),
            detail: detail.into(),
        }
    }
}

/// Everything applying a project would change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigDiff {
    pub added_objects: Vec<DiffEntry>,
    pub removed_objects: Vec<DiffEntry>,
    pub changed_objects: Vec<DiffEntry>,
    pub added_attributes: Vec<DiffEntry>,
    pub removed_attributes: Vec<DiffEntry>,
    pub changed_attributes: Vec<DiffEntry>,
    /// Posting rules that would stop matching the configuration.
    pub dropped_posting_rules: usize,
}

impl ConfigDiff {
    /// Nothing changes.
    pub fn is_empty(&self) -> bool {
        self.added_objects.is_empty()
            && self.removed_objects.is_empty()
            && self.changed_objects.is_empty()
            && self.added_attributes.is_empty()
            && self.removed_attributes.is_empty()
            && self.changed_attributes.is_empty()
            && self.dropped_posting_rules == 0
    }

    /// Short Russian lines with non-zero counts, e.g. `Добавлено объектов: 1`.
    /// Returns `Изменений нет` when the diff is empty.
    pub fn summary(&self) -> String {
        let mut lines = Vec::new();
        push_count(&mut lines, "Добавлено объектов", self.added_objects.len());
        push_count(&mut lines, "Удалено объектов", self.removed_objects.len());
        push_count(&mut lines, "Изменено объектов", self.changed_objects.len());
        push_count(&mut lines, "Добавлено реквизитов", self.added_attributes.len());
        push_count(&mut lines, "Удалено реквизитов", self.removed_attributes.len());
        push_count(&mut lines, "Изменено реквизитов", self.changed_attributes.len());
        push_count(
            &mut lines,
            "Удалено правил проведения",
            self.dropped_posting_rules,
        );
        if lines.is_empty() {
            "Изменений нет".to_string()
        } else {
            lines.join("\n")
        }
    }

    /// `true` when applying the diff to `db` would lose stored data or a
    /// posting rule.
    ///
    /// Mirrors the safety rules of [`crate::core::migration`]: a removed
    /// object or kind change with stored rows, a removed attribute with stored
    /// values, or a dropped posting rule.
    pub fn has_destructive_changes(&self, db: &Db) -> bool {
        if self.dropped_posting_rules > 0 {
            return true;
        }
        if self
            .removed_objects
            .iter()
            .any(|entry| rows_for_name(db, &entry.object) > 0)
        {
            return true;
        }
        if self.changed_objects.iter().any(|entry| {
            entry.detail.starts_with(KIND_CHANGE_PREFIX) && rows_for_name(db, &entry.object) > 0
        }) {
            return true;
        }
        self.removed_attributes.iter().any(|entry| {
            stored_attribute_values(
                db,
                &entry.object,
                entry.attribute.as_deref().unwrap_or_default(),
            ) > 0
        })
    }
}

const KIND_CHANGE_PREFIX: &str = "вид изменён";

fn push_count(lines: &mut Vec<String>, label: &str, count: usize) {
    if count > 0 {
        lines.push(format!("{}: {}", label, count));
    }
}

/// Compares `model` with `config` (the current configuration).
pub fn diff_model_against_configuration(
    model: &ConfigModel,
    config: &meta::Configuration,
) -> ConfigDiff {
    diff_configurations(config, &model.to_configuration())
}

/// Compares `model` with the configuration of `db` and its posting rules.
pub fn diff_model_against_db(model: &ConfigModel, db: &Db) -> ConfigDiff {
    let target = model.to_configuration();
    let mut diff = diff_configurations(&db.config, &target);
    diff.dropped_posting_rules = count_dropped_posting_rules(&target, db);
    diff
}

/// Object kinds the editable model can represent.
fn modeled_kind(kind: &ObjectKind) -> bool {
    matches!(
        kind,
        ObjectKind::Catalog
            | ObjectKind::Document
            | ObjectKind::AccumulationRegister
            | ObjectKind::InformationRegister
    )
}

fn kind_ru(kind: &ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Catalog => "Справочник",
        ObjectKind::Document => "Документ",
        ObjectKind::DocumentJournal => "Журнал документов",
        ObjectKind::BusinessProcess => "Бизнес-процесс",
        ObjectKind::Task => "Задача",
        ObjectKind::Enumeration => "Перечисление",
        ObjectKind::AccumulationRegister => "Регистр накопления",
        ObjectKind::InformationRegister => "Регистр сведений",
        ObjectKind::Report => "Отчёт",
        ObjectKind::DataProcessor => "Обработка",
        ObjectKind::Constant => "Константа",
        ObjectKind::ChartOfAccounts => "План счетов",
        ObjectKind::ChartOfCharacteristicTypes => "План видов характеристик",
        ObjectKind::ChartOfCalculationTypes => "План видов расчёта",
        ObjectKind::AccountingRegister => "Регистр бухгалтерии",
        ObjectKind::CalculationRegister => "Регистр расчёта",
        ObjectKind::ExchangePlan => "План обмена",
        ObjectKind::FilterCriterion => "Критерий отбора",
        ObjectKind::Sequence => "Последовательность",
        ObjectKind::ExternalDataSource => "Внешний источник данных",
    }
}

fn type_name(ty: &meta::TypeDef) -> String {
    match ty {
        meta::TypeDef::String { length } => format!("строка({length})"),
        meta::TypeDef::Number { length, precision } => format!("число({length},{precision})"),
        meta::TypeDef::Date | meta::TypeDef::DateOnly => "дата".to_string(),
        meta::TypeDef::Boolean => "булево".to_string(),
        meta::TypeDef::Uuid => "уникальныйидентификатор".to_string(),
        meta::TypeDef::Ref { object } => format!("ссылка({object})"),
        meta::TypeDef::Any => "произвольный".to_string(),
    }
}

fn diff_configurations(current: &meta::Configuration, target: &meta::Configuration) -> ConfigDiff {
    let mut diff = ConfigDiff::default();
    for old in &current.objects {
        if !modeled_kind(&old.kind) {
            continue;
        }
        match target.object(&old.name) {
            None => diff
                .removed_objects
                .push(DiffEntry::object(&old.name, kind_ru(&old.kind))),
            Some(new) if old.kind != new.kind => diff.changed_objects.push(DiffEntry::object(
                &old.name,
                format!(
                    "{}: {} -> {}",
                    KIND_CHANGE_PREFIX,
                    kind_ru(&old.kind),
                    kind_ru(&new.kind)
                ),
            )),
            Some(new) => diff_object(old, new, &mut diff),
        }
    }
    for new in &target.objects {
        if modeled_kind(&new.kind) && current.object(&new.name).is_none() {
            diff.added_objects
                .push(DiffEntry::object(&new.name, kind_ru(&new.kind)));
        }
    }
    diff
}

fn diff_object(old: &meta::MetadataObject, new: &meta::MetadataObject, diff: &mut ConfigDiff) {
    if old.synonym != new.synonym {
        diff.changed_objects
            .push(DiffEntry::object(&new.name, "синоним изменён"));
    }
    if old.module.trim().is_empty() != new.module.trim().is_empty() {
        let detail = if new.module.trim().is_empty() {
            "модуль удалён"
        } else {
            "модуль добавлен"
        };
        diff.changed_objects.push(DiffEntry::object(&new.name, detail));
    }
    if old.posting != new.posting {
        let detail = if new.posting {
            "проведение включено"
        } else {
            "проведение выключено"
        };
        diff.changed_objects.push(DiffEntry::object(&new.name, detail));
    }
    if old.number_length != new.number_length {
        diff.changed_objects.push(DiffEntry::object(
            &new.name,
            format!(
                "длина номера: {} -> {}",
                old.number_length, new.number_length
            ),
        ));
    }
    if old.number_auto != new.number_auto {
        let detail = if new.number_auto {
            "автонумерация включена"
        } else {
            "автонумерация выключена"
        };
        diff.changed_objects.push(DiffEntry::object(&new.name, detail));
    }
    for form in &old.forms {
        match new.forms.iter().find(|f| f.name == form.name) {
            None => diff.changed_objects.push(DiffEntry::object(
                &new.name,
                format!("форма '{}' удалена", form.name),
            )),
            Some(updated) if updated.kind != form.kind => diff.changed_objects.push(
                DiffEntry::object(&new.name, format!("вид формы '{}' изменён", form.name)),
            ),
            Some(_) => {}
        }
    }
    for form in &new.forms {
        if old.forms.iter().all(|f| f.name != form.name) {
            diff.changed_objects.push(DiffEntry::object(
                &new.name,
                format!("форма '{}' добавлена", form.name),
            ));
        }
    }

    diff_attributes(&new.name, &old.attributes, &new.attributes, None, diff);
    for section in &old.tabular_sections {
        match new.tabular_section(&section.name) {
            None => diff.changed_objects.push(DiffEntry::object(
                &new.name,
                format!("табличная часть '{}' удалена", section.name),
            )),
            Some(updated) => diff_attributes(
                &new.name,
                &section.attributes,
                &updated.attributes,
                Some(&section.name),
                diff,
            ),
        }
    }
    for section in &new.tabular_sections {
        if old.tabular_section(&section.name).is_none() {
            diff.changed_objects.push(DiffEntry::object(
                &new.name,
                format!("табличная часть '{}' добавлена", section.name),
            ));
        }
    }
}

fn diff_attributes(
    object: &str,
    old: &[meta::Attribute],
    new: &[meta::Attribute],
    section: Option<&str>,
    diff: &mut ConfigDiff,
) {
    let field = |name: &str| match section {
        Some(section) => format!("{}.{}", section, name),
        None => name.to_string(),
    };
    for before in old {
        match new.iter().find(|after| after.name == before.name) {
            None => diff.removed_attributes.push(DiffEntry::attribute(
                object,
                &field(&before.name),
                format!("тип {}", type_name(&before.ty)),
            )),
            Some(after) => {
                if before.ty != after.ty {
                    diff.changed_attributes.push(DiffEntry::attribute(
                        object,
                        &field(&before.name),
                        format!(
                            "тип: {} -> {}",
                            type_name(&before.ty),
                            type_name(&after.ty)
                        ),
                    ));
                }
                if before.required != after.required {
                    diff.changed_attributes.push(DiffEntry::attribute(
                        object,
                        &field(&before.name),
                        format!("обязательность: {} -> {}", before.required, after.required),
                    ));
                }
            }
        }
    }
    for after in new {
        if old.iter().all(|before| before.name != after.name) {
            diff.added_attributes.push(DiffEntry::attribute(
                object,
                &field(&after.name),
                format!("тип {}", type_name(&after.ty)),
            ));
        }
    }
}

fn count_dropped_posting_rules(model: &meta::Configuration, db: &Db) -> usize {
    db.posting_rules
        .iter()
        .filter(|rule| {
            // Register side is out of the model's scope; ignore rules that are
            // already dangling in the database.
            if db.config.object(&rule.register).is_none() {
                return false;
            }
            // Only rules of documents that exist in both configurations.
            let Some(_) = db.config.object(&rule.document) else {
                return false;
            };
            let Some(document) = model.object(&rule.document) else {
                return false;
            };
            if document.kind != ObjectKind::Document {
                return true;
            }
            let Some(section) = document.tabular_section(&rule.tabular_section) else {
                return true;
            };
            rule.dim_map
                .iter()
                .chain(rule.resource_map.iter())
                .any(|(_, source)| section.attribute(source).is_none())
        })
        .count()
}

/// Rows stored for an object in any of the database stores.
fn rows_for_name(db: &Db, name: &str) -> usize {
    db.catalogs.get(name).map_or(0, Vec::len)
        + db.documents.get(name).map_or(0, Vec::len)
        + db.registers.get(name).map_or(0, Vec::len)
        + db.information_registers.get(name).map_or(0, Vec::len)
}

/// Stored values of an attribute (or `<section>.<column>`) of an object.
fn stored_attribute_values(db: &Db, object: &str, attribute: &str) -> usize {
    let (section, column) = match attribute.split_once('.') {
        Some((section, column)) => (Some(section), column),
        None => (None, attribute),
    };
    let mut count = 0;
    if section.is_none() {
        if let Some(items) = db.catalogs.get(object) {
            count += items
                .iter()
                .filter(|item| item.attrs.contains_key(column))
                .count();
        }
    }
    if let Some(documents) = db.documents.get(object) {
        for document in documents {
            match section {
                None => {
                    if document.attrs.contains_key(column) {
                        count += 1;
                    }
                }
                Some(section) => {
                    if let Some(rows) = document.tabular.get(section) {
                        count += rows.iter().filter(|row| row.contains_key(column)).count();
                    }
                }
            }
        }
    }
    if section.is_none() {
        if let Some(movements) = db.registers.get(object) {
            count += movements
                .iter()
                .filter(|m| m.dims.contains_key(column) || m.resources.contains_key(column))
                .count();
        }
        if let Some(records) = db.information_registers.get(object) {
            count += records
                .iter()
                .filter(|r| r.dims.contains_key(column) || r.resources.contains_key(column))
                .count();
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{PostingRule, Value};
    use crate::designer::model::{
        AccKind, AttrDef, FormDef, FormKind, ObjectRef, RegisterRef, TabularDef, TypeDef,
    };

    fn attr(name: &str, ty: meta::TypeDef) -> meta::Attribute {
        meta::Attribute {
            name: name.into(),
            synonym: name.into(),
            ty,
            required: false,
            role: meta::AttributeRole::Attribute,
        }
    }

    fn base_model() -> ConfigModel {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Номенклатура", "Номенклатура").unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Наименование", "Наименование", TypeDef::String),
            )
            .unwrap();
        model.add_document("Заказы", "Заказы").unwrap();
        model
            .add_tabular_section(&ObjectRef::document("Заказы"), TabularDef::new("Товары", "Товары"))
            .unwrap();
        model
            .add_tabular_attribute(
                &ObjectRef::document("Заказы"),
                "Товары",
                AttrDef::new(
                    "Цена",
                    "Цена",
                    TypeDef::Number {
                        precision: 15,
                        scale: 2,
                    },
                ),
            )
            .unwrap();
        model
    }

    fn catalog(name: &str) -> meta::MetadataObject {
        meta::MetadataObject {
            name: name.into(),
            synonym: name.into(),
            kind: ObjectKind::Catalog,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        }
    }

    #[test]
    fn identical_model_and_configuration_is_empty() {
        let model = base_model();
        let config = model.to_configuration();
        let diff = diff_model_against_configuration(&model, &config);
        assert!(diff.is_empty());
        assert_eq!(diff.summary(), "Изменений нет");
    }

    #[test]
    fn identical_model_and_db_is_empty() {
        let model = base_model();
        let db = Db::new(model.to_configuration());
        let diff = diff_model_against_db(&model, &db);
        assert!(diff.is_empty());
        assert!(!diff.has_destructive_changes(&db));
    }

    #[test]
    fn added_catalog_and_document_are_reported() {
        let config = base_model().to_configuration();
        let mut model = base_model();
        model.add_catalog("Валюты", "Валюты").unwrap();
        model.add_document("Платежи", "Платежи").unwrap();
        let diff = diff_model_against_configuration(&model, &config);
        let names: Vec<&str> = diff.added_objects.iter().map(|e| e.object.as_str()).collect();
        assert_eq!(names, vec!["Валюты", "Платежи"]);
        assert_eq!(diff.added_objects[0].detail, "Справочник");
        assert_eq!(diff.added_objects[1].detail, "Документ");
    }

    #[test]
    fn added_registers_and_register_fields_are_reported() {
        let config = base_model().to_configuration();
        let mut model = base_model();
        model
            .add_accumulation_register("Остатки", "Остатки", AccKind::Turnovers)
            .unwrap();
        model
            .add_information_register("Курсы", "Курсы", true)
            .unwrap();
        let diff = diff_model_against_configuration(&model, &config);
        let names: Vec<&str> = diff.added_objects.iter().map(|e| e.object.as_str()).collect();
        assert_eq!(names, vec!["Остатки", "Курсы"]);
        assert_eq!(diff.added_objects[0].detail, "Регистр накопления");
        assert_eq!(diff.added_objects[1].detail, "Регистр сведений");

        // A field added to an existing register is an attribute change.
        let config = model.to_configuration();
        model
            .add_register_resource(
                &RegisterRef::information("Курсы"),
                AttrDef::new(
                    "Курс",
                    "Курс",
                    TypeDef::Number {
                        precision: 10,
                        scale: 4,
                    },
                ),
            )
            .unwrap();
        let diff = diff_model_against_configuration(&model, &config);
        assert_eq!(diff.added_attributes.len(), 1);
        assert_eq!(diff.added_attributes[0].object, "Курсы");
        assert_eq!(diff.added_attributes[0].attribute.as_deref(), Some("Курс"));
    }

    #[test]
    fn removed_object_is_reported() {
        let model = base_model();
        let mut config = base_model().to_configuration();
        config.objects.push(catalog("Валюты"));
        let diff = diff_model_against_configuration(&model, &config);
        assert_eq!(diff.removed_objects.len(), 1);
        assert_eq!(diff.removed_objects[0].object, "Валюты");
        assert_eq!(diff.removed_objects[0].attribute, None);
    }

    #[test]
    fn unmodeled_object_kinds_are_ignored() {
        let model = base_model();
        let mut config = base_model().to_configuration();
        config.objects.push(meta::MetadataObject {
            kind: ObjectKind::Report,
            ..catalog("Отчет")
        });
        let diff = diff_model_against_configuration(&model, &config);
        assert!(diff.is_empty(), "{:?}", diff);
    }

    #[test]
    fn kind_change_is_a_changed_object() {
        let model = base_model();
        let mut config = base_model().to_configuration();
        config
            .objects
            .iter_mut()
            .find(|o| o.name == "Номенклатура")
            .unwrap()
            .kind = ObjectKind::Document;
        let diff = diff_model_against_configuration(&model, &config);
        assert_eq!(diff.changed_objects.len(), 1);
        assert!(diff.changed_objects[0].detail.starts_with(KIND_CHANGE_PREFIX));
        assert!(diff.added_objects.is_empty());
        assert!(diff.removed_objects.is_empty());
    }

    #[test]
    fn changed_attribute_type_is_reported() {
        let config = base_model().to_configuration();
        let mut model = base_model();
        model
            .set_attribute_type(&ObjectRef::catalog("Номенклатура"), "Наименование", TypeDef::Date)
            .unwrap();
        let diff = diff_model_against_configuration(&model, &config);
        assert_eq!(diff.changed_attributes.len(), 1);
        let entry = &diff.changed_attributes[0];
        assert_eq!(entry.object, "Номенклатура");
        assert_eq!(entry.attribute.as_deref(), Some("Наименование"));
        assert!(entry.detail.contains("тип:"), "{}", entry.detail);
    }

    #[test]
    fn number_length_change_is_reported() {
        let config = base_model().to_configuration();
        let mut model = base_model();
        model.set_document_number_length("Заказы", 9).unwrap();
        let diff = diff_model_against_configuration(&model, &config);
        assert_eq!(diff.changed_objects.len(), 1);
        assert_eq!(diff.changed_objects[0].object, "Заказы");
        assert_eq!(diff.changed_objects[0].detail, "длина номера: 0 -> 9");
        assert!(!diff.has_destructive_changes(&Db::new(config)));
    }

    #[test]
    fn required_change_is_reported() {
        let config = base_model().to_configuration();
        let mut model = base_model();
        model
            .set_attribute_required(&ObjectRef::catalog("Номенклатура"), "Наименование", true)
            .unwrap();
        let diff = diff_model_against_configuration(&model, &config);
        assert_eq!(diff.changed_attributes.len(), 1);
        assert_eq!(
            diff.changed_attributes[0].detail,
            "обязательность: false -> true"
        );
    }

    #[test]
    fn tabular_attribute_added_and_removed() {
        let config = base_model().to_configuration();
        let mut model = base_model();
        let document = ObjectRef::document("Заказы");
        model
            .remove_tabular_attribute(&document, "Товары", "Цена")
            .unwrap();
        model
            .add_tabular_attribute(
                &document,
                "Товары",
                AttrDef::new(
                    "Количество",
                    "Количество",
                    TypeDef::Number {
                        precision: 15,
                        scale: 0,
                    },
                ),
            )
            .unwrap();
        let diff = diff_model_against_configuration(&model, &config);
        assert_eq!(diff.added_attributes.len(), 1);
        assert_eq!(
            diff.added_attributes[0].attribute.as_deref(),
            Some("Товары.Количество")
        );
        assert_eq!(diff.removed_attributes.len(), 1);
        assert_eq!(
            diff.removed_attributes[0].attribute.as_deref(),
            Some("Товары.Цена")
        );
    }

    #[test]
    fn module_and_form_presence_are_changed_objects() {
        let config = base_model().to_configuration();
        let mut model = base_model();
        let catalog = ObjectRef::catalog("Номенклатура");
        model.set_module(&catalog, "А = 1;").unwrap();
        model
            .add_form(&catalog, FormDef::new("ФормаСписка", "Форма списка", FormKind::List))
            .unwrap();
        let diff = diff_model_against_configuration(&model, &config);
        let details: Vec<&str> = diff
            .changed_objects
            .iter()
            .map(|e| e.detail.as_str())
            .collect();
        assert!(details.contains(&"модуль добавлен"), "{:?}", details);
        assert!(
            details.contains(&"форма 'ФормаСписка' добавлена"),
            "{:?}",
            details
        );
    }

    #[test]
    fn posting_rule_is_dropped_when_tabular_section_is_removed() {
        let mut config = base_model().to_configuration();
        config.objects.push(meta::MetadataObject {
            kind: ObjectKind::AccumulationRegister,
            attributes: vec![attr("Количество", meta::TypeDef::Number {
                length: 15,
                precision: 0,
            })],
            ..catalog("Остатки")
        });
        let mut db = Db::new(config);
        db.add_posting_rule(PostingRule {
            document: "Заказы".into(),
            tabular_section: "Товары".into(),
            register: "Остатки".into(),
            dim_map: Vec::new(),
            resource_map: vec![("Количество".into(), "Цена".into())],
        });

        let mut model = base_model();
        model
            .remove_tabular_section(&ObjectRef::document("Заказы"), "Товары")
            .unwrap();
        let diff = diff_model_against_db(&model, &db);
        assert_eq!(diff.dropped_posting_rules, 1);
        assert!(diff.has_destructive_changes(&db));
    }

    #[test]
    fn posting_rule_survives_when_its_columns_still_exist() {
        let mut config = base_model().to_configuration();
        config.objects.push(meta::MetadataObject {
            kind: ObjectKind::AccumulationRegister,
            ..catalog("Остатки")
        });
        let mut db = Db::new(config);
        db.add_posting_rule(PostingRule {
            document: "Заказы".into(),
            tabular_section: "Товары".into(),
            register: "Остатки".into(),
            dim_map: Vec::new(),
            resource_map: vec![("Количество".into(), "Цена".into())],
        });
        let model = base_model();
        let diff = diff_model_against_db(&model, &db);
        assert_eq!(diff.dropped_posting_rules, 0);
    }

    #[test]
    fn summary_lists_non_zero_counts_in_order() {
        let config = base_model().to_configuration();
        let mut model = base_model();
        model.add_catalog("Валюты", "Валюты").unwrap();
        model
            .set_attribute_type(&ObjectRef::catalog("Номенклатура"), "Наименование", TypeDef::Date)
            .unwrap();
        let diff = diff_model_against_configuration(&model, &config);
        let summary = diff.summary();
        let lines: Vec<&str> = summary.lines().collect();
        assert_eq!(
            lines,
            vec!["Добавлено объектов: 1", "Изменено реквизитов: 1"]
        );
    }

    #[test]
    fn destructive_removal_of_a_non_empty_catalog() {
        let model = base_model();
        let mut db = Db::new(base_model().to_configuration());
        db.create_catalog_item("Номенклатура", "", "товар").unwrap();

        let mut target = base_model();
        target.remove_catalog("Номенклатура").unwrap();
        let diff = diff_model_against_db(&target, &db);
        assert!(diff.has_destructive_changes(&db));

        let empty_db = Db::new(model.to_configuration());
        let diff_empty = diff_model_against_db(&target, &empty_db);
        assert!(!diff_empty.has_destructive_changes(&empty_db));
    }

    #[test]
    fn destructive_removal_of_an_attribute_with_values() {
        let mut db = Db::new(base_model().to_configuration());
        let reference = db.create_catalog_item("Номенклатура", "", "товар").unwrap();
        db.catalog_item_mut("Номенклатура", &reference.key)
            .unwrap()
            .attrs
            .insert("Наименование".into(), Value::String("товар".into()));

        let mut model = base_model();
        model
            .remove_attribute(&ObjectRef::catalog("Номенклатура"), "Наименование")
            .unwrap();
        let diff = diff_model_against_db(&model, &db);
        assert_eq!(diff.removed_attributes.len(), 1);
        assert!(diff.has_destructive_changes(&db));
    }
}
