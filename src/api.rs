//! Headless HTTP API session built on `core::Db` + `forms::runtime` forms.
//!
//! The JSON contract mirrors the legacy `app::state_json` shape, but state is
//! held in `Session` (Db + optional `ListForm`/`ItemForm`) instead of `Ent`.

use crate::app::{jesc, num, parse_num};
use crate::apply_config::{self, ApplyError, ApplyReport};
use crate::core::{Db, DocumentObject, PostingRule, RowMap, TabularRow, Value};
use crate::designer::{diff_model_against_db, ConfigDiff, ConfigModel, DiffEntry};
use crate::forms::{ItemForm, ListForm};
use crate::meta::demo::demo_configuration;
use crate::meta::rights::{Right, RightsManager};
use crate::meta::{MetadataObject, ObjectKind};
use crate::storage::Cd1File;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const DOC_OBJECT: &str = "Заказы";
const TABULAR_SECTION: &str = "Товары";
const DEFAULT_SECTIONS: [&str; 6] = [
    "Номенклатура",
    "Заказы",
    "Журналы документов",
    "Перечисления",
    "Отчеты",
    "РасчетСтоимостиЗаказа",
];

pub struct Session {
    pub db: Db,
    pub list: Option<ListForm>,
    pub item: Option<ItemForm>,
    pub sel_tab: i32,
    pub sections: Vec<String>,
    kind: String,
    title: String,
    /// Source infobase file when the session was opened from a real base
    /// (`Session::open_base`, i.e. `REMOVE1C_BASE`). Needed for write-back.
    source_base: Option<PathBuf>,
    /// When `true`, `db.config` is a placeholder and the real configuration
    /// is leased from an external owner (the HTTP server's shared base) for
    /// the duration of each operation. See [`Session::with_shared_db`].
    shared_config: bool,
    /// Original configuration parked here when a shared-config session
    /// replaces or mutates its configuration (copy-on-write detach).
    stashed_config: Option<crate::meta::Configuration>,
}

/// An empty configuration used as a placeholder while a configuration is
/// moved out of a [`Db`] or leased from a shared base.
pub fn placeholder_configuration() -> crate::meta::Configuration {
    crate::lang::interp::empty_configuration()
}

/// How a designer configuration is applied to a session.
///
/// Parsed from the optional `mode` member of a `/designer/apply` request body:
/// absent (or `"full"`) keeps the original full-synchronization contract,
/// `"merge"` applies the model as a project on top of the base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyMode {
    /// Synchronize the database with the model (removes what it omits).
    Full,
    /// Add or update the model's objects and keep the rest of the base.
    Merge,
}

impl ApplyMode {
    /// Parse the request's `mode` member; `None` means [`ApplyMode::Full`].
    pub fn parse(mode: Option<&str>) -> Result<ApplyMode, String> {
        match mode {
            None | Some("full") => Ok(ApplyMode::Full),
            Some("merge") => Ok(ApplyMode::Merge),
            Some(other) => Err(format!(
                "unknown apply mode '{}': expected 'full' or 'merge'",
                other
            )),
        }
    }

    /// Whether this mode keeps base objects the model does not mention.
    pub fn is_merge(self) -> bool {
        matches!(self, ApplyMode::Merge)
    }
}

fn posting_rule() -> PostingRule {
    PostingRule {
        document: DOC_OBJECT.into(),
        tabular_section: TABULAR_SECTION.into(),
        register: "ОстаткиТоваров".into(),
        dim_map: vec![("Номенклатура".into(), "Номенклатура".into())],
        resource_map: vec![("Количество".into(), "Количество".into())],
    }
}

fn ensure_posting_rule(db: &mut Db) {
    // Only wire the modeled demo movement when the session's configuration
    // actually has the demo document, its tabular columns and the register
    // with the mapped attributes. A custom configuration must not inherit a
    // dangling posting rule for objects it does not contain.
    let demo_objects_exist = matches!(
        db.config.object(DOC_OBJECT),
        Some(doc) if doc.kind == ObjectKind::Document
            && doc
                .tabular_section(TABULAR_SECTION)
                .map(|section| {
                    ["Номенклатура", "Количество"]
                        .iter()
                        .all(|name| section.attribute(name).is_some())
                })
                .unwrap_or(false)
    ) && matches!(
        db.config.object("ОстаткиТоваров"),
        Some(register) if register.kind == ObjectKind::AccumulationRegister
            && ["Номенклатура", "Количество"]
                .iter()
                .all(|name| register.attribute(name).is_some())
    );
    if !demo_objects_exist {
        return;
    }
    let exists = db
        .posting_rules
        .iter()
        .any(|r| r.document == DOC_OBJECT && r.register == "ОстаткиТоваров");
    if !exists {
        db.add_posting_rule(posting_rule());
    }
}

/// Prepare a base database once before sharing it across sessions: ensures
/// the modeled demo posting rule is wired exactly like [`Session::with_db`].
pub fn prepare_shared_base(mut db: Db) -> Db {
    ensure_posting_rule(&mut db);
    db
}

fn same_posting_rule_key(a: &PostingRule, b: &PostingRule) -> bool {
    a.document == b.document
        && a.tabular_section == b.tabular_section
        && a.register == b.register
}

fn posting_rule_still_valid(config: &crate::meta::Configuration, rule: &PostingRule) -> bool {
    matches!(config.object(&rule.document), Some(object) if object.kind == ObjectKind::Document)
        && matches!(config.object(&rule.register), Some(object) if object.kind == ObjectKind::AccumulationRegister)
}

/// Absolute, normalized form of `path` (canonicalizing the part that exists,
/// so a not-yet-created target still compares equal to an existing source).
fn resolve_target_path(path: &Path) -> Result<PathBuf, String> {
    if path.exists() {
        return std::fs::canonicalize(path)
            .map_err(|e| format!("resolving {}: {}", path.display(), e));
    }
    let file = path
        .file_name()
        .ok_or_else(|| format!("invalid target path {}", path.display()))?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = std::fs::canonicalize(parent)
        .map_err(|e| format!("resolving {}: {}", parent.display(), e))?;
    Ok(parent.join(file))
}

/// Compare resolved paths; Windows paths are case-insensitive (Unicode-aware
/// lowercase so non-ASCII file names compare correctly too).
fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// Decodes RLS access-restriction templates from the loaded base's role
/// resources and attaches them to the database automatically.
fn attach_rls_templates_from_cd1(file: &Cd1File, db: &mut Db) {
    let Ok(entries) = crate::meta::loader::load_config_entries(file) else {
        return;
    };
    attach_rls_templates_from_entries(db, &entries);
}

fn attach_rls_templates_from_entries(db: &mut Db, entries: &[crate::storage::dt::DtEntry]) {
    let role_guids = crate::meta::rights::role_guids_from_configuration(&db.config);
    db.apply_rls_templates_from_entries(entries, &role_guids);
}

fn dt_config_entries(path: &Path) -> Result<Vec<crate::storage::dt::DtEntry>, String> {
    let file = std::fs::File::open(path)
        .map_err(|e| format!("{}: {}", path.display(), e))?;
    let sections = crate::storage::dt::DtReader::new(file)?
        .read_folders_with_schema(&["Config"])?;
    Ok(sections
        .folders
        .get("Config")
        .cloned()
        .unwrap_or_default())
}

impl Session {
    /// Fresh session on the modeled demo configuration.
    pub fn new() -> Session {
        Session::with_db(Db::new(demo_configuration()))
    }

    /// Session over a loaded configuration (roles, object rights and decoded
    /// RLS restrictions are wired automatically by [`Db::new`]).
    pub fn from_configuration(config: crate::meta::Configuration) -> Session {
        Session::with_db(Db::new(config))
    }

    /// Session over an existing `Db` (for example loaded from a real 1CD).
    pub fn with_db(mut db: Db) -> Session {
        ensure_posting_rule(&mut db);
        Session {
            db,
            list: None,
            item: None,
            sel_tab: 0,
            sections: DEFAULT_SECTIONS.iter().map(|s| s.to_string()).collect(),
            kind: String::new(),
            title: String::new(),
            source_base: None,
            shared_config: false,
            stashed_config: None,
        }
    }

    /// Session over a forked [`Db`] whose configuration may be leased from a
    /// shared base: the caller must install a real configuration before using
    /// methods that need metadata and take it back afterwards (the HTTP
    /// server does this around every request).
    ///
    /// Unlike [`Session::with_db`] no posting rule is added here, because the
    /// shared base is expected to have been prepared once via
    /// [`prepare_shared_base`].
    pub fn with_shared_db(db: Db) -> Session {
        Session {
            db,
            list: None,
            item: None,
            sel_tab: 0,
            sections: DEFAULT_SECTIONS.iter().map(|s| s.to_string()).collect(),
            kind: String::new(),
            title: String::new(),
            source_base: None,
            shared_config: true,
            stashed_config: None,
        }
    }

    /// Whether this session participates in external/shared configuration
    /// leasing (installed by the HTTP server's base).
    pub fn uses_shared_config(&self) -> bool {
        self.shared_config
    }

    /// Install an externally owned configuration into this session's database
    /// (the configuration is moved in; see [`Session::take_shared_config`]).
    pub fn install_shared_config(&mut self, config: crate::meta::Configuration) {
        self.db.config = config;
    }

    /// Move the currently installed configuration out of the session,
    /// leaving [`placeholder_configuration`] in `db.config`.
    pub fn take_shared_config(&mut self) -> crate::meta::Configuration {
        std::mem::replace(&mut self.db.config, placeholder_configuration())
    }

    /// Park the original configuration before a shared-config session mutates
    /// or replaces it. The server restores the parked original into the
    /// shared base, while this session keeps its own copy.
    fn detach_shared_config(&mut self) {
        if self.shared_config && self.stashed_config.is_none() {
            let working = self.db.config.clone();
            let original = std::mem::replace(&mut self.db.config, working);
            self.stashed_config = Some(original);
            self.shared_config = false;
        }
    }

    /// Marks the session as the owner of its current configuration (stops
    /// external configuration leasing). Used when a session forks its own
    /// configuration from a shared base.
    pub fn mark_config_owned(&mut self) {
        self.shared_config = false;
        self.stashed_config = None;
    }

    /// Original configuration parked when the session detached from the
    /// shared config, if any. The server consumes it to restore the shared
    /// base; the session keeps its own configuration.
    pub fn take_stashed_config(&mut self) -> Option<crate::meta::Configuration> {
        self.stashed_config.take()
    }

    /// Rough memory footprint attributable to this session right now
    /// (copy-on-write maps that were already copied for this session plus its
    /// own configuration, rights and runtime state). Shared base data is not
    /// counted; a placeholder config contributes 0.
    pub fn estimated_memory_bytes(&self) -> u64 {
        self.db.estimated_exclusive_bytes()
    }

    /// Session for running the enterprise client with a designer
    /// configuration: builds the database with
    /// [`apply_config::enterprise_db`] and wraps it like [`Session::with_db`].
    pub fn from_model(model: &ConfigModel) -> Result<Session, ApplyError> {
        Ok(Session::with_db(apply_config::enterprise_db(model)?))
    }

    // ---- Authentication and rights ---------------------------------------

    /// Log in as `user`. Fails with a readable message for an unknown or
    /// disabled user when the configuration defines users.
    ///
    /// If the user has a password configured this fails; use
    /// [`Session::login_with_password`].
    pub fn login(&mut self, user: &str) -> Result<(), String> {
        self.db.authenticate(user).map(|_| ()).map_err(|e| e.to_string())
    }

