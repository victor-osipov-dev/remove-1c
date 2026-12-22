//! End-to-end loop check of the user cycle, headless.
//!
//! Runs on a temporary copy of `InfoBaseClone` (the original file is never
//! modified; the check is skipped when it is absent):
//!
//! a) load the designer project `examples/gui_project.txt`;
//! b) load the base copy into a [`Db`] and apply the project model on top of the
//!    base configuration with [`apply_config::apply_model_merged`] (a merge
//!    keeps every base object the project does not mention, so the migration
//!    cannot refuse the update as data loss);
//! c) create an enterprise [`Session`] from the result, add a catalog item, a
//!    document with a tabular line, write and post it;
//! d) save the database into a second 1CD copy with
//!    [`persist::save_to_cd1`] and reload it;
//! e) check that the created item/document survive the reload (and that the
//!    data also reads back under the applied configuration);
//! f) export the CONFIG bundle of the source, save it unchanged into a third
//!    copy and reload the configuration with
//!    [`persist::save_configuration_to_copy`];
//! g) save the CONFIG of the source edited with the project model into a fourth
//!    copy ([`meta::config_edit::save_model_to_copy`]) and reload it: a plain
//!    configuration reload now sees the project's changes.
//! h) apply a model extended with a new catalog (+ attribute, form and module)
//!    and register to a fresh copy with
//!    [`apply_config::apply_model_to_base_schema`], reload the copy with the
//!    loader (`CONFIG` + `PARAMS`/`DBSCHEMA` + physical schema), launch an
//!    enterprise session on it, create data in old and new objects, post a
//!    document, save the copy and reload it again.
//!
//! Every step prints one `PASS`/`FAIL` line; the process exits with code 1 when
//! a step fails and prints a final summary. Documented limitations found on the
//! way are printed as `NOTE` lines.

use remove_1c::api::Session;
use remove_1c::apply_config;
use remove_1c::core::persist;
use remove_1c::core::{Db, Ref, Value};
use remove_1c::designer::model::{
    AccKind, AttrDef, ConfigModel, FormDef, FormKind as ModelFormKind, ObjectRef, RegisterRef,
    TypeDef,
};
#[cfg(test)]
use remove_1c::designer::model::TabularDef;
use remove_1c::designer::Project;
use remove_1c::meta;
use remove_1c::storage::Cd1File;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Real infobase the loop runs against (copied first).
const BASE_1CD: &str = r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD";
/// Designer project loaded in step a.
const PROJECT_FILE: &str = "examples/gui_project.txt";
const CATALOG: &str = "Номенклатура";
const DOCUMENT: &str = "Заказы";
const TABULAR: &str = "Товары";
const REGISTER: &str = "ОстаткиТоваров";
const NEW_ITEM_NAME: &str = "Loop-товар";
const NEW_ITEM_QTY: f64 = 3.0;

// ---------------------------------------------------------------------------
// Step report
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Report {
    passed: usize,
    failed: usize,
    notes: Vec<String>,
}

impl Report {
    fn pass(&mut self, step: &str, detail: &str) {
        self.passed += 1;
        println!("PASS {} {}", step, detail);
    }

    fn fail(&mut self, step: &str, detail: &str) {
        self.failed += 1;
        println!("FAIL {} {}", step, detail);
    }

    fn note(&mut self, text: impl Into<String>) {
        self.notes.push(text.into());
    }
}

/// Run one step: print its PASS/FAIL line and stop the cycle on failure.
fn step<T>(
    report: &mut Report,
    label: &str,
    result: Result<(T, String), String>,
) -> Result<T, String> {
    match result {
        Ok((value, detail)) => {
            report.pass(label, &detail);
            Ok(value)
        }
        Err(err) => {
            report.fail(label, &err);
            Err(err)
        }
    }
}

// ---------------------------------------------------------------------------
// Temporary directory
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "remove1c-loop-{}-{}-{}",
            tag,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("creating the temporary directory");
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Merge the project's edits into the base configuration model.
///
/// Objects, attributes, tabular sections, forms and registers that already
/// exist in `base` are kept as they are (the base is the source of truth for
/// stored data); only missing ones are added from `project`.
///
/// Test-only: the loop itself now applies the project with
/// [`apply_config::apply_model_merged`], which performs this merge (and more)
/// on the database configuration.
#[cfg(test)]
fn merge_models(base: &ConfigModel, project: &ConfigModel) -> ConfigModel {
    let mut merged = base.clone();
    for catalog in &project.catalogs {
        match merged.catalogs.iter_mut().find(|c| c.name == catalog.name) {
            Some(existing) => {
                merge_attributes(&mut existing.attributes, &catalog.attributes);
                merge_tabular(&mut existing.tabular_sections, &catalog.tabular_sections);
            }
            None => merged.catalogs.push(catalog.clone()),
        }
    }
    for document in &project.documents {
        match merged.documents.iter_mut().find(|d| d.name == document.name) {
            Some(existing) => {
                merge_attributes(&mut existing.attributes, &document.attributes);
                merge_tabular(&mut existing.tabular_sections, &document.tabular_sections);
            }
            None => merged.documents.push(document.clone()),
        }
    }
    for register in &project.accumulation_registers {
        if merged.accumulation_register(&register.name).is_none() {
            merged.accumulation_registers.push(register.clone());
        }
    }
    for register in &project.information_registers {
        if merged.information_register(&register.name).is_none() {
            merged.information_registers.push(register.clone());
        }
    }
    merged
}

