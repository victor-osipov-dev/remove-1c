//! Checks of an editable [`ConfigModel`] for the configurator message panel.
//!
//! [`check_model`] validates the model without changing it and returns
//! [`CheckIssue`]s: dangling `Ref` attribute types, syntax errors in object and
//! form modules (through [`crate::lang::check_module`]), form element data paths
//! that do not resolve to object data, and an empty configuration. Empty and
//! duplicate names are already rejected by the editing API of
//! [`crate::designer::model`], so they are not reported again.
//!
//! Issues are ordered deterministically: the global empty-configuration warning
//! first, then catalogs and documents in model order, then accumulation and
//! information registers in model order. Within an object: attribute refs,
//! tabular section attribute refs, the object module, and for every form its
//! module followed by its element data paths. Within a register: dimension
//! refs followed by resource refs (registers have no forms or modules in the
//! model).
//!
//! Only the line of a module diagnostic is kept: [`CheckIssue`] has no column
//! field, and the parser reports a single error per module.

use super::model::{AttrDef, ConfigModel, FormDef, TabularDef, TypeDef};
use crate::lang::check_module;

/// How serious a [`CheckIssue`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckSeverity {
    /// The configuration is broken (dangling type, module syntax error).
    Error,
    /// Suspicious but usable (unknown form data path, empty configuration).
    Warning,
}

/// One problem found in a configuration model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckIssue {
    pub severity: CheckSeverity,
    /// Name of the configuration object the issue belongs to.
    pub object: String,
    /// Attribute, tabular column (`<section>.<column>`) or form name.
    pub field: Option<String>,
    pub message: String,
    /// 1-based source line for module syntax errors.
    pub line: Option<usize>,
}

/// Checks `model` and returns every issue found (empty when the model is
/// clean). See the module docs for the ordering.
pub fn check_model(model: &ConfigModel) -> Vec<CheckIssue> {
    let mut issues = Vec::new();
    if model.catalogs.is_empty()
        && model.documents.is_empty()
        && model.accumulation_registers.is_empty()
        && model.information_registers.is_empty()
    {
        issues.push(CheckIssue {
            severity: CheckSeverity::Warning,
            object: model.name.clone(),
            field: None,
            message: "empty configuration".to_string(),
            line: None,
        });
    }
    for catalog in &model.catalogs {
        check_object(
            model,
            &catalog.name,
            &catalog.module,
            &catalog.attributes,
            &catalog.tabular_sections,
            &catalog.forms,
            &mut issues,
        );
    }
    for document in &model.documents {
        check_object(
            model,
            &document.name,
            &document.module,
            &document.attributes,
            &document.tabular_sections,
            &document.forms,
            &mut issues,
        );
    }
    for register in &model.accumulation_registers {
        check_refs(model, &register.name, None, &register.dimensions, &mut issues);
        check_refs(model, &register.name, None, &register.resources, &mut issues);
    }
    for register in &model.information_registers {
        check_refs(model, &register.name, None, &register.dimensions, &mut issues);
        check_refs(model, &register.name, None, &register.resources, &mut issues);
    }
    issues
}

/// Renders [`check_model`] as one `Объект.Поле (строка N): сообщение` line per
/// issue, joined by newlines (empty string when there are no issues).
pub fn check_model_to_string(model: &ConfigModel) -> String {
    check_model(model)
        .iter()
        .map(render_issue)
        .collect::<Vec<_>>()
        .join("\n")
}

/// `true` when at least one issue is a [`CheckSeverity::Error`].
pub fn has_errors(issues: &[CheckIssue]) -> bool {
    issues.iter().any(|i| i.severity == CheckSeverity::Error)
}

fn render_issue(issue: &CheckIssue) -> String {
    let mut out = String::new();
    if !issue.object.is_empty() {
        out.push_str(&issue.object);
    }
    if let Some(field) = &issue.field {
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(field);
    }
    if let Some(line) = issue.line {
        out.push_str(&format!(" (строка {})", line));
    }
    if !out.is_empty() {
        out.push_str(": ");
    }
    out.push_str(&issue.message);
    out
}

fn check_object(
    model: &ConfigModel,
    object: &str,
    module: &str,
    attributes: &[AttrDef],
    sections: &[TabularDef],
    forms: &[FormDef],
    issues: &mut Vec<CheckIssue>,
) {
    check_refs(model, object, None, attributes, issues);
    for section in sections {
        check_refs(model, object, Some(&section.name), &section.attributes, issues);
    }
    check_module_source(object, None, module, issues);
    for form in forms {
        check_module_source(object, Some(form.name.clone()), &form.module, issues);
        check_data_paths(object, form, attributes, sections, issues);
    }
}