    /// Log in as `user` with a password. Users without a password log in as
    /// before; users with a stored password require the matching password.
    /// Unknown/disabled users and wrong passwords fail with a readable message
    /// (never echoing the password).
    pub fn login_with_password(&mut self, user: &str, password: &str) -> Result<(), String> {
        self.db
            .authenticate_with_password(user, password)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn logout(&mut self) {
        self.db.logout();
    }

    pub fn current_user(&self) -> Option<&str> {
        self.db.current_user()
    }

    /// Row-level restriction expressions of the current user on `object`.
    pub fn row_restrictions(&self, object: &str) -> Vec<String> {
        self.db.row_restrictions(object)
    }

    /// Sets a session parameter value available to RLS expressions as
    /// `&ИмяПараметра` (case-insensitive name; a leading `&` is allowed).
    pub fn set_session_parameter(&mut self, name: &str, value: Value) {
        self.db.set_session_parameter(name, value);
    }

    /// Current value of a session parameter (case-insensitive lookup).
    pub fn session_parameter(&self, name: &str) -> Option<Value> {
        self.db.session_parameter(name)
    }

    /// All session parameter values (lowercase names).
    pub fn session_parameters(&self) -> &BTreeMap<String, Value> {
        self.db.session_parameters()
    }

    /// Removes a session parameter; returns the previous value when present.
    pub fn remove_session_parameter(&mut self, name: &str) -> Option<Value> {
        self.db.remove_session_parameter(name)
    }

    /// Clears every session parameter.
    pub fn clear_session_parameters(&mut self) {
        self.db.clear_session_parameters();
    }

    /// Catalog items visible to the current session user (RLS-filtered).
    pub fn visible_catalog_items(&self, catalog: &str) -> Vec<&crate::core::CatalogItem> {
        self.db.visible_catalog_items(catalog)
    }

    /// Documents visible to the current session user (RLS-filtered).
    pub fn visible_documents(&self, doc_type: &str) -> Vec<&crate::core::DocumentObject> {
        self.db.visible_documents(doc_type)
    }

    pub fn has_right(&self, object: &str, right: Right) -> bool {
        self.db.has_right(object, right)
    }

    pub fn rights(&self) -> &RightsManager {
        self.db.rights()
    }

    /// Apply a designer configuration to this session's database with
    /// [`apply_config::apply_to_db`].
    ///
    /// The update is atomic: if the model is invalid or the migration would
    /// lose data, the database (and the open forms) are left unchanged and the
    /// error is returned.
    ///
    /// Posting rules are runtime wiring that a [`ConfigModel`] cannot describe
    /// (it models catalogs and documents only), so they are set aside while the
    /// migration runs and kept afterwards only when their document and
    /// accumulation register still exist in the applied configuration. Without
    /// this the migration's posting-rule data-loss guard would refuse every
    /// apply on a session that has the default demo posting rule. On success
    /// the open list/item forms are closed, because they may refer to objects
    /// the update removed or changed.
    pub fn apply_configuration(
        &mut self,
        model: &ConfigModel,
    ) -> Result<ApplyReport, ApplyError> {
        self.detach_shared_config();
        let posting_rules = std::mem::take(&mut self.db.posting_rules);
        match apply_config::apply_to_db(model, &mut self.db) {
            Ok(report) => {
                // Keep base rules that still refer to existing objects, but
                // never override a rule the model itself defined for the same
                // document/section/register (the model wins).
                let mut rules = self.db.posting_rules.clone();
                for rule in posting_rules {
                    if posting_rule_still_valid(&self.db.config, &rule)
                        && !rules.iter().any(|r| same_posting_rule_key(r, &rule))
                    {
                        rules.push(rule);
                    }
                }
                self.db.posting_rules = rules;
                self.go_home();
                Ok(report)
            }
            Err(err) => {
                self.db.posting_rules = posting_rules;
                Err(err)
            }
        }
    }

    /// Apply a designer configuration to this session's database as a project
    /// on top of it with [`apply_config::apply_model_merged`].
    ///
    /// Merge-style counterpart of [`Session::apply_configuration`]: modeled
    /// objects are added or updated while base objects the model does not
    /// mention are kept. Like it, the update is atomic (on error the database
    /// and the open forms are unchanged), posting rules that still refer to an
    /// existing document and register are kept, and the open list/item forms
    /// are closed on success.
    pub fn apply_configuration_merged(
        &mut self,
        model: &ConfigModel,
    ) -> Result<ApplyReport, String> {
        self.detach_shared_config();
        let posting_rules = std::mem::take(&mut self.db.posting_rules);
        match apply_config::apply_model_merged(model, &mut self.db) {
            Ok(report) => {
                // Keep base rules that still refer to existing objects, but
                // never override a rule the model itself defined for the same
                // document/section/register (the model wins).
                let mut rules = self.db.posting_rules.clone();
                for rule in posting_rules {
                    if posting_rule_still_valid(&self.db.config, &rule)
                        && !rules.iter().any(|r| same_posting_rule_key(r, &rule))
                    {
                        rules.push(rule);
                    }
                }
                self.db.posting_rules = rules;
                self.go_home();
                Ok(report)
            }
            Err(err) => {
                self.db.posting_rules = posting_rules;
                Err(err.to_string())
            }
        }
    }

    /// Preview of applying a designer configuration to this session's
    /// database, without changing it.
    ///
    /// [`ApplyMode::Full`] uses
    /// [`crate::designer::diff_model_against_db`]: the model is the complete
    /// configuration, so objects it omits are reported as removed.
    /// [`ApplyMode::Merge`] compares against the configuration a merged apply
    /// would produce (base overlaid with the model): base objects the model
    /// does not mention are kept, so they are not reported, and only the
    /// model's real additions and updates appear.
    ///
    /// The merge target is computed on a scratch copy of the configuration, so
    /// the session (database and open forms) is never changed; an invalid
    /// model is returned as an error instead.
    pub fn preview_configuration_apply(
        &self,
        model: &ConfigModel,
        mode: ApplyMode,
    ) -> Result<ConfigDiff, String> {
        match mode {
            ApplyMode::Full => Ok(diff_model_against_db(model, &self.db)),
            ApplyMode::Merge => merge_preview(&self.db, model),
        }
    }

    // ---- Raw `.dt` tables -------------------------------------------------

    /// Typed raw tables of the source `.dt` dump: every schema table with rows
    /// (including object kinds not modeled yet). Empty for sessions not opened
    /// from a `.dt` dump.
    pub fn raw_tables(&self) -> &crate::core::raw_store::RawTableStore {
        self.db.raw_tables()
    }

    /// One raw table by full name (`Reference53`, `Document56_VT57`) or by the
    /// short schema name of a sub-table (`VT57`).
    pub fn raw_table(&self, name: &str) -> Option<&crate::core::raw_store::RawTable> {
        self.db.raw_table(name)
    }

    // ---- Data snapshots ---------------------------------------------------

    /// Serialize the enterprise data of this session's database to snapshot
    /// text (configuration is not included).
    pub fn data_snapshot(&self) -> Result<String, String> {
        crate::core::snapshot::snapshot_data(&self.db)
    }

    /// Replace the enterprise data of this session's database from snapshot
    /// text. Atomic: on error the database is unchanged.
    pub fn load_data_snapshot(&mut self, text: &str) -> Result<(), String> {
        crate::core::snapshot::apply_snapshot(&mut self.db, text)
    }

    /// Save the session's enterprise data to a snapshot file atomically.
    pub fn save_data_snapshot(&self, path: &Path) -> Result<(), String> {
        crate::core::snapshot::save_snapshot(&self.db, path)
    }

    /// Load snapshot file into the session if it exists. Returns `Ok(true)` if
    /// applied, `Ok(false)` if missing. Streams the file line by line; on a
    /// parse error the session's database is unchanged.
    pub fn load_data_snapshot_file(&mut self, path: &Path) -> Result<bool, String> {
        crate::core::snapshot::load_snapshot_into(path, &mut self.db)
    }

    /// Load a real infobase with the data-driven persistence loader.
    ///
    /// The source path is remembered (canonicalized) so the modified database
    /// can be written back to a copy with [`Session::save_to`].
    pub fn open_base(path: &Path) -> Result<Session, String> {
        let file = Cd1File::open(path).map_err(|e| e.to_string())?;
        let (_config, mut db) =
            crate::core::persist::load_from_cd1(&file).map_err(|e| e.to_string())?;
        attach_rls_templates_from_cd1(&file, &mut db);
        let mut session = Session::with_db(db);
        session.source_base = Some(
            std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
        );
        Ok(session)
    }

    /// Loads only the configuration metadata of a 1CD infobase (no table
    /// rows). Used by the configurator so large file bases open without
    /// scanning every data table.
    pub fn open_base_config(path: &Path) -> Result<Session, String> {
        let file = Cd1File::open(path).map_err(|e| e.to_string())?;
        let config = crate::meta::loader::load_configuration(&file)?;
        let mut db = Db::new(config);
        db.seed_predefined_catalog_items();
        attach_rls_templates_from_cd1(&file, &mut db);
        let mut session = Session::with_db(db);
        session.source_base = Some(
            std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
        );
        Ok(session)
    }

    /// Loads a `.dt` infobase dump (data included) into a session.
    pub fn open_dt(path: &Path) -> Result<Session, String> {
        let mut file = std::fs::File::open(path)
            .map_err(|e| format!("{}: {}", path.display(), e))?;
        let (_config, mut db, _tables) = crate::meta::loader::load_dt_database(&mut file)?;
        if let Ok(entries) = dt_config_entries(path) {
            attach_rls_templates_from_entries(&mut db, &entries);
        }
        Ok(Session::with_db(db))
    }

    /// Loads only the configuration metadata of a `.dt` infobase dump (no
    /// table rows). Used by the configurator to open large accounting dumps
    /// quickly.
    pub fn open_dt_config(path: &Path) -> Result<Session, String> {
        let mut file = std::fs::File::open(path)
            .map_err(|e| format!("{}: {}", path.display(), e))?;
        let plans = crate::meta::loader::load_dt_plans(&mut file)?;
        let mut db = Db::new(plans.config);
        db.seed_predefined_catalog_items();
        if let Ok(entries) = dt_config_entries(path) {
            attach_rls_templates_from_entries(&mut db, &entries);
        }
        Ok(Session::with_db(db))
    }

    /// Loads a `.cf` configuration file (configuration metadata only; `.cf`
    /// does not contain infobase rows) into a session with empty data.
    pub fn open_cf(path: &Path) -> Result<Session, String> {
        let config = crate::meta::loader::load_configuration_from_cf(path)?;
        let mut db = Db::new(config);
        db.seed_predefined_catalog_items();
        if let Ok(entries) = crate::meta::loader::load_cf_entries(path) {
            let entries: Vec<crate::storage::dt::DtEntry> = entries
                .into_iter()
                .map(|(name, data)| crate::storage::dt::DtEntry { name, data })
                .collect();
            attach_rls_templates_from_entries(&mut db, &entries);
        }
        Ok(Session::with_db(db))
    }

    /// Alias for [`Session::open_cf`]: open a `.cf` file as configuration
    /// metadata only.
    pub fn open_cf_config(path: &Path) -> Result<Session, String> {
        Session::open_cf(path)
    }

    /// Source infobase file this session was opened from, if any.
    pub fn source_base(&self) -> Option<&Path> {
        self.source_base.as_deref()
    }

    /// Remember `path` as the source infobase of this session.
    ///
    /// Used by the headless server to attach the `REMOVE1C_BASE` file to the
    /// sessions it builds from a base snapshot, so configuration export and
    /// write-back have something to read from and copy.
    pub fn set_source_base(&mut self, path: impl Into<PathBuf>) {
        self.source_base = Some(path.into());
    }

    /// Write the current database into a copy of the source infobase at
    /// `target`, using the existing `core::persist` writer. Missing parent
    /// directories of `target` are created.
    ///
    /// The source infobase itself is never modified: when `target` resolves to
    /// the same file the call is refused. A session opened without a real base
    /// (`Session::new` / `Session::with_db`) has nothing to write back into and
    /// returns an error.
    pub fn save_to(&self, target: impl AsRef<Path>) -> Result<(), String> {
        let source = self.source_base.as_deref().ok_or_else(|| {
            "no source infobase: open the session from a real base \
             (Session::open_base / REMOVE1C_BASE) before saving"
                .to_string()
        })?;
        let target = target.as_ref();
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("creating {}: {}", parent.display(), e))?;
            }
        }
        let target_resolved = resolve_target_path(target)?;
        let source_resolved = resolve_target_path(source)?;
        if same_path(&source_resolved, &target_resolved) {
            return Err(format!(
                "refusing to overwrite the source infobase {}: choose a copy target",
                source.display()
            ));
        }
        crate::core::persist::save_database_copy(&self.db, source, target)
            .map_err(|e| e.to_string())
    }

    /// Convenience: save a copy of the base into `dir` under the source file
    /// name (e.g. `1Cv8.1CD`), creating the directory if needed. Returns the
    /// written path. Refused (like [`Session::save_to`]) if that path is the
    /// source infobase itself.
    pub fn save_copy_to_dir(&self, dir: impl AsRef<Path>) -> Result<PathBuf, String> {
        let source = self.source_base.as_deref().ok_or_else(|| {
            "no source infobase: open the session from a real base \
             (Session::open_base / REMOVE1C_BASE) before saving"
                .to_string()
        })?;
        let dir = dir.as_ref();
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("creating {}: {}", dir.display(), e))?;
        let name = source
            .file_name()
            .ok_or_else(|| format!("source infobase has no file name: {}", source.display()))?;
        let target = dir.join(name);
        self.save_to(&target)?;
        Ok(target)
    }

    /// Editable CONFIG metadata bundle of the source infobase, in the text
    /// format of [`crate::core::persist::configuration_text_from_cd1`]
    /// (`#CONFIG-BUNDLE 1` banner, one `#FILE`/`#DATA` pair per metadata file).
    ///
    /// A session opened without a real base (`Session::new` /
    /// `Session::with_db`) has no CONFIG stream to export and returns an
    /// error, like [`Session::save_to`].
    pub fn configuration_bundle(&self) -> Result<String, String> {
        let source = self.source_base.as_deref().ok_or_else(|| {
            "no source infobase: open the session from a real base \
             (Session::open_base / REMOVE1C_BASE) before exporting the configuration"
                .to_string()
        })?;
        crate::core::persist::configuration_text_from_cd1(source).map_err(|e| e.to_string())
    }

    /// Write an edited CONFIG bundle (as returned by
    /// [`Session::configuration_bundle`]) into a copy of the source infobase
    /// at `target`, using
    /// [`crate::core::persist::save_configuration_to_copy`]. Missing parent
    /// directories of `target` are created.
    ///
    /// Like [`Session::save_to`], the source infobase itself is never
    /// modified: a `target` that resolves to the source file is refused, and a
    /// session without a real base returns an error.
    pub fn save_configuration_bundle(&self, target: &Path, text: &str) -> Result<(), String> {
        let source = self.source_base.as_deref().ok_or_else(|| {
            "no source infobase: open the session from a real base \
             (Session::open_base / REMOVE1C_BASE) before saving the configuration"
                .to_string()
        })?;
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("creating {}: {}", parent.display(), e))?;
            }
        }
        let target_resolved = resolve_target_path(target)?;
        let source_resolved = resolve_target_path(source)?;
        if same_path(&source_resolved, &target_resolved) {
            return Err(format!(
                "refusing to overwrite the source infobase {}: choose a copy target",
                source.display()
            ));
        }
        crate::core::persist::save_configuration_to_copy(source, target, text)
            .map_err(|e| e.to_string())
    }

    /// Effective UI kind for the session (`""`, `docList`, `docItem`,
    /// `catalogList`, `catalogItem`), derived from item/list state.
    pub fn kind(&self) -> &str {
        if let Some(item) = &self.item {
            return match item.model.object_kind {
                ObjectKind::Catalog => "catalogItem",
                ObjectKind::Document => "docItem",
                _ => self.kind.as_str(),
            };
        }
        self.kind.as_str()
    }

    /// Current form title; document item forms include the dirty ` *` marker.
    pub fn title(&self) -> String {
        if let Some(item) = &self.item {
            if item.model.object_kind == ObjectKind::Document {
                return item.title();
            }
            return self.title.clone();
        }
        self.title.clone()
    }

    pub fn go_home(&mut self) {
        self.sel_tab = 0;
        self.item = None;
        self.list = None;
        self.kind.clear();
        self.title.clear();
    }

    /// Open an existing document by its business number/key (not fragile
    /// filtered row index).
    pub fn open_doc_by_key(&mut self, key: &str) -> Result<(), String> {
        let item = ItemForm::open_document(&self.db, DOC_OBJECT, key)
            .map_err(|e| e.to_string())?;
        self.item = Some(item);
        self.kind = "docItem".into();
        self.title = DOC_OBJECT.into();
        Ok(())
    }

    /// Begin editing a catalog item (new if `code` is None).
    pub fn begin_catalog_item(&mut self, catalog: &str, code: Option<&str>) -> Result<(), String> {
        let item = match code {
            Some(code) => ItemForm::open_catalog(&self.db, catalog, code),
            None => ItemForm::new_catalog(&self.db, catalog),
        }
        .map_err(|e| e.to_string())?;
        self.item = Some(item);
        self.kind = "catalogItem".into();
        self.title = catalog.to_string();
        Ok(())
    }

    pub fn item_number(&self) -> String {
        self.item
            .as_ref()
            .map(|i| i.number.clone())
            .unwrap_or_default()
    }

    pub fn item_date(&self) -> String {
        self.item
            .as_ref()
            .map(|i| i.date.clone())
            .unwrap_or_default()
    }

    pub fn item_set_field(&mut self, name: &str, value: Value) -> Result<(), String> {
        match self.item.as_mut() {
            Some(item) => item.set_field(name, value).map_err(|e| e.to_string()),
            None => Err("no open item".into()),
        }
    }

    pub fn item_add_row(&mut self, section: &str) -> Result<usize, String> {
        match self.item.as_mut() {
            Some(item) => item.add_table_row(section).map_err(|e| e.to_string()),
            None => Err("no open item".into()),
        }
    }

    pub fn item_set_cell(
        &mut self,
        section: &str,
        row: usize,
        col: &str,
        value: Value,
    ) -> Result<(), String> {
        match self.item.as_mut() {
            Some(item) => item
                .set_cell(section, row, col, value)
                .map_err(|e| e.to_string()),
            None => Err("no open item".into()),
        }
    }

    pub fn item_run_change_handlers(&mut self, candidates: &[String]) -> Result<usize, String> {
        let Some(item) = self.item.as_mut() else {
            return Ok(0);
        };
        let db = &mut self.db;
        item.run_change_handlers(db, candidates)
            .map_err(|e| e.to_string())
    }

    pub fn write_item(&mut self) -> Result<(), String> {
        let item = self.item.as_mut().ok_or_else(|| "no open item".to_string())?;
        item.write(&mut self.db).map_err(|e| e.to_string())
    }

    pub fn post_item(&mut self) -> Result<(), String> {
        let item = self.item.as_mut().ok_or_else(|| "no open item".to_string())?;
        item.post(&mut self.db).map_err(|e| e.to_string())
    }

    fn close_item_refresh_list(&mut self) {
        let saved = self
            .item
            .as_ref()
            .map(|i| (i.object.clone(), i.model.object_kind.clone()));
        self.item = None;
        if let Some((object, object_kind)) = saved {
            self.list = ListForm::open(&self.db, &object).ok();
            self.kind = match object_kind {
                ObjectKind::Document => "docList",
                ObjectKind::Catalog => "catalogList",
                _ => self.kind.as_str(),
            }
            .to_string();
            self.title = object;
        }
    }

    pub fn write_item_and_close(&mut self) -> Result<String, String> {
        let key = {
            let item = self.item.as_mut().ok_or_else(|| "no open item".to_string())?;
            item.write(&mut self.db).map_err(|e| e.to_string())?;
            let key = item.number.clone();
            item.close();
            key
        };
        self.close_item_refresh_list();
        Ok(key)
    }

    pub fn post_item_and_close(&mut self) -> Result<String, String> {
        let key = {
            let item = self.item.as_mut().ok_or_else(|| "no open item".to_string())?;
            item.post_and_close(&mut self.db).map_err(|e| e.to_string())?;
            item.number.clone()
        };
        self.close_item_refresh_list();
        Ok(key)
    }

    /// Discard current item edits and return to the refreshed list.
    pub fn close_item_without_save(&mut self) {
        self.close_item_refresh_list();
    }

    /// Seed the modeled GUI demo data (same rows as the legacy REMOVE1C_SEED=1
    /// block) and open the Заказы document list.
    pub fn seed_gui_demo(&mut self) {
        let _ = self
            .db
            .create_catalog_item("Номенклатура", "000000001", "Демо-товар");
        let _ = self
            .db
            .create_catalog_item("Номенклатура", "000000002", "ДТест-товар");
        self.db.set_next_catalog_code("Номенклатура", 3);
        let mkrow = || -> TabularRow {
            let mut row = TabularRow::new();
            row.insert("Номенклатура".into(), Value::String("Демо-товар".into()));
            row.insert("Цена".into(), Value::Number(100.0));
            row.insert("Количество".into(), Value::Number(2.0));
            row.insert("Скидка".into(), Value::Number(10.0));
            row.insert("Сумма".into(), Value::Number(180.0));
            row
        };
        let docs = [
            ("00000001", "15.12.2026 13:19:13", true),
            ("00000002", "15.12.2026 13:28:38", false),
        ];
        for (number, date, posted) in docs {
            let mut tabular = RowMap::new();
            tabular.insert("Товары".to_string(), vec![mkrow()]);
            let doc = DocumentObject {
                number: number.to_string(),
                date: date.to_string(),
                posted,
                written: true,
                marked: false,
                attrs: RowMap::new(),
                tabular,
            };
            let _ = self.db.save_document(DOC_OBJECT, doc);
        }
        self.db.set_next_document_number(DOC_OBJECT, 3);
        let _ = self.apply_op("enterprise.openSection", "", DOC_OBJECT);
    }

    /// Apply one enterprise action; returns `(ok, detail)`.
    pub fn apply_op(&mut self, op: &str, text: &str, path: &str) -> (bool, String) {
        match op {
            "enterprise.open" => {
                let mut fresh = Session::new();
                if self.shared_config {
                    fresh.stashed_config =
                        Some(std::mem::replace(&mut self.db.config, placeholder_configuration()));
                }
                *self = fresh;
                (true, "enterprise-opened".into())
            }
            "enterprise.openSection" => {
                self.item = None;
                self.sel_tab = 1;
                if path == DOC_OBJECT {
                    match ListForm::open(&self.db, DOC_OBJECT) {
                        Ok(list) => {
                            self.list = Some(list);
                            self.kind = "docList".into();
                            self.title = DOC_OBJECT.into();
                            (true, format!("form docList {}", path))
                        }
                        Err(e) => {
                            self.list = None;
                            (false, e.to_string())
                        }
                    }
                } else {
                    match ListForm::open(&self.db, path) {
                        Ok(list) => {
                            self.list = Some(list);
                            self.kind = "catalogList".into();
                            self.title = path.into();
                            (true, format!("form catalogList {}", path))
                        }
                        Err(e) => {
                            let denied = matches!(
                                &e,
                                crate::forms::FormError::Db(
                                    crate::core::DbError::PermissionDenied { .. }
                                )
                            );
                            self.list = None;
                            if denied {
                                (false, e.to_string())
                            } else {
                                self.kind = "catalogList".into();
                                self.title = path.into();
                                (true, format!("form catalogList {}", path))
                            }
                        }
                    }
                }
            }
            "enterprise.createDoc" => match ItemForm::new_document(&self.db, DOC_OBJECT) {
                Ok(form) => {
                    self.item = Some(form);
                    self.kind = "docItem".into();
                    self.title = DOC_OBJECT.into();
                    (true, "doc-create".into())
                }
                Err(e) => (false, e.to_string()),
            },
            "enterprise.docAddLine" => match self.item.as_mut() {
                Some(item) => match item.add_table_row(TABULAR_SECTION) {
                    Ok(_) => (true, "doc-line-added".into()),
                    Err(e) => (false, e.to_string()),
                },
                None => (false, "no open document".into()),
            },
            "enterprise.docSetLine" => {
                let Some(item) = self.item.as_mut() else {
                    return (false, "no open document".into());
                };
                let parsed = text.split_once('=').and_then(|(left, value)| {
                    let (idx_s, field) = left.split_once(':')?;
                    let idx = idx_s.trim().parse::<usize>().ok()?;
                    Some((idx, field.to_string(), value))
                });
                let Some((idx, field, value)) = parsed else {
                    return (false, format!("bad docSetLine text {}", text));
                };
                // Legacy pushes a row when idx is beyond the end; extend until idx exists.
                while item.table_rows(TABULAR_SECTION).len() <= idx {
                    if let Err(e) = item.add_table_row(TABULAR_SECTION) {
                        return (false, e.to_string());
                    }
                }
                let (col, cell_value) = match field.as_str() {
                    "nom" => ("Номенклатура", Value::String(value.to_string())),
                    "price" => ("Цена", Value::Number(parse_num(value))),
                    "qty" => ("Количество", Value::Number(parse_num(value))),
                    "discount" => ("Скидка", Value::Number(parse_num(value))),
                    "sum" => ("Сумма", Value::Number(parse_num(value))),
                    _ => return (true, "doc-line-set".into()),
                };
                if let Err(e) = item.set_cell(TABULAR_SECTION, idx, col, cell_value) {
                    return (false, e.to_string());
                }
                item.dirty = true;
                (true, "doc-line-set".into())
            }
            "enterprise.docPostClose" => {
                let number = match self.item.as_mut() {
                    Some(item) => {
                        if let Err(e) = item.post_and_close(&mut self.db) {
                            return (false, e.to_string());
                        }
                        item.number.clone()
                    }
                    None => return (false, "no open document".into()),
                };
                self.item = None;
                self.refresh_doc_list();
                self.kind = "docList".into();
                self.title = DOC_OBJECT.into();
                (true, format!("posted {}", number))
            }
            "enterprise.docWriteClose" => {
                let number = match self.item.as_mut() {
                    Some(item) => {
                        if let Err(e) = item.write(&mut self.db) {
                            return (false, e.to_string());
                        }
                        item.close();
                        item.number.clone()
                    }
                    None => return (false, "no open document".into()),
                };
                self.item = None;
                self.refresh_doc_list();
                self.kind = "docList".into();
                self.title = DOC_OBJECT.into();
                (true, format!("written {}", number))
            }
            "enterprise.docPost" => match self.item.as_mut() {
                Some(item) => match item.post(&mut self.db) {
                    Ok(()) => (true, "posted".into()),
                    Err(e) => (false, e.to_string()),
                },
                None => (false, "no open document".into()),
            },
            "enterprise.docWrite" => match self.item.as_mut() {
                Some(item) => match item.write(&mut self.db) {
                    Ok(()) => (true, "written".into()),
                    Err(e) => (false, e.to_string()),
                },
                None => (false, "no open document".into()),
            },
            "enterprise.docPostList" => {
                let Some(list) = self.list.as_mut() else {
                    return (false, "no document list".into());
                };
                if list.object_kind != ObjectKind::Document {
                    return (false, "no document list".into());
                }
                if list.rows.is_empty() {
                    return (true, "posted-from-list".into());
                }
                let last = list.rows.len() - 1;
                list.select(last);
                match list.post_selected(&mut self.db) {
                    Ok(()) => (true, "posted-from-list".into()),
                    Err(e) => (false, e.to_string()),
                }
            }
            "enterprise.openDoc" => {
                let idx: usize = text.trim().parse().unwrap_or(0);
                let Some(list) = self.list.as_ref() else {
                    return (false, "no such doc row".into());
                };
                if list.object_kind != ObjectKind::Document || idx >= list.rows.len() {
                    return (false, "no such doc row".into());
                }
                let key = list.rows[idx].key.clone();
                match ItemForm::open_document(&self.db, DOC_OBJECT, &key) {
                    Ok(item) => {
                        let number = item.number.clone();
                        self.item = Some(item);
                        self.kind = "docItem".into();
                        self.title = DOC_OBJECT.into();
                        (true, format!("opened {}", number))
                    }
                    Err(e) => (false, e.to_string()),
                }
            }
            _ => (false, format!("unknown op {}", op)),
        }
    }

    fn refresh_doc_list(&mut self) {
        self.list = ListForm::open(&self.db, DOC_OBJECT).ok();
    }

    /// Full `/state` JSON for this session.
    pub fn state_json(&self) -> String {
        let mut s = String::from(
            "{\"ok\":true,\"app\":\"1c-clone-rust\",\"mode\":\"headless-skeleton\",\"enterprise\":{\"form\":{",
        );
        let form_kind = if self.item.is_some() {
            "docItem"
        } else {
            self.kind.as_str()
        };
        let title = if let Some(item) = &self.item {
            item.title()
        } else {
            self.title.clone()
        };
        s.push_str(&format!(
            "\"kind\":{},\"title\":{},",
            jesc(form_kind),
            jesc(&title)
        ));
        if form_kind == "docItem" {
            if let Some(item) = &self.item {
                let written = !item.is_new;
                s.push_str(&format!(
                    "\"number\":{},\"date\":{},\"posted\":{},\"written\":{},\"tabular\":\"Товары\",\"columns\":[\"N\",\"Номенклатура\",\"Цена\",\"Количество\",\"Скидка\",\"Сумма\"],\"lines\":[",
                    jesc(&item.number),
                    jesc(&item.date),
                    item.posted,
                    written
                ));
                for (i, row) in item.table_rows(TABULAR_SECTION).iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    let nom = match row.get("Номенклатура") {
                        Some(Value::Ref(r)) => r.key.clone(),
                        Some(Value::String(v)) => v.clone(),
                        Some(Value::Undefined) | Some(Value::Null) | None => String::new(),
                        Some(other) => other.to_1c_string(),
                    };
                    let price = row
                        .get("Цена")
                        .and_then(|v| v.as_number())
                        .unwrap_or(0.0);
                    let qty = row
                        .get("Количество")
                        .and_then(|v| v.as_number())
                        .unwrap_or(0.0);
                    let discount = row
                        .get("Скидка")
                        .and_then(|v| v.as_number())
                        .unwrap_or(0.0);
                    let sum = row
                        .get("Сумма")
                        .and_then(|v| v.as_number())
                        .unwrap_or(0.0);
                    s.push_str(&format!(
                        "{{\"nom\":{},\"price\":{},\"qty\":{},\"discount\":{},\"sum\":{}}}",
                        jesc(&nom),
                        num(price),
                        num(qty),
                        num(discount),
                        num(sum)
                    ));
                }
                s.push_str("],\"modeled\":true");
            } else {
                s.push_str("\"rows\":[],\"modeled\":true");
            }
        } else if form_kind == "docList" {
            s.push_str("\"rows\":[");
            if let Some(list) = &self.list {
                for (i, row) in list.rows.iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    // Legacy contract marks the last row as selected.
                    let selected = !list.rows.is_empty() && i == list.rows.len() - 1;
                    s.push_str(&format!(
                        "{{\"date\":{},\"number\":{},\"posted\":{},\"selected\":{}}}",
                        jesc(&row.date),
                        jesc(&row.key),
                        row.posted,
                        selected
                    ));
                }
            }
            s.push_str("],\"modeled\":true");
        } else {
            s.push_str("\"rows\":[],\"modeled\":true");
        }
        s.push_str(&format!("}},\"selTab\":{},\"sections\":[", self.sel_tab));
        for (i, sec) in self.sections.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&jesc(sec));
        }
        s.push_str("],\"modeled\":true}}");
        s
    }
}