/// Append attributes of `source` that `target` does not have (by name).
#[cfg(test)]
fn merge_attributes(target: &mut Vec<AttrDef>, source: &[AttrDef]) {
    for attribute in source {
        if !target.iter().any(|a| a.name == attribute.name) {
            target.push(attribute.clone());
        }
    }
}

/// Append tabular sections of `source` that `target` does not have; an
/// existing section gets the missing attributes.
#[cfg(test)]
fn merge_tabular(target: &mut Vec<TabularDef>, source: &[TabularDef]) {
    for section in source {
        match target.iter_mut().find(|s| s.name == section.name) {
            Some(existing) => merge_attributes(&mut existing.attributes, &section.attributes),
            None => target.push(section.clone()),
        }
    }
}

/// True when `object` in `config` has an attribute `name` (own or tabular).
fn object_has_attribute(config: &meta::Configuration, object: &str, name: &str) -> bool {
    config
        .object(object)
        .map(|o| {
            o.attribute(name).is_some()
                || o.tabular_sections
                    .iter()
                    .any(|ts| ts.attribute(name).is_some())
        })
        .unwrap_or(false)
}

/// Check that every base object `modeled` does not mention is still present
/// and unchanged in `applied`; returns how many were checked.
///
/// This is the merge guarantee the loop relies on: a merged apply may add or
/// update modeled objects, but it must never remove or rewrite a base object
/// the project is silent about.
fn check_base_objects_kept(
    base: &meta::Configuration,
    applied: &meta::Configuration,
    modeled: &meta::Configuration,
) -> Result<usize, String> {
    let mut kept = 0;
    for object in &base.objects {
        if modeled.object(&object.name).is_some() {
            continue;
        }
        match applied.object(&object.name) {
            Some(current) if current == object => kept += 1,
            Some(_) => {
                return Err(format!(
                    "base object {} was changed by the merged apply",
                    object.name
                ))
            }
            None => {
                return Err(format!(
                    "base object {} was removed by the merged apply",
                    object.name
                ))
            }
        }
    }
    Ok(kept)
}

/// Check that a reloaded configuration carries the model's configuration and
/// catalog/document synonyms; returns how many objects matched.
fn check_config_matches_model(
    config: &meta::Configuration,
    model: &ConfigModel,
) -> Result<usize, String> {
    if config.synonym != model.synonym {
        return Err(format!(
            "configuration synonym is {:?}, expected {:?}",
            config.synonym, model.synonym
        ));
    }
    let mut checked = 0;
    for catalog in &model.catalogs {
        let object = config
            .object(&catalog.name)
            .ok_or_else(|| format!("catalog {} is missing from the CONFIG", catalog.name))?;
        if object.kind != meta::ObjectKind::Catalog {
            return Err(format!("{} is not a catalog in CONFIG", catalog.name));
        }
        if object.synonym != catalog.synonym {
            return Err(format!(
                "catalog {} synonym is {:?}, expected {:?}",
                catalog.name, object.synonym, catalog.synonym
            ));
        }
        checked += 1;
    }
    for document in &model.documents {
        let object = config
            .object(&document.name)
            .ok_or_else(|| format!("document {} is missing from the CONFIG", document.name))?;
        if object.kind != meta::ObjectKind::Document {
            return Err(format!("{} is not a document in CONFIG", document.name));
        }
        if object.synonym != document.synonym {
            return Err(format!(
                "document {} synonym is {:?}, expected {:?}",
                document.name, object.synonym, document.synonym
            ));
        }
        checked += 1;
    }
    Ok(checked)
}

/// Check that the saved catalog item and document are readable from a
/// reloaded database.
fn check_saved_data(db: &Db, code: &str, number: &str) -> Result<String, String> {
    let item = db
        .catalog_item(CATALOG, code)
        .ok_or_else(|| format!("catalog item {}.{} is missing after reload", CATALOG, code))?;
    if item.description != NEW_ITEM_NAME {
        return Err(format!(
            "catalog item {}.{} has description {:?}, expected {:?}",
            CATALOG, code, item.description, NEW_ITEM_NAME
        ));
    }
    let doc = db
        .document(DOCUMENT, number)
        .ok_or_else(|| format!("document {}.{} is missing after reload", DOCUMENT, number))?;
    if !doc.written || !doc.posted {
        return Err(format!(
            "document {} is written={} posted={}, expected both true",
            number, doc.written, doc.posted
        ));
    }
    let row = doc
        .tabular_rows(TABULAR)
        .first()
        .ok_or_else(|| format!("document {} has no {} line after reload", number, TABULAR))?;
    match row.get("Количество").and_then(|v| v.as_number()) {
        Some(qty) if qty == NEW_ITEM_QTY => {}
        other => {
            return Err(format!(
                "document {} line quantity is {:?}, expected {}",
                number, other, NEW_ITEM_QTY
            ))
        }
    }
    Ok(format!("item {} and document {} survived", code, number))
}

