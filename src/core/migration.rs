//! Schema migration: apply a target metadata configuration to a runtime
//! [`Db`].
//!
//! The configurator edits a configuration model; "Обновить конфигурацию базы
//! данных" turns those edits into a plan and applies it to the data engine.
//! This module computes the difference between a [`Db`]'s current
//! configuration and a target [`Configuration`]:
//!
//! * objects added by the target get empty stores;
//! * objects (or their kind) removed by the target lose their stores and rows;
//! * posting rules that refer to removed documents/registers are dropped;
//! * attribute additions/removals are reported (stored row values are kept as
//!   they are: missing attributes read as defaults, stale values are ignored).
//!
//! Rows are never silently lost: [`apply`] refuses when the migration would
//! drop non-empty stores or posting rules, while [`apply_forced`] performs the
//! destructive migration and reports what was dropped. [`plan`] can be used to
//! show a confirmation dialog before applying.

use super::{Db, Value};
use crate::meta::{Configuration, MetadataObject, ObjectKind};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// What a migration would change (also returned as the report of an applied
/// migration).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrationPlan {
    /// Objects present only in the target configuration.
    pub added_objects: Vec<String>,
    /// (object, rows) present only in the current configuration.
    pub removed_objects: Vec<(String, usize)>,
    /// (object, rows) whose metadata kind changes.
    pub kind_changes: Vec<(String, usize)>,
    /// (object or `section.attribute`, attribute) added by the target.
    pub added_attributes: Vec<(String, String)>,
    /// (object or `section.attribute`, attribute) removed by the target.
    pub removed_attributes: Vec<(String, String)>,
    /// (object, stored values) of attributes no longer declared by the target.
    pub stale_attribute_values: Vec<(String, usize)>,
    /// Posting rules that refer to removed documents/registers.
    pub dropped_posting_rules: usize,
}

impl MigrationPlan {
    /// Nothing changes.
    pub fn is_empty(&self) -> bool {
        self.added_objects.is_empty()
            && self.removed_objects.is_empty()
            && self.kind_changes.is_empty()
            && self.added_attributes.is_empty()
            && self.removed_attributes.is_empty()
            && self.stale_attribute_values.is_empty()
            && self.dropped_posting_rules == 0
    }

    /// Stored attribute values that would be dropped.
    pub fn dropped_attribute_values(&self) -> usize {
        self.stale_attribute_values.iter().map(|(_, n)| n).sum()
    }

    /// Rows that would be dropped (removed objects plus kind changes).
    pub fn data_loss_rows(&self) -> usize {
        self.removed_objects.iter().map(|(_, rows)| rows).sum::<usize>()
            + self.kind_changes.iter().map(|(_, rows)| rows).sum::<usize>()
    }

    /// `true` when applying the plan would lose rows, stored attribute values,
    /// posting rules or object-level data.
    pub fn has_data_loss(&self) -> bool {
        self.data_loss_rows() > 0
            || self.dropped_attribute_values() > 0
            || self.dropped_posting_rules > 0
    }

    /// Names of objects with data that would be lost.
    pub fn data_loss_objects(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .removed_objects
            .iter()
            .chain(self.kind_changes.iter())
            .filter(|(_, rows)| *rows > 0)
            .map(|(name, _)| name.clone())
            .chain(
                self.stale_attribute_values
                    .iter()
                    .filter(|(_, n)| *n > 0)
                    .map(|(name, _)| name.clone()),
            )
            .collect();
        names.sort();
        names.dedup();
        names
    }
}

/// Migration failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationError {
    /// The migration would drop data; use [`apply_forced`] after confirming.
    DataWouldBeLost { objects: Vec<String>, rows: usize },
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MigrationError::DataWouldBeLost { objects, rows } => write!(
                f,
                "migration would drop {} row(s) of: {}",
                rows,
                objects.join(", ")
            ),
        }
    }
}

impl std::error::Error for MigrationError {}

