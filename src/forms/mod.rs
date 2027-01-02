//! Metadata-driven form model.
//!
//! Forms are described logically (attributes, elements, tables, commands,
//! events) from configuration metadata — independent of pixels. The UI layer
//! maps this model onto the measured 1C skin; the data layer binds it to `core`.
//! This replaces the hand-coded screens as the engine matures.

pub mod default_forms;
pub mod object_form;
pub mod runtime;
pub mod managed;

pub use object_form::{FormProcedureInfo, ObjectForm};
pub use runtime::{
    ChoiceForm, CloseDecision, CompareOp, FormError, ItemForm, ListFilter, ListForm, ListRow,
    ListSettings, ListSettingsStore, ListSort, RegisterListForm,
};

use crate::meta::{Attribute, Configuration, FormKind, MetadataObject, ObjectKind, TypeDef};
use self::managed::{
    AppearanceCondition, AppearanceFormat, AppearanceItem, Comparison, ConditionalAppearance,
    FilterExpr, FormGroup, FormPage, GroupKind,
};
use crate::core::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElementKind {
    /// Single-line field bound to a form attribute or object attribute.
    Field,
    /// Tabular section displayed as a table; columns are element children.
    Table,
    /// Command button (e.g. "Провести и закрыть").
    Button,
    /// Static text (header / label / decoration).
    Label,
    /// Managed group/panel (including command bars, nested groups/pages).
    Group,
    /// One page of a `Pages` group (used in nested layout trees).
    Page,
    /// Checkbox/boolean field.
    CheckBox,
}

/// One element positioned for drawing by the UI layer.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderElement {
    pub name: String,
    pub kind: ElementKind,
    pub title: String,
    pub data_path: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FormElement {
    pub name: String,
    pub kind: ElementKind,
    /// Data path: form attribute name / object attribute / tabular section name.
    pub data_path: String,
    pub title: String,
    pub children: Vec<FormElement>,
    pub visible: bool,
}

impl FormElement {
    pub fn field(name: &str, data_path: &str, title: &str) -> Self {
        FormElement {
            name: name.into(),
            kind: ElementKind::Field,
            data_path: data_path.into(),
            title: title.into(),
            children: Vec::new(),
            visible: true,
        }
    }
    pub fn button(name: &str, title: &str) -> Self {
        FormElement {
            name: name.into(),
            kind: ElementKind::Button,
            data_path: String::new(),
            title: title.into(),
            children: Vec::new(),
            visible: true,
        }
    }
    pub fn label(name: &str, title: &str) -> Self {
        FormElement {
            name: name.into(),
            kind: ElementKind::Label,
            data_path: String::new(),
            title: title.into(),
            children: Vec::new(),
            visible: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FormCommand {
    pub name: String,
    pub title: String,
    pub action: String,
    pub enabled_when: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FormAttribute {
    pub name: String,
    pub ty: Option<TypeDef>,
    pub main: bool,
}

/// One column of the list table of a form, taken from the layout table's
/// child field elements (or from a tabular/dynamic-list layout attribute).
/// `key` is the normalized data key (table prefix removed) used to look up
/// row values (`Список.Дата` -> `Дата`); `title` is the displayed caption.
#[derive(Debug, Clone, PartialEq)]
pub struct ListColumn {
    /// Layout element / attribute name.
    pub name: String,
    /// Full layout data path (`Список.Дата`) or attribute name.
    pub data_path: String,
    /// Normalized value key (`Дата`), used for search/sort/filter/cells.
    pub key: String,
    /// Displayed header (layout synonym, metadata synonym or field name).
    pub title: String,
    pub visible: bool,
    /// Explicit column width when the layout provides one.
    pub width: Option<f64>,
    /// True for checkbox/boolean columns.
    pub checkbox: bool,
}

impl ListColumn {
    pub fn header(&self) -> &str {
        if self.title.trim().is_empty() {
            &self.key
        } else {
            &self.title
        }
    }
}

/// Logical form description: what the form shows and which events it handles.
#[derive(Debug, Clone)]
pub struct FormModel {
    /// Metadata object the form belongs to ("Заказы", "Номенклатура").
    pub object: String,
    pub object_kind: ObjectKind,
    pub kind: FormKind,
    pub title: String,
    pub attributes: Vec<FormAttribute>,
    pub elements: Vec<FormElement>,
    /// Columns of the form's list table captured from the layout (empty for
    /// generated/default forms, where columns are derived from the Table).
    pub list_columns: Vec<ListColumn>,
    /// True when the layout declares a `ДинамическийСписок` attribute.
    pub dynamic_list: bool,
    pub commands: Vec<FormCommand>,
    /// Event name -> handler procedure name.
    pub events: BTreeMap<String, String>,
    /// Command name/action (lowercase) -> handler procedure name in `module`.
    pub command_handlers: BTreeMap<String, String>,
    /// 1C module of the form (source text, possibly empty).
    pub module: String,
    /// Element name -> computed geometry `(x, y, width, height)`.
    pub layout_geometry: BTreeMap<String, (f64, f64, f64, f64)>,
    /// Conditional appearance rules (managed form «условное оформление»).
    pub appearance: ConditionalAppearance,
    /// Managed element groups/pages (`forms::managed::FormGroup`).
    pub groups: Vec<FormGroup>,
    /// Error of the last form-module parse/attach attempt, if any.
    pub module_error: Option<String>,
}

fn names_eq(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
}

/// ASCII/Unicode word key for matching standard command names: lowercase,
/// digits and letters only (`Провести и закрыть` -> `провестиизакрыть`).
fn command_key(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Strips the 1C command-name prefix `Команда` / `Command` when present.
fn strip_command_prefix(name: &str) -> Option<&str> {
    let lower = name.to_lowercase();
    for prefix in ["команда", "command"] {
        if lower.starts_with(prefix) && name.len() > prefix.len() {
            return Some(&name[prefix.len()..]);
        }
    }
    None
}

/// Turns an identifier into a readable title: `ПечатьДокумента` ->
/// `Печать Документа`, `my_command` -> `My Command` word boundaries.
fn humanize_identifier(raw: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for ch in raw.chars() {
        if ch == '_' || ch == '-' || ch == ' ' {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if ch.is_uppercase() && prev_lower && !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
        prev_lower = ch.is_lowercase() || ch.is_numeric();
        cur.push(ch);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    let title = words.join(" ");
    let mut chars = title.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => title,
    }
}

/// Recognizes standard 1C form commands (`Записать`, `Провести и закрыть`,
/// `Создать`, `Удалить`, ...) in a layout button name, including generated
/// names such as `СписокКнопкаСоздать` or `ФормаОбъект_ЗаписатьИЗакрыть`.
/// Returns `(action, russian title)`.
fn standard_command(name: &str) -> Option<(&'static str, &'static str)> {
    fn candidates(name: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut push = |s: &str| {
            let key = command_key(s);
            if !key.is_empty() && !out.contains(&key) {
                out.push(key);
            }
        };
        push(name);
        if let Some(suffix) = strip_command_prefix(name) {
            push(suffix);
        }
        // Generated standard button names carry control prefixes. Strip them
        // repeatedly so `СписокКнопкаСоздать` finds `создать`.
        const PREFIXES: &[&str] = &[
            "формаобъект",
            "формакоманднаяпанель",
            "списоккнопка",
            "формакнопка",
            "команднаяпанель",
            "список",
            "форма",
            "кнопка",
            "объект",
            "панель",
        ];
        let mut current = command_key(name);
        if let Some(suffix) = strip_command_prefix(name) {
            let key = command_key(suffix);
            if !key.is_empty() {
                current = key;
                push_owned(&mut out, &current);
            }
        }
        loop {
            let mut stripped = false;
            for prefix in PREFIXES {
                if let Some(rest) = current.strip_prefix(prefix) {
                    if !rest.is_empty() && rest != current {
                        current = rest.to_string();
                        push_owned(&mut out, &current);
                        stripped = true;
                        break;
                    }
                }
            }
            if !stripped {
                break;
            }
            for prefix in ["команда", "command"] {
                if let Some(rest) = current.strip_prefix(prefix) {
                    if !rest.is_empty() {
                        current = rest.to_string();
                        push_owned(&mut out, &current);
                    }
                }
            }
        }
        fn push_owned(out: &mut Vec<String>, key: &str) {
            if !key.is_empty() && !out.iter().any(|k| k == key) {
                out.push(key.to_string());
            }
        }
        out
    }
    for key in candidates(name) {
        let found = match key.as_str() {
            "записать" | "write" | "save" => Some(("write", "Записать")),
            "провести" | "post" => Some(("post", "Провести")),
            "отменитьпроведение" | "unpost" => Some(("unpost", "Отменить проведение")),
            "открыть" | "edit" => Some(("edit", "Открыть")),
            "провестиизакрыть" | "postandclose" | "postclose" => {
                Some(("post_close", "Провести и закрыть"))
            }
            "записатьизакрыть" | "writeandclose" | "writeclose" => {
                Some(("write_close", "Записать и закрыть"))
            }
            "создать" | "create" => Some(("create", "Создать")),
            "удалить" | "delete" => Some(("delete", "Удалить")),
            "закрыть" | "close" => Some(("close", "Закрыть")),
            "копировать" | "copy" => Some(("copy", "Копировать")),
            "обновить" | "refresh" | "перечитать" => Some(("refresh", "Обновить")),
            "еще" | "more" => Some(("more", "Еще")),
            "выбрать" | "choose" => Some(("choose", "Выбрать")),
            "отмена" | "cancel" => Some(("cancel", "Отмена")),
            _ => None,
        };
        if let Some((action, title)) = found {
            return Some((action, title));
        }
    }
    None
}

/// Removes generated control-name prefixes for a readable fallback caption.
fn clean_button_name(name: &str) -> &str {
    let lower = name.to_lowercase();
    for prefix in [
        "списоккнопка",
        "формаобъект",
        "формакнопка",
        "список",
        "форма",
    ] {
        if lower.starts_with(prefix) && name.len() > prefix.len() {
            let rest = &name[prefix.len()..];
            let rest = rest.trim_start_matches('_');
            if !rest.is_empty() {
                return rest;
            }
        }
    }
    name
}

/// Derives `(title, action, is_standard)` for a layout button (tag 29/31).
fn button_command_meta(name: &str) -> (String, String, bool) {
    if let Some((action, title)) = standard_command(name) {
        return (title.to_string(), action.to_string(), true);
    }
    let suffix = strip_command_prefix(name);
    let source = suffix.unwrap_or(name);
    let action = if suffix.is_some() {
        source.to_lowercase()
    } else {
        name.to_lowercase()
    };
    let cleaned = clean_button_name(source);
    (humanize_identifier(cleaned), action, false)
}

fn find_in_elements<'a>(elements: &'a [FormElement], name: &str) -> Option<&'a FormElement> {
    for element in elements {
        if names_eq(&element.name, name) {
            return Some(element);
        }
        if let Some(found) = find_in_elements(&element.children, name) {
            return Some(found);
        }
    }
    None
}

/// Visibility of `name` inside an element tree: the element and all of its
/// enclosing elements must be visible.
fn tree_visible(elements: &[FormElement], name: &str) -> Option<bool> {
    for element in elements {
        if names_eq(&element.name, name) {
            return Some(element.visible);
        }
        if let Some(inner) = tree_visible(&element.children, name) {
            return Some(element.visible && inner);
        }
    }
    None
}

fn collect_visible<'a>(elements: &'a [FormElement], out: &mut Vec<&'a FormElement>) {
    for element in elements {
        if !element.visible {
            continue;
        }
        out.push(element);
        collect_visible(&element.children, out);
    }
}

fn collect_group_visible<'a>(elements: &'a [FormElement], out: &mut Vec<&'a FormElement>) {
    for element in elements {
        if !element.visible {
            continue;
        }
        out.push(element);
        collect_group_visible(&element.children, out);
    }
}

fn tree_visible_refs(elements: &[&FormElement], name: &str) -> Option<bool> {
    for element in elements {
        if names_eq(&element.name, name) {
            return Some(element.visible);
        }
        if let Some(inner) = tree_visible_refs_ref(&element.children, name) {
            return Some(element.visible && inner);
        }
    }
    None
}

fn tree_visible_refs_ref(elements: &[FormElement], name: &str) -> Option<bool> {
    tree_visible(elements, name)
}

struct BuiltLayoutNode {
    tag: i64,
    layout_kind: crate::meta::form_layout::FormLayoutElementKind,
    element: FormElement,
}

fn effective_layout_kind(
    source: &crate::meta::form_layout::FormLayoutElement,
) -> crate::meta::form_layout::FormLayoutElementKind {
    use crate::meta::form_layout::FormLayoutElementKind as K;
    if source.kind != K::Unknown {
        return source.kind;
    }
    match source.tag {
        28 | 29 | 30 | 31 => K::Button,
        17 | 18 | 19 | 20 | 21 | 22 => K::Group,
        32 | 33 | 34 | 35 | 37 => K::Field,
        47 | 48 | 49 | 50 | 51 | 53 | 54 | 55 => K::Table,
        8 | 10 | 11 | 12 => K::Label,
        3 | 4 | 5 => K::SearchString,
        _ => K::Unknown,
    }
}

fn is_layout_group_kind(kind: crate::meta::form_layout::FormLayoutElementKind) -> bool {
    use crate::meta::form_layout::FormLayoutElementKind as K;
    matches!(
        kind,
        K::Group | K::ButtonGroup | K::Pages | K::Page | K::CommandBar | K::ContextMenu
    )
}

fn element_kind_for_layout(kind: crate::meta::form_layout::FormLayoutElementKind) -> ElementKind {
    use crate::meta::form_layout::FormLayoutElementKind as K;
    match kind {
        K::Button => ElementKind::Button,
        K::Field => ElementKind::Field,
        K::CheckBox => ElementKind::CheckBox,
        K::Table => ElementKind::Table,
        K::Page | K::Pages => ElementKind::Page,
        K::Group | K::ButtonGroup | K::CommandBar | K::ContextMenu => ElementKind::Group,
        K::Label | K::Decoration | K::ExtendedTooltip | K::SearchString | K::ViewState
        | K::SearchControl => ElementKind::Label,
        K::Unknown => ElementKind::Field,
    }
}

fn layout_button_title_and_action(
    source: &crate::meta::form_layout::FormLayoutElement,
    layout: &crate::meta::form_layout::FormLayout,
) -> (String, String) {
    let referenced = source.command.as_deref().and_then(|name| {
        layout
            .commands
            .iter()
            .find(|command| names_eq(&command.name, name))
    });
    if let Some(command) = referenced {
        let title = if !command.title.trim().is_empty() {
            command.title.clone()
        } else if let Some(title) = source.title.as_deref().filter(|t| !t.trim().is_empty()) {
            title.to_string()
        } else {
            button_command_meta(&source.name).0
        };
        let action = command
            .action
            .clone()
            .filter(|a| !a.trim().is_empty())
            .unwrap_or_else(|| command.name.clone())
            .to_lowercase();
        (title, action)
    } else {
        let (fallback_title, fallback_action, _) = button_command_meta(&source.name);
        let title = source
            .title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(fallback_title);
        (title, fallback_action)
    }
}

/// Builds the element tree of a form layout: `parent` indices become element
/// children and each layout kind maps to its logical [`ElementKind`].
fn build_layout_nodes(layout: &crate::meta::form_layout::FormLayout) -> Vec<BuiltLayoutNode> {
    let len = layout.elements.len();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); len];
    let mut roots: Vec<usize> = Vec::new();
    for (index, element) in layout.elements.iter().enumerate() {
        match element.parent {
            Some(parent) if parent < len && parent != index => children[parent].push(index),
            _ => roots.push(index),
        }
    }
    fn build(
        index: usize,
        layout: &crate::meta::form_layout::FormLayout,
        children: &[Vec<usize>],
        visited: &mut [bool],
    ) -> BuiltLayoutNode {
        visited[index] = true;
        let source = &layout.elements[index];
        let layout_kind = effective_layout_kind(source);
        let kind = element_kind_for_layout(layout_kind);
        let title = if kind == ElementKind::Button {
            layout_button_title_and_action(source, layout).0
        } else {
            source
                .title
                .clone()
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| source.name.clone())
        };
        let data_path = source
            .data_path
            .clone()
            .filter(|path| !path.trim().is_empty())
            .unwrap_or_else(|| source.name.clone());
        let visible = source.visible.unwrap_or_else(|| layout_kind.is_visual());
        let mut kids = Vec::new();
        for &child in &children[index] {
            if !visited[child] {
                kids.push(build(child, layout, children, visited).element);
            }
        }
        BuiltLayoutNode {
            tag: source.tag,
            layout_kind,
            element: FormElement {
                name: source.name.clone(),
                kind,
                data_path,
                title,
                children: kids,
                visible,
            },
        }
    }
    let mut visited = vec![false; len];
    let mut out = Vec::with_capacity(len);
    for &root in &roots {
        if !visited[root] {
            out.push(build(root, layout, &children, &mut visited));
        }
    }
    // Elements whose parent pointers form a cycle are still shown as roots.
    for index in 0..len {
        if !visited[index] {
            out.push(build(index, layout, &children, &mut visited));
        }
    }
    out
}

