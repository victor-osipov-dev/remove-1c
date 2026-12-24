//! Apply an editable designer configuration to a runtime database.
//!
//! The configurator edits a [`ConfigModel`]; "Обновить конфигурацию базы
//! данных" turns those edits into schema changes of a [`Db`]. This module is
//! the bridge between [`crate::designer`], [`crate::core`] and
//! [`crate::api`]:
//!
//! * [`apply_to_db`] exports the model with
//!   [`ConfigModel::to_configuration`] and runs the schema migration of
//!   [`crate::core::migration`] against the database;
//! * [`apply_model_merged`] applies the model as a project on top of the
//!   existing configuration: modeled objects are added or updated (attributes
//!   and tabular sections merged by name) while base objects the model does not
//!   mention are kept unchanged;
//! * [`enterprise_db`] builds a database from the modeled demo infobase, applies
//!   the model and returns it ready for [`crate::api::Session::with_db`].
//!
//! # What applying does to data
//!
//! The database configuration is synchronized with the model (the model is the
//! source of truth):
//!
//! * objects present in both keep their stores and rows; attributes that still
//!   exist keep their stored values;
//! * objects only in the model are created with empty stores;
//! * objects only in the database are removed together with their metadata.
//!   Their rows are never silently dropped: the migration refuses the whole
//!   update when a removed object (or a changed object kind, a removed
//!   attribute, a removed tabular section or a posting rule) would lose data.
//!   A confirmed destructive update can call
//!   [`crate::core::migration::apply_forced`] directly;
//! * renamed objects and attributes are a removal plus an addition, because the
//!   migration matches by name; their stored values are subject to the same
//!   data-loss check;
//! * a changed attribute type updates the metadata but keeps stored values
//!   unchanged (there is no value conversion); the change is reported in
//!   [`ApplyReport::changed_attributes`].
//!
//! Applying is atomic: it runs inside [`Db::transaction`], which works on a
//! snapshot and commits only on success, so a failed apply leaves the database
//! exactly as it was.
//!
//! # Applying a model to a real infobase copy
//!
//! [`apply_model_to_base_copy`] loads a [`Db`] from a `1Cv8.1CD` file, applies
//! the model like [`apply_to_db`] and writes the result to a *separate* target
//! file with [`crate::core::persist::save_database_copy`]. The source file is
//! only read: a target that resolves to the source is refused, and the target
//! is written through a temporary file in its directory that is renamed only
//! after a successful save, so a failed apply leaves no partial target.
//!
//! [`apply_model_to_base_schema`] does the same but also materializes the
//! physical schema the applied configuration needs: objects without a table get
//! one and new attributes get a column. Its default mode is merge (a project on
//! top of the base); [`apply_model_to_base_schema_with`] can run a full
//! synchronization instead.
//!
//! All real-copy apply paths also rewrite the target's `CONFIG` metadata and
//! its `PARAMS`/`DBSCHEMA` mappings via [`crate::meta::config_edit`]: edited
//! objects, attributes, tabular sections, forms and modules, added objects and
//! removed objects are persisted into the copy together with the physical
//! tables/columns they need. Reopening the written target with
//! [`crate::core::persist::load_from_cd1`] therefore sees the applied
//! configuration and its data. Form attributes, commands and basic elements
//! are written into the form layout resource (`<form guid>.0`) and imported
//! back by [`ConfigModel::from_configuration`]. Modeled limits remain for
//! register roles/accumulation kind and metadata not represented by the model
//! (see [`crate::meta::config_edit`] and [`ApplyReport`]); remaining unsupported
//! edits are reported rather than silently dropped.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::core::migration::{self, MigrationError, MigrationPlan};
use crate::core::{persist, Db, DbError};
use crate::designer::model::{FormDef, FormKind as ModelFormKind};
use crate::designer::{AttrDef, ConfigModel, TabularDef};
use crate::meta::demo::demo_configuration;
use crate::meta::rights::RightsManager;
use crate::meta::{self, Attribute, Configuration, MetadataObject, ObjectKind};
use crate::storage::Cd1File;

/// What applying a [`ConfigModel`] changed in the database.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyReport {
    /// The migration plan that was applied: objects added/removed, kind
    /// changes, attributes added/removed, stale attribute values and dropped
    /// posting rules (see [`MigrationPlan`]).
    pub migration: MigrationPlan,
    /// Objects kept by name whose metadata changed (attributes, types,
    /// synonyms, forms, module, document flags, ...).
    pub changed_objects: Vec<String>,
    /// Attributes kept by name whose definition changed (type, required,
    /// synonym, role), as `(object or section.attribute, attribute)`.
    pub changed_attributes: Vec<(String, String)>,
    /// Object modules written into the configuration metadata by this apply:
    /// objects whose module source changed, plus new objects that carry one.
    pub applied_modules: usize,
    /// Forms written into the configuration metadata by this apply: objects
    /// whose form list changed, plus new objects that have forms.
    pub applied_forms: usize,
    /// Base objects with no counterpart in the applied model that were kept
    /// unchanged. Filled only by [`apply_model_merged`] (a full synchronization
    /// removes them, so [`apply_to_db`] leaves it at 0).
    pub kept_objects: usize,
    /// Model edits that the CONFIG writer could not persist faithfully, copied
    /// from the CONFIG [`config_edit::EditReport::skipped`] list (unsupported
    /// form element kinds/data paths, non-text modules, ...).
    pub skipped_edits: Vec<String>,
}

impl ApplyReport {
    /// Nothing about the configuration changed.
    ///
    /// Kept base objects are not a change: a merged apply that touched nothing
    /// is empty while still reporting its [`ApplyReport::kept_objects`].
    pub fn is_empty(&self) -> bool {
        self.migration.is_empty()
            && self.changed_objects.is_empty()
            && self.changed_attributes.is_empty()
            && self.applied_modules == 0
            && self.applied_forms == 0
    }
}

/// Failure of [`apply_to_db`] / [`apply_model_merged`] / [`enterprise_db`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyError {
    /// The model cannot be turned into a valid configuration (empty or
    /// duplicate object, tabular section or attribute names).
    InvalidModel(String),
    /// The migration would lose data; the database was not changed.
    Migration(MigrationError),
    /// A database operation failed while applying; the database was not
    /// changed.
    Database(DbError),
    /// The target resolves to the source infobase; writing it would modify the
    /// source, so it is refused.
    TargetIsSource(String),
    /// Reading the source or writing the target failed; the target was left
    /// untouched.
    Io(String),
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApplyError::InvalidModel(message) => {
                write!(f, "invalid configuration model: {}", message)
            }
            ApplyError::Migration(err) => {
                write!(f, "cannot apply configuration to the database: {}", err)
            }
            ApplyError::Database(err) => {
                write!(f, "database error while applying the configuration: {}", err)
            }
            ApplyError::TargetIsSource(path) => write!(
                f,
                "refusing to overwrite the source infobase {}: choose a different target",
                path
            ),
            ApplyError::Io(message) => write!(f, "{}", message),
        }
    }
}

impl std::error::Error for ApplyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ApplyError::Migration(err) => Some(err),
            ApplyError::Database(err) => Some(err),
            ApplyError::InvalidModel(_) | ApplyError::TargetIsSource(_) | ApplyError::Io(_) => None,
        }
    }
}

impl From<MigrationError> for ApplyError {
    fn from(err: MigrationError) -> Self {
        ApplyError::Migration(err)
    }
}

