//! Edit operations of the configurator: every call changes a [`Project`] and
//! marks it dirty on success.
//!
//! The operations wrap [`ConfigModel`]'s editing API (and add the few setters
//! it does not have, such as object/attribute synonyms) so the GUI has one
//! place to call. The contract is uniform:
//!
//! * a successful edit changes the model and sets [`Project::dirty`];
//! * an error leaves the model *and* the dirty flag untouched (all checks run
//!   before the first mutation).
//!
//! Module sources are plain strings: the GUI keeps the edited text in its own
//! buffer and hands the whole buffer to [`set_object_module`] or
//! [`set_form_module`] when the user applies it.

use super::model::{
    AttrDef, ConfigModel, FormAttrDef, FormCommandDef, FormDef, FormElementDef, FormKind,
    ModelError, ObjectRef, PreservedObject, TabularDef, TypeDef,
};
use super::project::Project;

// ---------------------------------------------------------------------------
// Object access (catalogs and documents share these fields)
// ---------------------------------------------------------------------------

enum ObjectMut<'a> {
    Catalog(&'a mut super::model::CatalogDef),
    Document(&'a mut super::model::DocumentDef),
}

impl ObjectMut<'_> {
    fn synonym_mut(&mut self) -> &mut String {
        match self {
            ObjectMut::Catalog(c) => &mut c.synonym,
            ObjectMut::Document(d) => &mut d.synonym,
        }
    }

    fn module_mut(&mut self) -> &mut String {
        match self {
            ObjectMut::Catalog(c) => &mut c.module,
            ObjectMut::Document(d) => &mut d.module,
        }
    }

    fn attributes_mut(&mut self) -> &mut Vec<AttrDef> {
        match self {
            ObjectMut::Catalog(c) => &mut c.attributes,
            ObjectMut::Document(d) => &mut d.attributes,
        }
    }

    fn tabular_sections_mut(&mut self) -> &mut Vec<TabularDef> {
        match self {
            ObjectMut::Catalog(c) => &mut c.tabular_sections,
            ObjectMut::Document(d) => &mut d.tabular_sections,
        }
    }

    fn forms_mut(&mut self) -> &mut Vec<FormDef> {
        match self {
            ObjectMut::Catalog(c) => &mut c.forms,
            ObjectMut::Document(d) => &mut d.forms,
        }
    }
}

fn object_mut<'a>(
    model: &'a mut ConfigModel,
    object: &ObjectRef,
) -> Result<ObjectMut<'a>, ModelError> {
    match object {
        ObjectRef::Catalog(name) => model
            .catalogs
            .iter_mut()
            .find(|c| &c.name == name)
            .map(ObjectMut::Catalog)
            .ok_or_else(|| ModelError::NotFound {
                kind: "catalog",
                name: name.clone(),
            }),
        ObjectRef::Document(name) => model
            .documents
            .iter_mut()
            .find(|d| &d.name == name)
            .map(ObjectMut::Document)
            .ok_or_else(|| ModelError::NotFound {
                kind: "document",
                name: name.clone(),
            }),
    }
}

fn find_attribute_mut<'a>(
    attributes: &'a mut [AttrDef],
    name: &str,
) -> Result<&'a mut AttrDef, ModelError> {
    attributes
        .iter_mut()
        .find(|a| a.name == name)
        .ok_or_else(|| ModelError::NotFound {
            kind: "attribute",
            name: name.to_string(),
        })
}

fn find_form_mut<'a>(forms: &'a mut [FormDef], name: &str) -> Result<&'a mut FormDef, ModelError> {
    forms
        .iter_mut()
        .find(|f| f.name == name)
        .ok_or_else(|| ModelError::NotFound {
            kind: "form",
            name: name.to_string(),
        })
}

fn find_element_mut<'a>(
    elements: &'a mut [FormElementDef],
    name: &str,
) -> Result<&'a mut FormElementDef, ModelError> {
    elements
        .iter_mut()
        .find(|e| e.name == name)
        .ok_or_else(|| ModelError::NotFound {
            kind: "form element",
            name: name.to_string(),
        })
}

/// Attributes and tabular sections of a catalog or document, in that order.
fn object_data<'a>(
    model: &'a ConfigModel,
    object: &ObjectRef,
) -> Result<(&'a [AttrDef], &'a [TabularDef]), ModelError> {
    match object {
        ObjectRef::Catalog(name) => model
            .catalog(name)
            .map(|c| (c.attributes.as_slice(), c.tabular_sections.as_slice())),
        ObjectRef::Document(name) => model
            .document(name)
            .map(|d| (d.attributes.as_slice(), d.tabular_sections.as_slice())),
    }
    .ok_or_else(|| ModelError::NotFound {
        kind: match object {
            ObjectRef::Catalog(_) => "catalog",
            ObjectRef::Document(_) => "document",
        },
        name: match object {
            ObjectRef::Catalog(name) | ObjectRef::Document(name) => name.clone(),
        },
    })
}

/// Whether `path` names an attribute, a tabular section or a tabular column
/// (`<section>.<column>`) of the object.
///
/// This mirrors the data-path check of [`super::check`]; the editor keeps its
/// own copy because the check module exposes only the whole-model entry point.
fn data_path_resolves(path: &str, attributes: &[AttrDef], sections: &[TabularDef]) -> bool {
    if attributes.iter().any(|a| a.name == path) {
        return true;
    }
    if sections.iter().any(|s| s.name == path) {
        return true;
    }
    match path.split_once('.') {
        Some((table, column)) => sections
            .iter()
            .find(|s| s.name == table)
            .is_some_and(|s| s.attributes.iter().any(|a| a.name == column)),
        None => false,
    }
}

fn data_path_warning(path: &str, object: &ObjectRef) -> String {
    let object_name = match object {
        ObjectRef::Catalog(name) | ObjectRef::Document(name) => name,
    };
    format!(
        "data path '{}' does not resolve to an attribute or tabular section of '{}'",
        path, object_name
    )
}