/// Detail prefix [`ConfigDiff::has_destructive_changes`] treats as a kind
/// change (the same text as `designer::diff`).
const KIND_CHANGE_DETAIL: &str = "вид изменён";

fn preview_entry(object: &str, attribute: Option<&str>, detail: &str) -> DiffEntry {
    DiffEntry {
        object: object.to_string(),
        attribute: attribute.map(str::to_string),
        detail: detail.to_string(),
    }
}

/// Diff of a merged apply: the base configuration against the merged target.
///
/// The merged target is produced by [`apply_config::apply_model_merged`] on a
/// scratch database, so it uses exactly the same overlay rules as the real
/// apply. Its [`ApplyReport`] already lists added objects/attributes, changed
/// attributes and dropped posting rules; the object-level changes are compared
/// here (the report also counts attribute changes as object changes).
fn merge_preview(base: &Db, model: &ConfigModel) -> Result<ConfigDiff, String> {
    let mut scratch = Db::new(base.config.clone());
    let report = apply_config::apply_model_merged(model, &mut scratch)
        .map_err(|e| e.to_string())?;
    let target = &scratch.config;
    let mut diff = ConfigDiff::default();
    for name in &report.migration.added_objects {
        diff.added_objects.push(preview_entry(name, None, "добавлен"));
    }
    for (name, _rows) in &report.migration.removed_objects {
        diff.removed_objects.push(preview_entry(name, None, "удалён"));
    }
    for object in &target.objects {
        let Some(old) = base.config.object(&object.name) else {
            continue;
        };
        if let Some(detail) = object_change_detail(old, object) {
            diff.changed_objects
                .push(preview_entry(&object.name, None, &detail));
        }
    }
    for (object, attribute) in &report.migration.added_attributes {
        diff.added_attributes
            .push(preview_entry(object, Some(attribute), "добавлен"));
    }
    for (object, attribute) in &report.migration.removed_attributes {
        diff.removed_attributes
            .push(preview_entry(object, Some(attribute), "удалён"));
    }
    for (object, attribute) in &report.changed_attributes {
        diff.changed_attributes
            .push(preview_entry(object, Some(attribute), "изменён"));
    }
    diff.dropped_posting_rules = report.migration.dropped_posting_rules;
    Ok(diff)
}

/// Object-level difference between two versions of the same object (attributes
/// and tabular columns are reported separately, as in `designer::diff`).
fn object_change_detail(base: &MetadataObject, target: &MetadataObject) -> Option<String> {
    if base.kind != target.kind {
        return Some(KIND_CHANGE_DETAIL.to_string());
    }
    if base.synonym != target.synonym {
        return Some("синоним изменён".to_string());
    }
    if base.module.trim().is_empty() != target.module.trim().is_empty() {
        return Some(
            if target.module.trim().is_empty() {
                "модуль удалён"
            } else {
                "модуль добавлен"
            }
            .to_string(),
        );
    }
    if base.posting != target.posting {
        return Some(
            if target.posting {
                "проведение включено"
            } else {
                "проведение выключено"
            }
            .to_string(),
        );
    }
    if base.number_length != target.number_length {
        return Some(format!(
            "длина номера: {} -> {}",
            base.number_length, target.number_length
        ));
    }
    if base.number_auto != target.number_auto {
        return Some(
            if target.number_auto {
                "автонумерация включена"
            } else {
                "автонумерация выключена"
            }
            .to_string(),
        );
    }
    for form in &base.forms {
        match target.forms.iter().find(|f| f.name == form.name) {
            None => return Some(format!("форма '{}' удалена", form.name)),
            Some(updated) if updated.kind != form.kind => {
                return Some(format!("вид формы '{}' изменён", form.name))
            }
            Some(_) => {}
        }
    }
    for form in &target.forms {
        if base.forms.iter().all(|f| f.name != form.name) {
            return Some(format!("форма '{}' добавлена", form.name));
        }
    }
    for section in &base.tabular_sections {
        if target.tabular_section(&section.name).is_none() {
            return Some(format!("табличная часть '{}' удалена", section.name));
        }
    }
    for section in &target.tabular_sections {
        if base.tabular_section(&section.name).is_none() {
            return Some(format!("табличная часть '{}' добавлена", section.name));
        }
    }
    None
}

// ---- JSON / enterprise API helpers ----------------------------------------

/// JSON number without the display rounding of [`num`] (keeps full precision,
/// non-finite values become `null`).
pub fn json_number(value: f64) -> String {
    if !value.is_finite() {
        return "null".to_string();
    }
    if value == value.trunc() && value.abs() < 9_007_199_254_740_992.0 {
        format!("{}", value as i64)
    } else {
        format!("{}", value)
    }
}

/// JSON encoding of a runtime [`Value`]. References are objects
/// (`{"type":"ref","object":...,"key":...}`), arrays/structures keep their
/// shape; opaque interpreter values fall back to their 1C presentation.
pub fn value_json(value: &Value) -> String {
    match value {
        Value::Undefined | Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => json_number(*n),
        Value::String(s) | Value::Date(s) => jesc(s),
        Value::Ref(r) => format!(
            "{{\"type\":\"ref\",\"object\":{},\"key\":{}}}",
            jesc(&r.object),
            jesc(&r.key)
        ),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(value_json).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Structure(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}:{}", jesc(k), value_json(v)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Map(pairs) => {
            let parts: Vec<String> = pairs
                .iter()
                .map(|(k, v)| format!("[{},{}]", value_json(k), value_json(v)))
                .collect();
            format!("[{}]", parts.join(","))
        }
        other => jesc(&other.to_1c_string()),
    }
}

fn attrs_json(attrs: &BTreeMap<String, Value>) -> String {
    let parts: Vec<String> = attrs
        .iter()
        .map(|(k, v)| format!("{}:{}", jesc(k), value_json(v)))
        .collect();
    format!("{{{}}}", parts.join(","))
}

fn row_attrs_json(attrs: &RowMap<Value>) -> String {
    let parts: Vec<String> = attrs
        .iter()
        .map(|(k, v)| format!("{}:{}", jesc(k.as_str()), value_json(v)))
        .collect();
    format!("{{{}}}", parts.join(","))
}

fn rows_json(rows: &[TabularRow]) -> String {
    let parts: Vec<String> = rows.iter().map(row_attrs_json).collect();
    format!("[{}]", parts.join(","))
}

fn tabular_json(tabular: &RowMap<Vec<TabularRow>>) -> String {
    let parts: Vec<String> = tabular
        .iter()
        .map(|(section, rows)| format!("{}:{}", jesc(section.as_str()), rows_json(rows)))
        .collect();
    format!("{{{}}}", parts.join(","))
}

fn kind_name(kind: &ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Catalog => "Catalog",
        ObjectKind::Document => "Document",
        ObjectKind::DocumentJournal => "DocumentJournal",
        ObjectKind::BusinessProcess => "BusinessProcess",
        ObjectKind::Task => "Task",
        ObjectKind::Enumeration => "Enumeration",
        ObjectKind::AccumulationRegister => "AccumulationRegister",
        ObjectKind::InformationRegister => "InformationRegister",
        ObjectKind::Report => "Report",
        ObjectKind::DataProcessor => "DataProcessor",
        ObjectKind::Constant => "Constant",
        ObjectKind::ChartOfAccounts => "ChartOfAccounts",
        ObjectKind::ChartOfCharacteristicTypes => "ChartOfCharacteristicTypes",
        ObjectKind::ChartOfCalculationTypes => "ChartOfCalculationTypes",
        ObjectKind::AccountingRegister => "AccountingRegister",
        ObjectKind::CalculationRegister => "CalculationRegister",
        ObjectKind::ExchangePlan => "ExchangePlan",
        ObjectKind::FilterCriterion => "FilterCriterion",
        ObjectKind::Sequence => "Sequence",
        ObjectKind::ExternalDataSource => "ExternalDataSource",
    }
}

fn form_kind_name(kind: &crate::meta::FormKind) -> &'static str {
    match kind {
        crate::meta::FormKind::List => "list",
        crate::meta::FormKind::Item => "item",
        crate::meta::FormKind::Choice => "choice",
    }
}

fn type_json(ty: &crate::meta::TypeDef) -> String {
    match ty {
        crate::meta::TypeDef::String { length } => {
            format!("{{\"kind\":\"string\",\"length\":{}}}", length)
        }
        crate::meta::TypeDef::Number { length, precision } => format!(
            "{{\"kind\":\"number\",\"length\":{},\"precision\":{}}}",
            length, precision
        ),
        crate::meta::TypeDef::Date | crate::meta::TypeDef::DateOnly => "{\"kind\":\"date\"}".to_string(),
        crate::meta::TypeDef::Boolean => "{\"kind\":\"boolean\"}".to_string(),
        crate::meta::TypeDef::Uuid => "{\"kind\":\"uuid\"}".to_string(),
        crate::meta::TypeDef::Ref { object } => {
            format!("{{\"kind\":\"ref\",\"object\":{}}}", jesc(object))
        }
        crate::meta::TypeDef::Any => "{\"kind\":\"any\"}".to_string(),
    }
}

fn attributes_json(attributes: &[crate::meta::Attribute]) -> String {
    let parts: Vec<String> = attributes
        .iter()
        .map(|a| {
            format!(
                "{{\"name\":{},\"synonym\":{},\"type\":{}}}",
                jesc(&a.name),
                jesc(&a.synonym),
                type_json(&a.ty)
            )
        })
        .collect();
    format!("[{}]", parts.join(","))
}

fn catalog_item_json(item: &crate::core::CatalogItem) -> String {
    format!(
        "{{\"key\":{},\"code\":{},\"description\":{},\"marked\":{},\"attrs\":{},\"tabular\":{}}}",
        jesc(&item.code),
        jesc(&item.code),
        jesc(&item.description),
        item.marked,
        row_attrs_json(&item.attrs),
        tabular_json(&item.tabular)
    )
}