/// Computes what applying `target` to `db` would change.
pub fn plan(db: &Db, target: &Configuration) -> MigrationPlan {
    let mut plan = MigrationPlan::default();
    for object in &target.objects {
        match db.config.object(&object.name) {
            None => plan.added_objects.push(object.name.clone()),
            Some(old) if old.kind != object.kind => plan
                .kind_changes
                .push((object.name.clone(), rows_for_name(db, &object.name))),
            Some(old) => {
                diff_attributes(old, object, &mut plan);
                let stale = stale_attribute_values(db, object);
                if stale > 0 {
                    plan.stale_attribute_values
                        .push((object.name.clone(), stale));
                }
            }
        }
    }
    for old in &db.config.objects {
        if target.object(&old.name).is_none() {
            plan.removed_objects
                .push((old.name.clone(), rows_for_name(db, &old.name)));
        }
    }
    plan.dropped_posting_rules = db
        .posting_rules
        .iter()
        .filter(|rule| !rule_is_valid(target, &rule.document, &rule.register))
        .count();
    plan
}

fn diff_attributes(old: &MetadataObject, new: &MetadataObject, plan: &mut MigrationPlan) {
    let old_fields = field_names(old);
    let new_fields = field_names(new);
    for field in &new_fields {
        if !old_fields.contains(field) {
            plan.added_attributes.push((new.name.clone(), field.clone()));
        }
    }
    for field in &old_fields {
        if !new_fields.contains(field) {
            plan.removed_attributes.push((new.name.clone(), field.clone()));
        }
    }
}

/// Attribute names of an object, with tabular columns prefixed by the
/// section name (`Товары.Цена`).
fn field_names(object: &MetadataObject) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = object
        .attributes
        .iter()
        .map(|a| a.name.clone())
        .collect();
    for section in &object.tabular_sections {
        for column in &section.attributes {
            names.insert(format!("{}.{}", section.name, column.name));
        }
    }
    names
}

fn rows_for_name(db: &Db, name: &str) -> usize {
    db.catalogs.get(name).map_or(0, Vec::len)
        + db.documents.get(name).map_or(0, Vec::len)
        + db.registers.get(name).map_or(0, Vec::len)
        + db.information_registers.get(name).map_or(0, Vec::len)
        + db.accounting_registers.get(name).map_or(0, Vec::len)
}

/// Attribute names of the target object (without tabular columns).
fn attribute_set(object: &MetadataObject) -> BTreeSet<String> {
    object.attributes.iter().map(|a| a.name.clone()).collect()
}

/// Column names per tabular section of the target object.
fn section_columns(object: &MetadataObject) -> BTreeMap<String, BTreeSet<String>> {
    object
        .tabular_sections
        .iter()
        .map(|s| {
            (
                s.name.clone(),
                s.attributes.iter().map(|c| c.name.clone()).collect(),
            )
        })
        .collect()
}

fn count_stale<'a>(keys: impl Iterator<Item = &'a crate::core::AttrKey>, known: &BTreeSet<String>) -> usize {
    keys.filter(|key| !known.contains(key.as_str())).count()
}

/// Stored values that the target metadata no longer declares: attributes of
/// catalogs/documents/registers and rows of removed tabular sections.
fn stale_attribute_values(db: &Db, object: &MetadataObject) -> usize {
    let attrs = attribute_set(object);
    let sections = section_columns(object);
    match object.kind {
        ObjectKind::Catalog => db
            .catalogs
            .get(&object.name)
            .map(|items| {
                items
                    .iter()
                    .map(|item| count_stale(item.attrs.keys(), &attrs))
                    .sum()
            })
            .unwrap_or(0),
        ObjectKind::Document => db
            .documents
            .get(&object.name)
            .map(|docs| {
                docs.iter()
                    .map(|doc| {
                        count_stale(doc.attrs.keys(), &attrs)
                            + doc
                                .tabular
                                .iter()
                                .map(|(name, rows)| match sections.get(name.as_str()) {
                                    Some(columns) => rows
                                        .iter()
                                        .map(|row| count_stale(row.keys(), columns))
                                        .sum::<usize>(),
                                    None => rows.iter().map(|row| row.len()).sum::<usize>(),
                                })
                                .sum::<usize>()
                    })
                    .sum()
            })
            .unwrap_or(0),
        ObjectKind::AccumulationRegister => db
            .registers
            .get(&object.name)
            .map(|movements| {
                movements
                    .iter()
                    .map(|m| {
                        count_stale(m.dims.keys(), &attrs)
                            + count_stale(m.resources.keys(), &attrs)
                    })
                    .sum()
            })
            .unwrap_or(0),
        ObjectKind::InformationRegister => db
            .information_registers
            .get(&object.name)
            .map(|records| {
                records
                    .iter()
                    .map(|r| {
                        count_stale(r.dims.keys(), &attrs)
                            + count_stale(r.resources.keys(), &attrs)
                    })
                    .sum()
            })
            .unwrap_or(0),
        ObjectKind::AccountingRegister => db
            .accounting_registers
            .get(&object.name)
            .map(|entries| {
                entries
                    .iter()
                    .map(|entry| {
                        count_stale(entry.dims.keys(), &attrs)
                            + count_stale(entry.resources.keys(), &attrs)
                    })
                    .sum()
            })
            .unwrap_or(0),
        _ => 0,
    }
}