fn type_def_from_form_type(ty: crate::meta::FormType) -> Option<TypeDef> {
    match ty {
        crate::meta::FormType::String { length } => Some(TypeDef::String { length }),
        crate::meta::FormType::Number { length, precision } => Some(TypeDef::Number {
            length,
            precision,
        }),
        crate::meta::FormType::Date => Some(TypeDef::Date),
        crate::meta::FormType::Boolean => Some(TypeDef::Boolean),
        crate::meta::FormType::Uuid => Some(TypeDef::Uuid),
        crate::meta::FormType::Ref { object } => Some(TypeDef::Ref { object }),
        crate::meta::FormType::DynamicList | crate::meta::FormType::UnknownRef { .. } => None,
        // Composite/platform-object types have no schema `TypeDef`; keep an
        // explicit `Any` placeholder (the layout hint remains available on
        // `FormLayoutAttribute::form_type`).
        _ => Some(TypeDef::Any),
    }
}

fn type_def_from_hint_with_resolver(
    hint: Option<&str>,
    resolve: &mut impl FnMut(&str) -> Option<String>,
) -> Option<TypeDef> {
    let hint = hint?.trim();
    if hint.is_empty() {
        return None;
    }
    type_def_from_form_type(crate::meta::FormType::from_hint_with_resolver(
        hint, resolve,
    ))
}

#[cfg(test)]
fn type_def_from_hint(hint: Option<&str>) -> Option<TypeDef> {
    type_def_from_hint_with_resolver(hint, &mut |_| None)
}

/// Strips a table prefix (`Список.`) from a layout data path, keeping nested
/// suffixes (`Список.Контрагент.ИНН` -> `Контрагент.ИНН`). When the path does
/// not start with the table path/name it is returned unchanged.
fn normalize_column_key(data_path: &str, table_path: &str, table_name: &str) -> String {
    let path = data_path.trim();
    if path.is_empty() {
        return String::new();
    }
    for prefix in [table_path.trim(), table_name.trim()] {
        if prefix.is_empty() || path.len() <= prefix.len() + 1 {
            continue;
        }
        let Some(head) = path.get(..prefix.len()) else {
            continue;
        };
        if head.to_lowercase() == prefix.to_lowercase()
            && path.as_bytes().get(prefix.len()) == Some(&b'.')
        {
            if let Some(rest) = path.get(prefix.len() + 1..) {
                return rest.to_string();
            }
        }
    }
    path.to_string()
}

fn collect_tables<'a>(elements: &'a [FormElement], out: &mut Vec<&'a FormElement>) {
    for element in elements {
        if element.kind == ElementKind::Table {
            out.push(element);
        }
        collect_tables(&element.children, out);
    }
}

fn collect_tables_in_groups<'a>(groups: &'a [FormGroup], out: &mut Vec<&'a FormElement>) {
    for group in groups {
        collect_tables(&group.children, out);
        for page in &group.pages {
            collect_tables(&page.children, out);
        }
    }
}

fn select_list_table<'a>(
    tables: &[&'a FormElement],
    preferred: &[String],
    object: &str,
) -> Option<&'a FormElement> {
    for name in preferred {
        if let Some(table) = tables
            .iter()
            .copied()
            .find(|t| names_eq(&t.data_path, name) || names_eq(&t.name, name))
        {
            return Some(table);
        }
    }
    tables
        .iter()
        .copied()
        .find(|t| names_eq(&t.name, "Список") || names_eq(&t.data_path, "Список"))
        .or_else(|| {
            tables
                .iter()
                .copied()
                .find(|t| names_eq(&t.data_path, object) || names_eq(&t.name, object))
        })
        .or_else(|| tables.first().copied())
}

/// Default Russian captions for standard 1C fields when neither the layout nor
/// the object metadata supplies a synonym.
pub(crate) fn standard_column_title(field: &str) -> Option<&'static str> {
    let lower = field.to_lowercase();
    match lower.as_str() {
        "дата" | "date" => Some("Дата"),
        "номер" | "number" => Some("Номер"),
        "проведен" | "posted" => Some("Проведен"),
        "комментарий" | "comment" => Some("Комментарий"),
        "код" | "code" => Some("Код"),
        "наименование" | "description" => Some("Наименование"),
        "пометкаудаления" | "deletionmark" | "marked" => Some("Пометка удаления"),
        _ => None,
    }
}

fn layout_comparison_op(op: &str) -> Option<Comparison> {
    match op.trim().to_ascii_lowercase().as_str() {
        "equal" | "eq" => Some(Comparison::Eq),
        "notequal" | "ne" => Some(Comparison::Ne),
        "less" | "lt" => Some(Comparison::Lt),
        "lessorequal" | "le" => Some(Comparison::Le),
        "greater" | "gt" => Some(Comparison::Gt),
        "greaterorequal" | "ge" => Some(Comparison::Ge),
        "contains" => Some(Comparison::Contains),
        "filled" => Some(Comparison::IsFilled),
        "notfilled" => Some(Comparison::IsNotFilled),
        "inlist" => Some(Comparison::InList),
        "notinlist" => Some(Comparison::NotInList),
        _ => None,
    }
}

fn layout_value_type_is_field(value_type: &str) -> bool {
    let lower = value_type.trim().to_ascii_lowercase();
    lower == "dcscor:field"
        || lower == "field"
        || lower.ends_with(":field")
        || lower.ends_with(".field")
}

