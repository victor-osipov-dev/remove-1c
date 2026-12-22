//! Designer layer: editable configuration model and project management.
//!
//! The `meta` layer holds the configuration schema as loaded from an infobase
//! or a `.cf` file. The designer needs an *editable* representation with
//! validation, plus its own human-readable persistence format, so a
//! configuration can be changed and saved without touching an infobase.
//!
//! [`model`] provides that editable model; [`project`] adds project lifecycle
//! (open/save/revert, dirty tracking, recent projects).

pub mod check;
pub mod diff;
pub mod editor;
pub mod model;
pub mod obj_editor;
pub mod project;
pub mod query_console;

pub use check::{check_model, check_model_to_string, has_errors, CheckIssue, CheckSeverity};
pub use diff::{
    diff_model_against_configuration, diff_model_against_db, ConfigDiff, DiffEntry,
};
pub use model::{
    AttrDef, CatalogDef, ConfigModel, DocumentDef, ModelError, ObjectRef, TabularDef, TypeDef,
};
pub use project::{Project, ProjectError, RecentProjects};