/// Every `Ref` type must point to a catalog, document or register of the model.
fn check_refs(
    model: &ConfigModel,
    object: &str,
    prefix: Option<&str>,
    attributes: &[AttrDef],
    issues: &mut Vec<CheckIssue>,
) {
    for attribute in attributes {
        let TypeDef::Ref { to } = &attribute.ty else {
            continue;
        };
        if model.catalog(to).is_some()
            || model.document(to).is_some()
            || model.accumulation_register(to).is_some()
            || model.information_register(to).is_some()
        {
            continue;
        }
        let field = match prefix {
            Some(section) => format!("{}.{}", section, attribute.name),
            None => attribute.name.clone(),
        };
        issues.push(CheckIssue {
            severity: CheckSeverity::Error,
            object: object.to_string(),
            field: Some(field),
            message: format!("ref type points to unknown object '{}'", to),
            line: None,
        });
    }
}

fn check_module_source(
    object: &str,
    field: Option<String>,
    source: &str,
    issues: &mut Vec<CheckIssue>,
) {
    if source.trim().is_empty() {
        return;
    }
    for diagnostic in check_module(source) {
        issues.push(CheckIssue {
            severity: CheckSeverity::Error,
            object: object.to_string(),
            field: field.clone(),
            message: diagnostic.message,
            line: Some(diagnostic.line),
        });
    }
}

/// A data path must name an attribute or tabular section of the owning object,
/// or a tabular column as `<section>.<column>`.
fn check_data_paths(
    object: &str,
    form: &FormDef,
    attributes: &[AttrDef],
    sections: &[TabularDef],
    issues: &mut Vec<CheckIssue>,
) {
    for element in &form.elements {
        let Some(path) = &element.data_path else {
            continue;
        };
        if resolves(path, attributes, sections) {
            continue;
        }
        issues.push(CheckIssue {
            severity: CheckSeverity::Warning,
            object: object.to_string(),
            field: Some(form.name.clone()),
            message: format!(
                "element '{}': data path '{}' does not resolve to an attribute or tabular section",
                element.name, path
            ),
            line: None,
        });
    }
}