fn layout_iso_date_to_1c(text: &str) -> String {
    let text = text.trim();
    if let Some((date, time)) = text.split_once('T') {
        let parts: Vec<&str> = date.split('-').collect();
        if parts.len() == 3 && parts[0].len() == 4 && parts[1].len() == 2 && parts[2].len() == 2 {
            let time = time.trim_end_matches('Z');
            return format!("{}.{}.{} {}", parts[2], parts[1], parts[0], time);
        }
    } else {
        let parts: Vec<&str> = text.split('-').collect();
        if parts.len() == 3 && parts[0].len() == 4 {
            return format!("{}.{}.{}", parts[2], parts[1], parts[0]);
        }
    }
    text.to_string()
}

fn layout_literal_value(value: &crate::meta::form_layout::FormLayoutAppearanceValue) -> Value {
    let ty = value.value_type.trim().to_ascii_lowercase();
    let text = value.text.trim();
    if ty.ends_with("xs:boolean") || ty == "boolean" || ty == "bool" {
        match text.to_lowercase().as_str() {
            "true" | "истина" => Value::Bool(true),
            "false" | "ложь" => Value::Bool(false),
            _ => Value::String(text.to_string()),
        }
    } else if ty.ends_with("xs:decimal")
        || ty.ends_with("xs:integer")
        || ty.ends_with("xs:int")
        || ty.ends_with("xs:double")
        || ty == "number"
    {
        text.replace(',', ".")
            .parse::<f64>()
            .map(Value::Number)
            .unwrap_or_else(|_| Value::String(text.to_string()))
    } else if ty.contains("standardbeginningdate")
        || ty.ends_with("xs:datetime")
        || ty.ends_with("xs:date")
    {
        if text.is_empty() || text.starts_with("0001-01-01") {
            Value::Date(String::new())
        } else {
            Value::Date(layout_iso_date_to_1c(text))
        }
    } else if ty.contains("designtimevalue") {
        if text.ends_with(".ПустаяСсылка") || text.ends_with(".EmptyRef") {
            Value::Undefined
        } else {
            // `Перечисление.Статусы.Закрыт` / `Документ.X.ПустаяСсылка`:
            // runtime values in the clone carry the short value name.
            let short = text.rsplit('.').next().unwrap_or(text);
            Value::String(short.trim().to_string())
        }
    } else if ty.contains("localstringtype") {
        Value::String(value.text.trim().to_string())
    } else {
        Value::String(text.to_string())
    }
}

fn layout_filter_expr(
    filter: &crate::meta::form_layout::FormLayoutFilter,
) -> Option<FilterExpr> {
    use crate::meta::form_layout::FormLayoutFilter as L;
    match filter {
        L::Comparison(cmp) => {
            let left = cmp.left.trim();
            if left.is_empty() {
                return None;
            }
            let comparison = layout_comparison_op(&cmp.comparison)?;
            let mut right_field: Option<String> = None;
            let mut values: Vec<Value> = Vec::new();
            for right in &cmp.rights {
                if layout_value_type_is_field(&right.value_type) && right_field.is_none() {
                    let field = right.text.trim();
                    if !field.is_empty() {
                        right_field = Some(field.to_string());
                        continue;
                    }
                }
                values.push(layout_literal_value(right));
            }
            if let Some(field) = right_field {
                return Some(FilterExpr::Condition(AppearanceCondition::new_field(
                    left,
                    comparison,
                    field,
                )));
            }
            let value = match comparison {
                Comparison::InList | Comparison::NotInList => Value::Array(values),
                _ => values.into_iter().next().unwrap_or(Value::Undefined),
            };
            Some(FilterExpr::Condition(AppearanceCondition::new(
                left,
                comparison,
                value,
            )))
        }
        L::And(items) => {
            let converted = items
                .iter()
                .map(layout_filter_expr)
                .collect::<Option<Vec<_>>>()?;
            Some(FilterExpr::And(converted))
        }
        L::Or(items) => {
            let converted = items
                .iter()
                .map(layout_filter_expr)
                .collect::<Option<Vec<_>>>()?;
            Some(FilterExpr::Or(converted))
        }
        L::Not(item) => Some(FilterExpr::Not(Box::new(layout_filter_expr(item)?))),
    }
}

fn layout_bool_text(text: &str) -> Option<bool> {
    match text.trim().to_lowercase().as_str() {
        "true" | "истина" | "1" => Some(true),
        "false" | "ложь" | "0" => Some(false),
        _ => None,
    }
}

fn layout_format_from_rule(
    rule: &crate::meta::form_layout::FormLayoutAppearanceRule,
) -> AppearanceFormat {
    let mut format = AppearanceFormat::default();
    for param in &rule.appearance {
        if !param.enabled {
            continue;
        }
        let name = param.parameter.trim().to_lowercase();
        let value = &param.value;
        let text = value.text.trim();
        match name.as_str() {
            "цветтекста" => {
                if !text.is_empty() {
                    format.text_color = Some(text.to_string());
                }
            }
            "цветфона" => {
                if !text.is_empty() {
                    format.back_color = Some(text.to_string());
                }
            }
            "видимость" => {
                if let Some(flag) = layout_bool_text(text) {
                    format.visible = Some(flag);
                }
            }
            "доступность" => {
                if let Some(flag) = layout_bool_text(text) {
                    format.available = Some(flag);
                }
            }
            "отображать" => {
                if let Some(flag) = layout_bool_text(text) {
                    format.show = Some(flag);
                }
            }
            "толькопросмотр" => {
                if let Some(flag) = layout_bool_text(text) {
                    format.read_only = Some(flag);
                }
            }
            "отметканезаполненного" => {
                if let Some(flag) = layout_bool_text(text) {
                    format.mark_unfilled = Some(flag);
                }
            }
            "текст" => {
                if layout_value_type_is_field(&value.value_type) {
                    if !text.is_empty() {
                        format.text_field = Some(text.to_string());
                        format.text = None;
                    }
                } else {
                    format.text = Some(value.text.clone());
                    format.text_field = None;
                }
            }
            "формат" => {
                if !text.is_empty() {
                    format.format = Some(text.to_string());
                }
            }
            "горизонтальноеположение" => {
                if !text.is_empty() {
                    format.horizontal_align = Some(text.to_string());
                }
            }
            "шрифт" => {
                if let Some(flag) = value.attr("bold").and_then(layout_bool_text) {
                    format.bold = Some(flag);
                }
                if let Some(flag) = value.attr("italic").and_then(layout_bool_text) {
                    format.italic = Some(flag);
                }
                if let Some(flag) = value.attr("underline").and_then(layout_bool_text) {
                    format.underline = Some(flag);
                }
                if let Some(flag) = value.attr("strikeout").and_then(layout_bool_text) {
                    format.strikeout = Some(flag);
                }
                if let Some(font_ref) = value.attr("ref").filter(|r| !r.trim().is_empty()) {
                    format.font_ref = Some(font_ref.trim().to_string());
                }
            }
            _ => {}
        }
    }
    format
}

fn layout_appearance_item(
    index: usize,
    rule: &crate::meta::form_layout::FormLayoutAppearanceRule,
) -> Option<AppearanceItem> {
    let filter = match &rule.filter {
        Some(filter) => Some(layout_filter_expr(filter)?),
        None => None,
    };
    let fallback = format!("УсловноеОформление{}", index + 1);
    let presentation = if rule.presentation.trim().is_empty() {
        fallback.clone()
    } else {
        rule.presentation.trim().to_string()
    };
    let mut item = AppearanceItem::new(fallback, presentation)
        .with_targets(rule.selection.clone())
        .with_enabled(rule.enabled)
        .with_format(layout_format_from_rule(rule));
    if let Some(filter) = filter {
        item = item.with_filter(filter);
    }
    Some(item)
}

/// Applies layout attribute titles/synonyms as fallbacks to form elements
/// that have no explicit element title.
fn apply_layout_attribute_titles(
    elements: &mut [FormElement],
    layout: &crate::meta::form_layout::FormLayout,
) {
    for element in elements {
        let has_explicit_title = !element.title.trim().is_empty()
            && element.title != element.name;
        if !has_explicit_title
            && matches!(
                element.kind,
                ElementKind::Field | ElementKind::CheckBox | ElementKind::Table
            )
        {
            let suffix = element.data_path.rsplit('.').next().unwrap_or("");
            let attr = layout.attributes.iter().find(|attr| {
                names_eq(&attr.name, &element.name)
                    || names_eq(&attr.name, &element.data_path)
                    || (!suffix.is_empty() && names_eq(&attr.name, suffix))
            });
            if let Some(title) = attr
                .and_then(|attr| attr.title.as_deref())
                .map(str::trim)
                .filter(|title| !title.is_empty())
            {
                element.title = title.to_string();
            }
        }
        apply_layout_attribute_titles(&mut element.children, layout);
    }
}

fn layout_attr_is_dynamic(attr: &crate::meta::form_layout::FormLayoutAttribute) -> bool {
    attr.form_type() == crate::meta::FormType::DynamicList
        || attr
            .ty_hint
            .as_deref()
            .map(|hint| hint.eq_ignore_ascii_case("DynamicList"))
            .unwrap_or(false)
}

/// Columns declared by a tabular/dynamic-list layout attribute matching the
/// table (by attribute name or main flag).
fn layout_attribute_columns(
    layout: &crate::meta::form_layout::FormLayout,
    table_path: &str,
    table_name: &str,
) -> Vec<ListColumn> {
    let mut out = Vec::new();
    for attr in &layout.attributes {
        let matches = names_eq(&attr.name, table_path)
            || names_eq(&attr.name, table_name)
            || (attr.main && layout_attr_is_dynamic(attr));
        if !matches {
            continue;
        }
        for column in &attr.columns {
            let checkbox = column
                .ty_hint
                .as_deref()
                .map(|h| h.eq_ignore_ascii_case("Boolean") || h.eq_ignore_ascii_case("Bool"))
                .unwrap_or(false);
            let title = column
                .title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| column.name.clone());
            out.push(ListColumn {
                name: column.name.clone(),
                data_path: format!("{}.{}", attr.name, column.name),
                key: column.name.clone(),
                title,
                visible: true,
                width: None,
                checkbox,
            });
        }
    }
    out
}

fn layout_attr_column_info(
    layout: &crate::meta::form_layout::FormLayout,
    table_path: &str,
    table_name: &str,
    field_key: &str,
    field_name: &str,
) -> Option<(Option<String>, bool)> {
    for attr in &layout.attributes {
        let matches = names_eq(&attr.name, table_path)
            || names_eq(&attr.name, table_name)
            || (attr.main && layout_attr_is_dynamic(attr));
        if !matches {
            continue;
        }
        for column in &attr.columns {
            if names_eq(&column.name, field_key) || names_eq(&column.name, field_name) {
                let checkbox = column
                    .ty_hint
                    .as_deref()
                    .map(|h| h.eq_ignore_ascii_case("Boolean") || h.eq_ignore_ascii_case("Bool"))
                    .unwrap_or(false);
                return Some((column.title.clone(), checkbox));
            }
        }
    }
    None
}