/// Result of an edit that can succeed with warnings.
///
/// Warnings never block the edit: when they are returned the model has already
/// been changed. An empty list means the edit was fully consistent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditOutcome {
    pub warnings: Vec<String>,
}

impl EditOutcome {
    /// Outcome without warnings.
    pub fn clean() -> EditOutcome {
        EditOutcome::default()
    }

    /// `true` when no warning was produced.
    pub fn is_clean(&self) -> bool {
        self.warnings.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Configuration and object properties
// ---------------------------------------------------------------------------

/// Set the configuration synonym.
pub fn set_config_synonym(project: &mut Project, synonym: &str) -> Result<(), ModelError> {
    project.model.synonym = synonym.to_string();
    project.mark_dirty();
    Ok(())
}

/// Change the synonym of a preserved (non-catalog/document/register) object
/// and refresh its verbatim V8 snapshot.
pub fn set_preserved_object_synonym(
    project: &mut Project,
    name: &str,
    synonym: &str,
) -> Result<(), ModelError> {
    let not_found = || ModelError::NotFound {
        kind: "object".into(),
        name: name.to_string(),
    };
    let preserved = project
        .model
        .preserved_objects
        .iter_mut()
        .find(|p| p.name == name)
        .ok_or_else(not_found)?;
    let mut meta = preserved.to_metadata().ok_or_else(not_found)?;
    meta.synonym = synonym.to_string();
    *preserved = PreservedObject::from_metadata(&meta).ok_or_else(not_found)?;
    project.mark_dirty();
    Ok(())
}

pub fn add_preserved_attribute(
    project: &mut Project,
    object: &str,
    attribute: AttrDef,
) -> Result<(), ModelError> {
    project.model.add_preserved_attribute(object, attribute)?;
    project.mark_dirty();
    Ok(())
}

pub fn remove_preserved_attribute(
    project: &mut Project,
    object: &str,
    attribute: &str,
) -> Result<(), ModelError> {
    project.model.remove_preserved_attribute(object, attribute)?;
    project.mark_dirty();
    Ok(())
}

pub fn rename_preserved_attribute(
    project: &mut Project,
    object: &str,
    old: &str,
    new: &str,
) -> Result<(), ModelError> {
    project
        .model
        .rename_preserved_attribute(object, old, new)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_preserved_attribute_synonym(
    project: &mut Project,
    object: &str,
    attribute: &str,
    synonym: &str,
) -> Result<(), ModelError> {
    project
        .model
        .set_preserved_attribute_synonym(object, attribute, synonym)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_preserved_attribute_type(
    project: &mut Project,
    object: &str,
    attribute: &str,
    ty: TypeDef,
) -> Result<(), ModelError> {
    project
        .model
        .set_preserved_attribute_type(object, attribute, ty)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_preserved_object_module(
    project: &mut Project,
    object: &str,
    module: &str,
) -> Result<(), ModelError> {
    project.model.set_preserved_object_module(object, module)?;
    project.mark_dirty();
    Ok(())
}

pub fn add_preserved_tabular_section(
    project: &mut Project,
    object: &str,
    section: TabularDef,
) -> Result<(), ModelError> {
    project
        .model
        .add_preserved_tabular_section(object, section)?;
    project.mark_dirty();
    Ok(())
}

pub fn remove_preserved_tabular_section(
    project: &mut Project,
    object: &str,
    section: &str,
) -> Result<(), ModelError> {
    project
        .model
        .remove_preserved_tabular_section(object, section)?;
    project.mark_dirty();
    Ok(())
}

pub fn rename_preserved_tabular_section(
    project: &mut Project,
    object: &str,
    old: &str,
    new: &str,
) -> Result<(), ModelError> {
    project
        .model
        .rename_preserved_tabular_section(object, old, new)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_preserved_tabular_section_synonym(
    project: &mut Project,
    object: &str,
    section: &str,
    synonym: &str,
) -> Result<(), ModelError> {
    project
        .model
        .set_preserved_tabular_section_synonym(object, section, synonym)?;
    project.mark_dirty();
    Ok(())
}

pub fn add_preserved_tabular_attribute(
    project: &mut Project,
    object: &str,
    section: &str,
    attribute: AttrDef,
) -> Result<(), ModelError> {
    project
        .model
        .add_preserved_tabular_attribute(object, section, attribute)?;
    project.mark_dirty();
    Ok(())
}

pub fn remove_preserved_tabular_attribute(
    project: &mut Project,
    object: &str,
    section: &str,
    attribute: &str,
) -> Result<(), ModelError> {
    project
        .model
        .remove_preserved_tabular_attribute(object, section, attribute)?;
    project.mark_dirty();
    Ok(())
}

pub fn rename_preserved_tabular_attribute(
    project: &mut Project,
    object: &str,
    section: &str,
    old: &str,
    new: &str,
) -> Result<(), ModelError> {
    project
        .model
        .rename_preserved_tabular_attribute(object, section, old, new)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_preserved_tabular_attribute_synonym(
    project: &mut Project,
    object: &str,
    section: &str,
    attribute: &str,
    synonym: &str,
) -> Result<(), ModelError> {
    project.model.set_preserved_tabular_attribute_synonym(
        object, section, attribute, synonym,
    )?;
    project.mark_dirty();
    Ok(())
}

pub fn set_preserved_tabular_attribute_type(
    project: &mut Project,
    object: &str,
    section: &str,
    attribute: &str,
    ty: TypeDef,
) -> Result<(), ModelError> {
    project
        .model
        .set_preserved_tabular_attribute_type(object, section, attribute, ty)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_preserved_tabular_attribute_required(
    project: &mut Project,
    object: &str,
    section: &str,
    attribute: &str,
    required: bool,
) -> Result<(), ModelError> {
    project.model.set_preserved_tabular_attribute_required(
        object, section, attribute, required,
    )?;
    project.mark_dirty();
    Ok(())
}

pub fn add_preserved_form_element(
    project: &mut Project,
    object: &str,
    form: &str,
    element: &str,
    tag: i64,
) -> Result<(), ModelError> {
    project
        .model
        .add_preserved_form_element(object, form, element, tag)?;
    project.mark_dirty();
    Ok(())
}

pub fn remove_preserved_form_element(
    project: &mut Project,
    object: &str,
    form: &str,
    element: &str,
) -> Result<(), ModelError> {
    project
        .model
        .remove_preserved_form_element(object, form, element)?;
    project.mark_dirty();
    Ok(())
}

pub fn rename_preserved_form_element(
    project: &mut Project,
    object: &str,
    form: &str,
    old: &str,
    new: &str,
) -> Result<(), ModelError> {
    project
        .model
        .rename_preserved_form_element(object, form, old, new)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_preserved_form_element_tag(
    project: &mut Project,
    object: &str,
    form: &str,
    element: &str,
    tag: i64,
) -> Result<(), ModelError> {
    project
        .model
        .set_preserved_form_element_tag(object, form, element, tag)?;
    project.mark_dirty();
    Ok(())
}

pub fn add_preserved_form(
    project: &mut Project,
    object: &str,
    form: &str,
) -> Result<(), ModelError> {
    project.model.add_preserved_form(object, form)?;
    project.mark_dirty();
    Ok(())
}

pub fn remove_preserved_form(
    project: &mut Project,
    object: &str,
    form: &str,
) -> Result<(), ModelError> {
    project.model.remove_preserved_form(object, form)?;
    project.mark_dirty();
    Ok(())
}

pub fn rename_preserved_form(
    project: &mut Project,
    object: &str,
    old: &str,
    new: &str,
) -> Result<(), ModelError> {
    project
        .model
        .rename_preserved_form(object, old, new)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_preserved_form_module(
    project: &mut Project,
    object: &str,
    form: &str,
    module: &str,
) -> Result<(), ModelError> {
    project
        .model
        .set_preserved_form_module(object, form, module)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_preserved_attribute_required(
    project: &mut Project,
    object: &str,
    attribute: &str,
    required: bool,
) -> Result<(), ModelError> {
    project
        .model
        .set_preserved_attribute_required(object, attribute, required)?;
    project.mark_dirty();
    Ok(())
}

/// Set the synonym of a catalog or document.
pub fn set_object_synonym(
    project: &mut Project,
    object: &ObjectRef,
    synonym: &str,
) -> Result<(), ModelError> {
    *object_mut(&mut project.model, object)?.synonym_mut() = synonym.to_string();
    project.mark_dirty();
    Ok(())
}

/// Rename a catalog or document. References to the object follow the rename.
pub fn rename_object(
    project: &mut Project,
    object: &ObjectRef,
    new_name: &str,
) -> Result<(), ModelError> {
    match object {
        ObjectRef::Catalog(name) => project.model.rename_catalog(name, new_name)?,
        ObjectRef::Document(name) => project.model.rename_document(name, new_name)?,
    }
    project.mark_dirty();
    Ok(())
}

// ---------------------------------------------------------------------------
// Attributes
// ---------------------------------------------------------------------------

pub fn add_attribute(
    project: &mut Project,
    object: &ObjectRef,
    attribute: AttrDef,
) -> Result<(), ModelError> {
    project.model.add_attribute(object, attribute)?;
    project.mark_dirty();
    Ok(())
}

pub fn remove_attribute(
    project: &mut Project,
    object: &ObjectRef,
    name: &str,
) -> Result<(), ModelError> {
    project.model.remove_attribute(object, name)?;
    project.mark_dirty();
    Ok(())
}

pub fn rename_attribute(
    project: &mut Project,
    object: &ObjectRef,
    old: &str,
    new: &str,
) -> Result<(), ModelError> {
    project.model.rename_attribute(object, old, new)?;
    project.mark_dirty();
    Ok(())
}

/// Set an attribute synonym (attributes of objects and of tabular sections are
/// addressed the same way, `section` selects the tabular section).
pub fn set_attribute_synonym(
    project: &mut Project,
    object: &ObjectRef,
    section: Option<&str>,
    attribute: &str,
    synonym: &str,
) -> Result<(), ModelError> {
    let mut object_mut_ref = object_mut(&mut project.model, object)?;
    let attributes = match section {
        None => object_mut_ref.attributes_mut(),
        Some(section) => {
            let sections = object_mut_ref.tabular_sections_mut();
            &mut sections
                .iter_mut()
                .find(|s| s.name == section)
                .ok_or_else(|| ModelError::NotFound {
                    kind: "tabular section",
                    name: section.to_string(),
                })?
                .attributes
        }
    };
    find_attribute_mut(attributes, attribute)?.synonym = synonym.to_string();
    project.mark_dirty();
    Ok(())
}

pub fn set_attribute_type(
    project: &mut Project,
    object: &ObjectRef,
    attribute: &str,
    ty: TypeDef,
) -> Result<(), ModelError> {
    project.model.set_attribute_type(object, attribute, ty)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_attribute_required(
    project: &mut Project,
    object: &ObjectRef,
    attribute: &str,
    required: bool,
) -> Result<(), ModelError> {
    project.model.set_attribute_required(object, attribute, required)?;
    project.mark_dirty();
    Ok(())
}

// ---------------------------------------------------------------------------
// Tabular sections
// ---------------------------------------------------------------------------

pub fn add_tabular_section(
    project: &mut Project,
    object: &ObjectRef,
    section: TabularDef,
) -> Result<(), ModelError> {
    project.model.add_tabular_section(object, section)?;
    project.mark_dirty();
    Ok(())
}

pub fn remove_tabular_section(
    project: &mut Project,
    object: &ObjectRef,
    name: &str,
) -> Result<(), ModelError> {
    project.model.remove_tabular_section(object, name)?;
    project.mark_dirty();
    Ok(())
}

pub fn rename_tabular_section(
    project: &mut Project,
    object: &ObjectRef,
    old: &str,
    new: &str,
) -> Result<(), ModelError> {
    project.model.rename_tabular_section(object, old, new)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_tabular_section_synonym(
    project: &mut Project,
    object: &ObjectRef,
    section: &str,
    synonym: &str,
) -> Result<(), ModelError> {
    let mut object_mut_ref = object_mut(&mut project.model, object)?;
    let sections = object_mut_ref.tabular_sections_mut();
    sections
        .iter_mut()
        .find(|s| s.name == section)
        .ok_or_else(|| ModelError::NotFound {
            kind: "tabular section",
            name: section.to_string(),
        })?
        .synonym = synonym.to_string();
    project.mark_dirty();
    Ok(())
}

pub fn add_tabular_attribute(
    project: &mut Project,
    object: &ObjectRef,
    section: &str,
    attribute: AttrDef,
) -> Result<(), ModelError> {
    project
        .model
        .add_tabular_attribute(object, section, attribute)?;
    project.mark_dirty();
    Ok(())
}

pub fn remove_tabular_attribute(
    project: &mut Project,
    object: &ObjectRef,
    section: &str,
    attribute: &str,
) -> Result<(), ModelError> {
    project
        .model
        .remove_tabular_attribute(object, section, attribute)?;
    project.mark_dirty();
    Ok(())
}

pub fn rename_tabular_attribute(
    project: &mut Project,
    object: &ObjectRef,
    section: &str,
    old: &str,
    new: &str,
) -> Result<(), ModelError> {
    project
        .model
        .rename_tabular_attribute(object, section, old, new)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_tabular_attribute_type(
    project: &mut Project,
    object: &ObjectRef,
    section: &str,
    attribute: &str,
    ty: TypeDef,
) -> Result<(), ModelError> {
    project
        .model
        .set_tabular_attribute_type(object, section, attribute, ty)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_tabular_attribute_required(
    project: &mut Project,
    object: &ObjectRef,
    section: &str,
    attribute: &str,
    required: bool,
) -> Result<(), ModelError> {
    project
        .model
        .set_tabular_attribute_required(object, section, attribute, required)?;
    project.mark_dirty();
    Ok(())
}

// ---------------------------------------------------------------------------
// Forms and form elements
// ---------------------------------------------------------------------------

pub fn add_form(
    project: &mut Project,
    object: &ObjectRef,
    name: &str,
    synonym: &str,
    kind: FormKind,
) -> Result<(), ModelError> {
    project
        .model
        .add_form(object, FormDef::new(name, synonym, kind))?;
    project.mark_dirty();
    Ok(())
}

pub fn remove_form(project: &mut Project, object: &ObjectRef, name: &str) -> Result<(), ModelError> {
    project.model.remove_form(object, name)?;
    project.mark_dirty();
    Ok(())
}

pub fn rename_form(
    project: &mut Project,
    object: &ObjectRef,
    old: &str,
    new: &str,
) -> Result<(), ModelError> {
    project.model.rename_form(object, old, new)?;
    project.mark_dirty();
    Ok(())
}

pub fn set_form_synonym(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    synonym: &str,
) -> Result<(), ModelError> {
    let mut object_mut_ref = object_mut(&mut project.model, object)?;
    let forms = object_mut_ref.forms_mut();
    forms
        .iter_mut()
        .find(|f| f.name == form)
        .ok_or_else(|| ModelError::NotFound {
            kind: "form",
            name: form.to_string(),
        })?
        .synonym = synonym.to_string();
    project.mark_dirty();
    Ok(())
}

/// Change the kind of a form (item, list, choice or an engine-specific one).
pub fn set_form_kind(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    kind: FormKind,
) -> Result<(), ModelError> {
    let mut object_mut_ref = object_mut(&mut project.model, object)?;
    find_form_mut(object_mut_ref.forms_mut(), form)?.kind = kind;
    project.mark_dirty();
    Ok(())
}

pub fn add_form_element(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    element: FormElementDef,
) -> Result<(), ModelError> {
    project.model.add_form_element(object, form, element)?;
    project.mark_dirty();
    Ok(())
}

pub fn remove_form_element(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    element: &str,
) -> Result<(), ModelError> {
    project.model.remove_form_element(object, form, element)?;
    project.mark_dirty();
    Ok(())
}

/// Rename a form element (element names are unique within the form).
pub fn rename_form_element(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    old: &str,
    new: &str,
) -> Result<(), ModelError> {
    project
        .model
        .rename_form_element(object, form, old, new)?;
    project.mark_dirty();
    Ok(())
}

/// Change the control kind of a form element (`field`, `table`, `group`, ...).
///
/// The kind is a free-form string in the model, but an empty one is rejected
/// like an empty name.
pub fn set_form_element_kind(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    element: &str,
    kind: &str,
) -> Result<(), ModelError> {
    if kind.trim().is_empty() {
        return Err(ModelError::EmptyName);
    }
    let mut object_mut_ref = object_mut(&mut project.model, object)?;
    let form_def = find_form_mut(object_mut_ref.forms_mut(), form)?;
    find_element_mut(&mut form_def.elements, element)?.kind = kind.to_string();
    project.mark_dirty();
    Ok(())
}

/// Set (`Some`) or clear (`None`) the title of a form element.
pub fn set_form_element_title(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    element: &str,
    title: Option<String>,
) -> Result<(), ModelError> {
    let mut object_mut_ref = object_mut(&mut project.model, object)?;
    let form_def = find_form_mut(object_mut_ref.forms_mut(), form)?;
    find_element_mut(&mut form_def.elements, element)?.title = title;
    project.mark_dirty();
    Ok(())
}

/// Set (`Some`) or clear (`None`, or `Some("")`) the data path of a form
/// element.
///
/// The path is checked against the attributes and tabular sections of the
/// owning object. A path that does not resolve is still stored (the user may be
/// editing it in several steps) but reported in [`EditOutcome::warnings`].
pub fn set_form_element_data_path(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    element: &str,
    data_path: Option<String>,
) -> Result<EditOutcome, ModelError> {
    // An empty path means "no data path", exactly like `None`.
    let data_path = data_path.filter(|path| !path.trim().is_empty());
    let warnings = match &data_path {
        Some(path) => {
            let (attributes, sections) = object_data(&project.model, object)?;
            if data_path_resolves(path, attributes, sections) {
                Vec::new()
            } else {
                vec![data_path_warning(path, object)]
            }
        }
        None => Vec::new(),
    };
    let mut object_mut_ref = object_mut(&mut project.model, object)?;
    let form_def = find_form_mut(object_mut_ref.forms_mut(), form)?;
    find_element_mut(&mut form_def.elements, element)?.data_path = data_path;
    project.mark_dirty();
    Ok(EditOutcome { warnings })
}

// ---------------------------------------------------------------------------
// Module sources
// ---------------------------------------------------------------------------

/// Replace the object module source.
///
/// An empty string clears the module. Setting the text the object already has
/// is a no-op and does not mark the project dirty.
pub fn set_object_module(
    project: &mut Project,
    object: &ObjectRef,
    source: &str,
) -> Result<(), ModelError> {
    let changed = {
        let mut object_mut_ref = object_mut(&mut project.model, object)?;
        let module = object_mut_ref.module_mut();
        if module == source {
            false
        } else {
            *module = source.to_string();
            true
        }
    };
    if changed {
        project.mark_dirty();
    }
    Ok(())
}

/// Replace a form module source.
///
/// An empty string clears the module. Setting the text the form already has is
/// a no-op and does not mark the project dirty.
pub fn set_form_module(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    source: &str,
) -> Result<(), ModelError> {
    let changed = {
        let mut object_mut_ref = object_mut(&mut project.model, object)?;
        let form_def = find_form_mut(object_mut_ref.forms_mut(), form)?;
        if form_def.module == source {
            false
        } else {
            form_def.module = source.to_string();
            true
        }
    };
    if changed {
        project.mark_dirty();
    }
    Ok(())
}

/// Replace all form attributes after validating their names for emptiness and
/// uniqueness. On error neither the model nor the dirty flag changes.
pub fn set_form_attributes(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    attributes: Vec<FormAttrDef>,
) -> Result<(), ModelError> {
    project
        .model
        .set_form_attributes(object, form, attributes)?;
    project.mark_dirty();
    Ok(())
}

/// Replace all form commands after validating their names for emptiness and
/// uniqueness.
pub fn set_form_commands(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    commands: Vec<FormCommandDef>,
) -> Result<(), ModelError> {
    project.model.set_form_commands(object, form, commands)?;
    project.mark_dirty();
    Ok(())
}

/// Replace all form elements after validating their names. Data paths that do
/// not resolve to an object attribute or tabular section are stored (as with
/// [`set_form_element_data_path`]) and reported in [`EditOutcome::warnings`].
pub fn set_form_elements(
    project: &mut Project,
    object: &ObjectRef,
    form: &str,
    elements: Vec<FormElementDef>,
) -> Result<EditOutcome, ModelError> {
    let (attributes, sections) = object_data(&project.model, object)?;
    let warnings = elements
        .iter()
        .filter_map(|element| {
            let path = element.data_path.as_deref()?;
            if path.trim().is_empty() || data_path_resolves(path, attributes, sections) {
                None
            } else {
                Some(format!(
                    "Элемент «{}»: {}",
                    element.name,
                    data_path_warning(path, object)
                ))
            }
        })
        .collect();
    project.model.set_form_elements(object, form, elements)?;
    project.mark_dirty();
    Ok(EditOutcome { warnings })
}

/// Object module source of a catalog or document.
pub fn object_module<'a>(
    model: &'a ConfigModel,
    object: &ObjectRef,
) -> Result<&'a str, ModelError> {
    model.module(object)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Project {
        let mut model = ConfigModel::new("Учёт", "Учёт");
        model.add_catalog("Номенклатура", "Номенклатура").unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Наименование", "Наименование", TypeDef::String),
            )
            .unwrap();
        model.add_document("Заказы", "Заказы").unwrap();
        model
            .add_tabular_section(
                &ObjectRef::document("Заказы"),
                TabularDef::new("Товары", "Товары"),
            )
            .unwrap();
        Project::new(model)
    }

    fn catalog() -> ObjectRef {
        ObjectRef::catalog("Номенклатура")
    }

    fn document() -> ObjectRef {
        ObjectRef::document("Заказы")
    }

    #[test]
    fn set_object_synonym_marks_dirty() {
        let mut project = sample();
        set_object_synonym(&mut project, &catalog(), "Товары").unwrap();
        assert_eq!(project.model.catalog("Номенклатура").unwrap().synonym, "Товары");
        assert!(project.is_dirty());
    }

    #[test]
    fn set_object_synonym_of_missing_object_keeps_model() {
        let mut project = sample();
        let before = project.model.clone();
        let err = set_object_synonym(&mut project, &ObjectRef::catalog("Нет"), "X").unwrap_err();
        assert!(matches!(err, ModelError::NotFound { .. }));
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn add_attribute_marks_dirty_and_rejects_duplicates() {
        let mut project = sample();
        add_attribute(
            &mut project,
            &catalog(),
            AttrDef::new("Цена", "Цена", TypeDef::Number { precision: 10, scale: 2 }),
        )
        .unwrap();
        assert!(project.is_dirty());
        let attrs = &project.model.catalog("Номенклатура").unwrap().attributes;
        assert_eq!(attrs.len(), 2);

        project.dirty = false;
        let before = project.model.clone();
        let err = add_attribute(
            &mut project,
            &catalog(),
            AttrDef::new("Цена", "Цена", TypeDef::String),
        )
        .unwrap_err();
        assert!(matches!(err, ModelError::DuplicateName { .. }));
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn remove_attribute_marks_dirty() {
        let mut project = sample();
        remove_attribute(&mut project, &catalog(), "Наименование").unwrap();
        assert!(project.model.catalog("Номенклатура").unwrap().attributes.is_empty());
        assert!(project.is_dirty());
    }

    #[test]
    fn remove_missing_attribute_keeps_model_and_dirty_flag() {
        let mut project = sample();
        let before = project.model.clone();
        assert!(remove_attribute(&mut project, &catalog(), "Нет").is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn rename_attribute_marks_dirty_and_checks_uniqueness() {
        let mut project = sample();
        add_attribute(
            &mut project,
            &catalog(),
            AttrDef::new("Цена", "", TypeDef::String),
        )
        .unwrap();
        project.dirty = false;
        rename_attribute(&mut project, &catalog(), "Цена", "Стоимость").unwrap();
        assert!(project.is_dirty());
        assert!(project
            .model
            .catalog("Номенклатура")
            .unwrap()
            .attributes
            .iter()
            .any(|a| a.name == "Стоимость"));

        project.dirty = false;
        let before = project.model.clone();
        assert!(rename_attribute(&mut project, &catalog(), "Стоимость", "Наименование").is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn set_attribute_synonym_type_and_required() {
        let mut project = sample();
        set_attribute_synonym(&mut project, &catalog(), None, "Наименование", "Название")
            .unwrap();
        set_attribute_type(&mut project, &catalog(), "Наименование", TypeDef::Bool).unwrap();
        set_attribute_required(&mut project, &catalog(), "Наименование", true).unwrap();
        let attr = &project.model.catalog("Номенклатура").unwrap().attributes[0];
        assert_eq!(attr.synonym, "Название");
        assert_eq!(attr.ty, TypeDef::Bool);
        assert!(attr.required);
        assert!(project.is_dirty());
    }

    #[test]
    fn add_and_remove_tabular_section_with_attributes() {
        let mut project = sample();
        add_tabular_section(&mut project, &document(), TabularDef::new("Услуги", "Услуги"))
            .unwrap();
        add_tabular_attribute(
            &mut project,
            &document(),
            "Услуги",
            AttrDef::new("Наименование", "", TypeDef::String),
        )
        .unwrap();
        set_tabular_attribute_type(
            &mut project,
            &document(),
            "Услуги",
            "Наименование",
            TypeDef::Date,
        )
        .unwrap();
        set_tabular_attribute_required(&mut project, &document(), "Услуги", "Наименование", true)
            .unwrap();
        let doc = project.model.document("Заказы").unwrap();
        let section = doc.tabular_sections.iter().find(|s| s.name == "Услуги").unwrap();
        assert_eq!(section.attributes[0].ty, TypeDef::Date);
        assert!(section.attributes[0].required);
        assert!(project.is_dirty());

        remove_tabular_attribute(&mut project, &document(), "Услуги", "Наименование").unwrap();
        rename_tabular_section(&mut project, &document(), "Услуги", "Работы").unwrap();
        remove_tabular_section(&mut project, &document(), "Работы").unwrap();
        assert!(project
            .model
            .document("Заказы")
            .unwrap()
            .tabular_sections
            .iter()
            .all(|s| s.name != "Работы"));
    }

    #[test]
    fn set_attribute_synonym_of_tabular_attribute() {
        let mut project = sample();
        add_tabular_attribute(
            &mut project,
            &document(),
            "Товары",
            AttrDef::new("Номенклатура", "", TypeDef::String),
        )
        .unwrap();
        set_attribute_synonym(
            &mut project,
            &document(),
            Some("Товары"),
            "Номенклатура",
            "Товар",
        )
        .unwrap();
        let doc = project.model.document("Заказы").unwrap();
        let section = doc.tabular_sections.iter().find(|s| s.name == "Товары").unwrap();
        assert_eq!(section.attributes[0].synonym, "Товар");

        let before = project.model.clone();
        assert!(set_attribute_synonym(
            &mut project,
            &document(),
            Some("Нет"),
            "Номенклатура",
            "X"
        )
        .is_err());
        assert_eq!(project.model, before);
    }

    #[test]
    fn add_and_remove_form_with_element() {
        let mut project = sample();
        add_form(&mut project, &catalog(), "ФормаЭлемента", "Форма элемента", FormKind::Item)
            .unwrap();
        add_form_element(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            FormElementDef::new("Наименование", "field"),
        )
        .unwrap();
        let cat = project.model.catalog("Номенклатура").unwrap();
        let form = cat.forms.iter().find(|f| f.name == "ФормаЭлемента").unwrap();
        assert_eq!(form.elements.len(), 1);
        assert!(project.is_dirty());

        remove_form_element(&mut project, &catalog(), "ФормаЭлемента", "Наименование").unwrap();
        remove_form(&mut project, &catalog(), "ФормаЭлемента").unwrap();
        assert!(project
            .model
            .catalog("Номенклатура")
            .unwrap()
            .forms
            .is_empty());
    }

    #[test]
    fn set_object_and_form_module_source() {
        let mut project = sample();
        let source = "&НаСервере\\nПроцедура Тест()\\nКонецПроцедуры";
        set_object_module(&mut project, &catalog(), source).unwrap();
        assert_eq!(object_module(&project.model, &catalog()).unwrap(), source);
        assert!(project.is_dirty());

        add_form(&mut project, &catalog(), "Форма", "", FormKind::List).unwrap();
        set_form_module(&mut project, &catalog(), "Форма", "&НаКлиенте\\nА = 1;").unwrap();
        let catalog = project.model.catalog("Номенклатура").unwrap();
        assert_eq!(catalog.forms[0].module, "&НаКлиенте\\nА = 1;");
    }

    #[test]
    fn set_form_module_of_missing_form_keeps_model() {
        let mut project = sample();
        let before = project.model.clone();
        assert!(set_form_module(&mut project, &catalog(), "Нет", "X").is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn edits_survive_save_and_load() {
        let mut project = sample();
        set_object_synonym(&mut project, &catalog(), "Товары").unwrap();
        set_attribute_synonym(&mut project, &catalog(), None, "Наименование", "Название")
            .unwrap();
        set_object_module(&mut project, &catalog(), "Процедура П() КонецПроцедуры").unwrap();

        let dir = std::env::temp_dir().join(format!("remove1c-editor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("project.txt");
        project.save_as(&path).unwrap();
        let reopened = Project::open(&path).unwrap();
        let catalog = reopened.model.catalog("Номенклатура").unwrap();
        assert_eq!(catalog.synonym, "Товары");
        assert_eq!(catalog.attributes[0].synonym, "Название");
        assert_eq!(catalog.module, "Процедура П() КонецПроцедуры");
        assert!(!reopened.is_dirty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_object_updates_refs_and_marks_dirty() {
        let mut project = sample();
        add_attribute(
            &mut project,
            &document(),
            AttrDef::new(
                "Товар",
                "",
                TypeDef::Ref {
                    to: "Номенклатура".into(),
                },
            ),
        )
        .unwrap();
        project.dirty = false;
        rename_object(&mut project, &catalog(), "Товары").unwrap();
        assert!(project.is_dirty());
        let doc = project.model.document("Заказы").unwrap();
        assert_eq!(
            doc.attributes[0].ty,
            TypeDef::Ref {
                to: "Товары".into()
            }
        );
    }

    // -- slice 2: form elements, form kind, module text ----------------------

    fn project_with_form() -> Project {
        let mut project = sample();
        add_form(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            "Форма элемента",
            FormKind::Item,
        )
        .unwrap();
        add_form_element(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            FormElementDef::new("Наименование", "field"),
        )
        .unwrap();
        project.dirty = false;
        project
    }

    fn first_element(project: &Project) -> &FormElementDef {
        &project.model.catalog("Номенклатура").unwrap().forms[0].elements[0]
    }

    #[test]
    fn rename_document_updates_refs_and_marks_dirty() {
        let mut project = sample();
        add_attribute(
            &mut project,
            &catalog(),
            AttrDef::new(
                "Заказ",
                "",
                TypeDef::Ref {
                    to: "Заказы".into(),
                },
            ),
        )
        .unwrap();
        project.dirty = false;
        rename_object(&mut project, &document(), "Заказы2").unwrap();
        assert!(project.is_dirty());
        assert!(project.model.document("Заказы").is_none());
        assert!(project.model.document("Заказы2").is_some());
        let catalog = project.model.catalog("Номенклатура").unwrap();
        assert_eq!(
            catalog.attributes[1].ty,
            TypeDef::Ref {
                to: "Заказы2".into()
            }
        );
    }

    #[test]
    fn rename_object_to_duplicate_name_keeps_model_and_dirty_flag() {
        let mut project = sample();
        project.model.add_catalog("Товары", "Товары").unwrap();
        project.dirty = false;
        let before = project.model.clone();
        let err = rename_object(&mut project, &catalog(), "Товары").unwrap_err();
        assert!(matches!(err, ModelError::DuplicateName { .. }));
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn rename_missing_object_keeps_model() {
        let mut project = sample();
        let before = project.model.clone();
        assert!(rename_object(&mut project, &ObjectRef::document("Нет"), "X").is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn rename_form_element_marks_dirty_and_rejects_duplicate() {
        let mut project = project_with_form();
        add_form_element(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            FormElementDef::new("Код", "field"),
        )
        .unwrap();
        project.dirty = false;
        rename_form_element(&mut project, &catalog(), "ФормаЭлемента", "Код", "Артикул").unwrap();
        assert!(project.is_dirty());
        assert!(project.model.catalog("Номенклатура").unwrap().forms[0]
            .elements
            .iter()
            .any(|e| e.name == "Артикул"));

        project.dirty = false;
        let before = project.model.clone();
        assert!(
            rename_form_element(&mut project, &catalog(), "ФормаЭлемента", "Артикул", "Наименование")
                .is_err()
        );
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn set_form_element_kind_marks_dirty_and_rejects_empty() {
        let mut project = project_with_form();
        set_form_element_kind(&mut project, &catalog(), "ФормаЭлемента", "Наименование", "table")
            .unwrap();
        assert!(project.is_dirty());
        assert_eq!(first_element(&project).kind, "table");

        project.dirty = false;
        let before = project.model.clone();
        let err = set_form_element_kind(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            "Наименование",
            "  ",
        )
        .unwrap_err();
        assert_eq!(err, ModelError::EmptyName);
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn form_element_edits_of_missing_target_keep_model() {
        let mut project = project_with_form();
        let before = project.model.clone();
        assert!(
            set_form_element_kind(&mut project, &catalog(), "Нет", "Наименование", "table").is_err()
        );
        assert!(set_form_element_title(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            "Нет",
            Some("X".into())
        )
        .is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn set_form_element_data_path_resolves_object_data() {
        let mut project = project_with_form();
        add_tabular_section(&mut project, &catalog(), TabularDef::new("Товары", "Товары")).unwrap();
        add_tabular_attribute(
            &mut project,
            &catalog(),
            "Товары",
            AttrDef::new("Цена", "", TypeDef::Number { precision: 10, scale: 2 }),
        )
        .unwrap();
        project.dirty = false;

        for path in ["Наименование", "Товары", "Товары.Цена"] {
            let outcome = set_form_element_data_path(
                &mut project,
                &catalog(),
                "ФормаЭлемента",
                "Наименование",
                Some(path.into()),
            )
            .unwrap();
            assert!(outcome.is_clean(), "{:?}", outcome.warnings);
        }
        assert!(project.is_dirty());
    }

    #[test]
    fn set_form_element_data_path_warns_on_unknown_path_but_applies() {
        let mut project = project_with_form();
        let outcome = set_form_element_data_path(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            "Наименование",
            Some("НетТакого".into()),
        )
        .unwrap();
        assert_eq!(outcome.warnings.len(), 1);
        assert!(outcome.warnings[0].contains("НетТакого"));
        assert!(outcome.warnings[0].contains("Номенклатура"));
        assert!(project.is_dirty());
        assert_eq!(first_element(&project).data_path.as_deref(), Some("НетТакого"));
    }

    #[test]
    fn set_form_element_data_path_none_or_empty_clears() {
        let mut project = project_with_form();
        set_form_element_data_path(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            "Наименование",
            Some("Наименование".into()),
        )
        .unwrap();
        project.dirty = false;
        let outcome = set_form_element_data_path(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            "Наименование",
            None,
        )
        .unwrap();
        assert!(outcome.is_clean());
        assert!(project.is_dirty());
        assert_eq!(first_element(&project).data_path, None);

        set_form_element_data_path(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            "Наименование",
            Some("Наименование".into()),
        )
        .unwrap();
        project.dirty = false;
        let outcome = set_form_element_data_path(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            "Наименование",
            Some("   ".into()),
        )
        .unwrap();
        assert!(outcome.is_clean());
        assert!(project.is_dirty());
        assert_eq!(first_element(&project).data_path, None);
    }

    #[test]
    fn set_form_element_data_path_of_missing_element_keeps_model() {
        let mut project = project_with_form();
        let before = project.model.clone();
        assert!(set_form_element_data_path(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            "Нет",
            Some("X".into())
        )
        .is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn set_form_element_title_uses_option_semantics() {
        let mut project = project_with_form();
        set_form_element_title(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            "Наименование",
            Some("Заголовок".into()),
        )
        .unwrap();
        assert_eq!(first_element(&project).title.as_deref(), Some("Заголовок"));
        set_form_element_title(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            "Наименование",
            None,
        )
        .unwrap();
        assert_eq!(first_element(&project).title, None);
        assert!(project.is_dirty());
    }

    #[test]
    fn set_form_kind_and_synonym_marks_dirty() {
        let mut project = project_with_form();
        set_form_kind(&mut project, &catalog(), "ФормаЭлемента", FormKind::List).unwrap();
        set_form_synonym(&mut project, &catalog(), "ФормаЭлемента", "Список").unwrap();
        let form = &project.model.catalog("Номенклатура").unwrap().forms[0];
        assert_eq!(form.kind, FormKind::List);
        assert_eq!(form.synonym, "Список");
        assert!(project.is_dirty());
    }

    #[test]
    fn set_form_kind_of_missing_form_keeps_model() {
        let mut project = project_with_form();
        let before = project.model.clone();
        assert!(set_form_kind(&mut project, &catalog(), "Нет", FormKind::List).is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn empty_module_text_clears_the_module() {
        let mut project = sample();
        set_object_module(&mut project, &catalog(), "А = 1;").unwrap();
        project.dirty = false;
        set_object_module(&mut project, &catalog(), "").unwrap();
        assert_eq!(object_module(&project.model, &catalog()).unwrap(), "");
        assert!(project.is_dirty());
    }

    #[test]
    fn identical_module_text_is_a_noop() {
        let mut project = sample();
        set_object_module(&mut project, &catalog(), "А = 1;").unwrap();
        project.dirty = false;
        set_object_module(&mut project, &catalog(), "А = 1;").unwrap();
        assert!(!project.is_dirty());

        add_form(&mut project, &catalog(), "Форма", "", FormKind::List).unwrap();
        set_form_module(&mut project, &catalog(), "Форма", "Б = 2;").unwrap();
        project.dirty = false;
        set_form_module(&mut project, &catalog(), "Форма", "Б = 2;").unwrap();
        assert!(!project.is_dirty());
    }

    #[test]
    fn empty_form_module_text_clears_the_module() {
        let mut project = sample();
        add_form(&mut project, &catalog(), "Форма", "", FormKind::List).unwrap();
        set_form_module(&mut project, &catalog(), "Форма", "Б = 2;").unwrap();
        project.dirty = false;
        set_form_module(&mut project, &catalog(), "Форма", "").unwrap();
        let form = &project.model.catalog("Номенклатура").unwrap().forms[0];
        assert_eq!(form.module, "");
        assert!(project.is_dirty());
    }

    #[test]
    fn attribute_synonym_and_required_errors_keep_model() {
        let mut project = sample();
        set_attribute_required(&mut project, &catalog(), "Наименование", true).unwrap();
        assert!(project.model.catalog("Номенклатура").unwrap().attributes[0].required);

        project.dirty = false;
        let before = project.model.clone();
        assert!(set_attribute_synonym(&mut project, &catalog(), None, "Нет", "X").is_err());
        assert!(set_attribute_required(&mut project, &catalog(), "Нет", true).is_err());
        assert_eq!(project.model, before);
        assert!(!project.is_dirty());
    }

    #[test]
    fn set_form_attributes_commands_and_elements_validates() {
        let mut project = project_with_form();
        set_form_attributes(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            vec![FormAttrDef::new("Объект", "Объект")],
        )
        .unwrap();
        assert!(project.is_dirty());
        let form = &project.model.catalog("Номенклатура").unwrap().forms[0];
        assert_eq!(form.attributes.len(), 1);

        let before = project.model.clone();
        let result = set_form_attributes(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            vec![
                FormAttrDef::new("А", "А"),
                FormAttrDef::new("А", "Б"),
            ],
        );
        assert!(matches!(result, Err(ModelError::DuplicateName { .. })));
        assert_eq!(project.model, before);

        set_form_commands(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            vec![FormCommandDef::new("Записать", "Записать")],
        )
        .unwrap();
        let form = &project.model.catalog("Номенклатура").unwrap().forms[0];
        assert_eq!(form.commands.len(), 1);

        let before = project.model.clone();
        let result = set_form_commands(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            vec![
                FormCommandDef::new("К", "К"),
                FormCommandDef::new("К", "К2"),
            ],
        );
        assert!(result.is_err());
        assert_eq!(project.model, before);

        let mut good = FormElementDef::new("Наименование", "field");
        good.data_path = Some("Наименование".into());
        let mut unknown = FormElementDef::new("Поле", "field");
        unknown.data_path = Some("НетТакого".into());
        let outcome = set_form_elements(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            vec![good, unknown],
        )
        .unwrap();
        assert_eq!(outcome.warnings.len(), 1);
        assert!(outcome.warnings[0].contains("НетТакого"), "{:?}", outcome.warnings);
        let form = &project.model.catalog("Номенклатура").unwrap().forms[0];
        assert_eq!(form.elements.len(), 2);

        let before = project.model.clone();
        let result = set_form_elements(
            &mut project,
            &catalog(),
            "ФормаЭлемента",
            vec![
                FormElementDef::new("Э", "field"),
                FormElementDef::new("Э", "button"),
            ],
        );
        assert!(result.is_err());
        assert_eq!(project.model, before);
    }
}