/// Check that exactly one register row survived a reload with the expected
/// registrar, dimension value and resource quantity.
fn check_register_movements(
    db: &Db,
    register: &str,
    registrar: &Ref,
    dimension: &str,
    dimension_value: &Value,
    resource: &str,
    quantity: f64,
) -> Result<String, String> {
    let movements = db.register_movements(register);
    if movements.len() != 1 {
        return Err(format!(
            "register {} has {} rows after reload, expected 1",
            register,
            movements.len()
        ));
    }
    let movement = &movements[0];
    if &movement.registrar != registrar {
        return Err(format!(
            "register {} registrar is {}, expected {}",
            register, movement.registrar, registrar
        ));
    }
    match movement.dims.get(dimension) {
        Some(value) if value == dimension_value => {}
        other => {
            return Err(format!(
                "register {} dimension {} is {:?}, expected {:?}",
                register, dimension, other, dimension_value
            ))
        }
    }
    match movement.resources.get(resource) {
        Some(value) if *value == quantity => {}
        other => {
            return Err(format!(
                "register {} resource {} is {:?}, expected {}",
                register, resource, other, quantity
            ))
        }
    }
    Ok(format!(
        "register {}: 1 row, registrar {}, {} = {}, {} = {}",
        register, registrar, dimension, dimension_value, resource, quantity
    ))
}

/// Load the `CONFIG` metadata of the infobase at `path`.
fn load_config(path: &Path) -> Result<meta::Configuration, String> {
    let file = Cd1File::open(path).map_err(|e| format!("opening {}: {}", path.display(), e))?;
    meta::loader::load_configuration(&file).map_err(|e| format!("loading CONFIG: {}", e))
}

// ---------------------------------------------------------------------------
// The cycle
// ---------------------------------------------------------------------------

fn load_project() -> Result<(ConfigModel, String), String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(PROJECT_FILE);
    let project = Project::open(&path).map_err(|e| format!("opening {}: {}", path.display(), e))?;
    let model = project.model;
    if model.catalog(CATALOG).is_none() {
        return Err(format!("project has no catalog {}", CATALOG));
    }
    if model.document(DOCUMENT).is_none() {
        return Err(format!("project has no document {}", DOCUMENT));
    }
    let detail = format!(
        "loaded {} ({} catalogs, {} documents)",
        PROJECT_FILE,
        model.catalogs.len(),
        model.documents.len()
    );
    Ok((model, detail))
}

fn create_enterprise_data(session: &mut Session) -> Result<(String, String), String> {
    session
        .begin_catalog_item(CATALOG, None)
        .map_err(|e| format!("opening a new {} item: {}", CATALOG, e))?;
    session
        .item_set_field("Наименование", Value::String(NEW_ITEM_NAME.into()))
        .map_err(|e| format!("setting the item name: {}", e))?;
    let code = session
        .write_item_and_close()
        .map_err(|e| format!("writing the catalog item: {}", e))?;

    let (ok, detail) = session.apply_op("enterprise.createDoc", "", "");
    if !ok {
        return Err(format!("creating a document: {}", detail));
    }
    session
        .item_add_row(TABULAR)
        .map_err(|e| format!("adding a {} line: {}", TABULAR, e))?;
    let cells = [
        ("Номенклатура", Value::Ref(Ref::new(CATALOG, &code))),
        ("Цена", Value::Number(50.0)),
        ("Количество", Value::Number(NEW_ITEM_QTY)),
        ("Скидка", Value::Number(0.0)),
        ("Сумма", Value::Number(150.0)),
    ];
    for (column, value) in cells {
        session
            .item_set_cell(TABULAR, 0, column, value)
            .map_err(|e| format!("setting {} line column {}: {}", TABULAR, column, e))?;
    }
    session
        .write_item()
        .map_err(|e| format!("writing the document: {}", e))?;
    session
        .post_item()
        .map_err(|e| format!("posting the document: {}", e))?;
    let number = session.item_number();
    let document = session
        .db
        .document(DOCUMENT, &number)
        .ok_or_else(|| format!("document {} is missing after posting", number))?;
    if !document.posted || !document.written {
        return Err(format!("document {} was not written and posted", number));
    }
    let movements = session.db.register_movements(REGISTER).len();
    if movements == 0 {
        return Err(format!("posting wrote no movements to {}", REGISTER));
    }
    Ok((code, number))
}