fn columns_from_table(
    table: &FormElement,
    layout: Option<&crate::meta::form_layout::FormLayout>,
    geometry: &BTreeMap<String, (f64, f64, f64, f64)>,
) -> Vec<ListColumn> {
    let mut columns = Vec::new();
    for child in &table.children {
        if !matches!(child.kind, ElementKind::Field | ElementKind::CheckBox) {
            continue;
        }
        let data_path = if child.data_path.trim().is_empty() {
            child.name.clone()
        } else {
            child.data_path.clone()
        };
        let key = normalize_column_key(&data_path, &table.data_path, &table.name);
        let key = if key.is_empty() { child.name.clone() } else { key };
        let mut title = child.title.trim().to_string();
        let mut checkbox = child.kind == ElementKind::CheckBox;
        if let Some(layout) = layout {
            if let Some((col_title, col_checkbox)) = layout_attr_column_info(
                layout,
                &table.data_path,
                &table.name,
                &key,
                &child.name,
            ) {
                let col_title = col_title
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty());
                if let Some(col_title) = col_title {
                    if title.is_empty() || title == child.name || title == key {
                        title = col_title;
                    }
                }
                if col_checkbox {
                    checkbox = true;
                }
            }
        }
        if title.is_empty() {
            title = child
                .name
                .trim()
                .to_string();
        }
        if title.is_empty() {
            title = key.clone();
        }
        let width = geometry
            .get(&child.name)
            .map(|g| g.2)
            .filter(|w| *w > 0.0);
        columns.push(ListColumn {
            name: child.name.clone(),
            data_path,
            key,
            title,
            visible: child.visible,
            width,
            checkbox,
        });
    }
    if columns.is_empty() {
        if let Some(layout) = layout {
            columns = layout_attribute_columns(layout, &table.data_path, &table.name);
        }
    }
    columns
}

impl FormModel {
    /// List table columns of the form: explicit layout columns when captured,
    /// otherwise derived from the first table element's field children.
    pub fn list_columns(&self) -> Vec<ListColumn> {
        if !self.list_columns.is_empty() {
            return self.list_columns.clone();
        }
        let mut tables = Vec::new();
        collect_tables(&self.elements, &mut tables);
        collect_tables_in_groups(&self.groups, &mut tables);
        let preferred: Vec<String> = if self.dynamic_list {
            self.attributes
                .iter()
                .filter(|a| a.main || a.ty.is_none())
                .map(|a| a.name.clone())
                .collect()
        } else {
            Vec::new()
        };
        match select_list_table(&tables, &preferred, &self.object) {
            Some(table) => columns_from_table(table, None, &self.layout_geometry),
            None => Vec::new(),
        }
    }

    /// Visible columns of the list table (preserving layout order).
    pub fn visible_list_columns(&self) -> Vec<ListColumn> {
        self.list_columns()
            .into_iter()
            .filter(|column| column.visible)
            .collect()
    }

    /// Adds a managed group (with optional pages) to the form.
    pub fn add_group(&mut self, group: FormGroup) {
        self.groups.push(group);
    }

    /// Finds an element by name among top-level elements, nested children,
    /// group children and pages (case-insensitive).
    pub fn find_element_named(&self, name: &str) -> Option<&FormElement> {
        find_in_elements(&self.elements, name).or_else(|| {
            self.groups.iter().find_map(|g| {
                find_in_elements(&g.children, name).or_else(|| {
                    g.pages
                        .iter()
                        .find_map(|p| find_in_elements(&p.children, name))
                })
            })
        })
    }

    /// Whether an element is visible for the given field values: its own and
    /// enclosing group's visibility, active page for `Pages` groups, and the
    /// conditional appearance visibility flag.
    pub fn element_visible(&self, name: &str, values: &BTreeMap<String, Value>) -> bool {
        let mut visible = tree_visible(&self.elements, name);
        if visible.is_none() {
            for group in &self.groups {
                if !group.visible {
                    continue;
                }
                let children = group.visible_children();
                if let Some(v) = tree_visible_refs(&children, name) {
                    visible = Some(v);
                    break;
                }
            }
        }
        match visible {
            Some(v) => v && self.appearance.element_visible_for(name, values),
            None => false,
        }
    }

    /// Visible top-level elements plus visible children of visible groups
    /// (only the current page for `Pages` groups), recursively depth-first.
    pub fn visible_elements(&self) -> Vec<&FormElement> {
        let mut out: Vec<&FormElement> = Vec::new();
        collect_visible(&self.elements, &mut out);
        for group in &self.groups {
            for child in group.visible_children() {
                collect_group_visible(std::slice::from_ref(child), &mut out);
            }
        }
        out
    }

    /// Adds a conditional appearance rule to the form.
    pub fn add_appearance(&mut self, item: AppearanceItem) {
        self.appearance.add(item);
    }

    /// Merged conditional appearance for the given field values.
    pub fn appearance_format(&self, values: &BTreeMap<String, Value>) -> AppearanceFormat {
        self.appearance.format_for(values)
    }

    /// Merged conditional appearance for one element (targets/selection are
    /// respected; a rule with an empty selection still applies everywhere).
    pub fn appearance_format_for(
        &self,
        element: &str,
        values: &BTreeMap<String, Value>,
    ) -> AppearanceFormat {
        self.appearance.format_for_element(element, values)
    }

    /// Merged conditional appearance for an element known under several names
    /// (element name, data path, column key, table name).
    pub fn appearance_format_for_names<S: AsRef<str>>(
        &self,
        names: &[S],
        values: &BTreeMap<String, Value>,
    ) -> AppearanceFormat {
        self.appearance.format_for_names(names, values)
    }

    /// Merged conditional appearance of form-wide rules (empty selection).
    pub fn appearance_format_form(&self, values: &BTreeMap<String, Value>) -> AppearanceFormat {
        self.appearance.format_for_form(values)
    }

    /// Names of the list table element and its data path, used as candidates
    /// when a conditional appearance rule selects the whole list/table.
    pub fn list_table_names(&self) -> Vec<String> {
        let mut tables = Vec::new();
        collect_tables(&self.elements, &mut tables);
        collect_tables_in_groups(&self.groups, &mut tables);
        let preferred: Vec<String> = if self.dynamic_list {
            self.attributes
                .iter()
                .filter(|a| a.main || a.ty.is_none())
                .map(|a| a.name.clone())
                .collect()
        } else {
            Vec::new()
        };
        let Some(table) = select_list_table(&tables, &preferred, &self.object) else {
            return Vec::new();
        };
        let mut out = vec![table.name.clone()];
        if !table.data_path.trim().is_empty() && !table.data_path.eq_ignore_ascii_case(&table.name) {
            out.push(table.data_path.clone());
        }
        out
    }

    /// Positions form elements for drawing: uses `layout_geometry` when
    /// present and a simple vertical flow otherwise.
    pub fn render_layout(&self, width: f64, height: f64) -> Vec<RenderElement> {
        let width = width.max(80.0);
        let _ = height;
        let margin = 8.0;
        let row_h = 24.0;
        let gap = 4.0;
        let mut y = margin;
        let visible = self.visible_elements();
        let mut out = Vec::with_capacity(visible.len());
        for element in visible {
            let (x, ey, w, h) = if let Some(rect) = self.layout_geometry.get(&element.name) {
                *rect
            } else {
                let rect = (margin, y, (width - 2.0 * margin).max(40.0).min(240.0), row_h);
                y += row_h + gap;
                rect
            };
            y = y.max(ey + h + gap);
            out.push(RenderElement {
                name: element.name.clone(),
                kind: element.kind.clone(),
                title: element.title.clone(),
                data_path: element.data_path.clone(),
                x,
                y: ey,
                width: w,
                height: h,
            });
        }
        out
    }

    /// Applies a parsed `<form>.0` layout and/or module from metadata: computes
    /// auto-layout geometry, maps layout items to form elements (groups, fields
    /// and buttons), declares commands for every button, attaches the module
    /// and resolves event handlers. A configured form without a parsed layout
    /// still gets its module attached.
    pub fn apply_layout(&mut self, form: &crate::meta::FormMeta) {
        self.apply_layout_with_resolver(form, |_| None);
    }

    /// Like [`Self::apply_layout`], resolving `#<guid>` metadata type hints
    /// through `resolve(guid_lowercase)` -> metadata object name so form
    /// attribute schema types become typed references.
    pub fn apply_layout_with_resolver<F: FnMut(&str) -> Option<String>>(
        &mut self,
        form: &crate::meta::FormMeta,
        mut resolve: F,
    ) {
        let layout = form.layout.as_ref().map(|layout| {
            let mut layout = layout.clone();
            layout.compute_auto_geometry(800.0, 600.0);
            layout
        });
        if let Some(layout) = &layout {
            self.dynamic_list = layout.attributes.iter().any(layout_attr_is_dynamic);
            self.layout_geometry = layout
                .elements
                .iter()
                .filter_map(|e| e.geometry.map(|g| (e.name.clone(), g)))
                .collect();
            if !layout.conditional_appearance.is_empty() {
                let mut appearance = ConditionalAppearance::new();
                for (index, rule) in layout.conditional_appearance.iter().enumerate() {
                    if let Some(item) = layout_appearance_item(index, rule) {
                        appearance.add(item);
                    }
                }
                self.appearance = appearance;
            }
            if !layout.elements.is_empty() {
                let nodes = build_layout_nodes(layout);
                let mut elements = Vec::new();
                let mut groups = Vec::new();
                for node in nodes {
                    let is_group = is_layout_group_kind(node.layout_kind)
                        || matches!(node.tag, 21 | 22);
                    if is_group {
                        let mut regular = Vec::new();
                        let mut page_elements = Vec::new();
                        for child in node.element.children {
                            if child.kind == ElementKind::Page {
                                page_elements.push(child);
                            } else {
                                regular.push(child);
                            }
                        }
                        let use_pages = !page_elements.is_empty();
                        let visible_regular: Vec<&FormElement> =
                            regular.iter().filter(|c| c.visible).collect();
                        let kind = if use_pages {
                            GroupKind::Pages
                        } else if node.layout_kind
                            == crate::meta::form_layout::FormLayoutElementKind::ButtonGroup
                            || (!visible_regular.is_empty()
                                && visible_regular
                                    .iter()
                                    .all(|c| c.kind == ElementKind::Button))
                        {
                            GroupKind::ButtonGroup
                        } else {
                            GroupKind::Usual
                        };
                        let (children, pages) = if use_pages {
                            (
                                regular,
                                page_elements
                                    .into_iter()
                                    .map(|page| FormPage {
                                        name: page.name,
                                        title: page.title,
                                        children: page.children,
                                    })
                                    .collect(),
                            )
                        } else {
                            (regular, Vec::new())
                        };
                        groups.push(FormGroup {
                            name: node.element.name.clone(),
                            kind,
                            title: node.element.title.clone(),
                            visible: node.element.visible,
                            children,
                            pages,
                            current_page: 0,
                        });
                    } else {
                        elements.push(node.element);
                    }
                }
                self.elements = elements;
                self.groups = groups;
            }
            // Capture list-table columns from the layout (dynamic list fields
            // or table child fields, plus tabular layout attribute columns).
            self.list_columns.clear();
            let mut tables = Vec::new();
            collect_tables(&self.elements, &mut tables);
            collect_tables_in_groups(&self.groups, &mut tables);
            let preferred: Vec<String> = layout
                .attributes
                .iter()
                .filter(|a| layout_attr_is_dynamic(a))
                .map(|a| a.name.clone())
                .collect();
            if let Some(table) = select_list_table(&tables, &preferred, &self.object) {
                let columns = columns_from_table(table, Some(layout), &self.layout_geometry);
                if !columns.is_empty() {
                    self.list_columns = columns;
                }
            }
            // One command per layout button (all button records, not only 29)
            // plus standalone layout commands not represented by a button.
            let mut commands: Vec<FormCommand> = Vec::new();
            for element in &layout.elements {
                if effective_layout_kind(element)
                    != crate::meta::form_layout::FormLayoutElementKind::Button
                {
                    continue;
                }
                let (title, action) = layout_button_title_and_action(element, layout);
                commands.push(FormCommand {
                    name: element.name.clone(),
                    title,
                    action,
                    enabled_when: None,
                });
            }
            for command in &layout.commands {
                if commands
                    .iter()
                    .any(|existing| names_eq(&existing.name, &command.name))
                {
                    continue;
                }
                let action = command
                    .action
                    .clone()
                    .filter(|action| !action.trim().is_empty())
                    .unwrap_or_else(|| command.name.clone())
                    .to_lowercase();
                let title = if command.title.trim().is_empty() {
                    command.name.clone()
                } else {
                    command.title.clone()
                };
                commands.push(FormCommand {
                    name: command.name.clone(),
                    title,
                    action,
                    enabled_when: None,
                });
            }
            if !commands.is_empty() {
                self.commands = commands;
            }
            if !layout.attributes.is_empty() {
                for attribute in &layout.attributes {
                    let mapped = FormAttribute {
                        name: attribute.name.clone(),
                        ty: type_def_from_hint_with_resolver(
                            attribute.ty_hint.as_deref(),
                            &mut resolve,
                        ),
                        main: attribute.main,
                    };
                    if let Some(existing) = self
                        .attributes
                        .iter_mut()
                        .find(|a| names_eq(&a.name, &mapped.name))
                    {
                        if existing.ty.is_none() {
                            existing.ty = mapped.ty;
                        }
                        if mapped.main {
                            existing.main = true;
                        }
                    } else {
                        self.attributes.push(mapped);
                    }
                }
            }
            // Fill missing element titles from the layout attribute synonyms
            // (same title/synonym source as `Форма.ПолучитьРеквизиты()`).
            apply_layout_attribute_titles(&mut self.elements, layout);
            for group in &mut self.groups {
                apply_layout_attribute_titles(&mut group.children, layout);
                for page in &mut group.pages {
                    apply_layout_attribute_titles(&mut page.children, layout);
                }
            }
            if let Some(title) = layout
                .title
                .as_deref()
                .map(str::trim)
                .filter(|title| !title.is_empty())
            {
                self.title = title.to_string();
            }
        }
        let module_source = if !form.module.trim().is_empty() {
            Some(form.module.as_str())
        } else {
            layout
                .as_ref()
                .map(|l| l.module.as_str())
                .filter(|m| !m.trim().is_empty())
        };
        if let Some(source) = module_source {
            match self.attach_module(source) {
                Ok(()) => self.module_error = None,
                Err(e) => {
                    self.module = String::new();
                    self.events.clear();
                    self.command_handlers.clear();
                    self.module_error = Some(e);
                }
            }
        }
        if let Some(layout) = &layout {
            for (event, handler) in layout.resolved_events() {
                self.events.insert(event, handler);
            }
        }
    }