fn document_json(doc: &DocumentObject) -> String {
    format!(
        "{{\"key\":{},\"number\":{},\"date\":{},\"posted\":{},\"written\":{},\"marked\":{},\"attrs\":{},\"tabular\":{}}}",
        jesc(&doc.number),
        jesc(&doc.number),
        jesc(&doc.date),
        doc.posted,
        doc.written,
        doc.marked,
        row_attrs_json(&doc.attrs),
        tabular_json(&doc.tabular)
    )
}

impl Session {
    /// Metadata objects available to the current user (objects without the
    /// `Read` right are hidden), with attributes, tabular sections and forms.
    pub fn metadata_json(&self) -> String {
        let mut objects = Vec::new();
        for obj in &self.db.config.objects {
            if !self.db.has_right(&obj.name, Right::Read) {
                continue;
            }
            let attributes = attributes_json(&obj.attributes);
            let sections: Vec<String> = obj
                .tabular_sections
                .iter()
                .map(|section| {
                    format!(
                        "{{\"name\":{},\"synonym\":{},\"attributes\":{}}}",
                        jesc(&section.name),
                        jesc(&section.synonym),
                        attributes_json(&section.attributes)
                    )
                })
                .collect();
            let forms: Vec<String> = obj
                .forms
                .iter()
                .map(|form| {
                    format!(
                        "{{\"name\":{},\"kind\":{}}}",
                        jesc(&form.name),
                        jesc(form_kind_name(&form.kind))
                    )
                })
                .collect();
            objects.push(format!(
                "{{\"name\":{},\"synonym\":{},\"kind\":{},\"posting\":{},\"numberLength\":{},\"numberAuto\":{},\"periodic\":{},\"attributes\":{},\"tabularSections\":[{}],\"forms\":[{}]}}",
                jesc(&obj.name),
                jesc(&obj.synonym),
                jesc(kind_name(&obj.kind)),
                obj.posting,
                obj.number_length,
                obj.number_auto,
                obj.periodic,
                attributes,
                sections.join(","),
                forms.join(",")
            ));
        }
        format!(
            "{{\"ok\":true,\"configuration\":{{\"name\":{},\"synonym\":{},\"version\":{}}},\"objects\":[{}]}}",
            jesc(&self.db.config.name),
            jesc(&self.db.config.synonym),
            jesc(&self.db.config.version),
            objects.join(",")
        )
    }

    /// Available forms of one object (or of every readable object), including
    /// the generated default list/item forms for catalogs and documents.
    pub fn forms_json(&self, object: Option<&str>) -> Result<String, String> {
        let mut entries = Vec::new();
        for obj in &self.db.config.objects {
            if let Some(wanted) = object {
                if !obj.name.eq_ignore_ascii_case(wanted) {
                    continue;
                }
            }
            if !self.db.has_right(&obj.name, Right::Read) {
                if object.is_some() {
                    return Err(format!(
                        "user has no right Read on '{}'",
                        obj.name
                    ));
                }
                continue;
            }
            for form in &obj.forms {
                entries.push(format!(
                    "{{\"object\":{},\"name\":{},\"kind\":{},\"configured\":true}}",
                    jesc(&obj.name),
                    jesc(&form.name),
                    jesc(form_kind_name(&form.kind))
                ));
            }
            if matches!(obj.kind, ObjectKind::Catalog | ObjectKind::Document) {
                entries.push(format!(
                    "{{\"object\":{},\"name\":\"\",\"kind\":\"list\",\"configured\":false}}",
                    jesc(&obj.name)
                ));
                entries.push(format!(
                    "{{\"object\":{},\"name\":\"\",\"kind\":\"item\",\"configured\":false}}",
                    jesc(&obj.name)
                ));
            }
        }
        if let Some(wanted) = object {
            if self.db.config.object(wanted).is_none()
                && !self
                    .db
                    .config
                    .objects
                    .iter()
                    .any(|o| o.name.eq_ignore_ascii_case(wanted))
            {
                return Err(format!("object not found: {}", wanted));
            }
        }
        Ok(format!(
            "{{\"ok\":true,\"forms\":[{}]}}",
            entries.join(",")
        ))
    }

    /// Opens a catalog/document list form in this session.
    pub fn open_list_form(&mut self, object: &str) -> Result<(), String> {
        let meta = self
            .db
            .config
            .object(object)
            .ok_or_else(|| format!("object not found: {}", object))?;
        if !matches!(meta.kind, ObjectKind::Catalog | ObjectKind::Document) {
            return Err(format!("object '{}' has no list form", object));
        }
        let is_doc = meta.kind == ObjectKind::Document;
        let mut list = ListForm::open(&self.db, object).map_err(|e| e.to_string())?;
        // `ListForm::refresh` lists raw storage rows; enforce the session's
        // row-level restrictions before exposing the list through the API.
        if let Some(allowed) = self.visible_list_keys(&list) {
            list.rows.retain(|row| allowed.contains(&row.key));
        }
        self.item = None;
        self.list = Some(list);
        self.sel_tab = 1;
        self.kind = if is_doc { "docList" } else { "catalogList" }.to_string();
        self.title = object.to_string();
        Ok(())
    }

    /// Keys of the rows visible to the current session user for an open list
    /// (`None` means unrestricted: no users or an administrator).
    fn visible_list_keys(
        &self,
        list: &ListForm,
    ) -> Option<std::collections::BTreeSet<String>> {
        if !self.db.rights().has_users() || self.db.is_admin_session() {
            return None;
        }
        match list.object_kind {
            ObjectKind::Catalog => Some(
                self.db
                    .visible_catalog_items(&list.object)
                    .iter()
                    .map(|item| item.code.clone())
                    .collect(),
            ),
            ObjectKind::Document => Some(
                self.db
                    .visible_documents(&list.object)
                    .iter()
                    .map(|doc| doc.number.clone())
                    .collect(),
            ),
            _ => None,
        }
    }

    /// Opens an item form for `object`: an existing item when `key` is
    /// non-empty, otherwise a new item.
    pub fn open_item_form(&mut self, object: &str, key: Option<&str>) -> Result<(), String> {
        let meta = self
            .db
            .config
            .object(object)
            .ok_or_else(|| format!("object not found: {}", object))?;
        let key = key.map(str::trim).filter(|k| !k.is_empty());
        // Existing items are opened only when the current user may read the
        // object and row-level restrictions allow that row.
        if let Some(key) = key {
            self.db
                .check_right(object, Right::Read)
                .map_err(|e| e.to_string())?;
            let visible = match meta.kind {
                ObjectKind::Catalog => self
                    .db
                    .visible_catalog_items(object)
                    .iter()
                    .any(|i| i.code == key),
                ObjectKind::Document => self
                    .db
                    .visible_documents(object)
                    .iter()
                    .any(|d| d.number == key),
                _ => false,
            };
            if !visible {
                return Err(format!("object not found: {}.{}", object, key));
            }
        }
        let item = match meta.kind {
            ObjectKind::Catalog => match key {
                Some(code) => ItemForm::open_catalog(&self.db, object, code),
                None => ItemForm::new_catalog(&self.db, object),
            },
            ObjectKind::Document => match key {
                Some(number) => ItemForm::open_document(&self.db, object, number),
                None => ItemForm::new_document(&self.db, object),
            },
            _ => return Err(format!("object '{}' is not a catalog or document", object)),
        }
        .map_err(|e| e.to_string())?;
        self.kind = if meta.kind == ObjectKind::Document {
            "docItem"
        } else {
            "catalogItem"
        }
        .to_string();
        self.title = object.to_string();
        self.item = Some(item);
        Ok(())
    }

    /// JSON of the currently open list form.
    pub fn list_json(&self) -> Result<String, String> {
        let list = self
            .list
            .as_ref()
            .ok_or_else(|| "no open list form".to_string())?;
        let cols: Vec<String> = list
            .model
            .list_columns()
            .iter()
            .map(|c| {
                format!(
                    "{{\"name\":{},\"key\":{},\"title\":{},\"visible\":{}}}",
                    jesc(&c.name),
                    jesc(&c.key),
                    jesc(c.header()),
                    c.visible
                )
            })
            .collect();
        let allowed = self.visible_list_keys(list);
        let mut rows = Vec::new();
        for (i, row) in list.rows.iter().enumerate() {
            if let Some(allowed) = &allowed {
                if !allowed.contains(&row.key) {
                    continue;
                }
            }
            let selected = list.selected == Some(i);
            rows.push(format!(
                "{{\"index\":{},\"key\":{},\"number\":{},\"date\":{},\"posted\":{},\"description\":{},\"marked\":{},\"selected\":{},\"values\":{}}}",
                rows.len(),
                jesc(&row.key),
                jesc(&row.key),
                jesc(&row.date),
                row.posted,
                jesc(&row.description),
                row.marked,
                selected,
                attrs_json(&row.values)
            ));
        }
        let selected = list
            .selected
            .map(|i| i.to_string())
            .unwrap_or_else(|| "null".to_string());
        Ok(format!(
            "{{\"ok\":true,\"object\":{},\"title\":{},\"kind\":{},\"columns\":[{}],\"rows\":[{}],\"count\":{},\"selected\":{}}}",
            jesc(&list.object),
            jesc(&self.title),
            jesc(&self.kind()),
            cols.join(","),
            rows.join(","),
            rows.len(),
            selected
        ))
    }

    /// JSON of the currently open item form.
    pub fn item_json(&self) -> Result<String, String> {
        let item = self
            .item
            .as_ref()
            .ok_or_else(|| "no open item form".to_string())?;
        let iso_doc = item.model.object_kind == ObjectKind::Document;
        Ok(format!(
            "{{\"ok\":true,\"object\":{},\"kind\":{},\"title\":{},\"isNew\":{},\"number\":{},\"date\":{},\"posted\":{},\"written\":{},\"dirty\":{},\"fields\":{},\"tabular\":{}}}",
            jesc(&item.object),
            if iso_doc { "\"docItem\"" } else { "\"catalogItem\"" },
            jesc(&item.title()),
            item.is_new,
            jesc(&item.number),
            jesc(&item.date),
            item.posted,
            !item.is_new,
            item.dirty,
            row_attrs_json(&item.fields),
            tabular_json(&item.tables)
        ))
    }

    /// Visible (rights + RLS checked) catalog items as JSON.
    pub fn catalog_items_json(&self, catalog: &str) -> Result<String, String> {
        let meta = self
            .db
            .config
            .object(catalog)
            .ok_or_else(|| format!("object not found: {}", catalog))?;
        if meta.kind != ObjectKind::Catalog {
            return Err(format!("not a catalog: {}", catalog));
        }
        self.db
            .check_right(catalog, Right::Read)
            .map_err(|e| e.to_string())?;
        let items: Vec<String> = self
            .db
            .visible_catalog_items(catalog)
            .into_iter()
            .map(catalog_item_json)
            .collect();
        Ok(format!(
            "{{\"ok\":true,\"catalog\":{},\"items\":[{}],\"count\":{}}}",
            jesc(catalog),
            items.join(","),
            items.len()
        ))
    }

    /// One visible catalog item as JSON.
    pub fn catalog_item_json(&self, catalog: &str, key: &str) -> Result<String, String> {
        let meta = self
            .db
            .config
            .object(catalog)
            .ok_or_else(|| format!("object not found: {}", catalog))?;
        if meta.kind != ObjectKind::Catalog {
            return Err(format!("not a catalog: {}", catalog));
        }
        self.db
            .check_right(catalog, Right::Read)
            .map_err(|e| e.to_string())?;
        let item = self
            .db
            .visible_catalog_items(catalog)
            .into_iter()
            .find(|i| i.code == key)
            .ok_or_else(|| format!("object not found: {}.{}", catalog, key))?;
        Ok(format!(
            "{{\"ok\":true,\"catalog\":{},\"item\":{}}}",
            jesc(catalog),
            catalog_item_json(item)
        ))
    }

    /// Visible (rights + RLS checked) documents of one type as JSON.
    pub fn documents_json(&self, doc_type: &str) -> Result<String, String> {
        let meta = self
            .db
            .config
            .object(doc_type)
            .ok_or_else(|| format!("object not found: {}", doc_type))?;
        if meta.kind != ObjectKind::Document {
            return Err(format!("not a document: {}", doc_type));
        }
        self.db
            .check_right(doc_type, Right::Read)
            .map_err(|e| e.to_string())?;
        let docs: Vec<String> = self
            .db
            .visible_documents(doc_type)
            .into_iter()
            .map(document_json)
            .collect();
        Ok(format!(
            "{{\"ok\":true,\"document\":{},\"documents\":[{}],\"count\":{}}}",
            jesc(doc_type),
            docs.join(","),
            docs.len()
        ))
    }

    /// One visible document as JSON.
    pub fn document_json(&self, doc_type: &str, number: &str) -> Result<String, String> {
        let meta = self
            .db
            .config
            .object(doc_type)
            .ok_or_else(|| format!("object not found: {}", doc_type))?;
        if meta.kind != ObjectKind::Document {
            return Err(format!("not a document: {}", doc_type));
        }
        self.db
            .check_right(doc_type, Right::Read)
            .map_err(|e| e.to_string())?;
        let doc = self
            .db
            .visible_documents(doc_type)
            .into_iter()
            .find(|d| d.number == number)
            .ok_or_else(|| format!("object not found: {}.{}", doc_type, number))?;
        Ok(format!(
            "{{\"ok\":true,\"document\":{},\"item\":{}}}",
            jesc(doc_type),
            document_json(doc)
        ))
    }

    /// Direct catalog item creation with attributes; returns the new code.
    pub fn create_catalog_item(
        &mut self,
        catalog: &str,
        code: &str,
        description: &str,
        attrs: &BTreeMap<String, Value>,
    ) -> Result<String, String> {
        let reference = self
            .db
            .create_catalog_item(catalog, code.trim(), description)
            .map_err(|e| e.to_string())?;
        if let Some(item) = self.db.catalog_item_mut(catalog, &reference.key) {
            item.attrs = RowMap::from(attrs.clone());
        }
        Ok(reference.key)
    }

    /// Direct catalog item update (description and/or attributes).
    pub fn update_catalog_item(
        &mut self,
        catalog: &str,
        key: &str,
        description: Option<&str>,
        attrs: Option<&BTreeMap<String, Value>>,
    ) -> Result<(), String> {
        let meta = self
            .db
            .config
            .object(catalog)
            .ok_or_else(|| format!("object not found: {}", catalog))?;
        if meta.kind != ObjectKind::Catalog {
            return Err(format!("not a catalog: {}", catalog));
        }
        self.db
            .check_right(catalog, Right::Update)
            .map_err(|e| e.to_string())?;
        let item = self
            .db
            .catalog_item_mut(catalog, key)
            .ok_or_else(|| format!("object not found: {}.{}", catalog, key))?;
        if let Some(description) = description {
            item.description = description.to_string();
        }
        if let Some(attrs) = attrs {
            for (k, v) in attrs {
                item.attrs.insert(k.clone(), v.clone());
            }
        }
        Ok(())
    }

    /// Direct catalog item deletion.
    pub fn delete_catalog_item(&mut self, catalog: &str, key: &str) -> Result<(), String> {
        self.db
            .delete_catalog_item(catalog, key)
            .map_err(|e| e.to_string())
    }

    /// Save (insert/update) a document from fields; returns its number.
    pub fn save_document_data(
        &mut self,
        doc_type: &str,
        number: Option<&str>,
        date: Option<&str>,
        attrs: Option<&BTreeMap<String, Value>>,
        tabular: Option<&BTreeMap<String, Vec<TabularRow>>>,
    ) -> Result<String, String> {
        let meta = self
            .db
            .config
            .object(doc_type)
            .ok_or_else(|| format!("object not found: {}", doc_type))?;
        if meta.kind != ObjectKind::Document {
            return Err(format!("not a document: {}", doc_type));
        }
        let number = number.map(str::trim).unwrap_or("");
        let mut doc = if !number.is_empty() {
            match self.db.document(doc_type, number) {
                Some(existing) => existing.clone(),
                None => DocumentObject {
                    number: number.to_string(),
                    date: date.map(str::to_string).unwrap_or_else(crate::app::now_date),
                    ..Default::default()
                },
            }
        } else {
            let date = date
                .map(str::to_string)
                .unwrap_or_else(crate::app::now_date);
            DocumentObject {
                date,
                ..Default::default()
            }
        };
        if let Some(date) = date {
            doc.date = date.to_string();
        }
        if let Some(attrs) = attrs {
            for (k, v) in attrs {
                doc.attrs.insert(k.clone(), v.clone());
            }
        }
        if let Some(tabular) = tabular {
            for (section, rows) in tabular {
                doc.tabular.insert(section.clone(), rows.clone());
            }
        }
        self.db.save_document(doc_type, doc).map_err(|e| e.to_string())
    }

    /// Post a saved document by number.
    pub fn post_document_by_number(&mut self, doc_type: &str, number: &str) -> Result<(), String> {
        self.db
            .post_document(doc_type, number)
            .map_err(|e| e.to_string())
    }

    /// Unpost a document by number.
    pub fn unpost_document_by_number(
        &mut self,
        doc_type: &str,
        number: &str,
    ) -> Result<(), String> {
        self.db
            .unpost_document(doc_type, number)
            .map_err(|e| e.to_string())
    }