fn run(report: &mut Report) -> Result<(), String> {
    let base = PathBuf::from(BASE_1CD);
    if !base.exists() {
        println!("SKIP InfoBaseClone not found at {}", base.display());
        report.note("SKIP: InfoBaseClone is absent; the loop check did not run".to_string());
        return Ok(());
    }

    let dir = TempDir::new("cycle");
    let source = dir.0.join("source.1CD");
    fs::copy(&base, &source).map_err(|e| format!("copying {}: {}", base.display(), e))?;
    let source_bytes = fs::read(&source).map_err(|e| format!("reading {}: {}", source.display(), e))?;

    // a) project ------------------------------------------------------------
    let project = step(report, "a)", load_project())?;

    // b) base copy + merge-style apply --------------------------------------
    let source_cd1 = Cd1File::open(&source).map_err(|e| format!("opening source: {}", e))?;
    let (base_config, db) = persist::load_from_cd1(&source_cd1)
        .map_err(|e| format!("loading the base copy: {}", e))?;
    let base_catalog_items = db.catalog_items(CATALOG).len();
    // The project is applied as-is on top of the base; the register is only
    // added so the posted document has somewhere to write its movements.
    let mut model = project.clone();
    model
        .add_accumulation_register(REGISTER, "Остатки товаров", AccKind::Balances)
        .map_err(|e| format!("adding register {}: {}", REGISTER, e))?;
    let register = RegisterRef::accumulation(REGISTER);
    model
        .add_register_dimension(
            &register,
            AttrDef::new(
                "Номенклатура",
                "Номенклатура",
                TypeDef::Ref {
                    to: CATALOG.into(),
                },
            ),
        )
        .map_err(|e| format!("adding register dimension: {}", e))?;
    model
        .add_register_resource(
            &register,
            AttrDef::new(
                "Количество",
                "Количество",
                TypeDef::Number {
                    precision: 15,
                    scale: 3,
                },
            ),
        )
        .map_err(|e| format!("adding register resource: {}", e))?;

    let mut db = db;
    let apply_report = apply_config::apply_model_merged(&model, &mut db)
        .map_err(|e| format!("applying the project model: {}", e))?;
    if !object_has_attribute(&db.config, CATALOG, "Наименование") {
        return Err(format!("{} has no Наименование attribute after apply", CATALOG));
    }
    if db.config.object(REGISTER).is_none() {
        return Err(format!("register {} is missing after apply", REGISTER));
    }
    // Merge guarantee: base objects the project does not mention survive
    // unchanged (the full apply would have removed them).
    let modeled = model.to_configuration();
    let kept = check_base_objects_kept(&base_config, &db.config, &modeled)?;
    if kept != apply_report.kept_objects {
        return Err(format!(
            "{} base objects kept in the configuration, but the apply reported {}",
            kept, apply_report.kept_objects
        ));
    }
    if kept == 0 {
        report.note(
            "the base has no object outside the project, so no base-only object can be \
             observed here: the keep guarantee is covered by the helper tests.",
        );
    }
    report.pass(
        "b)",
        &format!(
            "merged project on the base copy: {} added, {} changed objects, {} base objects kept",
            apply_report.migration.added_objects.len(),
            apply_report.changed_objects.len(),
            kept
        ),
    );
    let applied_config = db.config.clone();

    // c) enterprise session -------------------------------------------------
    let mut session = Session::with_db(db);
    let (code, number) = step(
        report,
        "c)",
        create_enterprise_data(&mut session).map(|(code, number)| {
            (
                (code.clone(), number.clone()),
                format!(
                    "created catalog item {} and document {} (written, posted, movements present)",
                    code, number
                ),
            )
        }),
    )?;
    let item_ref = Ref::new(CATALOG, &code);
    let registrar = Ref::new(DOCUMENT, &number);

    // d) save a data copy and reload ----------------------------------------
    let data_copy = dir.0.join("data-copy.1CD");
    persist::save_to_cd1(&session.db, &source_cd1, &data_copy)
        .map_err(|e| format!("saving the data copy: {}", e))?;
    report.pass("d)", &format!("saved the database to {}", data_copy.display()));

    let data_copy_file =
        Cd1File::open(&data_copy).map_err(|e| format!("opening the data copy: {}", e))?;
    let (reloaded_config, reloaded_db) = persist::load_from_cd1(&data_copy_file)
        .map_err(|e| format!("reloading the data copy: {}", e))?;
    report.pass(
        "d)",
        &format!(
            "reloaded {} ({}, {})",
            data_copy.display(),
            plural(reloaded_db.catalog_items(CATALOG).len(), "catalog item"),
            plural(reloaded_db.documents(DOCUMENT).len(), "document")
        ),
    );

    // e) data survives; the applied configuration is only usable when
    //    reloading with it (CONFIG is not rewritten by save_to_cd1).
    let detail = check_saved_data(&reloaded_db, &code, &number)?;
    report.pass("e)", &format!("plain reload: {}", detail));
    let existing_width = reloaded_db
        .documents(DOCUMENT)
        .iter()
        .filter(|d| d.number != number)
        .map(|d| d.number.len())
        .max()
        .unwrap_or(0);
    if number.len() < existing_width {
        report.note(format!(
            "new document number {:?} is shorter than the existing {}-digit numbers: \
             applying a model drops document number_length (ConfigModel::from_configuration).",
            number, existing_width
        ));
    }
    if object_has_attribute(&reloaded_config, CATALOG, "Наименование") {
        return Err("plain reload unexpectedly has the applied attribute".to_string());
    }
    let applied_db = persist::load_demo(&data_copy_file, &applied_config)
        .map_err(|e| format!("reloading with the applied configuration: {}", e))?;
    let detail = check_saved_data(&applied_db, &code, &number)?;
    report.pass("e)", &format!("applied-config reload: {}", detail));
    let detail = check_register_movements(
        &applied_db,
        REGISTER,
        &registrar,
        "Номенклатура",
        &Value::Ref(item_ref.clone()),
        "Количество",
        NEW_ITEM_QTY,
    )?;
    report.pass("e)", &format!("register movements survived: {}", detail));

    // The register table did not exist in the source: the first save created
    // it. Saving the same database again on top of that copy must reuse the
    // table and keep exactly one movement row (no duplication).
    let second_copy = dir.0.join("data-copy-2.1CD");
    persist::save_to_cd1(&session.db, &data_copy_file, &second_copy)
        .map_err(|e| format!("saving the data copy a second time: {}", e))?;
    let second_file = Cd1File::open(&second_copy)
        .map_err(|e| format!("opening the second data copy: {}", e))?;
    let second_db = persist::load_demo(&second_file, &applied_config)
        .map_err(|e| format!("reloading the second data copy: {}", e))?;
    let detail = check_register_movements(
        &second_db,
        REGISTER,
        &registrar,
        "Номенклатура",
        &Value::Ref(item_ref),
        "Количество",
        NEW_ITEM_QTY,
    )?;
    report.pass(
        "e)",
        &format!(
            "second save did not duplicate the register table: {}",
            detail
        ),
    );
    report.note(
        "save_to_cd1 rewrites data tables only, not CONFIG: a plain reload of the data copy \
         returns the source configuration; the applied model must be reloaded with \
         load_demo (as checked here) or written separately (see step g).",
    );

    // f) CONFIG bundle round trip -------------------------------------------
    let bundle = persist::configuration_text_from_cd1(&source)
        .map_err(|e| format!("exporting the CONFIG bundle: {}", e))?;
    let config_copy = dir.0.join("config-copy.1CD");
    persist::save_configuration_to_copy(&source, &config_copy, &bundle)
        .map_err(|e| format!("saving the CONFIG bundle: {}", e))?;
    let before = load_config(&source)?;
    let after = load_config(&config_copy)?;
    if before != after {
        return Err("reloaded configuration differs from the source".to_string());
    }
    report.pass(
        "f)",
        &format!(
            "CONFIG bundle ({} files) saved unchanged and reloaded: {} objects",
            bundle.matches("#FILE ").count(),
            after.objects.len()
        ),
    );

    // g) CONFIG edited with the project model -------------------------------
    let model_copy = dir.0.join("config-model.1CD");
    let edit_report = meta::config_edit::save_model_to_copy(&source, &model_copy, &project)
        .map_err(|e| format!("saving the project CONFIG: {}", e))?;
    let model_config = load_config(&model_copy)?;
    let matched = check_config_matches_model(&model_config, &project)?;
    report.pass(
        "g)",
        &format!(
            "CONFIG saved from the project ({} files, {} fields) and reloaded: {} model objects match",
            edit_report.changed_files.len(),
            edit_report.changed_fields,
            matched
        ),
    );

    // h) full CONFIG + physical schema edit on a fresh copy ----------------
    let mut schema_model = model.clone();
    schema_model
        .add_catalog("Валюты", "Валюты")
        .map_err(|e| format!("adding catalog Валюты: {}", e))?;
    let currency = ObjectRef::catalog("Валюты");
    schema_model
        .add_attribute(
            &currency,
            AttrDef::new(
                "Курс",
                "Курс",
                TypeDef::Number {
                    precision: 10,
                    scale: 2,
                },
            ),
        )
        .map_err(|e| format!("adding currency attribute: {}", e))?;
    schema_model
        .set_module(&currency, "Функция Тест()\nВозврат 1;\nКонецФункции")
        .map_err(|e| format!("setting currency module: {}", e))?;
    let mut currency_form = FormDef::new(
        "ФормаЭлемента",
        "Форма элемента",
        ModelFormKind::Item,
    );
    currency_form.module = "Процедура ПриСозданииНаСервере()\nКонецПроцедуры".to_string();
    schema_model
        .add_form(&currency, currency_form)
        .map_err(|e| format!("adding currency form: {}", e))?;

    let schema_copy = dir.0.join("schema-copy.1CD");
    let schema_report = apply_config::apply_model_to_base_schema(&schema_model, &source, &schema_copy)
        .map_err(|e| format!("applying the model with schema and CONFIG: {}", e))?;
    let schema_file = Cd1File::open(&schema_copy)
        .map_err(|e| format!("opening schema copy: {}", e))?;
    let (schema_config, schema_db) = persist::load_from_cd1(&schema_file)
        .map_err(|e| format!("reloading the schema copy: {}", e))?;
    let currency_def = schema_config
        .object("Валюты")
        .ok_or_else(|| "added catalog Валюты is missing from the rewritten CONFIG".to_string())?;
    if currency_def.attribute("Курс").is_none()
        || currency_def.forms.is_empty()
        || currency_def.module.is_empty()
    {
        return Err(format!(
            "rewritten catalog Валюты lacks changes: attrs={:?} forms={:?} module={:?}",
            currency_def.attributes.len(),
            currency_def.forms.iter().map(|f| &f.name).collect::<Vec<_>>(),
            currency_def.module
        ));
    }
    if schema_config.object(REGISTER).is_none() {
        return Err(format!("register {} is missing from the rewritten CONFIG", REGISTER));
    }
    if schema_db.catalog_items(CATALOG).len() != base_catalog_items {
        return Err(format!(
            "existing {} rows changed by the schema apply: {} -> {}",
            CATALOG,
            base_catalog_items,
            schema_db.catalog_items(CATALOG).len()
        ));
    }
    report.pass(
        "h)",
        &format!(
            "full apply rewrote CONFIG ({} -> {} objects, {} added) and reloads: {} attr, {} form, module, register present",
            base_config.objects.len(),
            schema_config.objects.len(),
            schema_report.migration.added_objects.len(),
            currency_def.attributes.len(),
            currency_def.forms.len()
        ),
    );

    // Launch enterprise on the reloaded copy, create data in old and new
    // objects, post a document with register movements, save and reload.
    let mut schema_session = Session::with_db(schema_db);
    schema_session
        .begin_catalog_item("Валюты", None)
        .map_err(|e| format!("opening a currency item: {}", e))?;
    schema_session
        .item_set_field("Наименование", Value::String("Доллар".into()))
        .map_err(|e| format!("setting the currency name: {}", e))?;
    let currency_code = schema_session
        .write_item_and_close()
        .map_err(|e| format!("writing the currency item: {}", e))?;
    let (saved_code, saved_number) = create_enterprise_data(&mut schema_session)?;
    let saved_copy = dir.0.join("schema-saved.1CD");
    persist::save_to_cd1(&schema_session.db, &schema_file, &saved_copy)
        .map_err(|e| format!("saving the schema copy: {}", e))?;
    let saved_file = Cd1File::open(&saved_copy)
        .map_err(|e| format!("opening the saved schema copy: {}", e))?;
    let saved_config = remove_1c::meta::loader::load_configuration(&saved_file)
        .map_err(|e| format!("loading the saved schema CONFIG: {}", e))?;
    if saved_config.object("Валюты").is_none() {
        return Err("saved schema copy lost the added catalog in CONFIG".to_string());
    }
    let saved_db = persist::load_from_cd1(&saved_file)
        .map_err(|e| format!("reloading the saved schema copy: {}", e))?
        .1;
    let detail = check_saved_data(&saved_db, &saved_code, &saved_number)?;
    if saved_db.catalog_item("Валюты", &currency_code).is_none() {
        return Err("currency item did not survive the schema copy reload".to_string());
    }
    let saved_item_ref = Ref::new(CATALOG, &saved_code);
    let saved_registrar = Ref::new(DOCUMENT, &saved_number);
    let movement_detail = check_register_movements(
        &saved_db,
        REGISTER,
        &saved_registrar,
        "Номенклатура",
        &Value::Ref(saved_item_ref),
        "Количество",
        NEW_ITEM_QTY,
    )?;
    let _second_session = Session::with_db(saved_db);
    report.pass(
        "h)",
        &format!(
            "enterprise on the rewritten copy: {}, currency item survived, {}",
            detail, movement_detail
        ),
    );

    // The source copy is only ever read.
    let after_bytes =
        fs::read(&source).map_err(|e| format!("reading {}: {}", source.display(), e))?;
    if after_bytes != source_bytes {
        return Err("the source infobase copy was modified".to_string());
    }
    report.pass("guard", "the source infobase copy is unchanged");

    Ok(())
}