    /// Build the list form of a catalog/document from metadata.
    pub fn build_list(config: &Configuration, object_name: &str) -> Option<FormModel> {
        let obj = config.object(object_name)?;
        if !matches!(obj.kind, ObjectKind::Catalog | ObjectKind::Document) {
            return None;
        }
        let mut elements = vec![
            FormElement::button("Создать", "Создать"),
            FormElement::button("Удалить", "Удалить"),
            FormElement::button("Еще", "Еще"),
        ];
        let table = match obj.kind {
            ObjectKind::Document => {
                let mut cols = vec![
                    FormElement::field("Дата", "Дата", "Дата"),
                    FormElement::field("Номер", "Номер", "Номер"),
                    FormElement::field("Проведен", "Проведен", ""),
                ];
                cols.push(FormElement::field("Комментарий", "Комментарий", "Комментарий"));
                FormElement {
                    name: "Список".into(),
                    kind: ElementKind::Table,
                    data_path: obj.name.clone(),
                    title: obj.synonym.clone(),
                    children: cols,
                    visible: true,
                }
            }
            _ => {
                let cols = vec![
                    FormElement::field("Код", "Код", "Код"),
                    FormElement::field("Наименование", "Наименование", "Наименование"),
                ];
                FormElement {
                    name: "Список".into(),
                    kind: ElementKind::Table,
                    data_path: obj.name.clone(),
                    title: obj.synonym.clone(),
                    children: cols,
                    visible: true,
                }
            }
        };
        elements.push(table);
        Some(FormModel {
        appearance: ConditionalAppearance::default(),
            groups: Vec::new(),
            module_error: None,
        layout_geometry: BTreeMap::new(),
            object: obj.name.clone(),
            object_kind: obj.kind.clone(),
            kind: FormKind::List,
            title: obj.synonym.clone(),
            attributes: vec![],
            elements,
            list_columns: Vec::new(),
            dynamic_list: false,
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
                    enabled_when: if obj.kind == ObjectKind::Document {
                        Some("Проведен = Ложь".into())
                    } else {
                        None
                    },
                },
            ],
            events: BTreeMap::new(),
            command_handlers: BTreeMap::new(),
            module: String::new(),
        })
    }

    /// Build the item form of a catalog/document from metadata.
    pub fn build_item(config: &Configuration, object_name: &str) -> Option<FormModel> {
        let obj = config.object(object_name)?;
        if !matches!(obj.kind, ObjectKind::Catalog | ObjectKind::Document) {
            return None;
        }
        let mut elements = Vec::new();
        if obj.kind == ObjectKind::Document {
            elements.push(FormElement::button("Провести и закрыть", "Провести и закрыть"));
        }
        elements.push(FormElement::button("Записать", "Записать"));
        if obj.kind == ObjectKind::Document {
            elements.push(FormElement::button("Провести", "Провести"));
        }
        elements.push(FormElement::button("Еще", "Еще"));

        let mut attributes = Vec::new();
        if obj.kind == ObjectKind::Document {
            attributes.push(FormAttribute {
                name: "Номер".into(),
                ty: Some(TypeDef::String { length: obj.number_length.max(1) }),
                main: false,
            });
            attributes.push(FormAttribute {
                name: "Дата".into(),
                ty: Some(TypeDef::Date),
                main: false,
            });
        } else {
            attributes.push(FormAttribute {
                name: "Код".into(),
                ty: Some(TypeDef::String {
                    length: obj.number_length.max(1),
                }),
                main: false,
            });
        }
        attributes.push(FormAttribute {
            name: "Наименование".into(),
            ty: Some(TypeDef::String { length: 150 }),
            main: matches!(obj.kind, ObjectKind::Catalog),
        });
        for a in &obj.attributes {
            attributes.push(FormAttribute {
                name: a.name.clone(),
                ty: Some(a.ty.clone()),
                main: false,
            });
            elements.push(FormElement::field(&a.name, &a.name, &a.synonym));
        }
        for ts in &obj.tabular_sections {
            let mut cols = Vec::new();
            cols.push(FormElement::field("N", "N", "N"));
            for a in &ts.attributes {
                cols.push(FormElement::field(&a.name, &a.name, &a.synonym));
            }
            elements.push(FormElement {
                name: ts.name.clone(),
                kind: ElementKind::Table,
                data_path: ts.name.clone(),
                title: ts.synonym.clone(),
                children: cols,
                visible: true,
            });
        }
        Some(FormModel {
        appearance: ConditionalAppearance::default(),
            groups: Vec::new(),
            module_error: None,
        layout_geometry: BTreeMap::new(),
            object: obj.name.clone(),
            object_kind: obj.kind.clone(),
            kind: FormKind::Item,
            title: obj.synonym.clone(),
            attributes,
            elements,
            list_columns: Vec::new(),
            dynamic_list: false,
            commands: vec![
                FormCommand {
                    name: "ПровестиИЗакрыть".into(),
                    title: "Провести и закрыть".into(),
                    action: "post_close".into(),
                    enabled_when: None,
                },
                FormCommand {
                    name: "Записать".into(),
                    title: "Записать".into(),
                    action: "write".into(),
                    enabled_when: None,
                },
                FormCommand {
                    name: "Провести".into(),
                    title: "Провести".into(),
                    action: "post".into(),
                    enabled_when: None,
                },
                FormCommand {
                    name: "Еще".into(),
                    title: "Еще".into(),
                    action: "more".into(),
                    enabled_when: None,
                },
            ],
            events: BTreeMap::new(),
            command_handlers: BTreeMap::new(),
            module: String::new(),
        })
    }

    /// Parse and attach a 1C form module. Recognizes standard server event
    /// handlers (`ПриСозданииНаСервере`, `ПриЧтенииНаСервере`,
    /// `ПередЗаписьюНаСервере`, `ПриЗаписиНаСервере`,
    /// `ПослеЗаписиНаСервере`, `ПриОткрытии` and English aliases) and command
    /// handlers `Команда<ИмяКоманды>` / `Command<Name>` (also plain
    /// procedure names matching a command name or action).
    pub fn attach_module(&mut self, source: &str) -> Result<(), String> {
        let module = crate::lang::parse_module(source).map_err(|e| e.to_string())?;
        self.module = source.to_string();
        self.events.clear();
        self.command_handlers.clear();
        for event in crate::lang::FormEvent::ALL {
            if let Some(f) = module.functions.iter().find(|f| {
                event
                    .aliases()
                    .iter()
                    .any(|alias| names_eq(&f.name, alias))
            }) {
                self.events
                    .insert(event.handler_name().to_string(), f.name.clone());
            }
        }
        // `Команда<Name>` / `Command<Name>` procedures.
        for f in &module.functions {
            let lower = f.name.to_lowercase();
            let prefix_len = if lower.starts_with("команда") {
                "команда".len()
            } else if lower.starts_with("command") {
                "command".len()
            } else {
                continue;
            };
            let suffix = &f.name[prefix_len..];
            if !suffix.is_empty() {
                self.command_handlers
                    .entry(suffix.to_lowercase())
                    .or_insert_with(|| f.name.clone());
            }
        }
        // Bind declared form commands by name/action to module procedures.
        for cmd in &self.commands {
            let candidates = [
                format!("Команда{}", cmd.name),
                format!("Command{}", cmd.name),
                cmd.name.clone(),
                cmd.action.clone(),
                format!("Команда{}", cmd.action),
            ];
            if let Some(f) = module
                .functions
                .iter()
                .find(|f| candidates.iter().any(|c| names_eq(&f.name, c)))
            {
                self.command_handlers
                    .insert(cmd.name.to_lowercase(), f.name.clone());
                if !cmd.action.is_empty() {
                    self.command_handlers
                        .insert(cmd.action.to_lowercase(), f.name.clone());
                }
            }
        }
        Ok(())
    }

    /// Handler procedure name attached to a standard form event, if any.
    pub fn event_handler(&self, event: crate::lang::FormEvent) -> Option<&str> {
        let mut names: Vec<&str> = vec![event.handler_name()];
        names.extend(event.aliases().iter().copied());
        self.events
            .iter()
            .find(|(k, _)| names.iter().any(|n| names_eq(k, n)))
            .map(|(_, v)| v.as_str())
    }

    /// Find a form command by command name or action id.
    pub fn command(&self, name_or_action: &str) -> Option<&FormCommand> {
        self.commands.iter().find(|c| {
            names_eq(&c.name, name_or_action) || names_eq(&c.action, name_or_action)
        })
    }

    /// Handler procedure attached to a command (matched by command name or
    /// action id), if the form module defines one.
    pub fn command_handler(&self, name_or_action: &str) -> Option<&str> {
        if let Some(cmd) = self.command(name_or_action) {
            for key in [cmd.name.to_lowercase(), cmd.action.to_lowercase()] {
                if let Some(h) = self.command_handlers.get(&key) {
                    return Some(h.as_str());
                }
            }
        }
        self.command_handlers
            .get(&name_or_action.to_lowercase())
            .map(|s| s.as_str())
    }

    pub fn element(&self, name: &str) -> Option<&FormElement> {
        self.elements.iter().find(|e| e.name == name)
    }

    pub fn attribute(&self, name: &str) -> Option<&FormAttribute> {
        self.attributes.iter().find(|a| a.name == name)
    }
}