impl From<DbError> for ApplyError {
    fn from(err: DbError) -> Self {
        ApplyError::Database(err)
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

fn validate_model(model: &ConfigModel) -> Result<(), ApplyError> {
    let mut object_names = BTreeSet::new();
    for catalog in &model.catalogs {
        validate_object(
            "catalog",
            &catalog.name,
            &catalog.attributes,
            &catalog.tabular_sections,
            &mut object_names,
        )?;
    }
    for document in &model.documents {
        validate_object(
            "document",
            &document.name,
            &document.attributes,
            &document.tabular_sections,
            &mut object_names,
        )?;
    }
    for register in &model.accumulation_registers {
        validate_register(
            "accumulation register",
            &register.name,
            &register.dimensions,
            &register.resources,
            &mut object_names,
        )?;
    }
    for register in &model.information_registers {
        validate_register(
            "information register",
            &register.name,
            &register.dimensions,
            &register.resources,
            &mut object_names,
        )?;
    }
    validate_posting_rules(model)?;
    validate_roles_and_users(model, &object_names)?;
    Ok(())
}

fn validate_roles_and_users(
    model: &ConfigModel,
    object_names: &BTreeSet<String>,
) -> Result<(), ApplyError> {
    let mut known_objects: BTreeSet<String> = object_names
        .iter()
        .map(|name| name.to_lowercase())
        .collect();
    for preserved in &model.preserved_objects {
        if !preserved.name.trim().is_empty() {
            known_objects.insert(preserved.name.to_lowercase());
        }
    }
    let mut role_names: BTreeSet<String> = BTreeSet::new();
    for role in &model.roles {
        if role.name.trim().is_empty() {
            return Err(ApplyError::InvalidModel(
                "role name must not be empty".to_string(),
            ));
        }
        let key = role.name.to_lowercase();
        if !role_names.insert(key) {
            return Err(ApplyError::InvalidModel(format!(
                "duplicate role name '{}'",
                role.name
            )));
        }
        for object in role.objects.keys() {
            if object.trim().is_empty() {
                return Err(ApplyError::InvalidModel(format!(
                    "role '{}' grants a right on an empty object name",
                    role.name
                )));
            }
            if !known_objects.contains(&object.to_lowercase()) {
                return Err(ApplyError::InvalidModel(format!(
                    "role '{}' refers to unknown object '{}'",
                    role.name, object
                )));
            }
        }
        for (object, expressions) in &role.restrictions {
            if object.trim().is_empty() {
                return Err(ApplyError::InvalidModel(format!(
                    "role '{}' has a row restriction on an empty object name",
                    role.name
                )));
            }
            if !known_objects.contains(&object.to_lowercase()) {
                return Err(ApplyError::InvalidModel(format!(
                    "role '{}' has a row restriction on unknown object '{}'",
                    role.name, object
                )));
            }
            for expression in expressions {
                if let Err(message) = crate::meta::rights::CompiledRestriction::parse(expression) {
                    return Err(ApplyError::InvalidModel(format!(
                        "role '{}' has an invalid row restriction on '{}': {}",
                        role.name, object, message
                    )));
                }
            }
        }
    }
    let mut user_names: BTreeSet<String> = BTreeSet::new();
    for user in &model.users {
        if user.name.trim().is_empty() {
            return Err(ApplyError::InvalidModel(
                "user name must not be empty".to_string(),
            ));
        }
        if !user_names.insert(user.name.to_lowercase()) {
            return Err(ApplyError::InvalidModel(format!(
                "duplicate user name '{}'",
                user.name
            )));
        }
        for role_name in &user.roles {
            if !role_names.contains(&role_name.to_lowercase()) {
                return Err(ApplyError::InvalidModel(format!(
                    "user '{}' refers to unknown role '{}'",
                    user.name, role_name
                )));
            }
        }
        if !user.password_hash.is_empty() {
            if user.password_salt.is_empty()
                || user.password_iterations == 0
                || !user.password_hash.bytes().all(|b| b.is_ascii_hexdigit())
                || !user.password_salt.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(ApplyError::InvalidModel(format!(
                    "user '{}' has an invalid password hash",
                    user.name
                )));
            }
        } else if !user.password_salt.is_empty() || user.password_iterations != 0 {
            return Err(ApplyError::InvalidModel(format!(
                "user '{}' has password salt/iterations without a password hash",
                user.name
            )));
        }
    }
    Ok(())
}

fn validate_register(
    kind: &str,
    name: &str,
    dimensions: &[AttrDef],
    resources: &[AttrDef],
    object_names: &mut BTreeSet<String>,
) -> Result<(), ApplyError> {
    if name.trim().is_empty() {
        return Err(ApplyError::InvalidModel(format!(
            "{} name must not be empty",
            kind
        )));
    }
    if !object_names.insert(name.to_string()) {
        return Err(ApplyError::InvalidModel(format!(
            "duplicate object name '{}'",
            name
        )));
    }
    let mut field_names = BTreeSet::new();
    for field in dimensions.iter().chain(resources.iter()) {
        if field.name.trim().is_empty() {
            return Err(ApplyError::InvalidModel(format!(
                "{} '{}' has an attribute with an empty name",
                kind, name
            )));
        }
        if !field_names.insert(field.name.clone()) {
            return Err(ApplyError::InvalidModel(format!(
                "{} '{}' has a duplicate attribute '{}'",
                kind, name, field.name
            )));
        }
    }
    Ok(())
}

/// Checks that every posting rule refers to modeled objects and fields, so a
/// dangling rule cannot be applied to the database.
fn validate_posting_rules(model: &ConfigModel) -> Result<(), ApplyError> {
    let mut keys = BTreeSet::new();
    for rule in &model.posting_rules {
        let key = format!("{}.{}.{}", rule.document, rule.tabular_section, rule.register);
        if !keys.insert(key) {
            return Err(ApplyError::InvalidModel(format!(
                "duplicate posting rule '{}.{}.{}'",
                rule.document, rule.tabular_section, rule.register
            )));
        }
        let Some(document) = model.documents.iter().find(|d| d.name == rule.document) else {
            return Err(ApplyError::InvalidModel(format!(
                "posting rule refers to unknown document '{}'",
                rule.document
            )));
        };
        let Some(section) = document
            .tabular_sections
            .iter()
            .find(|s| s.name == rule.tabular_section)
        else {
            return Err(ApplyError::InvalidModel(format!(
                "posting rule refers to unknown tabular section '{}.{}'",
                rule.document, rule.tabular_section
            )));
        };
        let Some((register_dimensions, register_resources)) =
            model.posting_register_fields(&rule.register)
        else {
            return Err(ApplyError::InvalidModel(format!(
                "posting rule refers to unknown register '{}'",
                rule.register
            )));
        };
        for (register_attr, document_attr) in &rule.dim_map {
            if !register_dimensions.iter().any(|a| a == register_attr) {
                return Err(ApplyError::InvalidModel(format!(
                    "posting rule for '{}' refers to unknown dimension '{}'",
                    rule.register, register_attr
                )));
            }
            if !section.attributes.iter().any(|a| &a.name == document_attr) {
                return Err(ApplyError::InvalidModel(format!(
                    "posting rule for '{}.{}' refers to unknown column '{}'",
                    rule.document, rule.tabular_section, document_attr
                )));
            }
        }
        for (register_attr, document_attr) in &rule.resource_map {
            if !register_resources.iter().any(|a| a == register_attr) {
                return Err(ApplyError::InvalidModel(format!(
                    "posting rule for '{}' refers to unknown resource '{}'",
                    rule.register, register_attr
                )));
            }
            if !section.attributes.iter().any(|a| &a.name == document_attr) {
                return Err(ApplyError::InvalidModel(format!(
                    "posting rule for '{}.{}' refers to unknown column '{}'",
                    rule.document, rule.tabular_section, document_attr
                )));
            }
        }
    }
    Ok(())
}

fn validate_object(
    kind: &str,
    object: &str,
    attributes: &[AttrDef],
    sections: &[TabularDef],
    object_names: &mut BTreeSet<String>,
) -> Result<(), ApplyError> {
    if object.trim().is_empty() {
        return Err(ApplyError::InvalidModel(format!(
            "{} name must not be empty",
            kind
        )));
    }
    if !object_names.insert(object.to_string()) {
        return Err(ApplyError::InvalidModel(format!(
            "duplicate object name '{}'",
            object
        )));
    }
    validate_attributes(kind, object, attributes)?;
    let mut section_names = BTreeSet::new();
    for section in sections {
        if section.name.trim().is_empty() {
            return Err(ApplyError::InvalidModel(format!(
                "{} '{}' has a tabular section with an empty name",
                kind, object
            )));
        }
        if !section_names.insert(section.name.clone()) {
            return Err(ApplyError::InvalidModel(format!(
                "{} '{}' has a duplicate tabular section '{}'",
                kind, object, section.name
            )));
        }
        validate_attributes(
            kind,
            &format!("{}.{}", object, section.name),
            &section.attributes,
        )?;
    }
    Ok(())
}

fn validate_attributes(kind: &str, owner: &str, attributes: &[AttrDef]) -> Result<(), ApplyError> {
    let mut names = BTreeSet::new();
    for attribute in attributes {
        if attribute.name.trim().is_empty() {
            return Err(ApplyError::InvalidModel(format!(
                "{} '{}' has an attribute with an empty name",
                kind, owner
            )));
        }
        if !names.insert(attribute.name.clone()) {
            return Err(ApplyError::InvalidModel(format!(
                "{} '{}' has a duplicate attribute '{}'",
                kind, owner, attribute.name
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Apply
// ---------------------------------------------------------------------------

/// Applies `model` to `db`, synchronizing the database configuration with the
/// model and keeping existing data where the migration can.
///
/// The model is validated first ([`ApplyError::InvalidModel`]), then the
/// migration runs inside a transaction: if it would lose data
/// ([`ApplyError::Migration`]) the database is left unchanged. See the module
/// docs for exactly what happens to data of removed/renamed objects.
pub fn apply_to_db(model: &ConfigModel, db: &mut Db) -> Result<ApplyReport, ApplyError> {
    validate_model(model)?;
    let target = model.to_configuration();
    let before = db.config.clone();
    let result: Result<ApplyReport, ApplyError> = db.transaction(|tx| {
        let plan = migration::apply(tx, &target)?;
        apply_model_posting_rules(tx, model);
        apply_model_rights(tx, model);
        Ok(build_report(&before, &target, plan))
    });
    result
}

/// Synchronizes `db.rights` with the model's roles and users.
///
/// The manager is rebuilt from the database configuration (which carries the
/// applied role metadata), then each model role/user replaces a same-named
/// entry. Roles and users absent from the model are not invented.
fn apply_model_rights(db: &mut Db, model: &ConfigModel) {
    let mut manager = RightsManager::from_configuration(&db.config);
    for role in &model.roles {
        manager.remove_role(&role.name);
        let _ = manager.add_role(role.to_rights_role());
    }
    for user in &model.users {
        manager.remove_user(&user.name);
        let _ = manager.add_user(user.to_rights_user());
    }
    db.rights = manager;
}

/// Adds/replaces the model's posting rules in the runtime database. Existing
/// rules for other documents are left to the migration (it keeps the valid
/// ones); a model rule overrides a base rule with the same document, tabular
/// section and register.
fn apply_model_posting_rules(db: &mut Db, model: &ConfigModel) {
    for rule in &model.posting_rules {
        let converted = crate::core::PostingRule {
            document: rule.document.clone(),
            tabular_section: rule.tabular_section.clone(),
            register: rule.register.clone(),
            dim_map: rule.dim_map.clone(),
            resource_map: rule.resource_map.clone(),
        };
        match db.posting_rules.iter_mut().find(|existing| {
            existing.document == converted.document
                && existing.tabular_section == converted.tabular_section
                && existing.register == converted.register
        }) {
            Some(existing) => *existing = converted,
            None => db.posting_rules.push(converted),
        }
    }
}

/// Applies `model` to `db` as a *project on top of* the existing configuration:
/// modeled objects are added or updated, everything else is kept.
///
/// This is the merge-style counterpart of [`apply_to_db`] (which synchronizes
/// the database with the model and removes what the model does not describe):
///
/// * an object of the model that is absent from the database is added;
/// * an object present in both is updated: its attributes and tabular sections
///   are merged by name, with the model's definition winning for a shared name
///   and base-only entries kept (the same merge is used for forms);
/// * base objects the model does not mention are kept unchanged, and posting
///   rules that still refer to existing documents/registers stay;
/// * a merged apply never removes base metadata: it cannot delete an attribute,
///   tabular section or form, nor turn off posting or auto-numbering of a kept
///   object. Use [`apply_to_db`] for a full synchronization.
///
/// Object-level fields a model leaves at their default (`number_length` 0, an
/// empty module or synonym) do not erase the base value; an object whose kind
/// differs from the base's is replaced by the model's definition, which the
/// migration refuses when stored rows would be lost.
///
/// Like [`apply_to_db`], the model is validated first and the migration runs in
/// a transaction: on any error the database is unchanged. The returned
/// [`ApplyReport`] reports added/updated objects and the number of base objects
/// kept unchanged ([`ApplyReport::kept_objects`]).
pub fn apply_model_merged(model: &ConfigModel, db: &mut Db) -> Result<ApplyReport, ApplyError> {
    validate_model(model)?;
    let modeled = model.to_configuration();
    let before = db.config.clone();
    let target = merge_configuration(&before, &modeled);
    let kept = before
        .objects
        .iter()
        .filter(|object| modeled.object(&object.name).is_none())
        .count();
    db.transaction(|tx| {
        let plan = migration::apply(tx, &target)?;
        apply_model_posting_rules(tx, model);
        apply_model_rights(tx, model);
        let mut report = build_report(&before, &target, plan);
        report.kept_objects = kept;
        Ok(report)
    })
}

/// Overlays the objects of `model` onto `base`; base objects not in the model
/// are kept untouched.
fn merge_configuration(base: &Configuration, model: &Configuration) -> Configuration {
    let mut merged = base.clone();
    for object in &model.objects {
        match merged.objects.iter_mut().find(|o| o.name == object.name) {
            Some(existing) => {
                let updated = merge_object(existing, object);
                *existing = updated;
            }
            None => merged.objects.push(object.clone()),
        }
    }
    for module in &model.common_modules {
        let want = module.name.to_lowercase();
        match merged
            .common_modules
            .iter_mut()
            .find(|m| m.name.to_lowercase() == want)
        {
            Some(existing) => *existing = module.clone(),
            None => merged.common_modules.push(module.clone()),
        }
    }
    merged
}

/// Merges a modeled object into its base object of the same name.
///
/// A kind change replaces the object (the migration then refuses it when rows
/// would be lost). Otherwise the base metadata is preserved and the model only
/// adds or overrides: attributes, tabular sections and forms merge by name
/// (model wins on a shared name), and object-level fields are taken from the
/// model only when it carries a non-default value.
fn merge_object(base: &MetadataObject, model: &MetadataObject) -> MetadataObject {
    if base.kind != model.kind {
        return model.clone();
    }
    MetadataObject {
        name: base.name.clone(),
        synonym: if model.synonym.is_empty() {
            base.synonym.clone()
        } else {
            model.synonym.clone()
        },
        kind: base.kind.clone(),
        attributes: merge_attributes(&base.attributes, &model.attributes),
        tabular_sections: merge_tabular_sections(&base.tabular_sections, &model.tabular_sections),
        forms: merge_forms(&base.forms, &model.forms),
        module: if model.module.is_empty() {
            base.module.clone()
        } else {
            model.module.clone()
        },
        posting: base.posting || model.posting,
        number_length: if model.number_length == 0 {
            base.number_length
        } else {
            model.number_length
        },
        number_auto: base.number_auto || model.number_auto,
        periodic: base.periodic || model.periodic,
    }
}

/// Base attributes kept in order (a shared name takes the model's definition),
/// followed by attributes only the model has.
fn merge_attributes(base: &[Attribute], model: &[Attribute]) -> Vec<Attribute> {
    let mut merged = base.to_vec();
    for attribute in model {
        match merged.iter_mut().find(|a| a.name == attribute.name) {
            Some(existing) => *existing = attribute.clone(),
            None => merged.push(attribute.clone()),
        }
    }
    merged
}

/// Tabular sections merged by name; columns of an existing section are merged
/// like object attributes.
fn merge_tabular_sections(
    base: &[meta::TabularSection],
    model: &[meta::TabularSection],
) -> Vec<meta::TabularSection> {
    let mut merged = base.to_vec();
    for section in model {
        match merged.iter_mut().find(|s| s.name == section.name) {
            Some(existing) => {
                if !section.synonym.is_empty() {
                    existing.synonym = section.synonym.clone();
                }
                existing.attributes = merge_attributes(&existing.attributes, &section.attributes);
            }
            None => merged.push(section.clone()),
        }
    }
    merged
}

/// Forms merged by name (the model's kind, module and layout win), base-only
/// forms kept.
fn merge_forms(base: &[meta::FormMeta], model: &[meta::FormMeta]) -> Vec<meta::FormMeta> {
    let mut merged = base.to_vec();
    for form in model {
        match merged.iter_mut().find(|f| f.name == form.name) {
            Some(existing) => {
                existing.kind = form.kind;
                if !form.module.is_empty() {
                    existing.module = form.module.clone();
                    if let Some(layout) = &mut existing.layout {
                        layout.module = form.module.clone();
                    }
                }
                if let Some(layout) = &form.layout {
                    existing.layout = Some(layout.clone());
                }
            }
            None => merged.push(form.clone()),
        }
    }
    merged
}

/// Creates a database for running the enterprise client with `model`.
///
/// Starts from the modeled demo infobase ([`demo_configuration`]) and applies
/// the model with [`apply_to_db`]. The result can be passed to
/// [`crate::api::Session::with_db`].
///
/// Applying is a full synchronization, so objects the model does not describe
/// (for example registers or reports) are removed from the demo base: the
/// model is the source of truth for the resulting configuration.
pub fn enterprise_db(model: &ConfigModel) -> Result<Db, ApplyError> {
    let mut db = Db::new(demo_configuration());
    apply_to_db(model, &mut db)?;
    Ok(db)
}

/// Applies `model` to the infobase stored in `source` and writes the result to
/// `target`.
///
/// The database is loaded from `source`, the model is applied atomically (a
/// full synchronization, the model is the source of truth), modules/forms are
/// reconciled, the physical schema and data are written with
/// [`crate::core::persist::save_to_cd1_with_schema`], and then the `CONFIG`
/// metadata (all edited/added/removed objects, attributes, tabular sections,
/// forms and modules) plus the matching `PARAMS`/`DBSCHEMA` mappings are
/// rewritten in the copy with [`crate::meta::config_edit`].
///
/// `source` is never modified: `target` resolving to the same file is refused
/// with [`ApplyError::TargetIsSource`]. The target is written through a
/// temporary file next to it and renamed only on success.
///
/// # Modeled limitations
///
/// Form attributes/commands/elements are written into the form's CONFIG
/// layout resource (unsupported element kinds/data paths are listed in the
/// CONFIG [`config_edit::EditReport`]); form synonyms not represented by
/// [`meta::FormMeta`] are updated in the metadata descriptor, attribute roles
/// and the accumulation register kind are still modeled metadata without a
/// direct CONFIG field; remaining unsupported edits are listed in `skipped`
/// (not silently dropped).
pub fn apply_model_to_base_copy(
    model: &ConfigModel,
    source: &Path,
    target: &Path,
) -> Result<ApplyReport, ApplyError> {
    apply_model_to_base_internal(model, source, target, ModelApplyMode::Full)
}

/// How [`apply_model_to_base_schema`] treats base objects the model does not
/// mention.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModelApplyMode {
    /// Default: the model is a project on top of the base configuration
    /// ([`apply_model_merged`]). Base objects the model does not mention are
    /// kept, and attributes/sections are merged by name.
    #[default]
    Merge,
    /// The model is the whole configuration ([`apply_to_db`]). Objects the
    /// model does not describe are removed (refused when they hold data).
    Full,
}

/// Applies `model` to the infobase stored in `source`, creates the physical
/// tables and columns the applied configuration needs, and writes the result to
/// `target`.
///
/// This is the schema-aware counterpart of [`apply_model_to_base_copy`]: the
/// applied configuration is materialized physically and written into CONFIG:
///
/// * every catalog/document/register of the applied configuration without a
///   physical table gets one, with a schema derived from the metadata
///   ([`crate::core::persist::save_to_cd1_with_schema`]);
/// * attributes of existing objects that have no column yet are appended with
///   `add_field` (existing rows get the type default);
/// * the data rows are written, then the target's `CONFIG`, `PARAMS/DBNames`,
///   `PARAMS/*.si` mappings and `DBSCHEMA` are updated with the model's
///   objects/attributes/tabular sections/forms/modules
///   ([`crate::meta::config_edit::write_configuration_bundle`]).
///
/// The default mode is [`ModelApplyMode::Merge`] (a project on top of the
/// base); use [`apply_model_to_base_schema_with`] for a full synchronization.
///
/// `source` is never modified: `target` resolving to the same file is refused
/// with [`ApplyError::TargetIsSource`], and the target is written through a
/// temporary file next to it that is renamed only on success.
///
/// # Limitations
///
/// Physical ids of modeled objects are allocated deterministically (next free
/// number, or register order), not the GUID-derived ids 1C itself would
/// choose; indexes, totals/turnover tables and catalog tabular-section tables
/// are not created. The CONFIG/PARAMS/DBSCHEMA write-back is done by
/// [`crate::meta::config_edit`]; its module docs list the modeled/unsupported
/// edits (unsupported form element kinds, data paths on kinds without a
/// data-path slot, non-text modules on layout resources, enumeration value
/// edits, preserved-object additions, data-less removal of mappings, ...).
/// `CONFIG` `versions`/interface/role resource files are left untouched.
pub fn apply_model_to_base_schema(
    model: &ConfigModel,
    source: &Path,
    target: &Path,
) -> Result<ApplyReport, ApplyError> {
    apply_model_to_base_schema_with(model, source, target, ModelApplyMode::Merge)
}

/// [`apply_model_to_base_schema`] with an explicit [`ModelApplyMode`].
pub fn apply_model_to_base_schema_with(
    model: &ConfigModel,
    source: &Path,
    target: &Path,
    mode: ModelApplyMode,
) -> Result<ApplyReport, ApplyError> {
    apply_model_to_base_internal(model, source, target, mode)
}

fn config_edit_error(error: crate::meta::config_edit::ConfigEditError) -> ApplyError {
    match error {
        crate::meta::config_edit::ConfigEditError::Persist(db) => ApplyError::Database(db),
        other => ApplyError::Database(DbError::Storage(other.to_string())),
    }
}

fn apply_model_to_base_internal(
    model: &ConfigModel,
    source: &Path,
    target: &Path,
    mode: ModelApplyMode,
) -> Result<ApplyReport, ApplyError> {
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| {
                ApplyError::Io(format!("creating {}: {}", parent.display(), e))
            })?;
        }
    }
    refuse_source_target(source, target)?;

    let file = Cd1File::open(source).map_err(|e| {
        ApplyError::Io(format!("opening source infobase {}: {}", source.display(), e))
    })?;
    let (_config, mut db) = persist::load_from_cd1(&file)?;
    let before = db.config.clone();

    let applied = match mode {
        ModelApplyMode::Merge => apply_model_merged(model, &mut db)?,
        ModelApplyMode::Full => apply_to_db(model, &mut db)?,
    };
    apply_model_metadata(model, &mut db.config, mode);
    let mut report = build_report(&before, &db.config, applied.migration);
    report.kept_objects = applied.kept_objects;

    // 1) CONFIG/PARAMS/DBSCHEMA write-back (added/removed objects, attributes,
    //    tabular sections, forms, modules) plus missing physical tables and
    //    columns. The updated copy is then the source for the data rows, so
    //    the schema planner writes through the new metadata mapping.
    let edit_mode = match mode {
        ModelApplyMode::Merge => crate::meta::config_edit::ConfigEditMode::Merged,
        ModelApplyMode::Full => crate::meta::config_edit::ConfigEditMode::Full,
    };
    let bundle = persist::configuration_text_from_cd1(source).map_err(ApplyError::Database)?;
    let (edited_text, edit_report) = crate::meta::config_edit::edit_configuration_text_with_mode(
        &bundle, model, edit_mode,
    )
    .map_err(config_edit_error)?;
    report.skipped_edits = edit_report.skipped.clone();
    let needs_write = !edit_report.changed_files.is_empty()
        || !edit_report.added_files.is_empty()
        || !edit_report.removed_files.is_empty();
    let meta_tmp = if needs_write {
        let tmp = temp_path_for(target);
        if let Err(err) = crate::meta::config_edit::write_configuration_bundle(
            source,
            &tmp,
            &bundle,
            &edited_text,
            model,
            &edit_report,
            edit_mode,
        ) {
            let _ = std::fs::remove_file(&tmp);
            return Err(config_edit_error(err));
        }
        Some(tmp)
    } else {
        None
    };
    let data_source = match meta_tmp.as_ref() {
        Some(path) => Cd1File::open(path).map_err(|e| {
            let _ = std::fs::remove_file(path);
            ApplyError::Io(format!("opening prepared copy {}: {}", path.display(), e))
        })?,
        None => file,
    };

    // 2) Physical schema completion + data rows.
    let final_tmp = temp_path_for(target);
    if let Err(err) = persist::save_to_cd1_with_schema(&db, &data_source, &final_tmp) {
        let _ = std::fs::remove_file(&final_tmp);
        if let Some(meta) = meta_tmp {
            let _ = std::fs::remove_file(meta);
        }
        return Err(ApplyError::Database(err));
    }
    if let Some(meta) = meta_tmp {
        let _ = std::fs::remove_file(meta);
    }

    if let Err(err) = persist::replace_file(&final_tmp, target) {
        let _ = std::fs::remove_file(&final_tmp);
        return Err(ApplyError::Io(format!(
            "replacing {}: {}",
            target.display(),
            err
        )));
    }
    Ok(report)
}

/// Refuses a target that resolves to the source file.
///
/// A target that does not exist cannot be the (existing) source. Existing
/// paths are canonicalized first; on Windows the comparison is
/// case-insensitive.
fn refuse_source_target(source: &Path, target: &Path) -> Result<(), ApplyError> {    if !target.exists() {
        return Ok(());
    }
    let resolve = |path: &Path| {
        std::fs::canonicalize(path)
            .map_err(|e| ApplyError::Io(format!("resolving {}: {}", path.display(), e)))
    };
    let source = resolve(source)?;
    let target = resolve(target)?;
    let same = if cfg!(windows) {
        source.to_string_lossy().to_lowercase() == target.to_string_lossy().to_lowercase()
    } else {
        source == target
    };
    if same {
        return Err(ApplyError::TargetIsSource(
            target.to_string_lossy().into_owned(),
        ));
    }
    Ok(())
}

/// Unique temporary file next to `target` (same directory, so the final rename
/// stays on one volume).
fn temp_path_for(target: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "target".to_string());
    let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!(
        ".{}.tmp-{}-{}",
        name,
        std::process::id(),
        unique
    ))
}

/// Writes modules and forms of the model into an already-migrated
/// configuration.
///
/// The migration already copies the exported model metadata; this pass makes
/// the module/form intent explicit and keeps the model's own form-kind mapping
/// (the export maps [`ModelFormKind::Other`] by name too).
fn apply_model_metadata(model: &ConfigModel, config: &mut Configuration, mode: ModelApplyMode) {
    for catalog in &model.catalogs {
        apply_object_metadata(
            config,
            &catalog.name,
            ObjectKind::Catalog,
            &catalog.module,
            &catalog.forms,
            mode,
        );
    }
    for document in &model.documents {
        apply_object_metadata(
            config,
            &document.name,
            ObjectKind::Document,
            &document.module,
            &document.forms,
            mode,
        );
    }
}

fn apply_object_metadata(
    config: &mut Configuration,
    name: &str,
    kind: ObjectKind,
    module: &str,
    forms: &[FormDef],
    mode: ModelApplyMode,
) {
    let Some(object) = config
        .objects
        .iter_mut()
        .find(|o| o.name == name && o.kind == kind)
    else {
        return;
    };
    if !module.is_empty() {
        object.module = module.to_string();
    }
    for form in forms {
        let mapped = meta_form(form);
        match object.forms.iter_mut().find(|f| f.name == mapped.name) {
            Some(existing) => {
                existing.kind = mapped.kind;
                let mut module_changed = false;
                if !mapped.module.is_empty() && mapped.module != existing.module {
                    existing.module = mapped.module.clone();
                    module_changed = true;
                }
                let has_layout_data = !form.attributes.is_empty()
                    || !form.commands.is_empty()
                    || !form.elements.is_empty();
                let layout_changed = match &existing.layout {
                    Some(layout) => {
                        let baseline = crate::designer::model::form_from_meta(&meta::FormMeta {
                            name: form.name.clone(),
                            kind: mapped.kind,
                            module: existing.module.clone(),
                            layout: Some(layout.clone()),
                        });
                        form.attributes != baseline.attributes
                            || form.commands != baseline.commands
                            || form.elements != baseline.elements
                    }
                    None => has_layout_data,
                };
                // In merge mode an all-empty model form keeps the base layout
                // (the project did not describe layout data; backward
                // compatible with projects saved before form layout modeling).
                let keep_base_layout =
                    mode == ModelApplyMode::Merge && !has_layout_data && existing.layout.is_some();
                if !keep_base_layout && layout_changed {
                    let layout = crate::designer::model::form_def_to_layout(
                        form,
                        existing.layout.as_ref(),
                    );
                    existing.layout = Some(layout);
                }
                if module_changed {
                    if let Some(layout) = &mut existing.layout {
                        layout.module = mapped.module;
                    }
                }
            }
            None => object.forms.push(mapped),
        }
    }
}

/// Converts a model form to persisted metadata.
///
/// [`meta::FormMeta`] stores only a name and a kind, so the form's synonym,
/// module and elements are dropped. `meta::FormKind` has no "other" variant:
/// an unknown model kind is matched by its (localized) name and otherwise
/// becomes [`meta::FormKind::Item`].
fn meta_form(form: &FormDef) -> meta::FormMeta {
    let kind = match &form.kind {
        ModelFormKind::Item => meta::FormKind::Item,
        ModelFormKind::List => meta::FormKind::List,
        ModelFormKind::Choice => meta::FormKind::Choice,
        ModelFormKind::Other(name) => {
            let lower = name.to_lowercase();
            if lower.contains("list") || lower.contains("списк") {
                meta::FormKind::List
            } else if lower.contains("choice") || lower.contains("выбор") {
                meta::FormKind::Choice
            } else {
                meta::FormKind::Item
            }
        }
    };
    let has_layout = !form.attributes.is_empty()
        || !form.commands.is_empty()
        || !form.elements.is_empty();
    let layout = if has_layout {
        Some(crate::designer::model::form_def_to_layout(form, None))
    } else {
        None
    };
    meta::FormMeta {
        name: form.name.clone(),
        kind,
        module: form.module.clone(),
        layout,
    }
}

fn build_report(
    before: &Configuration,
    target: &Configuration,
    plan: MigrationPlan,
) -> ApplyReport {
    let (applied_modules, applied_forms) = metadata_changes(before, target);
    let mut report = ApplyReport {
        migration: plan,
        changed_objects: Vec::new(),
        changed_attributes: Vec::new(),
        applied_modules,
        applied_forms,
        kept_objects: 0,
        skipped_edits: Vec::new(),
    };
    for new in &target.objects {
        let Some(old) = before.object(&new.name) else {
            continue;
        };
        if old != new {
            report.changed_objects.push(new.name.clone());
        }
        if old.kind != new.kind {
            // Attributes of a catalog and a document are not comparable.
            continue;
        }
        let old_fields = fields(old);
        for (field, attribute) in fields(new) {
            if let Some(old_attribute) = old_fields.get(&field) {
                if *old_attribute != attribute {
                    report.changed_attributes.push((new.name.clone(), field));
                }
            }
        }
    }
    report
}

/// Counts objects whose module source or form list changed by this apply.
///
/// A new object counts only when it actually carries a module/forms, so adding
/// an empty object does not look like an applied module.
fn metadata_changes(before: &Configuration, target: &Configuration) -> (usize, usize) {
    let mut modules = 0;
    let mut forms = 0;
    for new in &target.objects {
        match before.object(&new.name) {
            Some(old) => {
                if old.module != new.module {
                    modules += 1;
                }
                if old.forms != new.forms {
                    forms += 1;
                }
            }
            None => {
                if !new.module.is_empty() {
                    modules += 1;
                }
                if !new.forms.is_empty() {
                    forms += 1;
                }
            }
        }
    }
    (modules, forms)
}

/// Attributes of an object by field name, with tabular columns keyed as
/// `section.attribute`.
fn fields(object: &MetadataObject) -> BTreeMap<String, &Attribute> {
    let mut fields: BTreeMap<String, &Attribute> = object
        .attributes
        .iter()
        .map(|a| (a.name.clone(), a))
        .collect();
    for section in &object.tabular_sections {
        for column in &section.attributes {
            fields.insert(format!("{}.{}", section.name, column.name), column);
        }
    }
    fields
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::migration::MigrationError;
    use crate::core::{TabularRow, Value};
    use crate::designer::model::{FormElementDef, FormKind};
    use crate::designer::{ObjectRef, TypeDef};
    use crate::meta::FormKind as MetaFormKind;
    use crate::meta::TypeDef as MetaType;
    use crate::storage::Cd1Table;

    fn demo_db() -> Db {
        Db::new(demo_configuration())
    }

    fn model_with_catalog(name: &str) -> ConfigModel {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog(name, name).unwrap();
        model
    }

    #[test]
    fn empty_model_clears_the_demo_database() {
        let mut db = demo_db();
        let report = apply_to_db(&ConfigModel::default(), &mut db).unwrap();

        assert!(db.config.objects.is_empty());
        assert!(db.catalogs.is_empty());
        assert!(db.documents.is_empty());
        assert!(db.registers.is_empty());
        assert!(db.information_registers.is_empty());
        assert!(report.migration.added_objects.is_empty());
        assert!(report.changed_objects.is_empty());
        assert!(!report.migration.removed_objects.is_empty());
    }

    #[test]
    fn added_catalog_with_attributes_exists_and_is_queryable() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Товары", "Товары").unwrap();
        let object = ObjectRef::catalog("Товары");
        model
            .add_attribute(
                &object,
                AttrDef::new("Наименование", "Наименование", TypeDef::String),
            )
            .unwrap();
        model
            .add_attribute(
                &object,
                AttrDef::new(
                    "Цена",
                    "Цена",
                    TypeDef::Number {
                        precision: 10,
                        scale: 2,
                    },
                ),
            )
            .unwrap();

        let mut db = demo_db();
        let report = apply_to_db(&model, &mut db).unwrap();
        assert_eq!(report.migration.added_objects, vec!["Товары".to_string()]);
        assert!(db.catalogs.contains_key("Товары"));
        let meta = db.config.object("Товары").unwrap();
        assert_eq!(meta.attributes.len(), 2);
        assert_eq!(
            meta.attribute("Цена").unwrap().ty,
            MetaType::Number {
                length: 10,
                precision: 2,
            }
        );

        db.create_catalog_item("Товары", "", "Первый").unwrap();
        db.catalog_item_mut("Товары", "000000001")
            .unwrap()
            .attrs
            .insert("Цена".into(), Value::Number(12.5));
        let result = crate::query::execute(
            &db,
            "ВЫБРАТЬ Наименование, Цена ИЗ Товары УПОРЯДОЧИТЬ ПО Наименование",
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0][0], Value::String("Первый".into()));
        assert_eq!(result.rows[0][1], Value::Number(12.5));
    }

    #[test]
    fn added_document_with_tabular_section_accepts_rows() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_document("Приход", "Приход").unwrap();
        let object = ObjectRef::document("Приход");
        model
            .add_tabular_section(&object, TabularDef::new("Товары", "Товары"))
            .unwrap();
        model
            .add_tabular_attribute(
                &object,
                "Товары",
                AttrDef::new("Номенклатура", "Номенклатура", TypeDef::String),
            )
            .unwrap();
        model
            .add_tabular_attribute(
                &object,
                "Товары",
                AttrDef::new(
                    "Количество",
                    "Количество",
                    TypeDef::Number {
                        precision: 15,
                        scale: 3,
                    },
                ),
            )
            .unwrap();

        let mut db = demo_db();
        let report = apply_to_db(&model, &mut db).unwrap();
        assert!(report
            .migration
            .added_objects
            .contains(&"Приход".to_string()));
        assert!(db.documents.contains_key("Приход"));
        let section = db
            .config
            .object("Приход")
            .unwrap()
            .tabular_section("Товары")
            .unwrap();
        assert_eq!(section.attributes.len(), 2);

        let mut doc = db.new_document("Приход").unwrap();
        let mut row = TabularRow::new();
        row.insert("Номенклатура".into(), Value::String("Товар".into()));
        row.insert("Количество".into(), Value::Number(3.0));
        doc.tabular_rows_mut("Товары").push(row);
        let number = db.save_document("Приход", doc).unwrap();
        assert_eq!(
            db.document("Приход", &number)
                .unwrap()
                .tabular_rows("Товары")
                .len(),
            1
        );
    }

    #[test]
    fn existing_data_survives_reapply() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Товары", "Товары").unwrap();
        model.add_document("Заказы", "Заказы").unwrap();
        let document = ObjectRef::document("Заказы");
        model
            .add_tabular_section(&document, TabularDef::new("Строки", "Строки"))
            .unwrap();
        model
            .add_tabular_attribute(
                &document,
                "Строки",
                AttrDef::new("Количество", "Количество", TypeDef::Number {
                    precision: 15,
                    scale: 3,
                }),
            )
            .unwrap();

        let mut db = demo_db();
        apply_to_db(&model, &mut db).unwrap();
        db.create_catalog_item("Товары", "", "Первый").unwrap();
        let mut doc = db.new_document("Заказы").unwrap();
        let mut row = TabularRow::new();
        row.insert("Количество".into(), Value::Number(7.0));
        doc.tabular_rows_mut("Строки").push(row);
        db.save_document("Заказы", doc).unwrap();

        // Grow the model: new attribute on a kept catalog, a new catalog.
        model
            .add_attribute(
                &ObjectRef::catalog("Товары"),
                AttrDef::new("Артикул", "Артикул", TypeDef::String),
            )
            .unwrap();
        model.add_catalog("Валюты", "Валюты").unwrap();
        let report = apply_to_db(&model, &mut db).unwrap();

        assert!(report
            .migration
            .added_objects
            .contains(&"Валюты".to_string()));
        assert!(report.changed_objects.contains(&"Товары".to_string()));
        assert!(db.catalogs.contains_key("Валюты"));
        assert_eq!(db.catalog_items("Товары").len(), 1);
        assert_eq!(db.catalog_items("Товары")[0].description, "Первый");
        assert_eq!(db.documents("Заказы").len(), 1);
        assert_eq!(
            db.documents("Заказы")[0].tabular_rows("Строки").len(),
            1
        );
    }

    #[test]
    fn changed_attribute_type_updates_metadata_and_keeps_values() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Товары", "Товары").unwrap();
        let object = ObjectRef::catalog("Товары");
        model
            .add_attribute(&object, AttrDef::new("Цена", "Цена", TypeDef::String))
            .unwrap();
        let mut db = demo_db();
        apply_to_db(&model, &mut db).unwrap();
        db.create_catalog_item("Товары", "", "Первый").unwrap();
        db.catalog_item_mut("Товары", "000000001")
            .unwrap()
            .attrs
            .insert("Цена".into(), Value::String("12.5".into()));

        model
            .set_attribute_type(
                &object,
                "Цена",
                TypeDef::Number {
                    precision: 10,
                    scale: 2,
                },
            )
            .unwrap();
        let report = apply_to_db(&model, &mut db).unwrap();

        assert!(report
            .changed_attributes
            .contains(&("Товары".to_string(), "Цена".to_string())));
        assert_eq!(
            db.config.object("Товары").unwrap().attribute("Цена").unwrap().ty,
            MetaType::Number {
                length: 10,
                precision: 2,
            }
        );
        // Migration semantics: stored values are not converted.
        assert_eq!(
            db.catalog_item("Товары", "000000001")
                .unwrap()
                .attrs
                .get("Цена"),
            Some(&Value::String("12.5".into()))
        );
    }

    #[test]
    fn empty_removed_object_is_dropped() {
        let mut model = model_with_catalog("Старое");
        let mut db = demo_db();
        apply_to_db(&model, &mut db).unwrap();
        model.remove_catalog("Старое").unwrap();

        let report = apply_to_db(&model, &mut db).unwrap();
        assert_eq!(
            report.migration.removed_objects,
            vec![("Старое".to_string(), 0)]
        );
        assert!(!db.catalogs.contains_key("Старое"));
        assert!(db.config.object("Старое").is_none());
    }

    #[test]
    fn rename_is_remove_plus_add_following_migration_semantics() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Старое", "Старое").unwrap();
        let object = ObjectRef::catalog("Старое");
        model
            .add_attribute(&object, AttrDef::new("КодТовара", "Код", TypeDef::String))
            .unwrap();
        let mut db = demo_db();
        apply_to_db(&model, &mut db).unwrap();

        model.rename_catalog("Старое", "Новое").unwrap();
        let report = apply_to_db(&model, &mut db).unwrap();
        assert!(report
            .migration
            .removed_objects
            .contains(&("Старое".to_string(), 0)));
        assert!(report
            .migration
            .added_objects
            .contains(&"Новое".to_string()));
        assert!(db.catalogs.contains_key("Новое"));
        assert!(!db.catalogs.contains_key("Старое"));

        // Renaming an attribute of a kept object is a removal plus an addition.
        model
            .rename_attribute(&ObjectRef::catalog("Новое"), "КодТовара", "Артикул")
            .unwrap();
        let report = apply_to_db(&model, &mut db).unwrap();
        assert!(report
            .migration
            .removed_attributes
            .contains(&("Новое".to_string(), "КодТовара".to_string())));
        assert!(report
            .migration
            .added_attributes
            .contains(&("Новое".to_string(), "Артикул".to_string())));
    }

    #[test]
    fn removing_non_empty_object_is_refused_and_leaves_db_unchanged() {
        let mut model = model_with_catalog("Товары");
        let mut db = demo_db();
        apply_to_db(&model, &mut db).unwrap();
        db.create_catalog_item("Товары", "", "Первый").unwrap();
        let before = db.config.clone();

        model.remove_catalog("Товары").unwrap();
        let err = apply_to_db(&model, &mut db).unwrap_err();
        match err {
            ApplyError::Migration(MigrationError::DataWouldBeLost { objects, rows }) => {
                assert_eq!(objects, vec!["Товары".to_string()]);
                assert_eq!(rows, 1);
            }
            other => panic!("unexpected error: {:?}", other),
        }
        assert_eq!(db.config, before);
        assert_eq!(db.catalog_items("Товары").len(), 1);
        assert!(db.catalog_item("Товары", "000000001").is_some());
    }

    #[test]
    fn invalid_model_is_refused_and_leaves_db_unchanged() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Дубль", "Дубль").unwrap();
        // Same name in the document collection: valid for the editing API,
        // invalid as one configuration.
        model.add_document("Дубль", "Дубль").unwrap();

        let mut db = demo_db();
        let before = db.config.clone();
        let err = apply_to_db(&model, &mut db).unwrap_err();
        assert!(matches!(err, ApplyError::InvalidModel(_)));
        assert!(err.to_string().contains("duplicate object name"));
        assert_eq!(db.config, before);
    }

    #[test]
    fn enterprise_db_is_usable_by_a_session() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Номенклатура", "Номенклатура").unwrap();
        model.add_document("Заказы", "Заказы").unwrap();
        model
            .add_tabular_section(
                &ObjectRef::document("Заказы"),
                TabularDef::new("Товары", "Товары"),
            )
            .unwrap();

        let db = enterprise_db(&model).unwrap();
        assert!(db.config.object("Заказы").is_some());
        assert!(db.config.object("Номенклатура").is_some());

        let mut session = crate::api::Session::with_db(db);
        let (ok, detail) = session.apply_op("enterprise.openSection", "", "Заказы");
        assert!(ok, "{}", detail);
        let (ok, detail) = session.apply_op("enterprise.createDoc", "", "");
        assert!(ok, "{}", detail);
    }

    #[test]
    fn accounting_register_posting_rule_round_trip_and_posting() {
        use crate::designer::model::{AttrDef, PostingRuleDef, PreservedObject};

        let mut model = ConfigModel::new("Учёт", "Учёт");
        model.add_document("Поступление", "Поступление").unwrap();
        model.set_document_posting("Поступление", true).unwrap();
        model.set_document_number_auto("Поступление", true).unwrap();
        let document = ObjectRef::document("Поступление");
        model
            .add_tabular_section(&document, TabularDef::new("Строки", "Строки"))
            .unwrap();
        for (name, ty) in [
            ("Склад", TypeDef::String),
            (
                "Сумма",
                TypeDef::Number {
                    precision: 15,
                    scale: 2,
                },
            ),
            ("СчетДт", TypeDef::String),
            ("СчетКт", TypeDef::String),
            ("СубконтоДт", TypeDef::String),
            ("СубконтоКт", TypeDef::String),
            ("Период", TypeDef::String),
        ] {
            model
                .add_tabular_attribute(&document, "Строки", AttrDef::new(name, name, ty))
                .unwrap();
        }

        // Accounting registers are preserved metadata objects in the model.
        use crate::meta::{Attribute, AttributeRole, MetadataObject, ObjectKind};
        let register = MetadataObject {
            name: "БухУчет".into(),
            synonym: "Бухгалтерский учёт".into(),
            kind: ObjectKind::AccountingRegister,
            attributes: vec![
                Attribute {
                    name: "Организация".into(),
                    synonym: "Организация".into(),
                    ty: MetaType::String { length: 20 },
                    required: false,
                    role: AttributeRole::Dimension,
                },
                Attribute {
                    name: "Сумма".into(),
                    synonym: "Сумма".into(),
                    ty: MetaType::Number {
                        length: 15,
                        precision: 2,
                    },
                    required: false,
                    role: AttributeRole::Resource,
                },
            ],
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        model
            .preserved_objects
            .push(PreservedObject::from_metadata(&register).unwrap());

        model
            .add_posting_rule(
                PostingRuleDef::new("Поступление", "Строки", "БухУчет")
                    .with_dim("Организация", "Склад")
                    .with_resource("Сумма", "Сумма"),
            )
            .unwrap();
        let loaded = ConfigModel::load_from_str(&model.save_to_str()).unwrap();
        assert_eq!(loaded.posting_rules.len(), 1);

        let mut db = enterprise_db(&loaded).unwrap();
        assert!(db.config.object("БухУчет").is_some());
        let mut doc = db.new_document("Поступление").unwrap();
        doc.date = "15.12.2026 10:00:00".into();
        let mut row = TabularRow::new();
        row.insert("Склад".into(), Value::String("Основной".into()));
        row.insert("Сумма".into(), Value::Number(250.0));
        row.insert("СчетДт".into(), Value::String("41".into()));
        row.insert("СчетКт".into(), Value::String("60".into()));
        row.insert(
            "СубконтоДт".into(),
            Value::Array(vec![Value::String("Товар".into())]),
        );
        doc.tabular_rows_mut("Строки").push(row);
        let number = db.save_document("Поступление", doc).unwrap();
        db.post_document("Поступление", &number).unwrap();
        let entries = db.accounting_entries("БухУчет");
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].recorder,
            Some(crate::core::Ref::new("Поступление", &number))
        );
        assert_eq!(entries[0].line_no, 1);
        assert_eq!(entries[0].period.as_deref(), Some("15.12.2026 10:00:00"));
        assert_eq!(entries[0].debit_account, Value::String("41".into()));
        assert_eq!(entries[0].credit_account, Value::String("60".into()));
        assert_eq!(
            entries[0].dims.get("Организация"),
            Some(&Value::String("Основной".into()))
        );
        assert_eq!(
            entries[0].resources.get("Сумма"),
            Some(&Value::Number(250.0))
        );
        db.unpost_document("Поступление", &number).unwrap();
        assert!(db.accounting_entries("БухУчет").is_empty());
    }

    #[test]
    fn real_infobase_configuration_imports_and_applies() {
        let path = std::path::Path::new(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        if !path.exists() {
            return;
        }
        let file = crate::storage::Cd1File::open(path).unwrap();
        let config = crate::meta::loader::load_configuration(&file).unwrap();
        let model = ConfigModel::from_configuration(&config);

        let mut db = demo_db();
        apply_to_db(&model, &mut db).unwrap();
        assert_eq!(
            db.config.objects.len(),
            model.catalogs.len() + model.documents.len()
        );
        assert_eq!(db.catalogs.len(), model.catalogs.len());
        assert_eq!(db.documents.len(), model.documents.len());
    }

    // ---- end-to-end own configuration (W3) ---------------------------------

    #[test]
    fn own_configuration_roundtrip_apply_enterprise_snapshot_reload() {
        use crate::api::Session;
        use crate::core::{DbError, InformationRecord, Value};
        use crate::designer::model::{AccKind, PostingRuleDef, PreservedObject, RegisterRef};
        use crate::designer::Project;

        let mut model = ConfigModel::new("СкладскойУчёт", "Складской учёт");

        // Catalog with attributes, a tabular section, a form and an object module.
        model.add_catalog("Товары", "Товары").unwrap();
        let catalog = ObjectRef::catalog("Товары");
        model
            .add_attribute(
                &catalog,
                AttrDef::new("Наименование", "Наименование", TypeDef::String),
            )
            .unwrap();
        model
            .add_attribute(
                &catalog,
                AttrDef::new(
                    "Цена",
                    "Цена",
                    TypeDef::Number {
                        precision: 10,
                        scale: 2,
                    },
                ),
            )
            .unwrap();
        model
            .add_tabular_section(&catalog, TabularDef::new("Характеристики", "Характеристики"))
            .unwrap();
        model
            .add_tabular_attribute(
                &catalog,
                "Характеристики",
                AttrDef::new("Значение", "Значение", TypeDef::String),
            )
            .unwrap();
        let mut catalog_form = FormDef::new("ФормаЭлемента", "Элемент", FormKind::Item);
        catalog_form.module =
            "Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)\nКонецПроцедуры"
                .into();
        let mut catalog_element = FormElementDef::new("Наименование", "field");
        catalog_element.data_path = Some("Наименование".into());
        catalog_element.title = Some("Наименование".into());
        catalog_form.elements.push(catalog_element);
        model.add_form(&catalog, catalog_form).unwrap();
        model
            .set_module(&catalog, "Процедура ПередЗаписью(Отказ)\nКонецПроцедуры")
            .unwrap();

        // Posting document with attributes, a tabular section, a form and an object
        // module implementing all three handlers.
        model
            .add_document("Поступление", "Поступление товаров")
            .unwrap();
        let document = ObjectRef::document("Поступление");
        model.set_document_posting("Поступление", true).unwrap();
        model.set_document_number_length("Поступление", 6).unwrap();
        model.set_document_number_auto("Поступление", true).unwrap();
        model
            .add_attribute(
                &document,
                AttrDef::new("Комментарий", "Комментарий", TypeDef::String),
            )
            .unwrap();
        model
            .add_tabular_section(&document, TabularDef::new("Строки", "Строки"))
            .unwrap();
        model
            .add_tabular_attribute(
                &document,
                "Строки",
                AttrDef::new("Товар", "Товар", TypeDef::Ref { to: "Товары".into() }),
            )
            .unwrap();
        model
            .add_tabular_attribute(
                &document,
                "Строки",
                AttrDef::new(
                    "Количество",
                    "Количество",
                    TypeDef::Number {
                        precision: 15,
                        scale: 3,
                    },
                ),
            )
            .unwrap();
        let document_module = r#"Процедура ПередЗаписью(Отказ)
    Если ЭтотОбъект.Комментарий = "запрет" Тогда
        Отказ = Истина;
        Возврат;
    КонецЕсли;
    ЭтотОбъект.Комментарий = "Записан";
КонецПроцедуры

Процедура ПриЗаписи(Отказ)
    ЭтотОбъект.Комментарий = "ПослеЗаписи";
КонецПроцедуры

Процедура ОбработкаПроведения(Отказ)
    ЭтотОбъект.Комментарий = "Проведён";
    Для Каждого Строка Из ЭтотОбъект.Строки Цикл
        Строка.Количество = Строка.Количество * 2;
    КонецЦикла;
КонецПроцедуры"#;
        model.set_module(&document, document_module).unwrap();
        let mut document_form = FormDef::new("ФормаДокумента", "Документ", FormKind::Item);
        document_form.module = "Процедура ПриОткрытии(Отказ)\nКонецПроцедуры".into();
        model.add_form(&document, document_form).unwrap();

        // Accumulation and periodic information registers.
        model
            .add_accumulation_register("ОстаткиСклад", "Остатки склада", AccKind::Balances)
            .unwrap();
        let accumulation = RegisterRef::accumulation("ОстаткиСклад");
        model
            .add_register_dimension(
                &accumulation,
                AttrDef::new("Товар", "Товар", TypeDef::Ref { to: "Товары".into() }),
            )
            .unwrap();
        model
            .add_register_resource(
                &accumulation,
                AttrDef::new(
                    "Количество",
                    "Количество",
                    TypeDef::Number {
                        precision: 15,
                        scale: 3,
                    },
                ),
            )
            .unwrap();
        model
            .add_information_register("ЦеныНоменклатуры", "Цены номенклатуры", true)
            .unwrap();
        let information = RegisterRef::information("ЦеныНоменклатуры");
        model
            .add_register_dimension(
                &information,
                AttrDef::new("Товар", "Товар", TypeDef::Ref { to: "Товары".into() }),
            )
            .unwrap();
        model
            .add_register_resource(
                &information,
                AttrDef::new(
                    "Цена",
                    "Цена",
                    TypeDef::Number {
                        precision: 10,
                        scale: 2,
                    },
                ),
            )
            .unwrap();

        // Movement rule: document rows write the register.
        let rule = PostingRuleDef::new("Поступление", "Строки", "ОстаткиСклад")
            .with_dim("Товар", "Товар")
            .with_resource("Количество", "Количество");
        model.add_posting_rule(rule).unwrap();

        // Preserved constant and enumeration (not modeled natively yet).
        let simple = |kind: ObjectKind, name: &str, synonym: &str| crate::meta::MetadataObject {
            name: name.into(),
            synonym: synonym.into(),
            kind,
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            module: String::new(),
            posting: false,
            number_length: 0,
            number_auto: false,
            periodic: false,
        };
        model.preserved_objects.push(
            PreservedObject::from_metadata(&simple(ObjectKind::Constant, "СтавкаНДС", "Ставка НДС"))
                .unwrap(),
        );
        model.preserved_objects.push(
            PreservedObject::from_metadata(&simple(
                ObjectKind::Enumeration,
                "СтатусыЗаказа",
                "Статусы заказа",
            ))
            .unwrap(),
        );

        // Save to the project text and load back (file and in-memory parser).
        let dir = TempDir::new("w3-own-config");
        let project_path = dir.0.join("W3Проект.txt");
        let mut project = Project::new(model.clone());
        project.save_as(&project_path).unwrap();
        let loaded = Project::open(&project_path).unwrap().model;
        assert_eq!(loaded, model);
        let text = loaded.save_to_str();
        assert!(
            text.contains("posting_rule Поступление Строки ОстаткиСклад"),
            "{}",
            text
        );
        assert_eq!(ConfigModel::load_from_str(&text).unwrap(), loaded);

        // Apply to an enterprise database and check the applied metadata.
        let mut session = Session::with_db(enterprise_db(&loaded).unwrap());
        assert_eq!(session.db.config.name, "СкладскойУчёт");
        assert_eq!(session.db.config.synonym, "Складской учёт");
        assert_eq!(session.db.config.object("Товары").unwrap().tabular_sections.len(), 1);
        assert_eq!(session.db.config.object("ОстаткиСклад").unwrap().attributes.len(), 2);
        assert_eq!(session.db.config.object("ЦеныНоменклатуры").unwrap().periodic, true);
        let applied_doc = session.db.config.object("Поступление").unwrap();
        assert_eq!(applied_doc.module, document_module);
        let applied_form = applied_doc
            .forms
            .iter()
            .find(|form| form.name == "ФормаДокумента")
            .expect("document form survived apply");
        assert_eq!(
            applied_form.module,
            "Процедура ПриОткрытии(Отказ)\nКонецПроцедуры"
        );
        // The object module is attached to the runtime automatically, and only
        // the model's posting rule exists (no dangling demo rule).
        assert_eq!(
            session.db.document_module("Поступление"),
            Some(document_module)
        );
        assert_eq!(session.db.posting_rules.len(), 1, "{:?}", session.db.posting_rules);
        assert_eq!(session.db.posting_rules[0].register, "ОстаткиСклад");
        assert!(session.db.constants.contains_key("СтавкаНДС"));
        assert!(session.db.enumerations.contains_key("СтатусыЗаказа"));

        // Enterprise work: catalog item, information record, document write/posting.
        let item = session.db.create_catalog_item("Товары", "", "Молоток").unwrap();
        assert_eq!(item.key, "000000001");
        {
            let entry = session.db.catalog_item_mut("Товары", &item.key).unwrap();
            entry
                .attrs
                .insert("Наименование".into(), Value::String("Молоток".into()));
            entry.attrs.insert("Цена".into(), Value::Number(450.5));
            let mut characteristic = TabularRow::new();
            characteristic.insert("Значение".into(), Value::String("Сталь".into()));
            entry
                .tabular_rows_mut("Характеристики")
                .push(characteristic);
        }
        session
            .db
            .constants
            .insert("СтавкаНДС".into(), Value::Number(20.0));

        let mut dims = crate::core::RowMap::new();
        dims.insert("Товар".into(), Value::Ref(item.clone()));
        let mut resources = crate::core::RowMap::new();
        resources.insert("Цена".into(), Value::Number(450.5));
        session
            .db
            .write_information_record(
                "ЦеныНоменклатуры",
                InformationRecord {
                    recorder: None,
                    period: Some("20260101120000".into()),
                    dims,
                    resources,
                },
            )
            .unwrap();
        assert_eq!(session.db.information_records("ЦеныНоменклатуры").len(), 1);

        // ПередЗаписью can cancel the write.
        let mut blocked = session.db.new_document("Поступление").unwrap();
        blocked
            .attrs
            .insert("Комментарий".into(), Value::String("запрет".into()));
        let mut blocked_row = TabularRow::new();
        blocked_row.insert("Товар".into(), Value::Ref(item.clone()));
        blocked_row.insert("Количество".into(), Value::Number(1.0));
        blocked.tabular_rows_mut("Строки").push(blocked_row);
        let err = session.db.save_document("Поступление", blocked).unwrap_err();
        assert!(matches!(err, DbError::WriteCancelled(_)), "{:?}", err);
        assert!(session.db.documents("Поступление").is_empty());

        // Normal write: ПередЗаписью changes are stored, ПриЗаписи changes are not.
        let mut doc = session.db.new_document("Поступление").unwrap();
        doc.date = "15.12.2026 10:00:00".into();
        doc.attrs
            .insert("Комментарий".into(), Value::String("исходный".into()));
        let mut row = TabularRow::new();
        row.insert("Товар".into(), Value::Ref(item.clone()));
        row.insert("Количество".into(), Value::Number(3.0));
        doc.tabular_rows_mut("Строки").push(row);
        let number = session.db.save_document("Поступление", doc).unwrap();
        assert_eq!(number, "000001");
        {
            let stored = session.db.document("Поступление", &number).unwrap();
            assert_eq!(
                stored.attrs.get("Комментарий"),
                Some(&Value::String("Записан".into()))
            );
            assert!(!stored.posted);
        }

        // Posting: ОбработкаПроведения doubles the row quantity, then the rule
        // writes one movement and the balance reflects it.
        session.db.post_document("Поступление", &number).unwrap();
        {
            let stored = session.db.document("Поступление", &number).unwrap();
            assert!(stored.posted);
            assert_eq!(
                stored.attrs.get("Комментарий"),
                Some(&Value::String("Проведён".into()))
            );
            assert_eq!(
                stored.tabular_rows("Строки")[0].get("Количество"),
                Some(&Value::Number(6.0))
            );
        }
        assert_eq!(session.db.register_movements("ОстаткиСклад").len(), 1);
        let balance = session.db.register_balance("ОстаткиСклад").unwrap();
        assert_eq!(balance.len(), 1);
        assert_eq!(balance[0].1, 6.0);
        assert_eq!(balance[0].0[0], Value::Ref(item.clone()));

        // Snapshot to a file, build a fresh session from the same model, load it.
        let snapshot_path = dir.0.join("data.snapshot");
        session.save_data_snapshot(&snapshot_path).unwrap();
        let mut restored = Session::from_model(&loaded).unwrap();
        assert!(restored.db.catalog_items("Товары").is_empty());
        assert!(restored.db.documents("Поступление").is_empty());
        assert!(restored.load_data_snapshot_file(&snapshot_path).unwrap());

        let restored_item = restored
            .db
            .catalog_item("Товары", "000000001")
            .expect("catalog item restored");
        assert_eq!(restored_item.description, "Молоток");
        assert_eq!(
            restored_item.attrs.get("Цена"),
            Some(&Value::Number(450.5))
        );
        assert_eq!(restored_item.tabular_rows("Характеристики").len(), 1);
        let restored_doc = restored
            .db
            .document("Поступление", "000001")
            .expect("document restored");
        assert!(restored_doc.posted);
        assert_eq!(
            restored_doc.attrs.get("Комментарий"),
            Some(&Value::String("Проведён".into()))
        );
        assert_eq!(
            restored_doc.tabular_rows("Строки")[0].get("Количество"),
            Some(&Value::Number(6.0))
        );
        assert_eq!(restored.db.register_movements("ОстаткиСклад").len(), 1);
        assert_eq!(restored.db.register_balance("ОстаткиСклад").unwrap()[0].1, 6.0);
        assert_eq!(restored.db.information_records("ЦеныНоменклатуры").len(), 1);
        assert_eq!(
            restored.db.constants.get("СтавкаНДС"),
            Some(&Value::Number(20.0))
        );
        assert_eq!(
            restored.db.document_module("Поступление"),
            Some(document_module)
        );
        assert_eq!(restored.db.posting_rules.len(), 1);

        // Handlers and rules still work in the restored session.
        let mut next_doc = restored.db.new_document("Поступление").unwrap();
        next_doc
            .attrs
            .insert("Комментарий".into(), Value::String("второй".into()));
        let mut next_row = TabularRow::new();
        next_row.insert("Товар".into(), Value::Ref(item.clone()));
        next_row.insert("Количество".into(), Value::Number(1.0));
        next_doc.tabular_rows_mut("Строки").push(next_row);
        let next_number = restored.db.save_document("Поступление", next_doc).unwrap();
        assert_eq!(next_number, "000002");
        restored
            .db
            .post_document("Поступление", &next_number)
            .unwrap();
        assert_eq!(restored.db.register_balance("ОстаткиСклад").unwrap()[0].1, 8.0);

        // Re-applying the loaded model is idempotent and keeps data, rules and modules.
        let report = restored.apply_configuration(&loaded).unwrap();
        assert!(report.migration.is_empty(), "{:?}", report);
        assert!(report.is_empty(), "{:?}", report);
        assert_eq!(restored.db.posting_rules.len(), 1);
        assert_eq!(
            restored.db.document_module("Поступление"),
            Some(document_module)
        );
        assert_eq!(restored.db.catalog_items("Товары").len(), 1);
        assert_eq!(restored.db.documents("Поступление").len(), 2);

        // Reloading the project text and building a fresh enterprise db again
        // yields the same modules and posting rule.
        let reloaded = ConfigModel::load_from_str(&text).unwrap();
        let fresh = enterprise_db(&reloaded).unwrap();
        assert!(fresh.catalog_items("Товары").is_empty());
        assert_eq!(fresh.posting_rules.len(), 1);
        assert_eq!(fresh.document_module("Поступление"), Some(document_module));
    }

    // ---- modules and forms ------------------------------------------------

    fn module_and_form_model() -> ConfigModel {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Товары", "Товары").unwrap();
        let object = ObjectRef::catalog("Товары");
        model
            .set_module(&object, "Процедура Тест()\nКонецПроцедуры")
            .unwrap();
        let mut form = FormDef::new("ФормаСписка", "Форма списка", FormKind::List);
        form.module = "Процедура ПриОткрытии()\nКонецПроцедуры".into();
        form.elements.push(FormElementDef::new("Список", "table"));
        model.add_form(&object, form).unwrap();
        model
    }

    #[test]
    fn module_and_forms_are_written_to_config_metadata() {
        let model = module_and_form_model();
        let mut db = demo_db();
        let report = apply_to_db(&model, &mut db).unwrap();

        let object = db.config.object("Товары").unwrap();
        assert_eq!(object.module, "Процедура Тест()\nКонецПроцедуры");
        assert_eq!(object.forms.len(), 1);
        assert_eq!(object.forms[0].name, "ФормаСписка");
        assert_eq!(object.forms[0].kind, MetaFormKind::List);
        assert_eq!(report.applied_modules, 1);
        assert_eq!(report.applied_forms, 1);

        // The persisted form metadata has no room for the form module or its
        // elements; only name and kind survive (documented limitation).
        assert_eq!(object.forms[0].name, "ФормаСписка");
        assert_eq!(object.forms[0].kind, MetaFormKind::List);
    }

    #[test]
    fn unknown_form_kinds_are_mapped_by_name() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Товары", "Товары").unwrap();
        let object = ObjectRef::catalog("Товары");
        for (name, kind) in [
            ("Список", FormKind::Other("Форма списка".into())),
            ("Выбор", FormKind::Other("Форма выбора".into())),
            ("Произвольная", FormKind::Other("Произвольная".into())),
        ] {
            model
                .add_form(&object, FormDef::new(name, name, kind))
                .unwrap();
        }
        let mut db = demo_db();
        apply_to_db(&model, &mut db).unwrap();

        let forms = &db.config.object("Товары").unwrap().forms;
        assert_eq!(forms[0].kind, MetaFormKind::List);
        assert_eq!(forms[1].kind, MetaFormKind::Choice);
        assert_eq!(forms[2].kind, MetaFormKind::Item);
    }

    #[test]
    fn module_and_form_counts_are_zero_when_nothing_changed() {
        let model = module_and_form_model();
        let mut db = demo_db();
        let first = apply_to_db(&model, &mut db).unwrap();
        assert_eq!((first.applied_modules, first.applied_forms), (1, 1));

        let second = apply_to_db(&model, &mut db).unwrap();
        assert_eq!((second.applied_modules, second.applied_forms), (0, 0));
        assert!(second.is_empty(), "{:?}", second);

        // Removing the module and the form is a change too.
        let mut shrunk = model.clone();
        shrunk
            .set_module(&ObjectRef::catalog("Товары"), "")
            .unwrap();
        shrunk
            .remove_form(&ObjectRef::catalog("Товары"), "ФормаСписка")
            .unwrap();
        let third = apply_to_db(&shrunk, &mut db).unwrap();
        assert_eq!((third.applied_modules, third.applied_forms), (1, 1));
        assert!(db.config.object("Товары").unwrap().module.is_empty());
        assert!(db.config.object("Товары").unwrap().forms.is_empty());
    }

    #[test]
    fn invalid_model_built_directly_leaves_db_unchanged() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Хороший", "Хороший").unwrap();
        // Bypass the editing API to build a model the configuration rejects.
        model.catalogs[0].name = "  ".into();

        let mut db = demo_db();
        let before = db.config.clone();
        let items_before = db.catalog_items("Номенклатура").len();
        let err = apply_to_db(&model, &mut db).unwrap_err();
        assert!(matches!(err, ApplyError::InvalidModel(_)), "{:?}", err);
        assert!(err.to_string().contains("must not be empty"));
        assert_eq!(db.config, before);
        assert_eq!(db.catalog_items("Номенклатура").len(), items_before);
    }

    // ---- applying to a real infobase copy ----------------------------------

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "remove1c-apply-{}-{}-{}",
                tag,
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        fn entries(&self) -> Vec<String> {
            std::fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn real_base() -> Option<std::path::PathBuf> {
        let path =
            std::path::PathBuf::from(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        path.exists().then_some(path)
    }

    fn temp_source(dir: &TempDir) -> std::path::PathBuf {
        let real = real_base().expect("caller checked the real base");
        let source = dir.0.join("source.1CD");
        std::fs::copy(real, &source).unwrap();
        source
    }

    fn fnv1a(bytes: &[u8]) -> u64 {
        let mut hash = 0xcbf29ce484222325u64;
        for &byte in bytes {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash
    }

    fn file_hash(path: &Path) -> u64 {
        fnv1a(&std::fs::read(path).unwrap())
    }

    #[test]
    fn base_copy_keeps_the_source_and_writes_the_applied_data() {
        let Some(_real) = real_base() else {
            return;
        };
        let dir = TempDir::new("base-copy");
        let source = temp_source(&dir);
        let source_hash = file_hash(&source);

        let file = Cd1File::open(&source).unwrap();
        let (config, loaded) = persist::load_from_cd1(&file).unwrap();
        let mut model = ConfigModel::from_configuration(&config);
        let catalog = model.catalogs.first().cloned().unwrap();
        let object = ObjectRef::catalog(&catalog.name);
        model
            .set_module(&object, "Процедура Тест()\nКонецПроцедуры")
            .unwrap();
        let form_name = format!("ФормаТест{}", catalog.forms.len());
        model
            .add_form(&object, FormDef::new(&form_name, &form_name, FormKind::Item))
            .unwrap();

        let target = dir.0.join("nested").join("target.1CD");
        let report = apply_model_to_base_copy(&model, &source, &target).unwrap();

        assert!(target.exists());
        assert_eq!(file_hash(&source), source_hash, "source must not change");
        assert!(report.applied_modules >= 1, "{:?}", report);
        assert!(report.applied_forms >= 1, "{:?}", report);

        // The target reloads with the source data intact.
        let target_file = Cd1File::open(&target).unwrap();
        let (_target_config, target_db) = persist::load_from_cd1(&target_file).unwrap();
        assert_eq!(
            target_db.catalog_items(&catalog.name).len(),
            loaded.catalog_items(&catalog.name).len()
        );
        assert_eq!(
            target_db.documents("Заказы").len(),
            loaded.documents("Заказы").len()
        );

        // The target's CONFIG is rewritten with the model; reloading its data
        // with the applied configuration shows the same model changes.
        let applied = model.to_configuration();
        let applied_db = persist::load_demo(&target_file, &applied).unwrap();
        assert_eq!(
            applied_db.catalog_items(&catalog.name).len(),
            loaded.catalog_items(&catalog.name).len()
        );
        let applied_catalog = applied.object(&catalog.name).unwrap();
        assert!(applied_catalog.module.contains("Процедура Тест"));
        assert!(
            applied_catalog.forms.iter().any(|f| f.name == form_name),
            "added form is missing: {:?}",
            applied_catalog.forms
        );
    }

    #[test]
    fn base_copy_refuses_a_target_that_is_the_source() {
        let Some(_real) = real_base() else {
            return;
        };
        let dir = TempDir::new("same-path");
        let source = temp_source(&dir);
        let before = std::fs::read(&source).unwrap();

        let err =
            apply_model_to_base_copy(&ConfigModel::default(), &source, &source).unwrap_err();
        assert!(matches!(err, ApplyError::TargetIsSource(_)), "{:?}", err);
        assert!(err.to_string().contains("refusing"));
        assert_eq!(std::fs::read(&source).unwrap(), before);

        // A different spelling of the same existing file is refused too.
        let alias = source.parent().unwrap().join(".").join("source.1CD");
        let err =
            apply_model_to_base_copy(&ConfigModel::default(), &source, &alias).unwrap_err();
        assert!(matches!(err, ApplyError::TargetIsSource(_)), "{:?}", err);
        assert_eq!(std::fs::read(&source).unwrap(), before);
    }

    #[test]
    fn failed_apply_leaves_no_partial_target() {
        let Some(_real) = real_base() else {
            return;
        };
        let dir = TempDir::new("no-partial");
        let source = temp_source(&dir);
        let target = dir.0.join("target.1CD");

        // Invalid model: two objects with the same name.
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Дубль", "Дубль").unwrap();
        model.add_document("Дубль", "Дубль").unwrap();
        let err = apply_model_to_base_copy(&model, &source, &target).unwrap_err();
        assert!(matches!(err, ApplyError::InvalidModel(_)), "{:?}", err);
        assert!(!target.exists());
        assert!(
            dir.entries().iter().all(|e| !e.contains(".tmp-")),
            "temporary file left behind: {:?}",
            dir.entries()
        );

        // A pre-existing target keeps its content on failure.
        std::fs::write(&target, b"keep me").unwrap();
        let err = apply_model_to_base_copy(&model, &source, &target).unwrap_err();
        assert!(matches!(err, ApplyError::InvalidModel(_)), "{:?}", err);
        assert_eq!(std::fs::read(&target).unwrap(), b"keep me");
        assert!(dir.entries().iter().all(|e| !e.contains(".tmp-")));
    }

    #[test]
    fn data_loss_is_refused_and_leaves_no_target() {
        let Some(_real) = real_base() else {
            return;
        };
        let dir = TempDir::new("data-loss");
        let source = temp_source(&dir);

        let file = Cd1File::open(&source).unwrap();
        let (config, db) = persist::load_from_cd1(&file).unwrap();
        let mut model = ConfigModel::from_configuration(&config);
        let Some(catalog) = model.catalogs.first().cloned() else {
            return;
        };
        if db.catalog_items(&catalog.name).is_empty() {
            return;
        }
        model.remove_catalog(&catalog.name).unwrap();

        let target = dir.0.join("target.1CD");
        let err = apply_model_to_base_copy(&model, &source, &target).unwrap_err();
        assert!(matches!(err, ApplyError::Migration(_)), "{:?}", err);
        assert!(!target.exists());
        assert!(dir.entries().iter().all(|e| !e.contains(".tmp-")));
    }

    #[test]
    fn base_copy_with_an_unchanged_model_writes_the_target_with_no_module_changes() {
        let Some(_real) = real_base() else {
            return;
        };
        let dir = TempDir::new("unchanged");
        let source = temp_source(&dir);
        let source_hash = file_hash(&source);
        let file = Cd1File::open(&source).unwrap();
        let (config, _db) = persist::load_from_cd1(&file).unwrap();
        let model = ConfigModel::from_configuration(&config);

        let target = dir.0.join("target.1CD");
        let report = apply_model_to_base_copy(&model, &source, &target).unwrap();
        assert!(target.exists());
        // Unchanged model round-trips forms/layouts/modules without recreating
        // any of the base's linked forms.
        assert_eq!(report.applied_modules, 0);
        assert_eq!(report.applied_forms, 0, "{:?}", report);
        assert_eq!(file_hash(&source), source_hash);
        // The target's CONFIG is now rewritten with the same model and reloads
        // as an equivalent configuration.
        let target_config =
            crate::meta::loader::load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        let source_config =
            crate::meta::loader::load_configuration(&Cd1File::open(&source).unwrap()).unwrap();
        assert_eq!(target_config.objects.len(), source_config.objects.len());
        for object in &source_config.objects {
            let reloaded = target_config.object(&object.name).expect("object kept");
            assert_eq!(reloaded.forms, object.forms, "forms of {}", object.name);
            assert_eq!(reloaded.attributes, object.attributes);
            assert_eq!(reloaded.tabular_sections, object.tabular_sections);
            assert_eq!(reloaded.module, object.module);
        }
    }

    // ---- merge-style apply ------------------------------------------------

    #[test]
    fn base_copy_form_layout_edits_reload_from_config() {
        use crate::designer::model::{FormAttrDef, FormCommandDef, FormElementDef};
        let Some(_real) = real_base() else {
            return;
        };
        let dir = TempDir::new("form-layout");
        let source = temp_source(&dir);
        let source_hash = file_hash(&source);
        let file = Cd1File::open(&source).unwrap();
        let (config, _db) = persist::load_from_cd1(&file).unwrap();
        let mut model = ConfigModel::from_configuration(&config);

        let mut picked: Option<(ObjectRef, String, String, String, usize, usize)> = None;
        for catalog in &model.catalogs {
            if let Some(form) = catalog
                .forms
                .iter()
                .find(|form| !form.attributes.is_empty() && !form.elements.is_empty())
            {
                let attribute = form.attributes[0].name.clone();
                let field = form
                    .elements
                    .iter()
                    .find(|element| element.kind == "field")
                    .map(|element| element.name.clone())
                    .or_else(|| form.elements.first().map(|element| element.name.clone()))
                    .unwrap();
                picked = Some((
                    ObjectRef::catalog(&catalog.name),
                    form.name.clone(),
                    attribute,
                    field,
                    form.attributes.len(),
                    form.elements.len(),
                ));
                break;
            }
        }
        if picked.is_none() {
            for document in &model.documents {
                if let Some(form) = document
                    .forms
                    .iter()
                    .find(|form| !form.attributes.is_empty() && !form.elements.is_empty())
                {
                    let attribute = form.attributes[0].name.clone();
                    let field = form
                        .elements
                        .iter()
                        .find(|element| element.kind == "field")
                        .map(|element| element.name.clone())
                        .or_else(|| form.elements.first().map(|element| element.name.clone()))
                        .unwrap();
                    picked = Some((
                        ObjectRef::document(&document.name),
                        form.name.clone(),
                        attribute,
                        field,
                        form.attributes.len(),
                        form.elements.len(),
                    ));
                    break;
                }
            }
        }
        let Some((
            object,
            form_name,
            original_attribute,
            original_element,
            original_attributes,
            original_elements,
        )) = picked
        else {
            // The cloned base has no layout-bearing form: nothing to check here.
            return;
        };

        // Edit an existing attribute and element of the real layout in place.
        model
            .set_form_attribute_title(
                &object,
                &form_name,
                &original_attribute,
                "Изменённый реквизит",
            )
            .unwrap();
        model
            .set_form_element_title(
                &object,
                &form_name,
                &original_element,
                Some("Изменённый элемент".into()),
            )
            .unwrap();
        model
            .set_form_element_data_path(
                &object,
                &form_name,
                &original_element,
                Some("РеквизитФормыТест".into()),
            )
            .unwrap();

        model
            .add_form_attribute(
                &object,
                &form_name,
                FormAttrDef {
                    name: "РеквизитФормыТест".into(),
                    title: "Реквизит формы (тест)".into(),
                    ty_hint: Some("Строка".into()),
                    main: false,
                },
            )
            .unwrap();
        model
            .add_form_command(
                &object,
                &form_name,
                FormCommandDef {
                    name: "КомандаФормыТест".into(),
                    title: "Команда формы (тест)".into(),
                    action: Some("ОбработчикКомандыТест".into()),
                },
            )
            .unwrap();
        model
            .add_form_element(
                &object,
                &form_name,
                FormElementDef {
                    name: "ПолеФормыТест".into(),
                    kind: "field".into(),
                    data_path: Some("РеквизитФормыТест".into()),
                    title: Some("Поле формы (тест)".into()),
                },
            )
            .unwrap();

        let target = dir.0.join("target.1CD");
        let report = apply_model_to_base_copy(&model, &source, &target).unwrap();
        assert_eq!(file_hash(&source), source_hash, "source must not change");
        assert!(report.applied_forms >= 1, "{:?}", report);

        let target_config =
            crate::meta::loader::load_configuration(&Cd1File::open(&target).unwrap()).unwrap();
        let reloaded = ConfigModel::from_configuration(&target_config);
        let object_name = match &object {
            ObjectRef::Catalog(name) | ObjectRef::Document(name) => name.clone(),
        };
        let reloaded_object = match &object {
            ObjectRef::Catalog(_) => reloaded.catalog(&object_name).map(|c| &c.forms),
            ObjectRef::Document(_) => reloaded.document(&object_name).map(|d| &d.forms),
        }
        .expect("object present after reload");
        let form = reloaded_object
            .iter()
            .find(|form| form.name.eq_ignore_ascii_case(&form_name))
            .expect("form present after reload");
        assert_eq!(form.attributes.len(), original_attributes + 1);
        let attribute = form
            .attributes
            .iter()
            .find(|attribute| attribute.name == "РеквизитФормыТест")
            .expect("added form attribute visible after reload");
        assert_eq!(attribute.title, "Реквизит формы (тест)");
        assert_eq!(attribute.ty_hint.as_deref(), Some("Строка"));
        assert!(!attribute.main);
        let edited_attribute = form
            .attributes
            .iter()
            .find(|attribute| attribute.name == original_attribute)
            .expect("existing attribute kept after reload");
        assert_eq!(edited_attribute.title, "Изменённый реквизит");
        let edited_element = form
            .elements
            .iter()
            .find(|element| element.name == original_element)
            .expect("existing element kept after reload");
        assert_eq!(edited_element.title.as_deref(), Some("Изменённый элемент"));
        assert_eq!(
            edited_element.data_path.as_deref(),
            Some("РеквизитФормыТест")
        );
        let command = form
            .commands
            .iter()
            .find(|command| command.name == "КомандаФормыТест")
            .expect("added form command visible after reload");
        assert_eq!(command.title, "Команда формы (тест)");
        assert_eq!(command.action.as_deref(), Some("ОбработчикКомандыТест"));
        assert_eq!(form.elements.len(), original_elements + 1);
        let element = form
            .elements
            .iter()
            .find(|element| element.name == "ПолеФормыТест")
            .expect("added form element visible after reload");
        assert_eq!(element.kind, "field");
        assert_eq!(element.title.as_deref(), Some("Поле формы (тест)"));
        assert_eq!(element.data_path.as_deref(), Some("РеквизитФормыТест"));
    }

    fn project_with_catalog(name: &str) -> ConfigModel {
        let mut model = ConfigModel::new("Проект", "Проект");
        model.add_catalog(name, name).unwrap();
        model
    }

    #[test]
    fn merged_apply_keeps_base_objects_the_project_does_not_mention() {
        let mut db = demo_db();
        let model = project_with_catalog("Валюты");
        let report = apply_model_merged(&model, &mut db).unwrap();

        assert!(db.catalogs.contains_key("Валюты"));
        assert!(db.config.object("Номенклатура").is_some());
        assert!(db.config.object("Заказы").is_some());
        assert!(db.config.object("ОстаткиТоваров").is_some());
        assert!(db.config.object("РасчетСтоимостиЗаказа").is_some());
        assert!(report.migration.removed_objects.is_empty());
        assert_eq!(report.migration.added_objects, vec!["Валюты".to_string()]);
        // The demo catalog, document, register and report have no counterpart
        // in the project and are kept unchanged.
        assert_eq!(report.kept_objects, 4);
    }

    #[test]
    fn merged_apply_updates_a_modeled_attribute() {
        let mut db = demo_db();
        let mut model = project_with_catalog("Номенклатура");
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new(
                    "Цена",
                    "Цена",
                    TypeDef::Number {
                        precision: 12,
                        scale: 3,
                    },
                ),
            )
            .unwrap();
        let report = apply_model_merged(&model, &mut db).unwrap();

        let object = db.config.object("Номенклатура").unwrap();
        assert_eq!(
            object.attribute("Цена").unwrap().ty,
            MetaType::Number {
                length: 12,
                precision: 3,
            }
        );
        assert!(report.changed_objects.contains(&"Номенклатура".to_string()));
        assert!(report
            .changed_attributes
            .contains(&("Номенклатура".to_string(), "Цена".to_string())));
    }

    #[test]
    fn merged_apply_keeps_a_base_only_attribute() {
        let mut db = demo_db();
        // The project catalog declares only one attribute; the base has two.
        let mut model = project_with_catalog("Номенклатура");
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Артикул", "Артикул", TypeDef::String),
            )
            .unwrap();
        apply_model_merged(&model, &mut db).unwrap();

        let object = db.config.object("Номенклатура").unwrap();
        assert!(object.attribute("Наименование").is_some());
        assert!(object.attribute("Цена").is_some());
        assert!(object.attribute("Артикул").is_some());
    }

    #[test]
    fn merged_apply_adds_a_tabular_attribute_and_keeps_base_columns() {
        let mut db = demo_db();
        let mut model = ConfigModel::new("Проект", "Проект");
        model.add_document("Заказы", "Заказы").unwrap();
        let document = ObjectRef::document("Заказы");
        model
            .add_tabular_section(&document, TabularDef::new("Товары", "Товары"))
            .unwrap();
        model
            .add_tabular_attribute(
                &document,
                "Товары",
                AttrDef::new("Артикул", "Артикул", TypeDef::String),
            )
            .unwrap();
        let report = apply_model_merged(&model, &mut db).unwrap();

        let section = db
            .config
            .object("Заказы")
            .unwrap()
            .tabular_section("Товары")
            .unwrap();
        assert!(section.attribute("Артикул").is_some());
        for column in ["Номенклатура", "Цена", "Количество", "Скидка", "Сумма"] {
            assert!(section.attribute(column).is_some(), "{} lost", column);
        }
        assert!(report
            .migration
            .added_attributes
            .contains(&("Заказы".to_string(), "Товары.Артикул".to_string())));
    }

    #[test]
    fn merged_apply_keeps_stored_rows_and_posting_rules() {
        let mut db = demo_db();
        db.create_catalog_item("Номенклатура", "", "Товар").unwrap();
        let mut doc = db.new_document("Заказы").unwrap();
        let mut row = TabularRow::new();
        row.insert("Количество".into(), Value::Number(2.0));
        doc.tabular_rows_mut("Товары").push(row);
        let number = db.save_document("Заказы", doc).unwrap();
        db.add_posting_rule(crate::core::PostingRule {
            document: "Заказы".into(),
            tabular_section: "Товары".into(),
            register: "ОстаткиТоваров".into(),
            dim_map: vec![("Номенклатура".into(), "Номенклатура".into())],
            resource_map: vec![("Количество".into(), "Количество".into())],
        });

        let mut model = project_with_catalog("Номенклатура");
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Артикул", "Артикул", TypeDef::String),
            )
            .unwrap();
        apply_model_merged(&model, &mut db).unwrap();

        assert_eq!(db.catalog_items("Номенклатура").len(), 1);
        let document = db.document("Заказы", &number).unwrap();
        assert_eq!(document.tabular_rows("Товары").len(), 1);
        assert_eq!(
            document.tabular_rows("Товары")[0].get("Количество"),
            Some(&Value::Number(2.0))
        );
        assert_eq!(db.posting_rules.len(), 1);
    }

    #[test]
    fn merged_apply_is_idempotent() {
        let mut db = demo_db();
        let mut model = project_with_catalog("Номенклатура");
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Артикул", "Артикул", TypeDef::String),
            )
            .unwrap();
        let first = apply_model_merged(&model, &mut db).unwrap();
        assert_eq!(
            first.migration.added_attributes,
            vec![("Номенклатура".to_string(), "Артикул".to_string())]
        );
        let config = db.config.clone();

        let second = apply_model_merged(&model, &mut db).unwrap();
        assert!(second.is_empty(), "{:?}", second);
        assert_eq!(second.kept_objects, first.kept_objects);
        assert_eq!(db.config, config);
    }

    #[test]
    fn merged_apply_with_an_invalid_model_leaves_db_unchanged() {
        let mut db = demo_db();
        let before = db.config.clone();
        let items = db.catalog_items("Номенклатура").len();

        let mut model = ConfigModel::new("Проект", "Проект");
        model.add_catalog("Дубль", "Дубль").unwrap();
        model.add_document("Дубль", "Дубль").unwrap();
        let err = apply_model_merged(&model, &mut db).unwrap_err();
        assert!(matches!(err, ApplyError::InvalidModel(_)), "{:?}", err);
        assert_eq!(db.config, before);
        assert_eq!(db.catalog_items("Номенклатура").len(), items);
    }

    #[test]
    fn merged_apply_keeps_base_registers() {
        let mut db = demo_db();
        let before = db
            .config
            .object("ОстаткиТоваров")
            .cloned()
            .expect("demo register");
        let model = project_with_catalog("Валюты");
        apply_model_merged(&model, &mut db).unwrap();

        assert!(db.registers.contains_key("ОстаткиТоваров"));
        assert_eq!(db.config.object("ОстаткиТоваров"), Some(&before));
    }

    // ---- applying the schema to a physical base copy -----------------------

    fn table_names(file: &Cd1File) -> Vec<String> {
        file.tables.iter().map(|t| t.name.clone()).collect()
    }

    /// Table created by an apply for a modeled object: not part of the source.
    fn new_table<'a>(source: &Cd1File, saved: &'a Cd1File, prefix: &str) -> &'a Cd1Table {
        let existing: Vec<&str> = source
            .tables
            .iter()
            .map(|t| t.name.as_str())
            .collect();
        saved
            .tables
            .iter()
            .find(|t| t.name.starts_with(prefix) && !existing.contains(&t.name.as_str()))
            .unwrap_or_else(|| panic!("no new {} table in {:?}", prefix, table_names(saved)))
    }

    #[test]
    fn schema_apply_creates_a_table_for_a_new_catalog() {
        let Some(_real) = real_base() else {
            return;
        };
        let dir = TempDir::new("schema-new-catalog");
        let source = temp_source(&dir);
        let file = Cd1File::open(&source).unwrap();
        let (config, _db) = persist::load_from_cd1(&file).unwrap();

        let mut model = ConfigModel::from_configuration(&config);
        model.add_catalog("Валюты", "Валюты").unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Валюты"),
                AttrDef::new(
                    "Курс",
                    "Курс",
                    TypeDef::Number {
                        precision: 10,
                        scale: 2,
                    },
                ),
            )
            .unwrap();

        let target = dir.0.join("target.1CD");
        let report = apply_model_to_base_schema(&model, &source, &target).unwrap();
        assert!(report
            .migration
            .added_objects
            .contains(&"Валюты".to_string()));

        let saved = Cd1File::open(&target).unwrap();
        let table = new_table(&file, &saved, "_Reference");
        for column in ["_IDRREF", "_MARKED", "_CODE", "_DESCRIPTION", "_FLD1"] {
            assert!(table.field(column).is_some(), "missing column {}", column);
        }
    }

    #[test]
    fn schema_apply_adds_a_column_for_a_new_attribute() {
        let Some(_real) = real_base() else {
            return;
        };
        let dir = TempDir::new("schema-new-attribute");
        let source = temp_source(&dir);
        let file = Cd1File::open(&source).unwrap();
        let (config, _db) = persist::load_from_cd1(&file).unwrap();
        let catalog = config
            .objects
            .iter()
            .find(|o| o.kind == ObjectKind::Catalog)
            .unwrap()
            .name
            .clone();

        let mut model = ConfigModel::from_configuration(&config);
        model
            .add_attribute(
                &ObjectRef::catalog(&catalog),
                AttrDef::new("Артикул", "Артикул", TypeDef::String),
            )
            .unwrap();

        let target = dir.0.join("target.1CD");
        apply_model_to_base_schema(&model, &source, &target).unwrap();

        let saved = Cd1File::open(&target).unwrap();
        let source_table = file.table("_Reference53").unwrap();
        let saved_table = saved.table("_Reference53").unwrap();
        assert_eq!(saved_table.fields.len(), source_table.fields.len() + 1);
        let added: Vec<&str> = saved_table
            .fields
            .iter()
            .filter(|f| source_table.field(&f.name).is_none())
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(added.len(), 1, "exactly one column: {:?}", added);
        assert!(added[0].starts_with("_FLD"));
    }

    #[test]
    fn schema_apply_keeps_existing_data() {
        let Some(_real) = real_base() else {
            return;
        };
        let dir = TempDir::new("schema-data");
        let source = temp_source(&dir);
        let file = Cd1File::open(&source).unwrap();
        let (config, loaded) = persist::load_from_cd1(&file).unwrap();
        let catalog = config
            .objects
            .iter()
            .find(|o| o.kind == ObjectKind::Catalog)
            .unwrap()
            .name
            .clone();

        let mut model = ConfigModel::from_configuration(&config);
        model
            .add_attribute(
                &ObjectRef::catalog(&catalog),
                AttrDef::new("Артикул", "Артикул", TypeDef::String),
            )
            .unwrap();
        let target = dir.0.join("target.1CD");
        apply_model_to_base_schema(&model, &source, &target).unwrap();

        let saved = Cd1File::open(&target).unwrap();
        let reloaded = persist::load_demo(&saved, &config).unwrap();
        assert_eq!(
            reloaded.catalog_items(&catalog).len(),
            loaded.catalog_items(&catalog).len()
        );
        for (a, b) in reloaded
            .catalog_items(&catalog)
            .iter()
            .zip(loaded.catalog_items(&catalog))
        {
            assert_eq!(a.code, b.code);
            assert_eq!(a.description, b.description);
        }
        assert_eq!(reloaded.documents("Заказы").len(), loaded.documents("Заказы").len());
        for (a, b) in reloaded
            .documents("Заказы")
            .iter()
            .zip(loaded.documents("Заказы"))
        {
            assert_eq!(a.number, b.number);
            assert_eq!(a.date, b.date);
            assert_eq!(a.tabular_rows("Товары").len(), b.tabular_rows("Товары").len());
        }
    }

    #[test]
    fn schema_apply_is_idempotent() {
        let Some(_real) = real_base() else {
            return;
        };
        let dir = TempDir::new("schema-idempotent");
        let source = temp_source(&dir);
        let file = Cd1File::open(&source).unwrap();
        let (config, _db) = persist::load_from_cd1(&file).unwrap();
        let mut model = ConfigModel::from_configuration(&config);
        model.add_catalog("Валюты", "Валюты").unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Валюты"),
                AttrDef::new("Курс", "Курс", TypeDef::String),
            )
            .unwrap();

        let first = dir.0.join("first.1CD");
        let second = dir.0.join("second.1CD");
        apply_model_to_base_schema(&model, &source, &first).unwrap();
        apply_model_to_base_schema(&model, &first, &second).unwrap();

        let first_file = Cd1File::open(&first).unwrap();
        let second_file = Cd1File::open(&second).unwrap();
        assert_eq!(
            first_file.tables.len(),
            second_file.tables.len(),
            "a second apply must not add tables"
        );
        let created = new_table(&file, &first_file, "_Reference");
        let again = second_file.table(&created.name).expect("same table name");
        let fields = |t: &Cd1Table| -> Vec<String> {
            t.fields.iter().map(|f| f.name.clone()).collect()
        };
        assert_eq!(fields(created), fields(again), "no duplicate fields");
    }

    #[test]
    fn schema_apply_never_touches_the_source() {
        let Some(_real) = real_base() else {
            return;
        };
        let dir = TempDir::new("schema-source");
        let source = temp_source(&dir);
        let hash = file_hash(&source);
        let file = Cd1File::open(&source).unwrap();
        let (config, _db) = persist::load_from_cd1(&file).unwrap();
        let mut model = ConfigModel::from_configuration(&config);
        model.add_catalog("Валюты", "Валюты").unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Валюты"),
                AttrDef::new("Курс", "Курс", TypeDef::Number {
                    precision: 10,
                    scale: 2,
                }),
            )
            .unwrap();

        apply_model_to_base_schema(&model, &source, &dir.0.join("target.1CD")).unwrap();
        assert_eq!(file_hash(&source), hash, "source must not change");
    }

    #[test]
    fn schema_apply_failure_leaves_no_partial_target() {
        let Some(_real) = real_base() else {
            return;
        };
        let dir = TempDir::new("schema-partial");
        let source = temp_source(&dir);
        let target = dir.0.join("target.1CD");

        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Дубль", "Дубль").unwrap();
        model.add_document("Дубль", "Дубль").unwrap();
        let err = apply_model_to_base_schema(&model, &source, &target).unwrap_err();
        assert!(matches!(err, ApplyError::InvalidModel(_)), "{:?}", err);
        assert!(!target.exists());
        assert!(dir.entries().iter().all(|e| !e.contains(".tmp-")));

        std::fs::write(&target, b"keep me").unwrap();
        let err = apply_model_to_base_schema(&model, &source, &target).unwrap_err();
        assert!(matches!(err, ApplyError::InvalidModel(_)), "{:?}", err);
        assert_eq!(std::fs::read(&target).unwrap(), b"keep me");
        assert!(dir.entries().iter().all(|e| !e.contains(".tmp-")));
    }

    #[test]
    fn schema_apply_creates_a_register_table() {
        let Some(_real) = real_base() else {
            return;
        };
        let dir = TempDir::new("schema-register");
        let source = temp_source(&dir);
        let file = Cd1File::open(&source).unwrap();
        let (config, _db) = persist::load_from_cd1(&file).unwrap();
        let catalog = config
            .objects
            .iter()
            .find(|o| o.kind == ObjectKind::Catalog)
            .unwrap()
            .name
            .clone();

        let mut model = ConfigModel::from_configuration(&config);
        model
            .add_accumulation_register(
                "ОстаткиСклад",
                "Остатки на складе",
                crate::designer::model::AccKind::Balances,
            )
            .unwrap();
        let register = &mut model.accumulation_registers[0];
        register.dimensions.push(AttrDef::new(
            "Товар",
            "Товар",
            TypeDef::Ref {
                to: catalog.clone(),
            },
        ));
        register.resources.push(AttrDef::new(
            "Количество",
            "Количество",
            TypeDef::Number {
                precision: 15,
                scale: 3,
            },
        ));

        let target = dir.0.join("target.1CD");
        apply_model_to_base_schema(&model, &source, &target).unwrap();

        let saved = Cd1File::open(&target).unwrap();
        let table = saved.table("_AccumRg1").expect("register table created");
        for column in ["_ACTIVE", "_FLD1RREF", "_FLD2"] {
            assert!(table.field(column).is_some(), "missing column {}", column);
        }
    }

    #[test]
    fn schema_apply_creates_a_tabular_section_table() {
        let Some(_real) = real_base() else {
            return;
        };
        let dir = TempDir::new("schema-tabular");
        let source = temp_source(&dir);
        let file = Cd1File::open(&source).unwrap();
        let (config, _db) = persist::load_from_cd1(&file).unwrap();
        let document = config
            .objects
            .iter()
            .find(|o| o.kind == ObjectKind::Document)
            .unwrap()
            .name
            .clone();

        let mut model = ConfigModel::from_configuration(&config);
        let object = ObjectRef::document(&document);
        model
            .add_tabular_section(&object, TabularDef::new("Доп", "Доп"))
            .unwrap();
        model
            .add_tabular_attribute(
                &object,
                "Доп",
                AttrDef::new("Значение", "Значение", TypeDef::String),
            )
            .unwrap();

        let target = dir.0.join("target.1CD");
        apply_model_to_base_schema(&model, &source, &target).unwrap();

        let saved = Cd1File::open(&target).unwrap();
        let table = new_table(&file, &saved, "_Document56_VT");
        assert!(table.field("_DOCUMENT56_IDRREF").is_some());
        assert!(table.field("_LINENO").is_some());
        assert!(table.field("_FLD1").is_some());
    }

    // ---- roles and users --------------------------------------------------

    fn model_with_roles() -> ConfigModel {
        use crate::designer::model::UserDef;
        use crate::meta::rights::Right;
        let mut model = ConfigModel::new("Роли", "Роли");
        model.add_catalog("Товары", "Товары").unwrap();
        model.add_role("Бухгалтер").unwrap();
        model.grant_role_right("Бухгалтер", "Товары", Right::Read).unwrap();
        model.grant_role_right("Бухгалтер", "Товары", Right::Insert).unwrap();
        model.grant_role_right("Бухгалтер", "Товары", Right::Delete).unwrap();
        model.add_role("Администратор").unwrap();
        model
            .add_user(
                UserDef::new("Иванов")
                    .with_full_name("Иванов Иван")
                    .with_role("Бухгалтер"),
            )
            .unwrap();
        model
            .add_user(UserDef::new("Админ").with_role("Администратор"))
            .unwrap();
        model
    }

    #[test]
    fn applying_roles_and_users_fills_db_rights() {
        use crate::meta::rights::Right;
        let model = model_with_roles();
        let mut db = demo_db();
        apply_to_db(&model, &mut db).unwrap();

        assert!(db.rights().has_users());
        assert!(db.rights().role("Бухгалтер").is_some());
        assert!(db.rights().role("Администратор").is_some());
        assert!(db.rights().has_right("Иванов", "Товары", Right::Read));
        assert!(db.rights().has_right("Иванов", "Товары", Right::Insert));
        assert!(db.rights().has_right("Иванов", "Товары", Right::Delete));
        assert!(!db.rights().has_right("Иванов", "Товары", Right::Update));
        for right in Right::all() {
            assert!(db.rights().has_right("Админ", "Товары", right));
            assert!(db.rights().has_right("Админ", "Неизвестный", right));
        }
        // The exported configuration carries the role metadata.
        assert!(db
            .config
            .metadata_refs
            .iter()
            .any(|r| r.kind_code == 6 && r.name == "Бухгалтер"));
        assert!(db.config.object_extras.contains_key("Товары"));
    }

    #[test]
    fn invalid_roles_and_users_are_rejected() {
        use crate::designer::model::UserDef;
        use crate::meta::rights::Right;

        // Duplicate role (case-insensitive).
        let mut model = model_with_roles();
        let duplicate = model.roles[0].clone();
        model.roles.push(duplicate);
        let mut db = demo_db();
        let err = apply_to_db(&model, &mut db).unwrap_err();
        assert!(matches!(err, ApplyError::InvalidModel(_)), "{:?}", err);
        assert!(err.to_string().contains("duplicate role"), "{}", err);

        // Duplicate user (case-insensitive).
        let mut model = model_with_roles();
        let duplicate = model.users[0].clone();
        let mut dup = duplicate;
        dup.name = dup.name.to_lowercase();
        model.users.push(dup);
        let err = apply_to_db(&model, &mut db).unwrap_err();
        assert!(matches!(err, ApplyError::InvalidModel(_)), "{:?}", err);
        assert!(err.to_string().contains("duplicate user"), "{}", err);

        // Empty user name.
        let mut model = model_with_roles();
        model.users.push(UserDef::new(" "));
        let err = apply_to_db(&model, &mut db).unwrap_err();
        assert!(matches!(err, ApplyError::InvalidModel(_)), "{:?}", err);
        assert!(err.to_string().contains("user name"), "{}", err);

        // Unknown role on a user.
        let mut model = model_with_roles();
        model
            .users
            .push(UserDef::new("Петров").with_role("Нет такой роли"));
        let err = apply_to_db(&model, &mut db).unwrap_err();
        assert!(matches!(err, ApplyError::InvalidModel(_)), "{:?}", err);
        assert!(err.to_string().contains("unknown role"), "{}", err);

        // Right on an unknown object.
        let mut model = model_with_roles();
        model.add_role("Странная").unwrap();
        model
            .grant_role_right("Странная", "НетОбъекта", Right::Read)
            .unwrap();
        let err = apply_to_db(&model, &mut db).unwrap_err();
        assert!(matches!(err, ApplyError::InvalidModel(_)), "{:?}", err);
        assert!(err.to_string().contains("unknown object"), "{}", err);
        assert!(db.rights().role_names().is_empty());
        assert!(db.config.object("Товары").is_none());

        // A right on a preserved object is valid.
        let mut config = demo_configuration();
        config.metadata_refs.clear();
        config.object_extras.clear();
        let mut model = ConfigModel::from_configuration(&config);
        model.add_role("Читатель").unwrap();
        if let Some(preserved) = model.preserved_objects.first() {
            let name = preserved.name.clone();
            model
                .grant_role_right("Читатель", name, Right::Read)
                .unwrap();
            let mut db = demo_db();
            apply_to_db(&model, &mut db).unwrap();
            assert!(db.rights().role("Читатель").is_some());
        }
    }

    #[test]
    fn merged_apply_keeps_base_roles_and_overrides_model_roles() {
        use crate::designer::model::UserDef;
        use crate::meta::rights::{Right, RIGHT_GUID_READ};
        use crate::meta::{MetadataRef, ObjectExtras, RoleRights};

        let mut base_config = demo_configuration();
        base_config.metadata_refs.push(MetadataRef {
            guid: "base-role-guid".into(),
            kind_code: 6,
            name: "БазоваяРоль".into(),
            synonym: String::new(),
        });
        let mut extras = ObjectExtras::default();
        extras.rights.push(RoleRights {
            role_guid: "base-role-guid".into(),
            role_name: "БазоваяРоль".into(),
            granted_rights: vec![RIGHT_GUID_READ.into()],
        });
        base_config.object_extras.insert("Номенклатура".into(), extras);
        let mut db = Db::new(base_config);
        assert!(db.rights().has_right("Кто-то", "Номенклатура", Right::Read) == false);
        assert!(db
            .rights()
            .role("БазоваяРоль")
            .unwrap()
            .has_object_right("Номенклатура", Right::Read));

        let mut model = ConfigModel::new("Проект", "Проект");
        model.add_catalog("Валюты", "Валюты").unwrap();
        // The model must mention "Номенклатура" to grant rights on it.
        model.add_catalog("Номенклатура", "Номенклатура").unwrap();
        model.add_role("Модельная").unwrap();
        model
            .grant_role_right("Модельная", "Номенклатура", Right::Insert)
            .unwrap();
        // Override the base role: the model definition replaces it.
        model.add_role("БазоваяРоль").unwrap();
        model
            .grant_role_right("БазоваяРоль", "Номенклатура", Right::Update)
            .unwrap();
        model
            .add_user(
                UserDef::new("Иванов")
                    .with_role("БазоваяРоль")
                    .with_role("Модельная"),
            )
            .unwrap();

        apply_model_merged(&model, &mut db).unwrap();
        let base_role = db.rights().role("БазоваяРоль").expect("base role kept");
        assert!(base_role.has_object_right("Номенклатура", Right::Update));
        assert!(!base_role.has_object_right("Номенклатура", Right::Read));
        assert!(db.rights().role("Модельная").is_some());
        assert!(db.rights().has_right("Иванов", "Номенклатура", Right::Update));
        assert!(db.rights().has_right("Иванов", "Номенклатура", Right::Insert));
        assert!(!db.rights().has_right("Иванов", "Номенклатура", Right::Read));
        assert!(db.config.object("Валюты").is_some());
        assert!(db.config.object("Номенклатура").is_some());
    }

    #[test]
    fn full_apply_without_roles_clears_old_roles_and_users() {
        let model = model_with_roles();
        let mut db = demo_db();
        apply_to_db(&model, &mut db).unwrap();
        assert!(db.rights().has_users());
        assert!(!db.rights().role_names().is_empty());

        let mut cleared = ConfigModel::new("Без ролей", "Без ролей");
        cleared.add_catalog("Товары", "Товары").unwrap();
        apply_to_db(&cleared, &mut db).unwrap();
        assert!(!db.rights().has_users());
        assert!(db.rights().role_names().is_empty());
        assert!(db.rights().user_names().is_empty());
        assert!(db.rights().has_users() == false);
    }

    #[test]
    fn apply_config_preserves_passwords_and_row_restrictions() {
        use crate::designer::model::UserDef;
        use crate::meta::rights::Right;
        let mut model = ConfigModel::new("Пароли", "Пароли");
        model.add_catalog("Товары", "Товары").unwrap();
        model.add_role("Менеджер").unwrap();
        model
            .grant_role_right("Менеджер", "Товары", Right::Read)
            .unwrap();
        model
            .set_role_restriction("Менеджер", "Товары", "Наименование = 'A'")
            .unwrap();
        model
            .add_user(
                UserDef::new("Иванов")
                    .with_role("Менеджер")
                    .with_password("секрет"),
            )
            .unwrap();

        // Round-trip through project text before applying.
        let text = model.save_to_str();
        assert!(!text.contains("секрет"));
        let loaded = ConfigModel::load_from_str(&text).unwrap();
        assert_eq!(loaded, model);

        let mut db = demo_db();
        apply_to_db(&loaded, &mut db).unwrap();
        let items = db.catalogs.get_mut("Товары").unwrap();
        items.push(crate::core::CatalogItem {
            code: "000000001".into(),
            description: "A".into(),
            ..Default::default()
        });
        items.push(crate::core::CatalogItem {
            code: "000000002".into(),
            description: "B".into(),
            ..Default::default()
        });

        let user = db.rights().user("Иванов").expect("user applied");
        assert!(user.has_password());
        assert!(!user.password_hash.contains("секрет"));
        assert!(db
            .rights()
            .authenticate_with_password("Иванов", "секрет")
            .is_some());
        assert!(db
            .rights()
            .authenticate_with_password("Иванов", "неверный")
            .is_none());
        assert_eq!(
            db.rights().row_restrictions_for("Иванов", "Товары"),
            vec!["Наименование = 'A'".to_string()]
        );

        // Legacy passwordless login is refused for a password user; the
        // password login works and typed reads are RLS-filtered.
        assert!(db.authenticate("Иванов").is_err());
        assert_eq!(db.authenticate_with_password("иванов", "секрет").unwrap(), "Иванов");
        let visible: Vec<&str> = db
            .visible_catalog_items("Товары")
            .iter()
            .map(|i| i.description.as_str())
            .collect();
        assert_eq!(visible, vec!["A"]);

        // Invalid restriction in a model is rejected before touching the db.
        let mut bad = loaded.clone();
        bad.roles[0]
            .restrictions
            .insert("Товары".into(), vec!["Наименование =".into()]);
        assert!(matches!(
            apply_to_db(&bad, &mut db),
            Err(ApplyError::InvalidModel(_))
        ));
        // Invalid password hash fields are rejected too.
        let mut bad_password = loaded.clone();
        bad_password.users[0].password_salt.clear();
        assert!(matches!(
            apply_to_db(&bad_password, &mut db),
            Err(ApplyError::InvalidModel(_))
        ));
        // Existing db state (users/passwords/restrictions) survives failed apply.
        assert!(db.rights().authenticate_with_password("Иванов", "секрет").is_some());
        assert_eq!(
            db.rights().row_restrictions_for("Иванов", "Товары"),
            vec!["Наименование = 'A'".to_string()]
        );
    }

    #[test]
    fn schema_apply_reloads_new_objects_attributes_forms_and_registers_through_config() {
        use crate::designer::model::{AccKind, RegisterRef};
        let Some(_real) = real_base() else {
            return;
        };
        let dir = TempDir::new("schema-cfg-roundtrip");
        let source = temp_source(&dir);
        let file = Cd1File::open(&source).unwrap();
        let (config, loaded) = persist::load_from_cd1(&file).unwrap();
        let catalog_name = config
            .objects
            .iter()
            .find(|o| o.kind == ObjectKind::Catalog)
            .unwrap()
            .name
            .clone();
        let mut model = ConfigModel::from_configuration(&config);
        // New attribute on an existing catalog.
        model
            .add_attribute(
                &ObjectRef::catalog(&catalog_name),
                AttrDef::new("Артикул", "Артикул", TypeDef::String),
            )
            .unwrap();
        // New catalog with an attribute, a form with a module and an object module.
        model.add_catalog("Валюты", "Валюты").unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Валюты"),
                AttrDef::new(
                    "Курс",
                    "Курс",
                    TypeDef::Number {
                        precision: 10,
                        scale: 2,
                    },
                ),
            )
            .unwrap();
        model
            .set_module(
                &ObjectRef::catalog("Валюты"),
                "Функция Тест()\nВозврат 1;\nКонецФункции",
            )
            .unwrap();
        let mut form = FormDef::new("ФормаЭлемента", "Форма элемента", FormKind::Item);
        form.module = "Процедура ПриСозданииНаСервере()\nКонецПроцедуры".into();
        model
            .add_form(&ObjectRef::catalog("Валюты"), form)
            .unwrap();
        // New accumulation register.
        model
            .add_accumulation_register("ОстаткиВалют", "Остатки валют", AccKind::Balances)
            .unwrap();
        let register = RegisterRef::accumulation("ОстаткиВалют");
        model
            .add_register_dimension(
                &register,
                AttrDef::new(
                    "Валюта",
                    "Валюта",
                    TypeDef::Ref {
                        to: "Валюты".into(),
                    },
                ),
            )
            .unwrap();
        model
            .add_register_resource(
                &register,
                AttrDef::new(
                    "Сумма",
                    "Сумма",
                    TypeDef::Number {
                        precision: 12,
                        scale: 2,
                    },
                ),
            )
            .unwrap();
        // New periodic information register.
        model
            .add_information_register("КурсыВалют", "Курсы валют", true)
            .unwrap();
        let info = RegisterRef::information("КурсыВалют");
        model
            .add_register_dimension(
                &info,
                AttrDef::new(
                    "Валюта",
                    "Валюта",
                    TypeDef::Ref {
                        to: "Валюты".into(),
                    },
                ),
            )
            .unwrap();
        model
            .add_register_resource(
                &info,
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
        // New document with a header attribute and a tabular section.
        model.add_document("НовыйДок", "Новый документ").unwrap();
        model
            .add_attribute(
                &ObjectRef::document("НовыйДок"),
                AttrDef::new("Комментарий", "Комментарий", TypeDef::String),
            )
            .unwrap();
        model
            .add_tabular_section(
                &ObjectRef::document("НовыйДок"),
                TabularDef::new("Строки", "Строки"),
            )
            .unwrap();
        model
            .add_tabular_attribute(
                &ObjectRef::document("НовыйДок"),
                "Строки",
                AttrDef::new(
                    "Товар",
                    "Товар",
                    TypeDef::Ref {
                        to: "Валюты".into(),
                    },
                ),
            )
            .unwrap();
        model
            .add_tabular_attribute(
                &ObjectRef::document("НовыйДок"),
                "Строки",
                AttrDef::new(
                    "Сумма",
                    "Сумма",
                    TypeDef::Number {
                        precision: 12,
                        scale: 2,
                    },
                ),
            )
            .unwrap();

        let target = dir.0.join("target.1CD");
        apply_model_to_base_schema(&model, &source, &target).unwrap();

        let target_file = Cd1File::open(&target).unwrap();
        let (reloaded_config, reloaded_db) = persist::load_from_cd1(&target_file).unwrap();
        let base_catalog = reloaded_config.object(&catalog_name).unwrap();
        assert!(
            base_catalog.attribute("Артикул").is_some(),
            "new attribute reloads: {:?}",
            base_catalog.attributes
        );
        let currency = reloaded_config
            .object("Валюты")
            .expect("new catalog reloads from rewritten CONFIG");
        assert_eq!(currency.kind, ObjectKind::Catalog);
        assert_eq!(currency.synonym, "Валюты");
        assert!(currency.attribute("Курс").is_some());
        assert!(currency.module.contains("Функция Тест"));
        assert!(currency
            .forms
            .iter()
            .any(|f| f.name == "ФормаЭлемента" && !f.module.is_empty()));
        let acc = reloaded_config.object("ОстаткиВалют").expect("register reloads");
        assert_eq!(acc.kind, ObjectKind::AccumulationRegister);
        assert_eq!(acc.attributes.len(), 2);
        let info = reloaded_config.object("КурсыВалют").expect("info register reloads");
        assert_eq!(info.kind, ObjectKind::InformationRegister);
        assert!(info.periodic, "periodic flag survives schema+CONFIG write");
        let new_doc = reloaded_config.object("НовыйДок").expect("new document reloads");
        assert_eq!(new_doc.kind, ObjectKind::Document);
        assert!(new_doc.attribute("Комментарий").is_some());
        let section = new_doc.tabular_section("Строки").expect("new document TS reloads");
        assert_eq!(section.attributes.len(), 2);
        // Existing data survives and the new catalog accepts new data.
        assert_eq!(reloaded_db.catalog_items(&catalog_name).len(), loaded.catalog_items(&catalog_name).len());
        assert_eq!(reloaded_db.documents("Заказы").len(), loaded.documents("Заказы").len());
        let mut session = crate::api::Session::with_db(reloaded_db);
        session.begin_catalog_item("Валюты", None).unwrap();
        session
            .item_set_field("Наименование", Value::String("Доллар".into()))
            .unwrap();
        let code = session.write_item_and_close().unwrap();
        assert!(session.db.catalog_item("Валюты", &code).is_some());
        let mut new_document = session.db.new_document("НовыйДок").unwrap();
        new_document.attrs.insert("Комментарий".into(), Value::String("Тест".into()));
        let mut row = TabularRow::new();
        row.insert("Товар".into(), Value::Ref(crate::core::Ref::new("Валюты", &code)));
        row.insert("Сумма".into(), Value::Number(12.5));
        new_document.tabular_rows_mut("Строки").push(row);
        let new_number = session.db.save_document("НовыйДок", new_document).unwrap();
        // Save the modified database with schema and reload it.
        let second = dir.0.join("second.1CD");
        persist::save_to_cd1_with_schema(&session.db, &target_file, &second).unwrap();
        let second_db = persist::load_from_cd1(&Cd1File::open(&second).unwrap())
            .unwrap()
            .1;
        assert!(second_db.catalog_item("Валюты", &code).is_some());
        let reloaded_doc = second_db
            .document("НовыйДок", &new_number)
            .expect("saved document with tabular rows reloads");
        assert_eq!(
            reloaded_doc.tabular_rows("Строки")[0].get("Сумма"),
            Some(&Value::Number(12.5))
        );
        assert_eq!(
            reloaded_doc.tabular_rows("Строки")[0].get("Товар"),
            Some(&Value::Ref(crate::core::Ref::new("Валюты", &code)))
        );
    }
}