    /// Register view JSON: accumulation movements/balances, information records,
    /// accounting entries or calculation records, according to the register
    /// kind and optional `view`.
    pub fn register_json(&self, name: &str, view: Option<&str>) -> Result<String, String> {
        let meta = self
            .db
            .config
            .object(name)
            .ok_or_else(|| format!("object not found: {}", name))?;
        self.db
            .check_right(name, Right::Read)
            .map_err(|e| e.to_string())?;
        let normalize = |v: &str| v.trim().to_lowercase();
        let requested = view.map(normalize).filter(|v| !v.is_empty());
        let unsupported = |kind: &str| format!("register '{}' has no '{}' view ({})", name, view.unwrap_or(""), kind);
        match meta.kind {
            ObjectKind::AccumulationRegister => {
                let which = requested.as_deref().unwrap_or("movements");
                match which {
                    "movements" | "movement" => {
                        let rows: Vec<String> = self
                            .db
                            .register_movements(name)
                            .iter()
                            .map(|m| {
                                let resources: BTreeMap<String, Value> = m
                                    .resources
                                    .iter()
                                    .map(|(k, v)| (k.to_string(), Value::Number(*v)))
                                    .collect();
                                format!(
                                    "{{\"registrar\":{{\"object\":{},\"key\":{}}},\"dims\":{},\"resources\":{},\"recordKind\":{},\"expense\":{}}}",
                                    jesc(&m.registrar.object),
                                    jesc(&m.registrar.key),
                                    row_attrs_json(&m.dims),
                                    attrs_json(&resources),
                                    json_number(m.record_kind),
                                    m.is_expense()
                                )
                            })
                            .collect();
                        Ok(format!(
                            "{{\"ok\":true,\"register\":{},\"kind\":\"AccumulationRegister\",\"view\":\"movements\",\"rows\":[{}],\"count\":{}}}",
                            jesc(name),
                            rows.join(","),
                            rows.len()
                        ))
                    }
                    "balances" | "balance" => {
                        let dims: Vec<String> = meta
                            .attributes
                            .iter()
                            .filter(|a| !matches!(a.ty, crate::meta::TypeDef::Number { .. }))
                            .map(|a| a.name.clone())
                            .collect();
                        let balances = self.db.register_balance(name).map_err(|e| e.to_string())?;
                        let rows: Vec<String> = balances
                            .iter()
                            .map(|(values, sum)| {
                                let mut map = BTreeMap::new();
                                for (i, dim) in dims.iter().enumerate() {
                                    map.insert(dim.clone(), values.get(i).cloned().unwrap_or(Value::Undefined));
                                }
                                format!(
                                    "{{\"dims\":{},\"balance\":{}}}",
                                    attrs_json(&map),
                                    json_number(*sum)
                                )
                            })
                            .collect();
                        Ok(format!(
                            "{{\"ok\":true,\"register\":{},\"kind\":\"AccumulationRegister\",\"view\":\"balances\",\"rows\":[{}],\"count\":{}}}",
                            jesc(name),
                            rows.join(","),
                            rows.len()
                        ))
                    }
                    other => Err(format!(
                        "unknown register view '{}': expected movements or balances",
                        other
                    )),
                }
            }
            ObjectKind::InformationRegister => {
                let which = requested.as_deref().unwrap_or("records");
                if !matches!(which, "records" | "record" | "movements") {
                    return Err(unsupported("expected records"));
                }
                let rows: Vec<String> = self
                    .db
                    .information_records(name)
                    .iter()
                    .map(|r| {
                        format!(
                            "{{\"period\":{},\"dims\":{},\"resources\":{}}}",
                            r.period.as_deref().map(jesc).unwrap_or_else(|| "null".to_string()),
                            row_attrs_json(&r.dims),
                            row_attrs_json(&r.resources)
                        )
                    })
                    .collect();
                Ok(format!(
                    "{{\"ok\":true,\"register\":{},\"kind\":\"InformationRegister\",\"view\":\"records\",\"rows\":[{}],\"count\":{}}}",
                    jesc(name),
                    rows.join(","),
                    rows.len()
                ))
            }
            ObjectKind::AccountingRegister => {
                let which = requested.as_deref().unwrap_or("entries");
                if !matches!(which, "entries" | "records") {
                    return Err(unsupported("expected entries"));
                }
                let rows: Vec<String> = self
                    .db
                    .accounting_entries(name)
                    .iter()
                    .map(|e| {
                        let subconto = |items: &[Value]| {
                            format!(
                                "[{}]",
                                items.iter().map(value_json).collect::<Vec<_>>().join(",")
                            )
                        };
                        format!(
                            "{{\"recorder\":{},\"lineNo\":{},\"period\":{},\"debitAccount\":{},\"creditAccount\":{},\"debitSubconto\":{},\"creditSubconto\":{},\"dims\":{},\"resources\":{}}}",
                            e.recorder
                                .as_ref()
                                .map(|r| format!(
                                    "{{\"object\":{},\"key\":{}}}",
                                    jesc(&r.object),
                                    jesc(&r.key)
                                ))
                                .unwrap_or_else(|| "null".to_string()),
                            e.line_no,
                            e.period.as_deref().map(jesc).unwrap_or_else(|| "null".to_string()),
                            value_json(&e.debit_account),
                            value_json(&e.credit_account),
                            subconto(&e.debit_subconto),
                            subconto(&e.credit_subconto),
                            row_attrs_json(&e.dims),
                            row_attrs_json(&e.resources)
                        )
                    })
                    .collect();
                Ok(format!(
                    "{{\"ok\":true,\"register\":{},\"kind\":\"AccountingRegister\",\"view\":\"entries\",\"rows\":[{}],\"count\":{}}}",
                    jesc(name),
                    rows.join(","),
                    rows.len()
                ))
            }
            ObjectKind::CalculationRegister => {
                let which = requested.as_deref().unwrap_or("calculation");
                if !matches!(which, "calculation" | "records") {
                    return Err(unsupported("expected calculation"));
                }
                let rows: Vec<String> = self
                    .db
                    .calculation_records(name)
                    .iter()
                    .map(|r| {
                        format!(
                            "{{\"recorder\":{},\"lineNo\":{},\"period\":{},\"calcKind\":{},\"active\":{},\"storno\":{},\"dims\":{},\"resources\":{}}}",
                            r.recorder
                                .as_ref()
                                .map(|r| format!(
                                    "{{\"object\":{},\"key\":{}}}",
                                    jesc(&r.object),
                                    jesc(&r.key)
                                ))
                                .unwrap_or_else(|| "null".to_string()),
                            r.line_no,
                            r.period.as_deref().map(jesc).unwrap_or_else(|| "null".to_string()),
                            value_json(&r.calc_kind),
                            r.active,
                            r.storno,
                            row_attrs_json(&r.dims),
                            row_attrs_json(&r.resources)
                        )
                    })
                    .collect();
                Ok(format!(
                    "{{\"ok\":true,\"register\":{},\"kind\":\"CalculationRegister\",\"view\":\"calculation\",\"rows\":[{}],\"count\":{}}}",
                    jesc(name),
                    rows.join(","),
                    rows.len()
                ))
            }
            _ => Err(format!("not a register: {}", name)),
        }
    }

    /// Execute a 1C query against this session's database (rights/RLS aware).
    pub fn execute_query(
        &self,
        query: &str,
        params: &BTreeMap<String, Value>,
    ) -> Result<crate::query::QueryResult, String> {
        crate::query::execute(&self.db, query, params).map_err(|e| e.to_string())
    }

    /// Execute a data composition schema (СКД) of `object`.
    pub fn execute_data_composition(
        &self,
        object: &str,
        template: Option<&str>,
        params: &BTreeMap<String, Value>,
        variant: Option<usize>,
    ) -> Result<crate::query::dcs::CompositionResult, String> {
        self.db
            .config
            .execute_data_composition(object, template, &self.db, params, variant)
            .map_err(|e| e.to_string())
    }

    /// Session parameter values as a JSON object.
    pub fn session_parameters_json(&self) -> String {
        let parts: Vec<String> = self
            .session_parameters()
            .iter()
            .map(|(k, v)| format!("{}:{}", jesc(k), value_json(v)))
            .collect();
        format!("{{\"ok\":true,\"parameters\":{{{}}}}}", parts.join(","))
    }
}

/// `/state` JSON; `None` mirrors legacy `enterprise:null`.
pub fn state_json(session: Option<&Session>) -> String {
    match session {
        Some(session) => session.state_json(),
        None => String::from(
            "{\"ok\":true,\"app\":\"1c-clone-rust\",\"mode\":\"headless-skeleton\",\"enterprise\":null}",
        ),
    }
}