/// Attributes displayed for a metadata object (helper shared by forms/tests).
pub fn visible_attributes(obj: &MetadataObject) -> Vec<&Attribute> {
    obj.attributes.iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::demo::demo_configuration;

    #[test]
    fn builds_demo_document_forms() {
        let cfg = demo_configuration();
        let list = FormModel::build_list(&cfg, "Заказы").unwrap();
        assert_eq!(list.kind, FormKind::List);
        let table = list
            .elements
            .iter()
            .find(|e| e.kind == ElementKind::Table)
            .unwrap();
        let cols: Vec<&str> = table.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(cols, vec!["Дата", "Номер", "Проведен", "Комментарий"]);

        let item = FormModel::build_item(&cfg, "Заказы").unwrap();
        assert_eq!(item.kind, FormKind::Item);
        let товары = item.element("Товары").unwrap();
        assert_eq!(товары.kind, ElementKind::Table);
        let col_names: Vec<&str> = товары.children.iter().map(|c| c.name.as_str()).collect();
        assert!(col_names.contains(&"Номенклатура"));
        assert!(col_names.contains(&"Сумма"));
        assert!(item.attribute("Номер").is_some());
        assert!(item.attribute("Дата").is_some());
        assert!(item.element("Провести и закрыть").is_some());
    }

    #[test]
    fn builds_catalog_forms() {
        let cfg = demo_configuration();
        let item = FormModel::build_item(&cfg, "Номенклатура").unwrap();
        assert!(item.attribute("Код").is_some());
        assert!(item.attribute("Наименование").unwrap().main);
        let list = FormModel::build_list(&cfg, "Номенклатура").unwrap();
        let table = list
            .elements
            .iter()
            .find(|e| e.kind == ElementKind::Table)
            .unwrap();
        assert_eq!(table.children.len(), 2);
    }

    #[test]
    fn apply_layout_builds_groups_and_commands_for_all_buttons() {
        use crate::forms::managed::GroupKind;
        use crate::meta::form_layout::{FormEventBinding, FormLayout, FormLayoutElement};
        use crate::meta::FormMeta;

        let layout = FormLayout {
            elements: vec![
                FormLayoutElement {
                    tag: 22,
                    name: "ГруппаКнопок".into(),
                    ..Default::default()
                },
                FormLayoutElement {
                    tag: 29,
                    name: "КомандаПечатьДокумента".into(),
                    parent: Some(0),
                    ..Default::default()
                },
                FormLayoutElement {
                    tag: 29,
                    name: "Записать".into(),
                    parent: Some(0),
                    ..Default::default()
                },
                FormLayoutElement {
                    tag: 29,
                    name: "CommandSearch".into(),
                    parent: Some(0),
                    ..Default::default()
                },
                FormLayoutElement {
                    tag: 29,
                    name: "ПровестиИЗакрыть".into(),
                    geometry: Some((10.0, 20.0, 120.0, 30.0)),
                    parent: None,
                    ..Default::default()
                },
                FormLayoutElement {
                    tag: 22,
                    name: "Поля".into(),
                    ..Default::default()
                },
                FormLayoutElement {
                    tag: 22,
                    name: "Сумма".into(),
                    parent: Some(5),
                    ..Default::default()
                },
            ],
            events: vec![FormEventBinding {
                event: "ПриОткрытии".into(),
                handler_guid: "52dbb775-1631-4fd5-8c55-c0f5e0b3b3a4".into(),
                ..Default::default()
            }],
            module: "Процедура КомандаПечатьДокумента(Команда)\nКонецПроцедуры\nПроцедура ПриОткрытии(Отказ)\nКонецПроцедуры".into(),
            ..Default::default()
        };
        let form = FormMeta {
            name: "ФормаЭлемента".into(),
            kind: FormKind::Item,
            module: String::new(),
            layout: Some(layout),
        };
        let mut model = FormModel::build_item(&demo_configuration(), "Номенклатура").unwrap();
        model.apply_layout(&form);

        // Tag 22 becomes a managed group with its children; nested tag 22
        // stays a group element inside its parent.
        assert_eq!(model.groups.len(), 2);
        assert_eq!(model.groups[0].name, "ГруппаКнопок");
        assert_eq!(model.groups[0].kind, GroupKind::ButtonGroup);
        let child_names: Vec<&str> = model.groups[0]
            .children
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(
            child_names,
            vec!["КомандаПечатьДокумента", "Записать", "CommandSearch"]
        );
        assert_eq!(model.groups[1].name, "Поля");
        assert_eq!(model.groups[1].children[0].name, "Сумма");
        // Root button remains a top-level element.
        assert!(model.element("ПровестиИЗакрыть").is_some());

        // Every tag-29 button declares a command with a derived title/action.
        assert_eq!(model.commands.len(), 4);
        let print = model.command("КомандаПечатьДокумента").unwrap();
        assert_eq!(print.title, "Печать Документа");
        assert_eq!(print.action, "печатьдокумента");
        assert_eq!(
            model.command_handler("КомандаПечатьДокумента"),
            Some("КомандаПечатьДокумента")
        );
        let write = model.command("Записать").unwrap();
        assert_eq!(write.title, "Записать");
        assert_eq!(write.action, "write");
        let search = model.command("CommandSearch").unwrap();
        assert_eq!(search.title, "Search");
        assert_eq!(search.action, "search");
        let post_close = model.command("ПровестиИЗакрыть").unwrap();
        assert_eq!(post_close.title, "Провести и закрыть");
        assert_eq!(post_close.action, "post_close");

        // Layout module is attached even when FormMeta.module is empty.
        assert!(model.module.contains("Процедура ПриОткрытии"));
        assert_eq!(
            model.events.get("ПриОткрытии").map(String::as_str),
            Some("ПриОткрытии")
        );
        assert!(model.module_error.is_none());

        // Auto geometry covers group children and render_layout exposes all
        // four layout buttons (not just top-level elements).
        assert_eq!(
            model.layout_geometry.get("ПровестиИЗакрыть"),
            Some(&(10.0, 20.0, 120.0, 30.0))
        );
        let rendered = model.render_layout(800.0, 600.0);
        let buttons: Vec<&str> = rendered
            .iter()
            .filter(|r| r.kind == ElementKind::Button)
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(buttons.len(), 4, "{:?}", buttons);
        assert!(buttons.contains(&"CommandSearch"));
        assert!(buttons.contains(&"ПровестиИЗакрыть"));
    }

    #[test]
    fn apply_layout_records_module_parse_error() {
        use crate::meta::FormMeta;
        let form = FormMeta {
            name: "Форма".into(),
            kind: FormKind::Item,
            module: "Процедура СломанныйМодуль(".into(),
            layout: None,
        };
        let mut model = FormModel::build_item(&demo_configuration(), "Номенклатура").unwrap();
        model.apply_layout(&form);
        assert!(model.module_error.is_some());
        assert!(model.module.is_empty());
    }

    #[test]
    fn apply_layout_maps_rich_attributes_commands_elements_and_events() {
        use crate::meta::form_layout::{
            FormEventBinding, FormLayout, FormLayoutAttribute, FormLayoutCommand,
            FormLayoutElement, FormLayoutElementKind as K,
        };
        use crate::meta::FormMeta;

        let module = r#"
            &НаКлиенте
            Процедура ОтправитьПовторно(Команда)
                ПричинаОтклонения = "Отправлено";
            КонецПроцедуры
            &НаСервере
            Процедура ПриСозданииНаСервере(Отказ, СтандартнаяОбработка)
            КонецПроцедуры
            &НаКлиенте
            Процедура ПользователиПриАктивизацииСтроки(Элемент)
            КонецПроцедуры
        "#;
        let attr = |id: i64, name: &str, hint: &str, main: bool| FormLayoutAttribute {
            id,
            name: name.into(),
            title: Some(format!("{} (синоним)", name)),
            ty_hint: Some(hint.into()),
            main,
            columns: Vec::new(),
        };
        let el = |tag: i64, name: &str, parent: Option<usize>, kind: K| FormLayoutElement {
            tag,
            name: name.into(),
            parent,
            kind,
            ..Default::default()
        };
        let mut field = el(37, "ПричинаОтклонения", Some(0), K::Field);
        field.title = Some("Причина".into());
        field.data_path = Some("ПричинаОтклонения".into());
        let mut checkbox = el(37, "Согласен", Some(0), K::CheckBox);
        checkbox.data_path = Some("Согласен".into());
        let mut button = el(31, "ОтправитьПовторно", Some(0), K::Button);
        button.title = Some("Отправить повторно".into());
        button.command = Some("ОтправитьПовторно".into());
        let mut table = el(55, "Подписи", Some(0), K::Table);
        table.data_path = Some("Подписи".into());
        let mut column = el(37, "ПодписиВладелец", Some(4), K::Field);
        column.title = Some("Владелец".into());
        column.data_path = Some("Подписи.Владелец".into());
        let mut tooltip = el(12, "ОтправитьПовторноРасширеннаяПодсказка", Some(3), K::ExtendedTooltip);
        tooltip.title = Some("Подсказка".into());

        let layout = FormLayout {
            title: Some("Форма электронного документа".into()),
            attributes: vec![
                attr(10, "Объект", "#874d34da", true),
                attr(7, "ПричинаОтклонения", "String", false),
                attr(9, "Согласен", "Boolean", false),
                attr(10, "Подписи", "#acf6192e", false),
            ],
            commands: vec![FormLayoutCommand {
                id: 6,
                name: "ОтправитьПовторно".into(),
                title: "Отправить повторно".into(),
                action: Some("ОтправитьПовторно".into()),
                ..Default::default()
            }],
            elements: vec![
                el(22, "ГруппаШапка", None, K::Group),
                field,
                checkbox,
                button,
                table,
                column,
                tooltip,
            ],
            events: vec![
                FormEventBinding {
                    event: "ПриСозданииНаСервере".into(),
                    handler_guid: "9f2e5ddb-3492-4f5d-8f0d-416b8d1d5c5b".into(),
                    handler_name: Some("ПриСозданииНаСервере".into()),
                },
                FormEventBinding {
                    event: "ПользователиПриАктивизацииСтроки".into(),
                    handler_guid: "60edb81d-887b-478e-94ee-7fef2b13393d".into(),
                    handler_name: Some("ПользователиПриАктивизацииСтроки".into()),
                },
            ],
            module: module.into(),
            ..Default::default()
        };
        let form = FormMeta {
            name: "ФормаЭлемента".into(),
            kind: FormKind::Item,
            module: String::new(),
            layout: Some(layout),
        };
        let mut model = FormModel::build_item(&demo_configuration(), "Номенклатура").unwrap();
        model.apply_layout(&form);

        assert_eq!(model.title, "Форма электронного документа");
        assert!(model.attributes.len() >= 4);
        for name in ["Объект", "ПричинаОтклонения", "Согласен", "Подписи"] {
            assert!(model.attribute(name).is_some(), "attribute {} kept", name);
        }
        assert!(model.attribute("Объект").unwrap().ty.is_none());
        assert_eq!(model.attribute("Объект").unwrap().name, "Объект");
        assert!(model.attribute("Объект").unwrap().main);
        assert_eq!(model.attribute("ПричинаОтклонения").unwrap().ty, Some(TypeDef::String { length: 0 }));
        assert_eq!(model.attribute("Согласен").unwrap().ty, Some(TypeDef::Boolean));
        assert!(!model.attribute("Подписи").unwrap().main);

        assert_eq!(model.groups.len(), 1);
        let group = &model.groups[0];
        assert_eq!(group.name, "ГруппаШапка");
        assert_eq!(group.title, "ГруппаШапка");
        assert_eq!(group.children.len(), 4);
        let field = group.children.iter().find(|e| e.name == "ПричинаОтклонения").unwrap();
        assert_eq!(field.kind, ElementKind::Field);
        assert_eq!(field.title, "Причина");
        assert_eq!(field.data_path, "ПричинаОтклонения");
        let checkbox = group.children.iter().find(|e| e.name == "Согласен").unwrap();
        assert_eq!(checkbox.kind, ElementKind::CheckBox);
        let table = group.children.iter().find(|e| e.name == "Подписи").unwrap();
        assert_eq!(table.kind, ElementKind::Table);
        assert_eq!(table.children.len(), 1);
        assert_eq!(table.children[0].title, "Владелец");
        assert_eq!(table.children[0].data_path, "Подписи.Владелец");
        let tooltip = group.children.iter().find(|e| e.name == "ОтправитьПовторноРасширеннаяПодсказка");
        assert!(tooltip.is_none(), "tooltip is a child of the button, not the group");
        let button = group.children.iter().find(|e| e.name == "ОтправитьПовторно").unwrap();
        assert_eq!(button.kind, ElementKind::Button);
        assert!(button.children.iter().any(|c| c.name == "ОтправитьПовторноРасширеннаяПодсказка" && !c.visible));

        let cmd = model.command("ОтправитьПовторно").expect("layout command");
        assert_eq!(cmd.title, "Отправить повторно");
        assert_eq!(cmd.action, "отправитьповторно");
        assert_eq!(
            model.command_handler("ОтправитьПовторно"),
            Some("ОтправитьПовторно")
        );
        assert_eq!(
            model.events.get("ПриСозданииНаСервере").map(String::as_str),
            Some("ПриСозданииНаСервере")
        );
        assert_eq!(
            model.events.get("ПользователиПриАктивизацииСтроки").map(String::as_str),
            Some("ПользователиПриАктивизацииСтроки")
        );
        assert!(model.module_error.is_none());
        // Invisible helper controls are not returned as visible elements.
        assert!(!model.visible_elements().iter().any(|e| e.name.ends_with("РасширеннаяПодсказка")));
    }

    #[test]
    fn apply_layout_builds_pages_group_from_page_children() {
        use crate::meta::form_layout::{FormLayout, FormLayoutElement, FormLayoutElementKind as K};
        use crate::meta::FormMeta;
        let el = |tag: i64, name: &str, parent: Option<usize>, kind: K| FormLayoutElement {
            tag,
            name: name.into(),
            parent,
            kind,
            title: Some(name.into()),
            ..Default::default()
        };
        let layout = FormLayout {
            elements: vec![
                el(22, "Страницы", None, K::Pages),
                el(22, "Страница1", Some(0), K::Page),
                el(37, "Поле1", Some(1), K::Field),
                el(22, "Страница2", Some(0), K::Page),
                el(37, "Поле2", Some(3), K::Field),
            ],
            ..Default::default()
        };
        let form = FormMeta {
            name: "Форма".into(),
            kind: FormKind::Item,
            module: String::new(),
            layout: Some(layout),
        };
        let mut model = FormModel::build_item(&demo_configuration(), "Номенклатура").unwrap();
        model.apply_layout(&form);
        assert_eq!(model.groups.len(), 1);
        let group = &model.groups[0];
        assert_eq!(group.kind, GroupKind::Pages);
        assert_eq!(group.pages.len(), 2);
        assert_eq!(group.pages[0].name, "Страница1");
        assert_eq!(group.pages[0].children[0].name, "Поле1");
        assert_eq!(group.pages[1].children[0].name, "Поле2");
        assert!(model.visible_elements().iter().any(|e| e.name == "Поле1"));
        assert!(!model.visible_elements().iter().any(|e| e.name == "Поле2"));
        model.groups[0].show_page("Страница2");
        assert!(model.visible_elements().iter().any(|e| e.name == "Поле2"));
    }

    #[test]
    fn list_columns_come_from_layout_table_children_and_titles() {
        use crate::meta::form_layout::{
            FormLayout, FormLayoutAttribute, FormLayoutElement, FormLayoutElementKind as K,
        };
        use crate::meta::FormMeta;
        let el = |tag: i64,
                  name: &str,
                  parent: Option<usize>,
                  kind: K,
                  title: Option<&str>,
                  path: Option<&str>| FormLayoutElement {
            tag,
            name: name.into(),
            parent,
            kind,
            title: title.map(str::to_string),
            data_path: path.map(str::to_string),
            ..Default::default()
        };
        let layout = FormLayout {
            title: Some("Список заказов за период".into()),
            attributes: vec![FormLayoutAttribute {
                id: 1,
                name: "Список".into(),
                title: None,
                ty_hint: Some("DynamicList".into()),
                main: true,
                columns: Vec::new(),
            }],
            elements: vec![
                el(55, "Список", None, K::Table, None, Some("Список")),
                el(
                    37,
                    "НомерДокумента",
                    Some(0),
                    K::Field,
                    Some("Номер документа"),
                    Some("Список.Номер"),
                ),
                el(
                    37,
                    "ДатаДокумента",
                    Some(0),
                    K::Field,
                    Some("Дата"),
                    Some("Список.Дата"),
                ),
                el(
                    37,
                    "Проведен",
                    Some(0),
                    K::CheckBox,
                    Some("Проведён"),
                    Some("Список.Проведен"),
                ),
                el(37, "СкрытоеПоле", Some(0), K::Field, Some("Скрытое"), Some("Список.Скрытое")),
                el(5, "УправлениеПоиском", Some(0), K::SearchControl, None, None),
            ],
            ..Default::default()
        };
        let form = FormMeta {
            name: "ФормаСписка".into(),
            kind: FormKind::List,
            module: String::new(),
            layout: Some(layout),
        };
        let mut model = FormModel::build_list(&demo_configuration(), "Заказы").unwrap();
        model.apply_layout(&form);
        assert_eq!(model.title, "Список заказов за период");
        assert!(model.dynamic_list);
        // Hide the last field to verify the visible flag is preserved.
        for column in &mut model.list_columns {
            if column.key == "Скрытое" {
                column.visible = false;
            }
        }
        let columns = model.list_columns();
        assert_eq!(columns.len(), 4);
        assert_eq!(
            columns
                .iter()
                .map(|c| (c.key.as_str(), c.title.as_str(), c.visible))
                .collect::<Vec<_>>(),
            vec![
                ("Номер", "Номер документа", true),
                ("Дата", "Дата", true),
                ("Проведен", "Проведён", true),
                ("Скрытое", "Скрытое", false),
            ]
        );
        assert_eq!(columns[0].data_path, "Список.Номер");
        assert!(columns[2].checkbox);
        let visible = model.visible_list_columns();
        assert_eq!(visible.len(), 3);
        assert_eq!(
            visible.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(),
            vec!["Номер документа", "Дата", "Проведён"]
        );
    }

    #[test]
    fn list_columns_fall_back_to_dynamic_list_attribute_columns() {
        use crate::meta::form_layout::{
            FormLayout, FormLayoutAttribute, FormLayoutElement, FormLayoutElementKind as K,
        };
        use crate::meta::FormMeta;
        let layout = FormLayout {
            title: Some("Динамический список".into()),
            attributes: vec![FormLayoutAttribute {
                id: 1,
                name: "Список".into(),
                title: None,
                ty_hint: Some("DynamicList".into()),
                main: true,
                columns: vec![
                    FormLayoutAttribute {
                        id: 10,
                        name: "Наименование".into(),
                        title: Some("Товар".into()),
                        ty_hint: Some("String".into()),
                        main: false,
                        columns: Vec::new(),
                    },
                    FormLayoutAttribute {
                        id: 11,
                        name: "Проведен".into(),
                        title: None,
                        ty_hint: Some("Boolean".into()),
                        main: false,
                        columns: Vec::new(),
                    },
                ],
            }],
            elements: vec![FormLayoutElement {
                tag: 55,
                name: "Список".into(),
                parent: None,
                kind: K::Table,
                data_path: Some("Список".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let form = FormMeta {
            name: "ФормаСписка".into(),
            kind: FormKind::List,
            module: String::new(),
            layout: Some(layout),
        };
        let mut model = FormModel::build_list(&demo_configuration(), "Заказы").unwrap();
        model.apply_layout(&form);
        let columns = model.list_columns();
        assert_eq!(columns.len(), 2);
        assert_eq!(columns[0].title, "Товар");
        assert_eq!(columns[0].key, "Наименование");
        assert_eq!(columns[0].data_path, "Список.Наименование");
        assert_eq!(columns[1].title, "Проведен");
        assert!(columns[1].checkbox);
    }

    #[test]
    fn default_list_form_keeps_its_columns_without_layout() {
        let model = FormModel::build_list(&demo_configuration(), "Заказы").unwrap();
        let keys: Vec<String> = model.list_columns().into_iter().map(|c| c.key).collect();
        assert_eq!(keys, vec!["Дата", "Номер", "Проведен", "Комментарий"]);
        let catalog = FormModel::build_list(&demo_configuration(), "Номенклатура").unwrap();
        let headers: Vec<String> = catalog
            .list_columns()
            .into_iter()
            .map(|c| c.header().to_string())
            .collect();
        assert_eq!(headers, vec!["Код", "Наименование"]);
    }

    #[test]
    fn apply_layout_maps_real_conditional_appearance_rules_to_the_model() {
        use crate::meta::form_layout::{
            FormLayout, FormLayoutAppearanceParam, FormLayoutAppearanceRule,
            FormLayoutAppearanceValue, FormLayoutComparison, FormLayoutFilter,
        };
        use crate::meta::FormMeta;
        let right = |value_type: &str, text: &str| FormLayoutAppearanceValue {
            value_type: value_type.into(),
            text: text.into(),
            attrs: Vec::new(),
        };
        let param = |name: &str, value_type: &str, text: &str| FormLayoutAppearanceParam {
            parameter: name.into(),
            value: right(value_type, text),
            enabled: true,
        };
        let font_value = FormLayoutAppearanceParam {
            parameter: "Шрифт".into(),
            value: FormLayoutAppearanceValue {
                value_type: "v8ui:Font".into(),
                text: String::new(),
                attrs: vec![
                    ("bold".into(), "true".into()),
                    ("italic".into(), "true".into()),
                    ("ref".into(), "sys:DefaultGUIFont".into()),
                ],
            },
            enabled: true,
        };
        let rule1 = FormLayoutAppearanceRule {
            presentation: "Просроченные".into(),
            enabled: true,
            selection: vec!["СписокНомер".into(), "СписокДата".into()],
            filter: Some(FormLayoutFilter::And(vec![
                FormLayoutFilter::Comparison(FormLayoutComparison {
                    left: "Список.Статус".into(),
                    comparison: "NotEqual".into(),
                    rights: vec![right(
                        "dcscor:DesignTimeValue",
                        "Перечисление.Статусы.Закрыт",
                    )],
                }),
                FormLayoutFilter::Comparison(FormLayoutComparison {
                    left: "Список.Сумма".into(),
                    comparison: "InList".into(),
                    rights: vec![right("xs:decimal", "0"), right("xs:decimal", "10")],
                }),
            ])),
            appearance: vec![
                param("ЦветФона", "v8ui:Color", "#FFF8CB"),
                param("ЦветТекста", "v8ui:Color", "web:DarkGreen"),
                param("Текст", "v8:LocalStringType", "Закрыт"),
                param("Формат", "v8:LocalStringType", "ЧДЦ=2"),
                param("ТолькоПросмотр", "xs:boolean", "true"),
                param("Отображать", "xs:boolean", "true"),
                param("ОтметкаНезаполненного", "xs:boolean", "true"),
                param("ГоризонтальноеПоложение", "v8ui:HorizontalAlign", "Center"),
                font_value,
                FormLayoutAppearanceParam {
                    parameter: "Доступность".into(),
                    value: right("xs:boolean", "false"),
                    enabled: false,
                },
            ],
        };
        let rule2 = FormLayoutAppearanceRule {
            presentation: "Скрыть непроведённые".into(),
            enabled: true,
            selection: vec!["Проведен".into()],
            filter: Some(FormLayoutFilter::Comparison(FormLayoutComparison {
                left: "Объект.Проведен".into(),
                comparison: "Equal".into(),
                rights: vec![right("xs:boolean", "false")],
            })),
            appearance: vec![param("Видимость", "xs:boolean", "false")],
        };
        let rule3 = FormLayoutAppearanceRule {
            presentation: "Отключено".into(),
            enabled: false,
            selection: vec!["СписокНомер".into()],
            filter: Some(FormLayoutFilter::Comparison(FormLayoutComparison {
                left: "Список.Статус".into(),
                comparison: "Filled".into(),
                rights: Vec::new(),
            })),
            appearance: vec![param("ЦветТекста", "v8ui:Color", "web:Red")],
        };
        let layout = FormLayout {
            conditional_appearance: vec![rule1, rule2, rule3],
            ..Default::default()
        };
        let form = FormMeta {
            name: "ФормаСписка".into(),
            kind: FormKind::List,
            module: String::new(),
            layout: Some(layout),
        };
        let mut model = FormModel::build_list(&demo_configuration(), "Заказы").unwrap();
        model.apply_layout(&form);
        assert_eq!(model.appearance.items().len(), 3);
        assert!(!model.appearance.items()[2].matches(&BTreeMap::new()));

        let mut values = BTreeMap::new();
        values.insert("Статус".into(), Value::String("В работе".into()));
        values.insert("Сумма".into(), Value::Number(10.0));
        values.insert("Проведен".into(), Value::Bool(false));
        let number_fmt = model.appearance_format_for("СписокНомер", &values);
        assert_eq!(number_fmt.text_color.as_deref(), Some("web:DarkGreen"));
        assert_eq!(number_fmt.back_color.as_deref(), Some("#FFF8CB"));
        assert_eq!(number_fmt.text.as_deref(), Some("Закрыт"));
        assert_eq!(number_fmt.format.as_deref(), Some("ЧДЦ=2"));
        assert_eq!(number_fmt.read_only, Some(true));
        assert_eq!(number_fmt.show, Some(true));
        assert_eq!(number_fmt.mark_unfilled, Some(true));
        assert_eq!(number_fmt.horizontal_align.as_deref(), Some("Center"));
        assert_eq!(number_fmt.bold, Some(true));
        assert_eq!(number_fmt.italic, Some(true));
        assert_eq!(number_fmt.font_ref.as_deref(), Some("sys:DefaultGUIFont"));
        // Disabled appearance parameter is not applied.
        assert_eq!(number_fmt.available, None);
        // Another element does not receive the targeted rule.
        let other_fmt = model.appearance_format_for("ДругоеПоле", &values);
        assert_eq!(other_fmt.text_color, None);
        assert_eq!(other_fmt.back_color, None);
        // Form-wide formatting ignores targeted rules.
        let form_fmt = model.appearance_format_form(&values);
        assert_eq!(form_fmt.back_color, None);
        assert_eq!(form_fmt.text_color, None);
        // Rule 2 hides only the selected element.
        assert!(!model.element_visible("Проведен", &values));
        assert!(model.element_visible("Номер", &values));

        values.insert("Сумма".into(), Value::Number(5.0));
        assert_eq!(
            model.appearance_format_for("СписокНомер", &values).back_color,
            None
        );
        values.insert("Статус".into(), Value::String("Закрыт".into()));
        values.insert("Сумма".into(), Value::Number(0.0));
        assert_eq!(
            model.appearance_format_for("СписокНомер", &values).back_color,
            None
        );
        values.insert("Проведен".into(), Value::Bool(true));
        assert!(model.element_visible("Проведен", &values));
    }

    #[test]
    fn type_def_from_hint_decodes_form_layout_types() {
        assert_eq!(type_def_from_hint(None), None);
        assert_eq!(
            type_def_from_hint(Some("String(20)")),
            Some(TypeDef::String { length: 20 })
        );
        assert_eq!(
            type_def_from_hint(Some("Number(10,2)")),
            Some(TypeDef::Number {
                length: 10,
                precision: 2
            })
        );
        assert_eq!(type_def_from_hint(Some("Date")), Some(TypeDef::Date));
        assert_eq!(
            type_def_from_hint(Some("Boolean")),
            Some(TypeDef::Boolean)
        );
        assert_eq!(type_def_from_hint(Some("DynamicList")), None);
        // Unresolved metadata GUIDs stay explicit `None` (no fake object).
        assert_eq!(
            type_def_from_hint(Some("#bea591d6-913b-4aee-b85c-ce26d4a90e31")),
            None
        );
        // Platform objects and type unions use the explicit `Any` placeholder.
        assert_eq!(
            type_def_from_hint(Some("#acf6192e-81ca-46ef-93a6-5a6968b78663")),
            Some(TypeDef::Any)
        );
        assert_eq!(
            type_def_from_hint(Some(
                "#bea591d6-913b-4aee-b85c-ce26d4a90e31|String(200)"
            )),
            Some(TypeDef::Any)
        );
        // Configuration metadata type GUIDs resolve to typed references.
        let metadata_guid = "aabbcccc-cccc-cccc-cccc-cccccccccccc";
        assert_eq!(
            type_def_from_hint_with_resolver(
                Some(&format!("#{}", metadata_guid.to_ascii_uppercase())),
                &mut |guid| (guid == metadata_guid).then(|| "Номенклатура".to_string()),
            ),
            Some(TypeDef::Ref {
                object: "Номенклатура".into()
            })
        );
        // Unresolved metadata GUIDs still stay explicit `None`.
        assert_eq!(
            type_def_from_hint_with_resolver(
                Some(&format!("#{}", metadata_guid)),
                &mut |_| None,
            ),
            None
        );
    }

    #[test]
    fn apply_layout_with_resolver_sets_typed_form_attributes() {
        let metadata_guid = "aabbcccc-cccc-cccc-cccc-cccccccccccc";
        let form = crate::meta::FormMeta {
            name: "Форма".into(),
            kind: crate::meta::FormKind::Item,
            module: String::new(),
            layout: Some(crate::meta::form_layout::FormLayout {
                attributes: vec![crate::meta::form_layout::FormLayoutAttribute {
                    name: "Организация".into(),
                    title: Some("Организация формы".into()),
                    ty_hint: Some(format!("#{}", metadata_guid)),
                    main: true,
                    ..Default::default()
                }],
                elements: vec![crate::meta::form_layout::FormLayoutElement {
                    tag: 35,
                    name: "Организация".into(),
                    kind: crate::meta::form_layout::FormLayoutElementKind::Field,
                    data_path: Some("Организация".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }),
        };
        let mut model = FormModel::build_item(&demo_configuration(), "Номенклатура").unwrap();
        model.apply_layout_with_resolver(&form, |guid| {
            (guid == metadata_guid).then(|| "Организации".to_string())
        });
        assert_eq!(
            model
                .attributes
                .iter()
                .find(|a| a.name == "Организация")
                .and_then(|a| a.ty.clone()),
            Some(TypeDef::Ref {
                object: "Организации".into()
            })
        );
        assert!(model
            .elements
            .iter()
            .any(|e| e.name == "Организация" && e.title == "Организация формы"));
    }

    #[test]
    fn nested_pages_container_inside_group_keeps_page_elements() {
        use crate::meta::form_layout::{FormLayout, FormLayoutElement, FormLayoutElementKind};
        let form = crate::meta::FormMeta {
            name: "Форма".into(),
            kind: crate::meta::FormKind::Item,
            module: String::new(),
            layout: Some(FormLayout {
                elements: vec![
                    FormLayoutElement {
                        tag: 22,
                        name: "Документ".into(),
                        kind: FormLayoutElementKind::Group,
                        ..Default::default()
                    },
                    FormLayoutElement {
                        tag: 22,
                        name: "Страницы".into(),
                        kind: FormLayoutElementKind::Pages,
                        parent: Some(0),
                        ..Default::default()
                    },
                    FormLayoutElement {
                        tag: 22,
                        name: "Главное".into(),
                        kind: FormLayoutElementKind::Page,
                        parent: Some(1),
                        ..Default::default()
                    },
                    FormLayoutElement {
                        tag: 37,
                        name: "Поле1".into(),
                        kind: FormLayoutElementKind::Field,
                        parent: Some(2),
                        data_path: Some("Поле1".into()),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }),
        };
        let mut model = FormModel::build_item(&demo_configuration(), "Номенклатура").unwrap();
        model.apply_layout_with_resolver(&form, |_| None);
        fn has_element(elements: &[FormElement], name: &str) -> bool {
            elements.iter().any(|e| {
                e.name == name
                    || e.children
                        .iter()
                        .any(|c| c.name == name || has_element(&c.children, name))
            })
        }
        let found = model.elements.iter().any(|e| {
            e.name == "Поле1"
                || e.children.iter().any(|c| c.name == "Поле1" || has_element(&c.children, "Поле1"))
        }) || model.groups.iter().any(|g| {
            g.children.iter().any(|c| {
                c.name == "Поле1" || c.children.iter().any(|x| x.name == "Поле1" || has_element(&x.children, "Поле1"))
            }) || g.pages.iter().any(|p| {
                p.children.iter().any(|c| {
                    c.name == "Поле1" || c.children.iter().any(|x| x.name == "Поле1" || has_element(&x.children, "Поле1"))
                })
            })
        });
        assert!(found, "nested page field should survive layout model build");
    }
}