fn resolves(path: &str, attributes: &[AttrDef], sections: &[TabularDef]) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::designer::model::{FormElementDef, FormKind, ObjectRef};

    fn model_with_catalog() -> (ConfigModel, ObjectRef) {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Номенклатура", "Номенклатура").unwrap();
        let catalog = ObjectRef::catalog("Номенклатура");
        (model, catalog)
    }

    fn element(name: &str, data_path: &str) -> FormElementDef {
        FormElementDef {
            name: name.to_string(),
            kind: "field".to_string(),
            data_path: Some(data_path.to_string()),
            title: None,
        }
    }

    #[test]
    fn valid_model_has_no_issues() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Номенклатура", "Номенклатура").unwrap();
        model.add_document("Заказы", "Заказы").unwrap();
        let catalog = ObjectRef::catalog("Номенклатура");
        let document = ObjectRef::document("Заказы");
        model
            .add_attribute(
                &catalog,
                AttrDef::new("Наименование", "Наименование", TypeDef::String),
            )
            .unwrap();
        model
            .add_attribute(
                &document,
                AttrDef::new("Товар", "Товар", TypeDef::Ref {
                    to: "Номенклатура".into(),
                }),
            )
            .unwrap();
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

        let mut form = FormDef::new("ФормаДокумента", "Форма документа", FormKind::Item);
        form.module = "Процедура ПриОткрытии()\nКонецПроцедуры".into();
        form.elements.push(element("Товар", "Товар"));
        form.elements.push(element("Строки", "Строки"));
        form.elements.push(element("Количество", "Строки.Количество"));
        model.add_form(&document, form).unwrap();
        model
            .set_module(&catalog, "Процедура Тест()\nКонецПроцедуры")
            .unwrap();

        assert_eq!(check_model(&model), Vec::new());
        assert_eq!(check_model_to_string(&model), "");
    }

    #[test]
    fn dangling_ref_is_an_error() {
        let (mut model, catalog) = model_with_catalog();
        model
            .add_attribute(
                &catalog,
                AttrDef::new("Товар", "Товар", TypeDef::Ref {
                    to: "НетТакого".into(),
                }),
            )
            .unwrap();

        let issues = check_model(&model);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].severity, CheckSeverity::Error);
        assert_eq!(issues[0].object, "Номенклатура");
        assert_eq!(issues[0].field.as_deref(), Some("Товар"));
        assert!(issues[0].message.contains("НетТакого"));
        assert!(has_errors(&issues));
    }

    #[test]
    fn ref_to_a_document_is_valid() {
        let mut model = ConfigModel::new("Тестовая", "Тестовая");
        model.add_catalog("Номенклатура", "Номенклатура").unwrap();
        model.add_document("Заказы", "Заказы").unwrap();
        model
            .add_attribute(
                &ObjectRef::catalog("Номенклатура"),
                AttrDef::new("Заказ", "Заказ", TypeDef::Ref {
                    to: "Заказы".into(),
                }),
            )
            .unwrap();
        assert_eq!(check_model(&model), Vec::new());
    }

    #[test]
    fn tabular_ref_reports_section_and_column() {
        let (mut model, catalog) = model_with_catalog();
        model
            .add_tabular_section(&catalog, TabularDef::new("Товары", "Товары"))
            .unwrap();
        model
            .add_tabular_attribute(
                &catalog,
                "Товары",
                AttrDef::new("Номенклатура", "Номенклатура", TypeDef::Ref {
                    to: "НетТакого".into(),
                }),
            )
            .unwrap();

        let issues = check_model(&model);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].field.as_deref(), Some("Товары.Номенклатура"));
    }

    #[test]
    fn module_syntax_error_keeps_line() {
        let (mut model, catalog) = model_with_catalog();
        model.set_module(&catalog, "А = 1;\nБ = ;").unwrap();

        let issues = check_model(&model);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].severity, CheckSeverity::Error);
        assert_eq!(issues[0].object, "Номенклатура");
        assert_eq!(issues[0].field, None);
        assert_eq!(issues[0].line, Some(2));
    }

    #[test]
    fn form_module_error_is_attributed_to_the_form() {
        let (mut model, catalog) = model_with_catalog();
        let mut form = FormDef::new("ФормаСписка", "Форма списка", FormKind::List);
        form.module = "Процедура Тест()\n\tА = ;\nКонецПроцедуры".into();
        model.add_form(&catalog, form).unwrap();

        let issues = check_model(&model);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].field.as_deref(), Some("ФормаСписка"));
        assert_eq!(issues[0].line, Some(2));
    }

    #[test]
    fn module_without_errors_is_clean() {
        let (mut model, catalog) = model_with_catalog();
        model
            .set_module(&catalog, "Процедура Тест()\n\tСообщить(\"ok\");\nКонецПроцедуры")
            .unwrap();
        assert_eq!(check_model(&model), Vec::new());
    }

    #[test]
    fn unknown_form_data_path_is_a_warning() {
        let (mut model, catalog) = model_with_catalog();
        model
            .add_attribute(
                &catalog,
                AttrDef::new("Наименование", "Наименование", TypeDef::String),
            )
            .unwrap();
        let mut form = FormDef::new("ФормаСписка", "Форма списка", FormKind::List);
        form.elements.push(element("Наименование", "Наименование"));
        form.elements.push(element("НетТакого", "НетТакого"));
        model.add_form(&catalog, form).unwrap();

        let issues = check_model(&model);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].severity, CheckSeverity::Warning);
        assert_eq!(issues[0].object, "Номенклатура");
        assert_eq!(issues[0].field.as_deref(), Some("ФормаСписка"));
        assert!(issues[0].message.contains("НетТакого"));
        assert!(!has_errors(&issues));
    }

    #[test]
    fn empty_configuration_is_a_warning() {
        let model = ConfigModel::new("Пустая", "Пустая");
        let issues = check_model(&model);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].severity, CheckSeverity::Warning);
        assert_eq!(issues[0].message, "empty configuration");
        assert!(!has_errors(&issues));
    }

    #[test]
    fn has_errors_ignores_warnings() {
        assert!(!has_errors(&[]));
        let warning = CheckIssue {
            severity: CheckSeverity::Warning,
            object: "О".into(),
            field: None,
            message: "w".into(),
            line: None,
        };
        let error = CheckIssue {
            severity: CheckSeverity::Error,
            ..warning.clone()
        };
        assert!(!has_errors(&[warning.clone()]));
        assert!(has_errors(&[warning, error]));
    }

    #[test]
    fn issues_render_as_object_field_line_lines() {
        let issue = CheckIssue {
            severity: CheckSeverity::Error,
            object: "Заказы".into(),
            field: Some("Товар".into()),
            message: "bad ref".into(),
            line: Some(3),
        };
        assert_eq!(render_issue(&issue), "Заказы.Товар (строка 3): bad ref");
        let bare = CheckIssue {
            severity: CheckSeverity::Warning,
            object: "Заказы".into(),
            field: None,
            message: "empty configuration".into(),
            line: None,
        };
        assert_eq!(render_issue(&bare), "Заказы: empty configuration");
    }

    #[test]
    fn model_to_string_joins_issues_in_order() {
        let (mut model, catalog) = model_with_catalog();
        model
            .add_attribute(
                &catalog,
                AttrDef::new("Товар", "Товар", TypeDef::Ref {
                    to: "НетТакого".into(),
                }),
            )
            .unwrap();
        model.set_module(&catalog, "А = 1;\nБ = ;").unwrap();

        let text = check_model_to_string(&model);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "Номенклатура.Товар: ref type points to unknown object 'НетТакого'");
        assert!(
            lines[1].starts_with("Номенклатура (строка 2): "),
            "{}",
            lines[1]
        );
    }
}