/// Apply an op against optional session state (creates a fresh demo session on
/// `enterprise.open` if none exists). Main handles `REMOVE1C_BASE` reset itself.
pub fn apply_op(
    session: &mut Option<Session>,
    op: &str,
    text: &str,
    path: &str,
) -> (bool, String) {
    if op == "enterprise.open" && session.is_none() {
        *session = Some(Session::new());
        return (true, "enterprise-opened".into());
    }
    match session {
        Some(s) => s.apply_op(op, text, path),
        None => (false, "no enterprise window".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_cells(session: &mut Session, idx: usize) {
        for (field, value) in [
            ("nom", "Демо-товар"),
            ("price", "100"),
            ("qty", "2"),
            ("discount", "10"),
            ("sum", "180"),
        ] {
            let text = format!("{}:{}={}", idx, field, value);
            let (ok, detail) = session.apply_op("enterprise.docSetLine", &text, "");
            assert!(ok, "{}", detail);
        }
    }

    #[test]
    fn open_section_create_doc_and_lines_state_json() {
        let mut s = Session::new();
        let (ok, _) = s.apply_op("enterprise.open", "", "");
        assert!(ok);
        let (ok, detail) = s.apply_op("enterprise.openSection", "", "Заказы");
        assert!(ok, "{}", detail);
        let (ok, _) = s.apply_op("enterprise.createDoc", "", "");
        assert!(ok);
        let (ok, _) = s.apply_op("enterprise.docAddLine", "", "");
        assert!(ok);
        set_cells(&mut s, 0);

        let json = s.state_json();
        assert!(json.contains("\"ok\":true,\"app\":\"1c-clone-rust\""));
        assert!(json.contains("\"kind\":\"docItem\""));
        assert!(json.contains("\"title\":\"Заказы (создание) *\""));
        assert!(json.contains("\"tabular\":\"Товары\""));
        assert!(json.contains(
            "\"columns\":[\"N\",\"Номенклатура\",\"Цена\",\"Количество\",\"Скидка\",\"Сумма\"]"
        ));
        assert!(json.contains(
            "\"lines\":[{\"nom\":\"Демо-товар\",\"price\":100,\"qty\":2,\"discount\":10,\"sum\":180}]"
        ));
        assert!(json.contains("\"modeled\":true"));
        assert!(s.item.is_some());

        // Setting a line at an index past the end adds rows until it exists.
        let (ok, _) = s.apply_op("enterprise.docSetLine", "2:qty=3,5", "");
        assert!(ok);
        assert_eq!(s.item.as_ref().unwrap().table_rows("Товары").len(), 3);
        let json = s.state_json();
        assert!(json.contains("\"qty\":3.5"));
    }

    #[test]
    fn post_close_refreshes_list_and_open_doc_reopens_item() {
        let mut s = Session::new();
        s.apply_op("enterprise.openSection", "", "Заказы");
        s.apply_op("enterprise.createDoc", "", "");
        s.apply_op("enterprise.docAddLine", "", "");
        set_cells(&mut s, 0);
        let (ok, detail) = s.apply_op("enterprise.docPostClose", "", "");
        assert!(ok, "{}", detail);
        assert!(detail.contains("00000001"));
        assert!(s.item.is_none());
        let list = s.list.as_ref().unwrap();
        assert_eq!(list.rows.len(), 1);
        assert_eq!(list.rows[0].key, "00000001");
        assert!(list.rows[0].posted);

        let json = s.state_json();
        assert!(json.contains("\"kind\":\"docList\""));
        assert!(json.contains("\"title\":\"Заказы\""));
        assert!(json.contains(
            "\"rows\":[{\"date\":\"")); // date prefix; full fields checked below
        assert!(json.contains("\"number\":\"00000001\",\"posted\":true,\"selected\":true"));
        assert!(json.contains("\"selTab\":1"));

        let (ok, detail) = s.apply_op("enterprise.openDoc", "0", "");
        assert!(ok, "{}", detail);
        let json = s.state_json();
        assert!(json.contains("\"kind\":\"docItem\""));
        assert!(json.contains("\"number\":\"00000001\""));
        assert!(json.contains("\"posted\":true"));
        assert!(json.contains("\"written\":true"));
        assert!(json.contains(
            "\"lines\":[{\"nom\":\"Демо-товар\",\"price\":100,\"qty\":2,\"discount\":10,\"sum\":180}]"
        ));
    }

    #[test]
    fn write_close_new_doc_is_unposted_and_post_list_posts_last_row() {
        let mut s = Session::new();
        s.apply_op("enterprise.openSection", "", "Заказы");
        s.apply_op("enterprise.createDoc", "", "");
        s.apply_op("enterprise.docAddLine", "", "");
        set_cells(&mut s, 0);
        let (ok, detail) = s.apply_op("enterprise.docWriteClose", "", "");
        assert!(ok, "{}", detail);
        assert!(detail.contains("00000001"));
        assert_eq!(s.list.as_ref().unwrap().rows.len(), 1);
        assert!(!s.list.as_ref().unwrap().rows[0].posted);
        let json = s.state_json();
        assert!(json.contains("\"kind\":\"docList\""));
        assert!(json.contains("\"posted\":false,\"selected\":true"));

        // Second document written without posting.
        s.apply_op("enterprise.createDoc", "", "");
        s.apply_op("enterprise.docAddLine", "", "");
        set_cells(&mut s, 0);
        let (ok, _) = s.apply_op("enterprise.docWriteClose", "", "");
        assert!(ok);
        let list = s.list.as_ref().unwrap();
        assert_eq!(list.rows.len(), 2);
        assert_eq!(list.rows[1].key, "00000002");
        assert!(!list.rows[1].posted);

        let (ok, detail) = s.apply_op("enterprise.docPostList", "", "");
        assert!(ok, "{}", detail);
        let list = s.list.as_ref().unwrap();
        assert!(list.rows[1].posted);
        assert!(s.db.document("Заказы", "00000002").unwrap().posted);
        let json = s.state_json();
        assert!(json.contains("\"number\":\"00000002\",\"posted\":true,\"selected\":true"));
    }

    #[test]
    fn doc_post_and_write_keep_item_open_and_catalog_section_fallback() {
        let mut s = Session::new();
        // Fresh enterprise state before opening a section.
        s.apply_op("enterprise.open", "", "");
        let json = s.state_json();
        assert!(json.contains("\"kind\":\"\",\"title\":\"\""));
        assert!(json.contains("\"selTab\":0"));

        let (ok, detail) = s.apply_op("enterprise.openSection", "", "Номенклатура");
        assert!(ok, "{}", detail);
        let json = s.state_json();
        assert!(json.contains("\"kind\":\"catalogList\",\"title\":\"Номенклатура\""));
        assert!(json.contains("\"rows\":[]"));

        // Generic unknown section is still accepted as catalogList.
        let (ok, _) = s.apply_op("enterprise.openSection", "", "Отчеты");
        assert!(ok);
        assert!(s.state_json().contains("\"kind\":\"catalogList\",\"title\":\"Отчеты\""));

        s.apply_op("enterprise.openSection", "", "Заказы");
        s.apply_op("enterprise.createDoc", "", "");
        s.apply_op("enterprise.docAddLine", "", "");
        set_cells(&mut s, 0);
        let (ok, _) = s.apply_op("enterprise.docWrite", "", "");
        assert!(ok);
        assert!(s.item.is_some());
        assert!(s.state_json().contains("\"number\":\"00000001\""));
        let (ok, _) = s.apply_op("enterprise.docPost", "", "");
        assert!(ok);
        assert!(s.item.as_ref().unwrap().posted);
        assert!(s.state_json().contains("\"posted\":true"));
        assert_eq!(s.db.register_movements("ОстаткиТоваров").len(), 1);

        let (ok, detail) = s.apply_op("enterprise.unknownOp", "", "");
        assert!(!ok);
        assert_eq!(detail, "unknown op enterprise.unknownOp");
    }

    #[test]
    fn with_db_adds_posting_rule_and_keeps_data() {
        let mut db = Db::new(demo_configuration());
        let nom = db
            .create_catalog_item("Номенклатура", "", "Товар")
            .unwrap();
        let mut doc = db.new_document("Заказы").unwrap();
        let mut row = crate::core::TabularRow::new();
        row.insert("Номенклатура".into(), Value::Ref(nom));
        row.insert("Цена".into(), Value::Number(10.0));
        row.insert("Количество".into(), Value::Number(3.0));
        doc.tabular_rows_mut("Товары").push(row);
        db.save_document("Заказы", doc).unwrap();

        let mut s = Session::with_db(db);
        assert!(s
            .db
            .posting_rules
            .iter()
            .any(|r| r.document == "Заказы" && r.register == "ОстаткиТоваров"));
        s.db.post_document("Заказы", "00000001").unwrap();
        assert_eq!(s.db.register_movements("ОстаткиТоваров").len(), 1);
        s.apply_op("enterprise.openSection", "", "Заказы");
        assert_eq!(s.list.as_ref().unwrap().rows.len(), 1);
    }

    #[test]
    fn state_json_none_is_null_enterprise() {
        let json = state_json(None);
        assert_eq!(
            json,
            "{\"ok\":true,\"app\":\"1c-clone-rust\",\"mode\":\"headless-skeleton\",\"enterprise\":null}"
        );
    }

    #[test]
    fn gui_demo_seed_matches_legacy_rows() {
        let mut s = Session::new();
        s.seed_gui_demo();
        assert_eq!(s.kind(), "docList");
        assert_eq!(s.title(), "Заказы");
        assert_eq!(s.sel_tab, 1);
        assert_eq!(s.db.catalog_items("Номенклатура").len(), 2);
        assert_eq!(s.db.catalog_items("Номенклатура")[0].code, "000000001");
        assert_eq!(s.db.catalog_items("Номенклатура")[1].code, "000000002");
        assert_eq!(s.db.documents("Заказы").len(), 2);
        assert_eq!(s.db.documents("Заказы")[0].number, "00000001");
        assert!(s.db.documents("Заказы")[0].posted);
        assert_eq!(s.db.documents("Заказы")[1].number, "00000002");
        assert!(!s.db.documents("Заказы")[1].posted);
        let json = s.state_json();
        assert!(json.contains("\"number\":\"00000001\",\"posted\":true"));
        assert!(json.contains("\"number\":\"00000002\",\"posted\":false"));
    }

    #[test]
    fn catalog_item_begin_write_close_flow() {
        let mut s = Session::new();
        s.apply_op("enterprise.openSection", "", "Номенклатура");
        assert_eq!(s.kind(), "catalogList");
        s.begin_catalog_item("Номенклатура", None).unwrap();
        assert_eq!(s.kind(), "catalogItem");
        s.item_set_field("Наименование", Value::String("Товар А".into()))
            .unwrap();
        let code = s.write_item_and_close().unwrap();
        assert_eq!(code, "000000001");
        assert_eq!(s.kind(), "catalogList");
        assert_eq!(s.db.catalog_items("Номенклатура").len(), 1);
        assert_eq!(s.db.catalog_item("Номенклатура", "000000001").unwrap().description, "Товар А");
        assert_eq!(s.list.as_ref().unwrap().rows.len(), 1);
    }

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "remove1c-api-{}-{}-{}",
                tag,
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn real_base() -> Option<std::path::PathBuf> {
        let path = std::path::PathBuf::from(r"C:\Users\victor\Documents\InfoBaseClone\1Cv8.1CD");
        path.exists().then_some(path)
    }

    /// Temp copy of the real infobase plus a session opened from it.
    fn open_temp_copy(tag: &str) -> Option<(TempDir, std::path::PathBuf, Session)> {
        let real = real_base()?;
        let dir = TempDir::new(tag);
        let source = dir.0.join("source.1CD");
        std::fs::copy(&real, &source).unwrap();
        let session = Session::open_base(&source).unwrap();
        Some((dir, source, session))
    }

    #[test]
    fn save_to_writes_a_modified_document_into_a_copy() {
        let Some((dir, _source, mut s)) = open_temp_copy("save") else {
            return;
        };
        s.db.document_mut("Заказы", "000000001").unwrap().date = "01.02.2026 10:20:30".into();
        s.db.document_mut("Заказы", "000000002").unwrap().posted = true;
        let target = dir.0.join("copy.1CD");
        s.save_to(&target).unwrap();
        assert!(target.exists());

        let reloaded = Session::open_base(&target).unwrap();
        assert_eq!(
            reloaded.db.document("Заказы", "000000001").unwrap().date,
            "01.02.2026 10:20:30"
        );
        assert!(reloaded.db.document("Заказы", "000000002").unwrap().posted);
    }

    #[test]
    fn save_to_refuses_to_overwrite_the_source_infobase() {
        let Some((_dir, source, s)) = open_temp_copy("guard") else {
            return;
        };
        let expected = std::fs::canonicalize(&source).unwrap();
        assert_eq!(s.source_base(), Some(expected.as_path()));
        let before = std::fs::read(&source).unwrap();
        let err = s.save_to(&source).unwrap_err();
        assert!(err.contains("refusing"), "{}", err);
        assert_eq!(std::fs::read(&source).unwrap(), before);
    }

    #[test]
    fn save_to_without_a_source_base_is_an_error() {
        let dir = TempDir::new("no-source");
        let s = Session::new();
        assert!(s.source_base().is_none());
        let target = dir.0.join("out.1CD");
        let err = s.save_to(&target).unwrap_err();
        assert!(err.contains("no source infobase"), "{}", err);
        assert!(!target.exists());
    }

    // ---- applying a designer configuration --------------------------------

    use crate::designer::{AttrDef, ObjectRef, Project, TabularDef, TypeDef};

    fn catalog_model() -> ConfigModel {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Товары", "Товары").unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Товары"),
                AttrDef::new("Наименование", "Наименование", TypeDef::String),
            )
            .unwrap();
        model
    }

    #[test]
    fn from_model_creates_a_session_with_the_model_objects() {
        let mut model = catalog_model();
        model.add_document("Заказы", "Заказы").unwrap();
        let mut s = Session::from_model(&model).unwrap();

        assert!(s.db.config.object("Товары").is_some());
        assert!(s.db.config.object("Заказы").is_some());
        assert!(s.db.catalogs.contains_key("Товары"));
        assert!(s.db.documents.contains_key("Заказы"));
        assert!(s.db.catalog_items("Товары").is_empty());

        let (ok, detail) = s.apply_op("enterprise.openSection", "", "Товары");
        assert!(ok, "{}", detail);
        assert_eq!(s.kind(), "catalogList");
        assert_eq!(s.title(), "Товары");
    }

    #[test]
    fn from_model_rejects_an_invalid_model() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Дубль", "Дубль").unwrap();
        model.add_document("Дубль", "Дубль").unwrap();

        let err = match Session::from_model(&model) {
            Ok(_) => panic!("invalid model was accepted"),
            Err(err) => err,
        };
        assert!(matches!(err, ApplyError::InvalidModel(_)), "{:?}", err);
        assert!(err.to_string().contains("duplicate object name"));
    }

    #[test]
    fn apply_configuration_adds_an_object_to_a_demo_session() {
        let mut s = Session::new();
        let mut model = ConfigModel::from_configuration(&s.db.config);
        model.add_catalog("Валюты", "Валюты").unwrap();

        let report = s.apply_configuration(&model).unwrap();
        assert!(report
            .migration
            .added_objects
            .contains(&"Валюты".to_string()));
        assert!(s.db.config.object("Валюты").is_some());
        assert!(s.db.catalogs.contains_key("Валюты"));

        s.db.create_catalog_item("Валюты", "", "Доллар").unwrap();
        assert_eq!(s.db.catalog_items("Валюты").len(), 1);
    }

    #[test]
    fn apply_configuration_failure_leaves_the_session_unchanged() {
        let mut s = Session::new();
        s.apply_op("enterprise.openSection", "", "Заказы");
        s.db.create_catalog_item("Номенклатура", "", "Товар").unwrap();
        s.db.create_catalog_item("Номенклатура", "", "Ещё товар").unwrap();
        let before_config = s.db.config.clone();
        let before_items = s.db.catalog_items("Номенклатура").len();
        let before_kind = s.kind().to_string();
        let before_rows = s.list.as_ref().map(|l| l.rows.len());

        // Removing a non-empty catalog must be refused by the migration.
        let mut model = ConfigModel::from_configuration(&s.db.config);
        model.remove_catalog("Номенклатура").unwrap();
        let err = s.apply_configuration(&model).unwrap_err();
        assert!(matches!(err, ApplyError::Migration(_)), "{:?}", err);

        assert_eq!(s.db.config, before_config);
        assert_eq!(s.db.catalog_items("Номенклатура").len(), before_items);
        assert_eq!(s.kind(), before_kind);
        assert_eq!(s.list.as_ref().map(|l| l.rows.len()), before_rows);
        assert!(s.item.is_none());
    }

    #[test]
    fn apply_configuration_is_idempotent() {
        let mut s = Session::new();
        let mut model = ConfigModel::from_configuration(&s.db.config);
        model.add_catalog("Валюты", "Валюты").unwrap();

        let first = s.apply_configuration(&model).unwrap();
        assert!(!first.is_empty());
        let second = s.apply_configuration(&model).unwrap();
        assert!(second.is_empty(), "{:?}", second);
        assert_eq!(s.db.catalogs.len(), model.catalogs.len());
    }

    // ---- applying a designer configuration in merge mode -------------------

    #[test]
    fn merged_apply_keeps_base_objects_and_closes_forms() {
        let mut s = Session::new();
        s.apply_op("enterprise.openSection", "", "Заказы");
        assert!(!s.kind().is_empty());

        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Валюты", "Валюты").unwrap();
        let report = s.apply_configuration_merged(&model).unwrap();

        assert!(s.db.config.object("Номенклатура").is_some());
        assert!(s.db.config.object("Заказы").is_some());
        assert!(s.db.config.object("ОстаткиТоваров").is_some());
        assert!(s.db.config.object("Валюты").is_some());
        assert!(report.migration.removed_objects.is_empty());
        assert!(report.kept_objects > 0, "{:?}", report);
        assert!(s.kind().is_empty());
        assert!(s.list.is_none());
    }

    #[test]
    fn merged_apply_updates_a_model_attribute_and_keeps_values() {
        let mut s = Session::new();
        s.db.create_catalog_item("Номенклатура", "", "Товар").unwrap();
        s.db.catalog_item_mut("Номенклатура", "000000001")
            .unwrap()
            .attrs
            .insert("Цена".into(), Value::Number(5.0));

        let mut model = ConfigModel::from_configuration(&s.db.config);
        model
            .set_attribute_type(&ObjectRef::catalog("Номенклатура"), "Цена", TypeDef::String)
            .unwrap();
        let report = s.apply_configuration_merged(&model).unwrap();

        assert!(report
            .changed_attributes
            .contains(&("Номенклатура".to_string(), "Цена".to_string())));
        let ty = &s
            .db
            .config
            .object("Номенклатура")
            .unwrap()
            .attribute("Цена")
            .unwrap()
            .ty;
        assert!(matches!(ty, crate::meta::TypeDef::String { .. }), "{:?}", ty);
        // Base objects and stored data survive a merged apply.
        assert!(s.db.config.object("ОстаткиТоваров").is_some());
        assert_eq!(s.db.catalog_items("Номенклатура").len(), 1);
        assert_eq!(
            s.db.catalog_item("Номенклатура", "000000001")
                .unwrap()
                .attrs
                .get("Цена"),
            Some(&Value::Number(5.0))
        );
    }

    #[test]
    fn full_apply_still_removes_what_the_model_omits() {
        let mut s = Session::new();
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Валюты", "Валюты").unwrap();

        s.apply_configuration_merged(&model).unwrap();
        assert!(s.db.config.object("Номенклатура").is_some());

        s.apply_configuration(&model).unwrap();
        assert!(s.db.config.object("Номенклатура").is_none());
        assert!(s.db.config.object("Валюты").is_some());
    }

    #[test]
    fn merged_apply_invalid_model_leaves_the_session_unchanged() {
        let mut s = Session::new();
        s.apply_op("enterprise.openSection", "", "Заказы");
        let before_config = s.db.config.clone();
        let before_kind = s.kind().to_string();
        let before_rows = s.list.as_ref().map(|l| l.rows.len());

        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Дубль", "Дубль").unwrap();
        // Same name in the document collection: invalid as one configuration.
        model.add_document("Дубль", "Дубль").unwrap();
        let err = s.apply_configuration_merged(&model).unwrap_err();

        assert!(err.contains("duplicate object name"), "{}", err);
        assert_eq!(s.db.config, before_config);
        assert_eq!(s.kind(), before_kind);
        assert_eq!(s.list.as_ref().map(|l| l.rows.len()), before_rows);
        assert!(s.item.is_none());
    }

    #[test]
    fn merged_apply_is_idempotent() {
        let mut s = Session::new();
        let mut model = ConfigModel::from_configuration(&s.db.config);
        model.add_catalog("Валюты", "Валюты").unwrap();

        let first = s.apply_configuration_merged(&model).unwrap();
        assert!(!first.is_empty());
        let objects = s.db.config.objects.len();

        let second = s.apply_configuration_merged(&model).unwrap();
        assert!(second.is_empty(), "{:?}", second);
        assert_eq!(second.kept_objects, first.kept_objects);
        assert_eq!(s.db.config.objects.len(), objects);
    }

    #[test]
    fn apply_mode_parsing_defaults_to_full_and_rejects_unknown() {
        assert_eq!(ApplyMode::parse(None).unwrap(), ApplyMode::Full);
        assert_eq!(ApplyMode::parse(Some("full")).unwrap(), ApplyMode::Full);
        assert_eq!(ApplyMode::parse(Some("merge")).unwrap(), ApplyMode::Merge);
        assert!(ApplyMode::parse(Some("merge")).unwrap().is_merge());
        assert!(!ApplyMode::parse(None).unwrap().is_merge());

        let err = ApplyMode::parse(Some("partial")).unwrap_err();
        assert!(err.contains("unknown apply mode"), "{}", err);
        assert!(err.contains("partial"), "{}", err);
    }

    #[test]
    fn applied_configuration_database_saves_and_reloads() {
        let Some(real) = real_base() else {
            return;
        };
        let file = Cd1File::open(&real).unwrap();
        let config = crate::meta::loader::load_configuration(&file).unwrap();
        let model = ConfigModel::from_configuration(&config);
        let mut s = Session::from_model(&model).unwrap();
        let Some(catalog) = model.catalogs.first() else {
            return;
        };
        s.db.create_catalog_item(&catalog.name, "", "Проверка")
            .unwrap();

        // `from_model` has no real base; attach the source so `save_to` can
        // write a copy through the existing persistence writer.
        s.source_base = Some(std::fs::canonicalize(&real).unwrap());
        let dir = TempDir::new("apply-save");
        let target = dir.0.join("applied.1CD");
        s.save_to(&target).unwrap();

        let reloaded = Session::open_base(&target).unwrap();
        let item = reloaded
            .db
            .catalog_item(&catalog.name, "000000001")
            .expect("saved catalog item is missing after reload");
        assert_eq!(item.description, "Проверка");
    }

    #[test]
    fn save_copy_to_dir_creates_the_directory_and_returns_the_path() {
        let Some((dir, _source, s)) = open_temp_copy("copy-dir") else {
            return;
        };
        let out = dir.0.join("nested").join("copy");
        let written = s.save_copy_to_dir(&out).unwrap();
        assert_eq!(written, out.join("source.1CD"));
        let reloaded = Session::open_base(&written).unwrap();
        assert_eq!(reloaded.db.documents("Заказы").len(), 2);
    }

    // ---- CONFIG bundle through the session --------------------------------

    /// Configuration decoded from the infobase at `path`.
    fn config_for(path: &Path) -> crate::meta::Configuration {
        let file = Cd1File::open(path).unwrap();
        crate::meta::loader::load_configuration(&file).unwrap()
    }

    /// Replace the `#DATA` line of the `#FILE <name>` section of a bundle.
    fn with_bundle_data(bundle: &str, name: &str, text: &str) -> String {
        let mut out = String::new();
        let mut replacing = false;
        let mut found = false;
        for line in bundle.lines() {
            if replacing {
                let escaped = text
                    .replace('\\', "\\\\")
                    .replace('\n', "\\n")
                    .replace('\r', "\\r");
                out.push_str("#DATA ");
                out.push_str(&escaped);
                out.push('\n');
                replacing = false;
            } else if line == format!("#FILE {}", name) {
                out.push_str(line);
                out.push('\n');
                replacing = true;
                found = true;
            } else {
                out.push_str(line);
                out.push('\n');
            }
        }
        assert!(found && !replacing, "bundle has no complete {:?} section", name);
        out
    }

    #[test]
    fn configuration_bundle_from_a_source_base_has_the_banner() {
        let Some((_dir, _source, s)) = open_temp_copy("bundle-read") else {
            return;
        };
        let bundle = s.configuration_bundle().unwrap();
        assert!(bundle.starts_with("#CONFIG-BUNDLE 1"));
        assert!(bundle.contains("#CONFIG-BUNDLE 1"));
        assert!(bundle.contains("#FILE root"));
    }

    #[test]
    fn saved_configuration_bundle_reloads_the_same_configuration() {
        let Some((dir, source, s)) = open_temp_copy("bundle-save") else {
            return;
        };
        let before_bytes = std::fs::read(&source).unwrap();
        let before = config_for(&source);
        let bundle = s.configuration_bundle().unwrap();
        let target = dir.0.join("config-copy.1CD");

        s.save_configuration_bundle(&target, &bundle).unwrap();

        assert_eq!(std::fs::read(&source).unwrap(), before_bytes, "source was modified");
        assert_eq!(config_for(&target), before);
    }

    #[test]
    fn save_configuration_bundle_refuses_the_source_infobase() {
        let Some((_dir, source, s)) = open_temp_copy("bundle-guard") else {
            return;
        };
        let bundle = s.configuration_bundle().unwrap();
        let before = std::fs::read(&source).unwrap();
        let err = s
            .save_configuration_bundle(&source, &bundle)
            .unwrap_err();
        assert!(err.contains("refusing"), "{}", err);
        assert_eq!(std::fs::read(&source).unwrap(), before);
    }

    #[test]
    fn configuration_bundle_without_a_source_base_is_an_error() {
        let dir = TempDir::new("bundle-no-source");
        let s = Session::new();
        let err = s.configuration_bundle().unwrap_err();
        assert!(err.contains("no source infobase"), "{}", err);
        let target = dir.0.join("out.1CD");
        let err = s
            .save_configuration_bundle(&target, "#CONFIG-BUNDLE 1\n")
            .unwrap_err();
        assert!(err.contains("no source infobase"), "{}", err);
        assert!(!target.exists());
    }

    #[test]
    fn changed_version_in_a_bundle_reloads_the_changed_version() {
        let Some((dir, source, s)) = open_temp_copy("bundle-version") else {
            return;
        };
        let bundle = s.configuration_bundle().unwrap();
        let changed = with_bundle_data(&bundle, "version", "{2,424242}");
        let target = dir.0.join("version.1CD");

        s.save_configuration_bundle(&target, &changed).unwrap();

        let before = config_for(&source);
        let after = config_for(&target);
        assert_ne!(before.version, "424242");
        assert_eq!(after.version, "424242");
        assert_eq!(after.name, before.name);
    }

    #[test]
    fn malformed_configuration_bundle_is_refused_without_a_target() {
        let Some((dir, _source, s)) = open_temp_copy("bundle-bad") else {
            return;
        };
        let target = dir.0.join("bad.1CD");
        let err = s.save_configuration_bundle(&target, "not a bundle").unwrap_err();
        assert!(err.contains("CONFIG bundle"), "{}", err);
        assert!(!target.exists());
    }

    // ---- previewing a designer configuration apply ------------------------

    #[test]
    fn preview_full_reports_removals_of_a_smaller_project() {
        let mut base_model = catalog_model();
        base_model.add_catalog("Валюты", "Валюты").unwrap();
        let s = Session::from_model(&base_model).unwrap();

        let smaller = catalog_model();
        let diff = s
            .preview_configuration_apply(&smaller, ApplyMode::Full)
            .unwrap();
        assert_eq!(diff.removed_objects.len(), 1, "{:?}", diff);
        assert_eq!(diff.removed_objects[0].object, "Валюты");

        // Merge keeps the base objects the model omits.
        let merged = s
            .preview_configuration_apply(&smaller, ApplyMode::Merge)
            .unwrap();
        assert!(merged.removed_objects.is_empty(), "{:?}", merged);
        assert!(merged.removed_attributes.is_empty(), "{:?}", merged);
    }

    #[test]
    fn preview_merge_reports_only_model_changes() {
        let model = catalog_model();
        let s = Session::from_model(&model).unwrap();

        let mut changed = model.clone();
        changed.add_catalog("Валюты", "Валюты").unwrap();
        changed
            .add_attribute(
                &ObjectRef::catalog("Товары"),
                AttrDef::new("Артикул", "Артикул", TypeDef::String),
            )
            .unwrap();

        let diff = s
            .preview_configuration_apply(&changed, ApplyMode::Merge)
            .unwrap();
        assert_eq!(diff.added_objects.len(), 1, "{:?}", diff);
        assert_eq!(diff.added_objects[0].object, "Валюты");
        assert_eq!(diff.added_attributes.len(), 1, "{:?}", diff);
        assert_eq!(diff.added_attributes[0].object, "Товары");
        assert_eq!(
            diff.added_attributes[0].attribute.as_deref(),
            Some("Артикул")
        );
        assert!(diff.removed_objects.is_empty(), "{:?}", diff);
        assert!(diff.removed_attributes.is_empty(), "{:?}", diff);
        assert!(diff.changed_objects.is_empty(), "{:?}", diff.changed_objects);
        assert!(diff.changed_attributes.is_empty(), "{:?}", diff);
    }

    #[test]
    fn preview_identical_model_is_empty_in_both_modes() {
        let model = catalog_model();
        let s = Session::from_model(&model).unwrap();
        for mode in [ApplyMode::Full, ApplyMode::Merge] {
            let diff = s.preview_configuration_apply(&model, mode).unwrap();
            assert!(diff.is_empty(), "{:?}: {:?}", mode, diff);
            assert_eq!(diff.summary(), "Изменений нет");
        }
    }

    #[test]
    fn preview_marks_removals_of_stored_rows_as_destructive() {
        let model = catalog_model();
        let mut s = Session::from_model(&model).unwrap();
        s.db.create_catalog_item("Товары", "", "Товар").unwrap();

        let empty = ConfigModel::new("Тестовая", "Тестовая");
        let diff = s
            .preview_configuration_apply(&empty, ApplyMode::Full)
            .unwrap();
        assert!(!diff.removed_objects.is_empty(), "{:?}", diff);
        assert!(diff.has_destructive_changes(&s.db));

        // Merge keeps the catalog, so it reports nothing and loses nothing.
        let merged = s
            .preview_configuration_apply(&empty, ApplyMode::Merge)
            .unwrap();
        assert!(merged.is_empty(), "{:?}", merged);
        assert!(!merged.has_destructive_changes(&s.db));

        // A kind change of a non-empty object is destructive in merge mode too.
        let mut kind_changed = ConfigModel::new("Тестовая", "Тестовая");
        kind_changed.add_document("Товары", "Товары").unwrap();
        let diff = s
            .preview_configuration_apply(&kind_changed, ApplyMode::Merge)
            .unwrap();
        assert!(
            diff.changed_objects
                .iter()
                .any(|e| e.detail.starts_with(KIND_CHANGE_DETAIL)),
            "{:?}",
            diff
        );
        assert!(diff.has_destructive_changes(&s.db));
    }

    #[test]
    fn preview_mode_defaults_to_full() {
        assert_eq!(ApplyMode::parse(None).unwrap(), ApplyMode::Full);
        assert_eq!(ApplyMode::parse(Some("full")).unwrap(), ApplyMode::Full);
        assert_eq!(ApplyMode::parse(Some("merge")).unwrap(), ApplyMode::Merge);
        assert!(ApplyMode::parse(Some("partial")).is_err());

        // The default mode has full-synchronization semantics.
        let mut base_model = catalog_model();
        base_model.add_catalog("Валюты", "Валюты").unwrap();
        let s = Session::from_model(&base_model).unwrap();
        let smaller = catalog_model();
        let default_mode = ApplyMode::parse(None).unwrap();
        let diff = s
            .preview_configuration_apply(&smaller, default_mode)
            .unwrap();
        assert!(!diff.removed_objects.is_empty(), "{:?}", diff);
    }

    #[test]
    fn preview_project_open_rejects_a_missing_path() {
        let dir = TempDir::new("preview-missing");
        let missing = dir.0.join("no-such-project.cl1c");
        let err = Project::open(&missing).unwrap_err();
        assert!(matches!(err, crate::designer::ProjectError::Io { .. }), "{:?}", err);
        assert!(err.to_string().contains("no-such-project"), "{}", err);
    }

    #[test]
    fn preview_never_changes_the_session() {
        let model = catalog_model();
        let mut s = Session::from_model(&model).unwrap();
        s.apply_op("enterprise.openSection", "", "Товары");
        s.db.create_catalog_item("Товары", "", "Товар").unwrap();
        let before_config = s.db.config.clone();
        let before_kind = s.kind().to_string();
        let before_items = s.db.catalog_items("Товары").len();

        let empty = ConfigModel::new("Тестовая", "Тестовая");
        s.preview_configuration_apply(&empty, ApplyMode::Full).unwrap();
        s.preview_configuration_apply(&empty, ApplyMode::Merge).unwrap();

        // An invalid model is an error, not a partial apply.
        let mut invalid = ConfigModel::new("Тестовая", "Тестовая");
        invalid.add_catalog("Дубль", "Дубль").unwrap();
        invalid.add_document("Дубль", "Дубль").unwrap();
        let err = s
            .preview_configuration_apply(&invalid, ApplyMode::Merge)
            .unwrap_err();
        assert!(err.contains("duplicate object name"), "{}", err);

        assert_eq!(s.db.config, before_config);
        assert_eq!(s.kind(), before_kind);
        assert_eq!(s.db.catalog_items("Товары").len(), before_items);
    }

    // ---- roles, users and rights end-to-end --------------------------------

    fn rights_model() -> ConfigModel {
        use crate::designer::model::{AccKind, PostingRuleDef, RegisterRef, UserDef};
        use crate::meta::rights::Right;
        let mut model = ConfigModel::new("Права", "Права");
        model.add_catalog("Товары", "Товары").unwrap();
        model.add_catalog("Закрытый", "Закрытый").unwrap();
        model.add_document("Заказы", "Заказы").unwrap();
        model.set_document_posting("Заказы", true).unwrap();
        model.set_document_number_length("Заказы", 8).unwrap();
        let doc = ObjectRef::document("Заказы");
        model
            .add_tabular_section(&doc, TabularDef::new("Товары", "Товары"))
            .unwrap();
        model
            .add_tabular_attribute(
                &doc,
                "Товары",
                AttrDef::new(
                    "Номенклатура",
                    "Номенклатура",
                    TypeDef::Ref {
                        to: "Товары".into(),
                    },
                ),
            )
            .unwrap();
        model
            .add_tabular_attribute(
                &doc,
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
        model
            .add_accumulation_register("ОстаткиТоваров", "Остатки товаров", AccKind::Balances)
            .unwrap();
        let register = RegisterRef::accumulation("ОстаткиТоваров");
        model
            .add_register_dimension(
                &register,
                AttrDef::new(
                    "Номенклатура",
                    "Номенклатура",
                    TypeDef::Ref {
                        to: "Товары".into(),
                    },
                ),
            )
            .unwrap();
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
            .unwrap();
        model
            .add_posting_rule(
                PostingRuleDef::new("Заказы", "Товары", "ОстаткиТоваров")
                    .with_dim("Номенклатура", "Номенклатура")
                    .with_resource("Количество", "Количество"),
            )
            .unwrap();

        model.add_role("Бухгалтер").unwrap();
        for right in [Right::Read, Right::Insert] {
            model.grant_role_right("Бухгалтер", "Товары", right).unwrap();
        }
        model
            .grant_role_right("Бухгалтер", "ОстаткиТоваров", Right::Read)
            .unwrap();
        for right in [Right::Read, Right::Insert, Right::Update, Right::Post] {
            model.grant_role_right("Бухгалтер", "Заказы", right).unwrap();
        }

        model.add_role("Наблюдатель").unwrap();
        model
            .grant_role_right("Наблюдатель", "Товары", Right::Read)
            .unwrap();
        for right in [Right::Read, Right::Insert, Right::Update] {
            model
                .grant_role_right("Наблюдатель", "Заказы", right)
                .unwrap();
        }

        model.add_role("Администратор").unwrap();
        model
            .add_user(
                UserDef::new("Бухгалтер")
                    .with_full_name("Петрова Анна")
                    .with_role("Бухгалтер"),
            )
            .unwrap();
        model
            .add_user_with_roles("Наблюдатель", "Сидоров Иван", ["Наблюдатель"])
            .unwrap();
        model
            .add_user_with_roles("Администратор", "Администратор", ["Администратор"])
            .unwrap();
        model
    }

    #[test]
    fn roles_users_and_rights_end_to_end() {
        use crate::core::{DbError, Ref};
        use crate::forms::FormError;
        use crate::meta::rights::Right;

        let model = rights_model();
        let text = model.save_to_str();
        let loaded = ConfigModel::load_from_str(&text).expect("load model with roles");
        assert_eq!(loaded, model);

        let mut s = Session::from_model(&loaded).unwrap();
        assert!(s.rights().role("Бухгалтер").is_some());
        assert!(s.rights().role("Администратор").is_some());
        assert_eq!(
            s.rights().user("Бухгалтер").unwrap().full_name,
            "Петрова Анна"
        );
        assert!(s.login("Нет такого").is_err());
        assert!(s.current_user().is_none());

        // Accountant logs in.
        s.login("бухгалтер").unwrap();
        assert_eq!(s.current_user(), Some("Бухгалтер"));
        assert!(s.has_right("Заказы", Right::Post));
        assert!(!s.has_right("Товары", Right::Delete));

        // Inaccessible object is refused with a readable error.
        let err = s
            .begin_catalog_item("Закрытый", Some("000000001"))
            .unwrap_err();
        assert!(err.contains("has no right Read"), "{}", err);
        let err = s.begin_catalog_item("Закрытый", None).unwrap_err();
        assert!(err.contains("has no right Insert"), "{}", err);
        let (ok, detail) = s.apply_op("enterprise.openSection", "", "Закрытый");
        assert!(!ok);
        assert!(detail.contains("has no right Read"), "{}", detail);

        // Create a catalog item.
        s.begin_catalog_item("Товары", None).unwrap();
        s.item_set_field("Наименование", Value::String("Товар 1".into()))
            .unwrap();
        let code = s.write_item_and_close().unwrap();
        assert_eq!(code, "000000001");
        assert_eq!(
            s.db.catalog_item("Товары", "000000001").unwrap().description,
            "Товар 1"
        );

        // Write and post a document; movements appear in the register.
        let (ok, detail) = s.apply_op("enterprise.openSection", "", "Заказы");
        assert!(ok, "{}", detail);
        let (ok, detail) = s.apply_op("enterprise.createDoc", "", "");
        assert!(ok, "{}", detail);
        let row = s.item_add_row("Товары").unwrap();
        s.item_set_cell(
            "Товары",
            row,
            "Номенклатура",
            Value::Ref(Ref::new("Товары", &code)),
        )
        .unwrap();
        s.item_set_cell("Товары", row, "Количество", Value::Number(5.0))
            .unwrap();
        s.write_item().unwrap();
        let number = s.item_number();
        assert_eq!(number, "00000001");
        s.post_item().unwrap();
        assert!(s.db.document("Заказы", &number).unwrap().posted);
        assert_eq!(s.db.register_movements("ОстаткиТоваров").len(), 1);
        assert_eq!(s.db.register_balance("ОстаткиТоваров").unwrap()[0].1, 5.0);
        assert!(crate::forms::RegisterListForm::open(&s.db, "ОстаткиТоваров").is_ok());

        // Deleting a catalog item without Delete is refused.
        let (ok, detail) = s.apply_op("enterprise.openSection", "", "Товары");
        assert!(ok, "{}", detail);
        let mut list = s.list.take().unwrap();
        list.select_by_key(&code);
        let err = list.delete_selected(&mut s.db).unwrap_err();
        assert!(
            matches!(&err, FormError::Db(DbError::PermissionDenied { right, .. }) if right == "Delete"),
            "{:?}",
            err
        );
        assert!(s.db.catalog_item("Товары", &code).is_some());
        s.list = Some(list);
        let err = s.db.delete_catalog_item("Товары", &code).unwrap_err();
        assert!(err.to_string().contains("has no right Delete"), "{}", err);

        // Observer may write but not post a document.
        s.logout();
        assert!(s.current_user().is_none());
        s.login("наблюдатель").unwrap();
        assert_eq!(s.current_user(), Some("Наблюдатель"));
        let (ok, detail) = s.apply_op("enterprise.openSection", "", "Заказы");
        assert!(ok, "{}", detail);
        let (ok, detail) = s.apply_op("enterprise.createDoc", "", "");
        assert!(ok, "{}", detail);
        let row = s.item_add_row("Товары").unwrap();
        s.item_set_cell(
            "Товары",
            row,
            "Номенклатура",
            Value::Ref(Ref::new("Товары", &code)),
        )
        .unwrap();
        s.item_set_cell("Товары", row, "Количество", Value::Number(2.0))
            .unwrap();
        s.write_item().unwrap();
        let second = s.item_number();
        let err = s.post_item().unwrap_err();
        assert!(err.contains("has no right Post"), "{}", err);
        assert!(!s.db.document("Заказы", &second).unwrap().posted);

        // Administrator can delete the catalog item.
        s.logout();
        s.login("администратор").unwrap();
        assert_eq!(s.current_user(), Some("Администратор"));
        assert!(s.has_right("Закрытый", Right::Delete));
        let (ok, detail) = s.apply_op("enterprise.openSection", "", "Товары");
        assert!(ok, "{}", detail);
        let mut list = s.list.take().unwrap();
        list.select_by_key(&code);
        list.delete_selected(&mut s.db).unwrap();
        assert!(s.db.catalog_item("Товары", &code).is_none());

        // Rights survive saving/loading the project text and rebuilding the
        // session; current_user/logout work through Session.
        let reloaded = ConfigModel::load_from_str(&model.save_to_str()).unwrap();
        let mut s2 = Session::from_model(&reloaded).unwrap();
        assert!(s2.rights().role("Бухгалтер").is_some());
        assert!(s2.login("Бухгалтер").is_ok());
        assert!(s2.has_right("Заказы", Right::Post));
        assert!(!s2.has_right("Товары", Right::Delete));
        assert!(s2.begin_catalog_item("Товары", None).is_ok());
        s2.logout();
        assert!(s2.current_user().is_none());
    }

    #[test]
    fn session_apply_configuration_updates_rights() {
        use crate::meta::rights::Right;
        let mut s = Session::new();
        let mut model = ConfigModel::from_configuration(&s.db.config);
        model.add_role("НоваяРоль").unwrap();
        model
            .grant_role_right("НоваяРоль", "Номенклатура", Right::Read)
            .unwrap();
        model
            .add_user_with_roles("НовыйПользователь", "Новый", ["НоваяРоль"])
            .unwrap();
        s.apply_configuration(&model).unwrap();
        assert!(s.rights().role("НоваяРоль").is_some());
        assert!(s.rights().user("НовыйПользователь").is_some());
        s.login("новыйпользователь").unwrap();
        assert_eq!(s.current_user(), Some("НовыйПользователь"));
        assert!(s.has_right("Номенклатура", Right::Read));
        assert!(!s.has_right("Номенклатура", Right::Insert));

        let mut merged = ConfigModel::new("Проект", "Проект");
        merged.add_catalog("Валюты", "Валюты").unwrap();
        merged.add_role("МодельнаяРоль").unwrap();
        merged
            .grant_role_right("МодельнаяРоль", "Валюты", Right::Read)
            .unwrap();
        merged
            .add_user_with_roles("Второй", "Второй", ["МодельнаяРоль"])
            .unwrap();
        s.apply_configuration_merged(&merged).unwrap();
        assert!(s.rights().role("МодельнаяРоль").is_some());
        // Base roles from the database configuration are preserved.
        assert!(s.rights().role("НоваяРоль").is_some());
        assert!(s.rights().user("Второй").is_some());
        assert!(s.login("Второй").is_ok());
    }

    fn sample_raw_store() -> crate::core::raw_store::RawTableStore {
        use crate::core::raw_store::{RawTable, RawTableStore, RawValue};
        let mut store = RawTableStore::new();
        store.insert(RawTable {
            name: "Document56_VT57".into(),
            schema_name: "VT57".into(),
            kind: "I".into(),
            owner: "Document56".into(),
            fields: vec!["LineNo58".into(), "Fld59".into()],
            field_types: vec![vec!["N".into()], vec!["S".into()]],
            rows: vec![vec![
                RawValue::Number(1.0),
                RawValue::String("строка".into()),
            ]],
            prefixes: Vec::new(),
        });
        store
    }

    #[test]
    fn raw_tables_survive_apply_configuration_and_data_snapshot() {
        use crate::core::raw_store::RawValue;

        let mut s = Session::new();
        s.db.set_raw_tables(sample_raw_store());

        // Full-synchronization apply via Db::transaction keeps raw tables.
        let model = ConfigModel::from_configuration(&s.db.config);
        s.apply_configuration(&model).unwrap();
        let raw = s.db.raw_table("VT57").expect("raw preserved after apply");
        assert_eq!(raw.row_count(), 1);
        assert_eq!(
            raw.field_value(0, "Fld59"),
            Some(&RawValue::String("строка".into()))
        );

        // Merge apply keeps them as well.
        let mut merged = ConfigModel::new("Проект", "Проект");
        merged.add_catalog("Валюты", "Валюты").unwrap();
        s.apply_configuration_merged(&merged).unwrap();
        assert!(s.db.raw_table("Document56_VT57").is_some());

        // Data snapshot round trip (no raw data in the snapshot) keeps them.
        let snapshot = s.data_snapshot().unwrap();
        s.load_data_snapshot(&snapshot).unwrap();
        assert!(s.db.raw_table("VT57").is_some());
        assert_eq!(s.db.raw_table("VT57").unwrap().field_value(0, "Fld59"),
            Some(&RawValue::String("строка".into())));
    }

    #[test]
    fn session_login_with_password_rls_and_snapshot_keep_users_and_passwords() {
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
        model.add_role("Администратор").unwrap();
        model
            .add_user(
                UserDef::new("Иванов")
                    .with_role("Менеджер")
                    .with_password("секрет"),
            )
            .unwrap();
        model
            .add_user(
                UserDef::new("Админ")
                    .with_role("Администратор")
                    .with_password("админ"),
            )
            .unwrap();

        let mut s = Session::from_model(&model).unwrap();
        assert!(s.login("Иванов").is_err());
        assert!(s.login_with_password("Иванов", "неверный").is_err());
        assert!(s.current_user().is_none());
        assert!(s.login_with_password("админ", "админ").is_ok());
        assert_eq!(s.current_user(), Some("Админ"));
        s.db.create_catalog_item("Товары", "", "A").unwrap();
        s.db.create_catalog_item("Товары", "", "B").unwrap();
        s.logout();

        s.login_with_password("иванов", "секрет").unwrap();
        assert_eq!(s.current_user(), Some("Иванов"));
        assert_eq!(
            s.row_restrictions("Товары"),
            vec!["Наименование = 'A'".to_string()]
        );
        let visible: Vec<&str> = s
            .db
            .visible_catalog_items("Товары")
            .iter()
            .map(|i| i.description.as_str())
            .collect();
        assert_eq!(visible, vec!["A"]);
        // Password is never echoed in error messages.
        s.logout();
        let err = s.login_with_password("Иванов", "супер-секрет-123").unwrap_err();
        assert!(!err.contains("супер-секрет-123"), "{}", err);
        assert!(s.login_with_password("Иванов", "секрет").is_ok());

        // Data snapshot round trip keeps the live rights, users and passwords.
        let snapshot = s.data_snapshot().unwrap();
        assert!(!snapshot.contains("секрет"));
        s.load_data_snapshot(&snapshot).unwrap();
        s.logout();
        assert!(s.login_with_password("Иванов", "плохой").is_err());
        assert!(s.login_with_password("Иванов", "секрет").is_ok());
        assert_eq!(s.db.visible_catalog_items("Товары").len(), 1);

        // Project text round trip and a fresh session keep passwords/RLS.
        let text = model.save_to_str();
        assert!(!text.contains("секрет"));
        let loaded = ConfigModel::load_from_str(&text).unwrap();
        let mut fresh = Session::from_model(&loaded).unwrap();
        assert!(fresh.login("Иванов").is_err());
        fresh.login_with_password("Иванов", "секрет").unwrap();
        assert_eq!(fresh.row_restrictions("Товары").len(), 1);
        fresh.logout();
        fresh.login_with_password("Админ", "админ").unwrap();
        assert!(fresh.row_restrictions("Товары").is_empty());
    }

    #[test]
    fn session_session_parameters_wrappers() {
        let mut s = Session::new();
        assert_eq!(s.session_parameter("Организация"), None);
        s.set_session_parameter("Организация", Value::String("Заря".into()));
        assert_eq!(
            s.session_parameter("организация"),
            Some(Value::String("Заря".into()))
        );
        assert_eq!(s.session_parameters().len(), 1);
        assert_eq!(
            s.remove_session_parameter("ОРГАНИЗАЦИЯ"),
            Some(Value::String("Заря".into()))
        );
        s.set_session_parameter("&A", Value::Number(1.0));
        assert_eq!(s.session_parameter("a"), Some(Value::Number(1.0)));
        s.clear_session_parameters();
        assert!(s.session_parameters().is_empty());
    }

    #[test]
    fn session_from_configuration_auto_wires_rls_login_params_and_snapshot() {
        use crate::meta::rights::{RlsTemplate, User, RIGHT_GUID_READ};
        use crate::meta::{MetadataRef, ObjectExtras, RoleRights};
        use std::collections::HashMap;

        let mut config = demo_configuration();
        config.metadata_refs.push(MetadataRef {
            guid: "role-reader".into(),
            kind_code: 6,
            name: "Читатель".into(),
            synonym: "Читатель".into(),
        });
        let mut restrictions = BTreeMap::new();
        restrictions.insert(
            "Читатель".to_string(),
            vec!["ГДЕ Наименование = &ТекущийПользователь".to_string()],
        );
        let mut extras = HashMap::new();
        extras.insert(
            "Номенклатура".to_string(),
            ObjectExtras {
                rights: vec![RoleRights {
                    role_guid: "role-reader".into(),
                    role_name: "Читатель".into(),
                    granted_rights: vec![RIGHT_GUID_READ.into()],
                }],
                row_restrictions: restrictions,
                ..Default::default()
            },
        );
        config.object_extras = extras;

        let mut s = Session::from_configuration(config);
        s.db.create_catalog_item("Номенклатура", "", "Иванов").unwrap();
        s.db.create_catalog_item("Номенклатура", "", "Петров").unwrap();
        s.db.rights_mut()
            .add_user(User::new("Иванов").with_role("Читатель"))
            .unwrap();
        assert!(s.visible_catalog_items("Номенклатура").is_empty());
        s.login("Иванов").unwrap();
        assert_eq!(
            s.session_parameter("ТекущийПользователь"),
            Some(Value::String("Иванов".into()))
        );
        let names: Vec<&str> = s
            .visible_catalog_items("Номенклатура")
            .iter()
            .map(|i| i.description.as_str())
            .collect();
        assert_eq!(names, vec!["Иванов"]);
        assert_eq!(s.row_restrictions("Номенклатура").len(), 1);

        // Runtime RLS state survives a data snapshot round trip.
        let template = RlsTemplate::from_signature(
            "ДляОбъекта(ПолеОбъекта)",
            "ГДЕ #ПолеОбъекта = &ТекущийПользователь",
        );
        s.db.set_rls_template(template.clone());
        let snapshot = s.data_snapshot().unwrap();
        let mut restored = Session::new();
        restored.load_data_snapshot(&snapshot).unwrap();
        assert_eq!(
            restored.session_parameter("ТекущийПользователь"),
            Some(Value::String("Иванов".into()))
        );
        assert_eq!(restored.db.rls_templates(), &[template]);
    }

    #[test]
    fn session_api_views_crud_document_posting_register_and_query() {
        let mut s = Session::new();

        // Metadata and forms.
        let metadata = s.metadata_json();
        assert!(metadata.contains("\"name\":\"Номенклатура\""));
        assert!(metadata.contains("\"kind\":\"Catalog\""));
        assert!(metadata.contains("\"name\":\"Товары\""));
        let forms = s.forms_json(Some("Заказы")).unwrap();
        assert!(forms.contains("\"kind\":\"list\""));
        assert!(forms.contains("\"kind\":\"item\""));
        assert!(s.forms_json(Some("НетSuch")).unwrap_err().contains("not found"));

        // Catalog CRUD through the Session wrapper.
        let mut attrs = BTreeMap::new();
        attrs.insert("Цена".to_string(), Value::Number(100.0));
        let code = s
            .create_catalog_item("Номенклатура", "", "Товар", &attrs)
            .unwrap();
        let items = s.catalog_items_json("Номенклатура").unwrap();
        assert!(items.contains("\"key\":\"000000001\""));
        assert!(items.contains("\"Цена\":100"));
        let item = s.catalog_item_json("Номенклатура", &code).unwrap();
        assert!(item.contains("\"description\":\"Товар\""));
        let mut patch = BTreeMap::new();
        patch.insert("Цена".to_string(), Value::Number(250.0));
        s.update_catalog_item("Номенклатура", &code, Some("Товар-2"), Some(&patch))
            .unwrap();
        let item = s.catalog_item_json("Номенклатура", &code).unwrap();
        assert!(item.contains("\"description\":\"Товар-2\""));
        assert!(item.contains("\"Цена\":250"));

        // List and item forms JSON, write and post.
        s.open_list_form("Номенклатура").unwrap();
        let list = s.list_json().unwrap();
        assert!(list.contains("\"object\":\"Номенклатура\""));
        assert!(list.contains("\"description\":\"Товар-2\""));
        s.open_item_form("Заказы", None).unwrap();
        assert!(s.item_json().unwrap().contains("\"isNew\":true"));
        s.item_set_field("Комментарий", Value::String("Тест".into()))
            .unwrap();
        s.item_add_row("Товары").unwrap();
        s.item_set_cell(
            "Товары",
            0,
            "Номенклатура",
            Value::Ref(crate::core::Ref::new("Номенклатура", &code)),
        )
        .unwrap();
        s.item_set_cell("Товары", 0, "Количество", Value::Number(2.0))
            .unwrap();
        s.post_item().unwrap();
        let number = s.item_number();
        assert!(!number.is_empty());
        let posted_item = s.item_json().unwrap();
        assert!(posted_item.contains("\"posted\":true"));
        assert!(posted_item.contains("\"Комментарий\":\"Тест\""));

        // Document view, register views (movement and balance) after posting.
        let doc = s.document_json("Заказы", &number).unwrap();
        assert!(doc.contains("\"posted\":true"));
        assert!(s.documents_json("Заказы").unwrap().contains("\"count\":1"));
        let movements = s.register_json("ОстаткиТоваров", None).unwrap();
        assert!(movements.contains("\"view\":\"movements\""));
        assert!(movements.contains("\"count\":1"));
        let balances = s.register_json("ОстаткиТоваров", Some("balances")).unwrap();
        assert!(balances.contains("\"view\":\"balances\""));
        assert!(balances.contains("\"balance\":2"));
        assert!(s
            .register_json("Заказы", None)
            .unwrap_err()
            .contains("not a register"));

        // Unpost clears register movements; post again restores them.
        s.unpost_document_by_number("Заказы", &number).unwrap();
        assert!(s
            .register_json("ОстаткиТоваров", None)
            .unwrap()
            .contains("\"count\":0"));
        s.post_document_by_number("Заказы", &number).unwrap();
        assert!(s
            .register_json("ОстаткиТоваров", None)
            .unwrap()
            .contains("\"count\":1"));

        // Direct document save and query execution.
        let saved = s
            .save_document_data(
                "Заказы",
                None,
                Some("01.01.2026 10:00:00"),
                None,
                None,
            )
            .unwrap();
        assert_eq!(saved.len(), 8);
        let query = s
            .execute_query(
                "ВЫБРАТЬ Количество ИЗ РегистрНакопления.ОстаткиТоваров",
                &BTreeMap::new(),
            )
            .unwrap();
        assert_eq!(query.columns.len(), 1);
        assert!(!query.rows.is_empty());
        let query_with_param = s.execute_query(
            "ВЫБРАТЬ Наименование ИЗ Справочник.Номенклатура ГДЕ Цена = &Цена",
            &BTreeMap::from([("Цена".to_string(), Value::Number(250.0))]),
        );
        assert!(query_with_param.is_ok());

        // Session parameters JSON and value encoding.
        s.set_session_parameter("Фильтр", Value::String("A\"B".into()));
        let params = s.session_parameters_json();
        assert!(params.contains("\"фильтр\":\"A\\\"B\""));
        assert_eq!(
            value_json(&Value::Ref(crate::core::Ref::new("Номенклатура", "001"))),
            "{\"type\":\"ref\",\"object\":\"Номенклатура\",\"key\":\"001\"}"
        );
        assert_eq!(value_json(&Value::Number(1.5)), "1.5");
        assert_eq!(value_json(&Value::Bool(true)), "true");
        assert_eq!(value_json(&Value::Null), "null");

        // Delete removes the item from JSON views.
        s.delete_catalog_item("Номенклатура", &code).unwrap();
        assert!(s
            .catalog_items_json("Номенклатура")
            .unwrap()
            .contains("\"count\":0"));
    }

    #[test]
    fn shared_base_sessions_use_cow_and_isolate_until_flatten() {
        let mut base = Db::new(demo_configuration());
        base.create_catalog_item("Номенклатура", "001", "Base item").unwrap();
        let base = std::sync::Arc::new(base);

        let mut a = Session::with_db((*base).clone());
        let b = Session::with_db((*base).clone());
        // Forked sessions share the immutable collections behind Arc.
        assert!(a.db.catalogs.ptr_eq(&b.db.catalogs));
        assert!(a.db.documents.ptr_eq(&b.db.documents));
        assert!(std::sync::Arc::ptr_eq(
            &a.db.raw_tables,
            &b.db.raw_tables
        ));
        assert_eq!(base.catalog_items("Номенклатура").len(), 1);

        // Session A's delta is not visible in B, the shared base or snapshots.
        a.db.create_catalog_item("Номенклатура", "002", "A only item")
            .unwrap();
        assert_eq!(a.db.catalog_items("Номенклатура").len(), 2);
        assert_eq!(b.db.catalog_items("Номенклатура").len(), 1);
        assert!(b
            .catalog_items_json("Номенклатура")
            .unwrap()
            .contains("\"count\":1"));
        assert!(!b
            .catalog_items_json("Номенклатура")
            .unwrap()
            .contains("A only item"));
        assert_eq!(base.catalog_items("Номенклатура").len(), 1);
        assert!(!b.data_snapshot().unwrap().contains("A only item"));

        // Flattening A (its snapshot) includes base + A's delta and round-trips
        // into a fresh session; B and the base stay untouched.
        let a_snapshot = a.data_snapshot().unwrap();
        assert!(a_snapshot.contains("A only item"));
        let mut restored = Session::new();
        restored.load_data_snapshot(&a_snapshot).unwrap();
        assert_eq!(restored.db.catalog_items("Номенклатура").len(), 2);
        assert_eq!(base.catalog_items("Номенклатура").len(), 1);
        assert_eq!(b.db.catalog_items("Номенклатура").len(), 1);

        // Restoring B's snapshot into A discards A's delta atomically; its own
        // subsequent change is again invisible to restored/B.
        let b_snapshot = b.data_snapshot().unwrap();
        a.load_data_snapshot(&b_snapshot).unwrap();
        assert_eq!(a.db.catalog_items("Номенклатура").len(), 1);
        assert_eq!(restored.db.catalog_items("Номенклатура").len(), 2);
        a.db
            .create_catalog_item("Номенклатура", "003", "After restore")
            .unwrap();
        assert_eq!(b.db.catalog_items("Номенклатура").len(), 1);
        assert!(!b.data_snapshot().unwrap().contains("After restore"));

        // A broken snapshot leaves the session unchanged.
        assert!(a.load_data_snapshot("not a snapshot").is_err());
        assert_eq!(a.db.catalog_items("Номенклатура").len(), 2);
    }

    #[test]
    fn shared_config_session_detaches_a_private_copy_on_config_apply() {
        let mut base = prepare_shared_base(Db::new(demo_configuration()));
        let shared = std::mem::replace(&mut base.config, placeholder_configuration());
        let original_objects = shared.objects.len();
        let mut session = Session::with_shared_db(base);
        session.install_shared_config(shared);
        assert!(session.uses_shared_config());

        let model = ConfigModel::from_configuration(&session.db.config);
        session.apply_configuration(&model).unwrap();
        assert!(!session.uses_shared_config());
        let stashed = session.take_stashed_config().expect("original parked");
        assert_eq!(stashed.objects.len(), original_objects);
        assert_eq!(session.db.config.objects.len(), original_objects);
        assert!(session.db.estimated_exclusive_bytes() > 0);
    }

    #[test]
    fn concurrent_shared_base_forks_do_not_interfere() {
        let mut base = Db::new(demo_configuration());
        base.create_catalog_item("Номенклатура", "000", "Base item").unwrap();
        let base = std::sync::Arc::new(base);
        let mut handles = Vec::new();
        for t in 0..4usize {
            let base = std::sync::Arc::clone(&base);
            handles.push(std::thread::spawn(move || {
                let mut session = Session::with_db((*base).clone());
                for i in 0..25 {
                    session
                        .db
                        .create_catalog_item(
                            "Номенклатура",
                            &format!("{}{:04}", t, i),
                            &format!("Thread {} item {}", t, i),
                        )
                        .unwrap();
                }
                // Concurrent read/query while others write (snapshot isolation).
                let _ = session.data_snapshot().unwrap();
                let count = session.db.catalog_items("Номенклатура").len();
                let snapshot = session.data_snapshot().unwrap();
                (t, count, snapshot)
            }));
        }
        for handle in handles {
            let (t, count, snapshot) = handle.join().unwrap();
            assert_eq!(count, 26);
            assert!(snapshot.contains(&format!("Thread {} item 24", t)));
            for other in 0..4usize {
                if other != t {
                    assert!(!snapshot.contains(&format!("Thread {} item 0", other)));
                }
            }
        }
        assert_eq!(base.catalog_items("Номенклатура").len(), 1);
    }
}