/// Removes stored values that the target metadata no longer declares.
fn clean_object(db: &mut Db, object: &MetadataObject) {
    let attrs = attribute_set(object);
    let sections = section_columns(object);
    match object.kind {
        ObjectKind::Catalog => {
            if let Some(items) = db.catalogs.get_mut(&object.name) {
                for item in items {
                    item.attrs.retain(|key, _| attrs.contains(key.as_str()));
                }
            }
        }
        ObjectKind::Document => {
            if let Some(docs) = db.documents.get_mut(&object.name) {
                for doc in docs {
                    doc.attrs.retain(|key, _| attrs.contains(key.as_str()));
                    doc.tabular.retain(|name, _| sections.contains_key(name.as_str()));
                    for (name, rows) in doc.tabular.iter_mut() {
                        let columns = &sections[name.as_str()];
                        for row in rows {
                            row.retain(|key, _| columns.contains(key.as_str()));
                        }
                    }
                }
            }
        }
        ObjectKind::AccumulationRegister => {
            if let Some(movements) = db.registers.get_mut(&object.name) {
                for movement in movements {
                    movement.dims.retain(|key, _| attrs.contains(key.as_str()));
                    movement.resources.retain(|key, _| attrs.contains(key.as_str()));
                }
            }
        }
        ObjectKind::InformationRegister => {
            if let Some(records) = db.information_registers.get_mut(&object.name) {
                for record in records {
                    record.dims.retain(|key, _| attrs.contains(key.as_str()));
                    record.resources.retain(|key, _| attrs.contains(key.as_str()));
                }
            }
        }
        ObjectKind::AccountingRegister => {
            if let Some(entries) = db.accounting_registers.get_mut(&object.name) {
                for entry in entries {
                    entry.dims.retain(|key, _| attrs.contains(key.as_str()));
                    entry.resources.retain(|key, _| attrs.contains(key.as_str()));
                }
            }
        }
        _ => {}
    }
}

fn rule_is_valid(target: &Configuration, document: &str, register: &str) -> bool {
    matches!(target.object(document), Some(o) if o.kind == ObjectKind::Document)
        && matches!(
            target.object(register),
            Some(o) if matches!(
                o.kind,
                ObjectKind::AccumulationRegister | ObjectKind::AccountingRegister
            )
        )
}

/// Applies `target` to `db`, refusing to drop rows or posting rules.
pub fn apply(db: &mut Db, target: &Configuration) -> Result<MigrationPlan, MigrationError> {
    let plan = plan(db, target);
    if plan.has_data_loss() {
        return Err(MigrationError::DataWouldBeLost {
            objects: plan.data_loss_objects(),
            rows: plan.data_loss_rows(),
        });
    }
    Ok(apply_plan(db, target, plan))
}

/// Applies `target` to `db`, dropping rows of removed/re-kinded objects and
/// stale posting rules (the returned plan reports what was dropped).
pub fn apply_forced(db: &mut Db, target: &Configuration) -> MigrationPlan {
    let plan = plan(db, target);
    apply_plan(db, target, plan)
}