fn plural(count: usize, word: &str) -> String {
    format!("{} {}{}", count, word, if count == 1 { "" } else { "s" })
}

fn main() {
    let mut report = Report::default();
    let result = run(&mut report);
    if let Err(err) = &result {
        println!("cycle aborted: {}", err);
    }
    println!();
    println!(
        "Summary: {} passed, {} failed",
        report.passed, report.failed
    );
    for note in &report.notes {
        println!("NOTE {}", note);
    }
    let failed = report.failed > 0 || result.is_err();
    println!("RESULT: {}", if failed { "FAIL" } else { "PASS" });
    std::process::exit(if failed { 1 } else { 0 });
}

// ---------------------------------------------------------------------------
// Tests of the helpers
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use remove_1c::core::Movement;
    use remove_1c::designer::model::{CatalogDef, DocumentDef};
    use std::collections::BTreeMap;

    fn catalog(name: &str, attrs: &[&str]) -> CatalogDef {
        let mut catalog = CatalogDef {
            name: name.into(),
            synonym: name.into(),
            module: String::new(),
            attributes: Vec::new(),
            tabular_sections: Vec::new(),
            forms: Vec::new(),
            code_length: 0,
        };
        for attr in attrs {
            catalog.attributes.push(AttrDef::new(
                *attr,
                *attr,
                TypeDef::String,
            ));
        }
        catalog
    }

    fn document(name: &str, section: &str, attrs: &[&str]) -> DocumentDef {
        let mut tabular = TabularDef::new(section, section);
        for attr in attrs {
            tabular
                .attributes
                .push(AttrDef::new(*attr, *attr, TypeDef::String));
        }
        DocumentDef {
            name: name.into(),
            synonym: name.into(),
            module: String::new(),
            attributes: Vec::new(),
            tabular_sections: vec![tabular],
            forms: Vec::new(),
            posting: true,
            number_length: 0,
            number_auto: false,
            number_periodicity: Default::default(),
        }
    }

    #[test]
    fn merge_keeps_base_attributes_and_adds_project_ones() {
        let mut base = ConfigModel::new("База", "База");
        base.catalogs.push(catalog("Справочник", &["Код"]));
        let mut project = ConfigModel::new("Проект", "Проект");
        project
            .catalogs
            .push(catalog("Справочник", &["Код", "Новое"]));

        let merged = merge_models(&base, &project);
        let attrs: Vec<&str> = merged.catalogs[0]
            .attributes
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(attrs, ["Код", "Новое"]);
    }

    #[test]
    fn merge_does_not_duplicate_tabular_attributes() {
        let mut base = ConfigModel::new("База", "База");
        base.documents.push(document("Док", "Строки", &["Товар"]));
        let mut project = ConfigModel::new("Проект", "Проект");
        project
            .documents
            .push(document("Док", "Строки", &["Товар", "Цена"]));

        let merged = merge_models(&base, &project);
        assert_eq!(merged.documents.len(), 1);
        let attrs: Vec<&str> = merged.documents[0].tabular_sections[0]
            .attributes
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(attrs, ["Товар", "Цена"]);
    }

    #[test]
    fn merge_adds_missing_objects() {
        let mut base = ConfigModel::new("База", "База");
        base.catalogs.push(catalog("Старый", &[]));
        let mut project = ConfigModel::new("Проект", "Проект");
        project.catalogs.push(catalog("Новый", &[]));
        project.documents.push(document("Док", "Строки", &[]));

        let merged = merge_models(&base, &project);
        assert_eq!(merged.catalogs.len(), 2);
        assert_eq!(merged.documents.len(), 1);
    }

    #[test]
    fn merge_adds_a_register_only_once() {
        let mut base = ConfigModel::new("База", "База");
        base.add_accumulation_register("Остатки", "Остатки", AccKind::Balances)
            .unwrap();
        let mut project = ConfigModel::new("Проект", "Проект");
        project
            .add_accumulation_register("Остатки", "Остатки", AccKind::Turnovers)
            .unwrap();
        project
            .add_accumulation_register("Новый", "Новый", AccKind::Balances)
            .unwrap();

        let merged = merge_models(&base, &project);
        assert_eq!(merged.accumulation_registers.len(), 2);
        // The base definition is kept.
        assert_eq!(merged.accumulation_registers[0].kind, AccKind::Balances);
    }

    #[test]
    fn object_has_attribute_checks_own_and_tabular_attributes() {
        let mut model = ConfigModel::new("Тест", "Тест");
        model.add_catalog("С", "С").unwrap();
        model
            .add_attribute(
                &remove_1c::designer::ObjectRef::catalog("С"),
                AttrDef::new("Свой", "Свой", TypeDef::String),
            )
            .unwrap();
        model.add_document("Д", "Д").unwrap();
        model
            .add_tabular_section(
                &remove_1c::designer::ObjectRef::document("Д"),
                TabularDef::new("Т", "Т"),
            )
            .unwrap();
        model
            .add_tabular_attribute(
                &remove_1c::designer::ObjectRef::document("Д"),
                "Т",
                AttrDef::new("Колонка", "Колонка", TypeDef::String),
            )
            .unwrap();
        let config = model.to_configuration();

        assert!(object_has_attribute(&config, "С", "Свой"));
        assert!(object_has_attribute(&config, "Д", "Колонка"));
        assert!(!object_has_attribute(&config, "С", "Колонка"));
        assert!(!object_has_attribute(&config, "Нет", "Свой"));
    }

    fn base_with_two_objects() -> meta::Configuration {
        let mut model = ConfigModel::new("База", "База");
        model.add_catalog("Старый", "Старый").unwrap();
        model.add_document("Документ", "Документ").unwrap();
        model.to_configuration()
    }

    #[test]
    fn base_only_objects_are_counted_as_kept() {
        let base = base_with_two_objects();
        let modeled = ConfigModel::new("Проект", "Проект").to_configuration();
        assert_eq!(check_base_objects_kept(&base, &base, &modeled).unwrap(), 2);
    }

    #[test]
    fn base_only_check_detects_removed_and_changed_objects() {
        let base = base_with_two_objects();
        let modeled = ConfigModel::new("Проект", "Проект").to_configuration();

        let mut removed = base.clone();
        removed.objects.retain(|o| o.name != "Старый");
        let err = check_base_objects_kept(&base, &removed, &modeled).unwrap_err();
        assert!(err.contains("Старый") && err.contains("removed"), "{}", err);

        let mut changed = base.clone();
        changed
            .objects
            .iter_mut()
            .find(|o| o.name == "Документ")
            .unwrap()
            .synonym = "Другой".into();
        let err = check_base_objects_kept(&base, &changed, &modeled).unwrap_err();
        assert!(err.contains("Документ") && err.contains("changed"), "{}", err);
    }

    #[test]
    fn modeled_objects_are_not_counted_as_kept() {
        let base = base_with_two_objects();
        let mut model = ConfigModel::new("Проект", "Проект");
        model.add_catalog("Старый", "Старый").unwrap();
        let modeled = model.to_configuration();
        assert_eq!(check_base_objects_kept(&base, &base, &modeled).unwrap(), 1);
    }

    #[test]
    fn config_check_accepts_model_synonyms() {
        let mut model = ConfigModel::new("Проект", "Проект");
        model.add_catalog("Справочник", "Синоним справочника").unwrap();
        model.add_document("Документ", "Синоним документа").unwrap();
        let config = model.to_configuration();
        assert_eq!(check_config_matches_model(&config, &model).unwrap(), 2);
    }

    #[test]
    fn config_check_detects_synonym_differences() {
        let mut model = ConfigModel::new("Проект", "Проект");
        model.add_catalog("Справочник", "Синоним справочника").unwrap();
        let config = model.to_configuration();

        let mut wrong_config = config.clone();
        wrong_config.synonym = "Другой".into();
        let err = check_config_matches_model(&wrong_config, &model).unwrap_err();
        assert!(err.contains("configuration synonym"), "{}", err);

        let mut wrong_object = config.clone();
        wrong_object.objects[0].synonym = "Другой".into();
        let err = check_config_matches_model(&wrong_object, &model).unwrap_err();
        assert!(err.contains("Справочник"), "{}", err);

        let mut missing = config;
        missing.objects.clear();
        let err = check_config_matches_model(&missing, &model).unwrap_err();
        assert!(err.contains("missing"), "{}", err);
    }

    #[test]
    fn check_saved_data_reports_missing_records() {
        let config = remove_1c::meta::demo::demo_configuration();
        let mut db = Db::new(config);
        let item = db
            .create_catalog_item(CATALOG, "", NEW_ITEM_NAME)
            .unwrap();
        let mut doc = db.new_document(DOCUMENT).unwrap();
        doc.posted = true;
        doc.written = true;
        let mut row = remove_1c::core::TabularRow::new();
        row.insert("Количество".into(), Value::Number(NEW_ITEM_QTY));
        doc.tabular_rows_mut(TABULAR).push(row);
        let number = db.save_document(DOCUMENT, doc).unwrap();

        let detail = check_saved_data(&db, &item.key, &number).unwrap();
        assert!(detail.contains(&number));

        let err = check_saved_data(&db, "000000999", &number).unwrap_err();
        assert!(err.contains("missing after reload"), "{}", err);
    }

    fn db_with_movement(registrar: &Ref, dimension: Value, quantity: f64) -> Db {
        let mut db = Db::new(remove_1c::meta::demo::demo_configuration());
        db.registers
            .entry(REGISTER.into())
            .or_default()
            .push(Movement {
                registrar: registrar.clone(),
                dims: BTreeMap::from([("Номенклатура".into(), dimension)]),
                resources: BTreeMap::from([("Количество".into(), quantity)]),
                record_kind: 0.0,
            });
        db
    }

    #[test]
    fn register_movement_check_accepts_a_matching_row() {
        let registrar = Ref::new(DOCUMENT, "000000003");
        let item = Ref::new(CATALOG, "000000003");
        let db = db_with_movement(&registrar, Value::Ref(item.clone()), NEW_ITEM_QTY);

        let detail = check_register_movements(
            &db,
            REGISTER,
            &registrar,
            "Номенклатура",
            &Value::Ref(item),
            "Количество",
            NEW_ITEM_QTY,
        )
        .unwrap();
        assert!(detail.contains(&registrar.to_string()), "{}", detail);
        assert!(detail.contains("1 row"), "{}", detail);
    }

    #[test]
    fn register_movement_check_rejects_mismatches() {
        let registrar = Ref::new(DOCUMENT, "000000003");
        let item = Ref::new(CATALOG, "000000003");
        let db = db_with_movement(&registrar, Value::Ref(item.clone()), NEW_ITEM_QTY);

        let err = check_register_movements(
            &db,
            REGISTER,
            &Ref::new(DOCUMENT, "000000004"),
            "Номенклатура",
            &Value::Ref(item.clone()),
            "Количество",
            NEW_ITEM_QTY,
        )
        .unwrap_err();
        assert!(err.contains("registrar"), "{}", err);

        let err = check_register_movements(
            &db,
            REGISTER,
            &registrar,
            "Номенклатура",
            &Value::Ref(Ref::new(CATALOG, "000000999")),
            "Количество",
            NEW_ITEM_QTY,
        )
        .unwrap_err();
        assert!(err.contains("dimension"), "{}", err);

        let err = check_register_movements(
            &db,
            REGISTER,
            &registrar,
            "Номенклатура",
            &Value::Ref(item),
            "Количество",
            5.0,
        )
        .unwrap_err();
        assert!(err.contains("resource"), "{}", err);
    }

    #[test]
    fn register_movement_check_rejects_duplicate_or_missing_rows() {
        let registrar = Ref::new(DOCUMENT, "000000003");
        let item = Ref::new(CATALOG, "000000003");
        let mut db = db_with_movement(&registrar, Value::Ref(item.clone()), NEW_ITEM_QTY);

        let duplicate = db.registers.get(REGISTER).unwrap()[0].clone();
        db.registers.get_mut(REGISTER).unwrap().push(duplicate);
        let err = check_register_movements(
            &db,
            REGISTER,
            &registrar,
            "Номенклатура",
            &Value::Ref(item.clone()),
            "Количество",
            NEW_ITEM_QTY,
        )
        .unwrap_err();
        assert!(err.contains("2 rows"), "{}", err);

        db.registers.get_mut(REGISTER).unwrap().clear();
        let err = check_register_movements(
            &db,
            REGISTER,
            &registrar,
            "Номенклатура",
            &Value::Ref(item),
            "Количество",
            NEW_ITEM_QTY,
        )
        .unwrap_err();
        assert!(err.contains("0 rows"), "{}", err);
    }
}