fn apply_plan(db: &mut Db, target: &Configuration, plan: MigrationPlan) -> MigrationPlan {
    db.posting_rules
        .retain(|rule| rule_is_valid(target, &rule.document, &rule.register));

    let keep = |name: &String, kind: ObjectKind| {
        matches!(target.object(name), Some(object) if object.kind == kind)
    };
    db.catalogs.retain(|name, _| keep(name, ObjectKind::Catalog));
    db.documents.retain(|name, _| keep(name, ObjectKind::Document));
    db.registers
        .retain(|name, _| keep(name, ObjectKind::AccumulationRegister));
    db.information_registers
        .retain(|name, _| keep(name, ObjectKind::InformationRegister));
    db.accounting_registers
        .retain(|name, _| keep(name, ObjectKind::AccountingRegister));

    for object in &target.objects {
        clean_object(db, object);
        match object.kind {
            ObjectKind::Catalog => {
                db.catalogs.entry(object.name.clone()).or_default();
            }
            ObjectKind::Document => {
                db.documents.entry(object.name.clone()).or_default();
            }
            ObjectKind::AccumulationRegister => {
                db.registers.entry(object.name.clone()).or_default();
            }
            ObjectKind::InformationRegister => {
                db.information_registers.entry(object.name.clone()).or_default();
            }
            ObjectKind::AccountingRegister => {
                db.accounting_registers.entry(object.name.clone()).or_default();
            }
            _ => {}
        }
    }

    // Keep the special stores in sync with the target metadata: constants
    // and enumerations added by the target get a store, stale ones are dropped.
    let constants: BTreeSet<&str> = target
        .objects
        .iter()
        .filter(|o| o.kind == ObjectKind::Constant)
        .map(|o| o.name.as_str())
        .collect();
    db.constants.retain(|name, _| constants.contains(name.as_str()));
    for object in target.objects.iter().filter(|o| o.kind == ObjectKind::Constant) {
        db.constants
            .entry(object.name.clone())
            .or_insert(Value::Undefined);
    }
    let enumerations: BTreeSet<&str> = target
        .objects
        .iter()
        .filter(|o| o.kind == ObjectKind::Enumeration)
        .map(|o| o.name.as_str())
        .collect();
    db.enumerations
        .retain(|name, _| enumerations.contains(name.as_str()));
    for object in target
        .objects
        .iter()
        .filter(|o| o.kind == ObjectKind::Enumeration)
    {
        db.enumerations.entry(object.name.clone()).or_default();
    }

    db.config = target.clone();
    db.sync_document_modules_from_config();
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Db;
    use crate::meta::demo::demo_configuration;
    use crate::meta::{Attribute, AttributeRole, TypeDef};

    fn catalog(name: &str) -> MetadataObject {
        MetadataObject {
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

    fn attr(name: &str) -> Attribute {
        Attribute {
            name: name.into(),
            synonym: name.into(),
            ty: TypeDef::String { length: 20 },
            required: false,
            role: AttributeRole::Attribute,
        }
    }

    fn demo_with_extra_catalog(name: &str) -> Configuration {
        let mut config = demo_configuration();
        config.objects.push(catalog(name));
        config
    }

    #[test]
    fn identical_configuration_has_empty_plan() {
        let config = demo_configuration();
        let mut db = Db::new(config.clone());
        let plan = plan(&db, &config);
        assert!(plan.is_empty());
        assert!(!plan.has_data_loss());
        let report = apply(&mut db, &config).expect("apply identical");
        assert!(report.is_empty());
        assert_eq!(db.config, config);
    }

    #[test]
    fn added_objects_get_empty_stores() {
        let mut target = demo_configuration();
        target.objects.push(catalog("Валюты"));
        let mut db = Db::new(demo_configuration());

        let plan = plan(&db, &target);
        assert_eq!(plan.added_objects, vec!["Валюты".to_string()]);
        assert!(!plan.has_data_loss());

        let report = apply(&mut db, &target).expect("apply additive");
        assert_eq!(report.added_objects, vec!["Валюты".to_string()]);
        assert!(db.catalogs.contains_key("Валюты"));
        db.create_catalog_item("Валюты", "", "рубль")
            .expect("create item in migrated catalog");
        assert_eq!(db.catalog_items("Валюты").len(), 1);
        assert!(db.config.object("Валюты").is_some());
    }

    #[test]
    fn removing_an_empty_object_needs_no_confirmation() {
        let source = demo_with_extra_catalog("Валюты");
        let target = demo_configuration();
        let mut db = Db::new(source);

        let plan = plan(&db, &target);
        assert_eq!(plan.removed_objects, vec![("Валюты".to_string(), 0)]);
        assert!(!plan.has_data_loss());

        let report = apply(&mut db, &target).expect("remove empty object");
        assert_eq!(report.removed_objects, vec![("Валюты".to_string(), 0)]);
        assert!(!db.catalogs.contains_key("Валюты"));
    }

    #[test]
    fn removing_a_non_empty_object_requires_force() {
        let source = demo_with_extra_catalog("Валюты");
        let target = demo_configuration();
        let mut db = Db::new(source);
        db.create_catalog_item("Валюты", "", "рубль").unwrap();

        let plan = plan(&db, &target);
        assert_eq!(plan.removed_objects, vec![("Валюты".to_string(), 1)]);
        assert_eq!(plan.data_loss_rows(), 1);
        assert!(plan.has_data_loss());
        assert_eq!(plan.data_loss_objects(), vec!["Валюты".to_string()]);

        let err = apply(&mut db, &target).unwrap_err();
        assert_eq!(
            err,
            MigrationError::DataWouldBeLost {
                objects: vec!["Валюты".to_string()],
                rows: 1,
            }
        );
        assert!(db.catalogs.contains_key("Валюты"));
        assert_eq!(db.catalog_items("Валюты").len(), 1);

        let report = apply_forced(&mut db, &target);
        assert_eq!(report.removed_objects, vec![("Валюты".to_string(), 1)]);
        assert!(!db.catalogs.contains_key("Валюты"));
        assert_eq!(db.config, target);
    }

    #[test]
    fn kind_change_moves_the_store() {
        let mut source = demo_configuration();
        source.objects.push(catalog("Спорный"));
        let mut target = source.clone();
        target.objects.last_mut().unwrap().kind = ObjectKind::Document;

        let mut db = Db::new(source);
        db.create_catalog_item("Спорный", "", "значение").unwrap();

        let plan = plan(&db, &target);
        assert_eq!(plan.kind_changes, vec![("Спорный".to_string(), 1)]);
        assert_eq!(plan.removed_objects, Vec::new());
        assert!(apply(&mut db, &target).is_err());

        let report = apply_forced(&mut db, &target);
        assert_eq!(report.kind_changes, vec![("Спорный".to_string(), 1)]);
        assert!(!db.catalogs.contains_key("Спорный"));
        assert!(db.documents.contains_key("Спорный"));
        db.new_document("Спорный").expect("document store exists");
    }

    #[test]
    fn stale_attribute_values_require_force_and_are_cleaned() {
        let mut source = demo_configuration();
        let mut object = catalog("Валюты");
        object.attributes.push(attr("Старый"));
        object.attributes.push(attr("Новый"));
        source.objects.push(object);

        let mut target = demo_configuration();
        let mut object = catalog("Валюты");
        object.attributes.push(attr("Новый"));
        target.objects.push(object);

        let mut db = Db::new(source);
        let reference = db.create_catalog_item("Валюты", "", "рубль").unwrap();
        {
            let item = db.catalog_item_mut("Валюты", &reference.key).unwrap();
            item.attrs
                .insert("Старый".into(), crate::core::Value::String("x".into()));
            item.attrs
                .insert("Новый".into(), crate::core::Value::Number(1.0));
        }

        let plan = plan(&db, &target);
        assert_eq!(
            plan.stale_attribute_values,
            vec![("Валюты".to_string(), 1)]
        );
        assert_eq!(plan.dropped_attribute_values(), 1);
        assert!(plan.has_data_loss());
        assert!(plan.data_loss_objects().contains(&"Валюты".to_string()));

        assert!(apply(&mut db, &target).is_err());
        assert!(db
            .catalog_item("Валюты", &reference.key)
            .unwrap()
            .attrs
            .contains_key("Старый"));

        let report = apply_forced(&mut db, &target);
        assert_eq!(
            report.stale_attribute_values,
            vec![("Валюты".to_string(), 1)]
        );
        let item = db.catalog_item("Валюты", &reference.key).unwrap();
        assert!(!item.attrs.contains_key("Старый"));
        assert!(item.attrs.contains_key("Новый"));
    }

    #[test]
    fn removed_tabular_section_rows_are_cleaned() {
        let source = demo_configuration();
        let mut target = demo_configuration();
        target
            .objects
            .iter_mut()
            .find(|o| o.name == "Заказы")
            .unwrap()
            .tabular_sections
            .clear();

        let mut db = Db::new(source);
        {
            let docs = db.documents.get_mut("Заказы").unwrap();
            let mut row = crate::core::RowMap::new();
            row.insert(
                "Номенклатура".to_string(),
                crate::core::Value::String("Товар".into()),
            );
            row.insert("Цена".to_string(), crate::core::Value::Number(10.0));
            let mut tabular = crate::core::RowMap::new();
            tabular.insert("Товары".to_string(), vec![row]);
            docs.push(crate::core::DocumentObject {
                number: "00000001".into(),
                tabular,
                ..Default::default()
            });
        }

        let plan = plan(&db, &target);
        assert_eq!(plan.stale_attribute_values, vec![("Заказы".to_string(), 2)]);
        assert!(apply(&mut db, &target).is_err());

        let report = apply_forced(&mut db, &target);
        assert_eq!(report.stale_attribute_values, vec![("Заказы".to_string(), 2)]);
        assert!(db.documents["Заказы"][0].tabular.is_empty());
        assert_eq!(db.documents["Заказы"].len(), 1);
    }

    #[test]
    fn posting_rules_and_attribute_diff_are_reported() {
        let mut source = demo_configuration();
        let mut db = Db::new(source.clone());
        db.add_posting_rule(crate::core::PostingRule {
            document: "Заказы".into(),
            tabular_section: "Товары".into(),
            register: "ОстаткиТоваров".into(),
            dim_map: vec![("Номенклатура".into(), "Номенклатура".into())],
            resource_map: vec![("Количество".into(), "Количество".into())],
        });

        // Drop the register and add an attribute to the catalog.
        source.objects.retain(|o| o.name != "ОстаткиТоваров");
        source
            .objects
            .iter_mut()
            .find(|o| o.name == "Номенклатура")
            .unwrap()
            .attributes
            .push(attr("Артикул"));

        let plan = plan(&db, &source);
        assert_eq!(plan.dropped_posting_rules, 1);
        assert_eq!(
            plan.added_attributes,
            vec![("Номенклатура".to_string(), "Артикул".to_string())]
        );
        assert!(plan.has_data_loss());

        let report = apply_forced(&mut db, &source);
        assert_eq!(report.dropped_posting_rules, 1);
        assert!(db.posting_rules.is_empty());
        assert!(!db.registers.contains_key("ОстаткиТоваров"));
        assert_eq!(db.config, source);
    }

    #[test]
    fn migration_replaces_configuration_with_common_modules() {
        let config = demo_configuration();
        let mut db = Db::new(config.clone());
        let mut target = config.clone();
        target.common_modules.push(crate::meta::CommonModule {
            name: "Модуль".into(),
            synonym: "Модуль".into(),
            module: "Функция Тест() Экспорт\nВозврат 1;\nКонецФункции".into(),
            server: true,
            ..Default::default()
        });
        let report = apply_forced(&mut db, &target);
        assert!(report.is_empty());
        assert_eq!(db.common_module("модуль").unwrap().module, target.common_modules[0].module);
        // Removing the module again drops it from the runtime configuration.
        apply_forced(&mut db, &config);
        assert!(db.common_module("Модуль").is_none());
    }
}
