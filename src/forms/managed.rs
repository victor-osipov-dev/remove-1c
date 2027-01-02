//! Managed form structure: element groups and conditional appearance
//! (1C "управляемые формы": группы и условное оформление).
//!
//! [`FormGroup`] is a container of form elements: a plain group, columns, a
//! button group or pages with one current page. [`ConditionalAppearance`]
//! binds formatting (colors, font flags, visibility, availability, title) to
//! conditions over form field values; matching items are applied in order, so
//! later items override earlier ones.
//!
//! This module is the logical model used by the GUI; it does not render and
//! does not modify the runtime form.

use super::{FormAttribute, FormCommand, FormElement, FormModel};
use crate::core::Value;
use std::collections::BTreeMap;
use std::fmt;

/// Kind of a managed form group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupKind {
    /// Vertical/horizontal group of elements.
    Usual,
    /// Group arranged in columns.
    Columns,
    /// Pages container; children live in [`FormGroup::pages`].
    Pages,
    /// Button group.
    ButtonGroup,
    /// Group shown as a table.
    Table,
}

impl GroupKind {
    pub fn as_str(self) -> &'static str {
        match self {
            GroupKind::Usual => "Usual",
            GroupKind::Columns => "Columns",
            GroupKind::Pages => "Pages",
            GroupKind::ButtonGroup => "ButtonGroup",
            GroupKind::Table => "Table",
        }
    }
}

/// One page of a `Pages` group.
#[derive(Debug, Clone)]
pub struct FormPage {
    pub name: String,
    pub title: String,
    pub children: Vec<FormElement>,
}

impl FormPage {
    pub fn new(name: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            title: title.into(),
            children: Vec::new(),
        }
    }

    pub fn add_child(&mut self, element: FormElement) -> &mut Self {
        self.children.push(element);
        self
    }
}

/// Group of managed form elements.
#[derive(Debug, Clone)]
pub struct FormGroup {
    pub name: String,
    pub kind: GroupKind,
    pub title: String,
    pub visible: bool,
    pub children: Vec<FormElement>,
    /// Pages, used when `kind == GroupKind::Pages`.
    pub pages: Vec<FormPage>,
    /// Index of the current page (0-based).
    pub current_page: usize,
}

impl FormGroup {
    pub fn new(name: impl Into<String>, kind: GroupKind, title: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind,
            title: title.into(),
            visible: true,
            children: Vec::new(),
            pages: Vec::new(),
            current_page: 0,
        }
    }

    pub fn add_child(&mut self, element: FormElement) -> &mut Self {
        self.children.push(element);
        self
    }

    pub fn add_page(&mut self, page: FormPage) -> &mut Self {
        self.pages.push(page);
        self
    }

    pub fn page(&self, name: &str) -> Option<&FormPage> {
        self.pages.iter().find(|p| p.name == name)
    }

    /// Makes `name` the current page; `false` when there is no such page.
    pub fn show_page(&mut self, name: &str) -> bool {
        match self.pages.iter().position(|p| p.name == name) {
            Some(index) => {
                self.current_page = index;
                true
            }
            None => false,
        }
    }

    pub fn current_page(&self) -> Option<&FormPage> {
        self.pages.get(self.current_page)
    }

    /// Visible children of the group (of the current page for `Pages`).
    pub fn visible_children(&self) -> Vec<&FormElement> {
        if !self.visible {
            return Vec::new();
        }
        let children = if self.kind == GroupKind::Pages {
            self.current_page()
                .map(|p| p.children.as_slice())
                .unwrap_or(&[])
        } else {
            self.children.as_slice()
        };
        children.iter().filter(|child| child.visible).collect()
    }

    /// Number of elements in the group (pages and children, recursively).
    pub fn element_count(&self) -> usize {
        let mut count = self.children.iter().map(count_element).sum::<usize>();
        for page in &self.pages {
            count += page.children.iter().map(count_element).sum::<usize>();
        }
        count
    }
}

fn count_element(element: &FormElement) -> usize {
    1 + element.children.iter().map(count_element).sum::<usize>()
}

/// Condition comparison of conditional appearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    /// String contains (case-insensitive).
    Contains,
    /// Value is `NULL`/`Неопределено`.
    IsNull,
    /// Value is filled (see [`is_filled`]).
    IsFilled,
    /// Value is not filled (`Filled` / `NotFilled` in 1C settings).
    IsNotFilled,
    /// Value equals one of the list values stored in `value` as an array.
    InList,
    /// Value equals none of the list values stored in `value` as an array.
    NotInList,
}

/// One condition of a conditional appearance item.
#[derive(Debug, Clone, PartialEq)]
pub struct AppearanceCondition {
    pub field: String,
    pub comparison: Comparison,
    /// Ignored by `IsNull`/`IsFilled`/`IsNotFilled`.
    pub value: Value,
    /// Optional right-hand field for field-to-field comparisons.
    pub right_field: Option<String>,
}

impl AppearanceCondition {
    pub fn new(field: impl Into<String>, comparison: Comparison, value: Value) -> Self {
        Self {
            field: field.into(),
            comparison,
            value,
            right_field: None,
        }
    }

    /// Field-to-field comparison (`Слева = Справа`, both resolved in the value map).
    pub fn new_field(
        field: impl Into<String>,
        comparison: Comparison,
        right_field: impl Into<String>,
    ) -> Self {
        Self {
            field: field.into(),
            comparison,
            value: Value::Undefined,
            right_field: Some(right_field.into()),
        }
    }

    pub fn is_null(field: impl Into<String>) -> Self {
        Self::new(field, Comparison::IsNull, Value::Undefined)
    }

    pub fn is_filled(field: impl Into<String>) -> Self {
        Self::new(field, Comparison::IsFilled, Value::Undefined)
    }

    pub fn is_not_filled(field: impl Into<String>) -> Self {
        Self::new(field, Comparison::IsNotFilled, Value::Undefined)
    }

    pub fn matches(&self, values: &BTreeMap<String, Value>) -> bool {
        let left = lookup_value(values, &self.field);
        let Some(value) = left else {
            return matches!(self.comparison, Comparison::IsNull | Comparison::IsNotFilled);
        };
        let right_owned;
        let self_value = if let Some(right_field) = &self.right_field {
            match lookup_value(values, right_field) {
                Some(v) => {
                    right_owned = v.clone();
                    &right_owned
                }
                None => &Value::Undefined,
            }
        } else {
            &self.value
        };
        match self.comparison {
            Comparison::Eq => values_equal(value, self_value),
            Comparison::Ne => !values_equal(value, self_value),
            Comparison::Contains => match (value, self_value) {
                (Value::String(text), Value::String(pattern)) => {
                    text.to_lowercase().contains(&pattern.to_lowercase())
                }
                _ => false,
            },
            Comparison::IsNull => matches!(value, Value::Null | Value::Undefined),
            Comparison::IsFilled => is_filled(value),
            Comparison::IsNotFilled => !is_filled(value),
            Comparison::InList | Comparison::NotInList => {
                let found = match self_value {
                    Value::Array(items) => items.iter().any(|item| values_equal(value, item)),
                    other => values_equal(value, other),
                };
                if self.comparison == Comparison::InList {
                    found
                } else {
                    !found
                }
            }
            comparison => compare_values(value, self_value)
                .map(|ordering| match comparison {
                    Comparison::Lt => ordering == std::cmp::Ordering::Less,
                    Comparison::Le => ordering != std::cmp::Ordering::Greater,
                    Comparison::Gt => ordering == std::cmp::Ordering::Greater,
                    Comparison::Ge => ordering != std::cmp::Ordering::Less,
                    _ => false,
                })
                .unwrap_or(false),
        }
    }
}

/// Resolves a layout data path in a field-value map. Besides exact keys this
/// accepts path prefixes (`Объект.Статус` -> `Статус`, `Список.Дата` -> `Дата`,
/// `Таблица.Колонка` -> `Колонка`) and case-insensitive matches.
fn lookup_value<'a>(values: &'a BTreeMap<String, Value>, field: &str) -> Option<&'a Value> {
    let field = field.trim();
    if field.is_empty() {
        return None;
    }
    if let Some(value) = values.get(field) {
        return Some(value);
    }
    if let Some((_, value)) = values
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(field))
    {
        return Some(value);
    }
    let mut rest = field;
    while let Some((_, tail)) = rest.split_once('.') {
        rest = tail;
        if rest.is_empty() {
            break;
        }
        if let Some(value) = values.get(rest) {
            return Some(value);
        }
        if let Some((_, value)) = values
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(rest))
        {
            return Some(value);
        }
    }
    None
}

/// Public access to the data-path-aware lookup used by conditions.
pub fn resolve_condition_value<'a>(
    values: &'a BTreeMap<String, Value>,
    field: &str,
) -> Option<&'a Value> {
    lookup_value(values, field)
}

/// Boolean condition tree of a conditional appearance rule (1C DCS filter:
/// comparison items grouped by `И`/`Или`/`Не`).
#[derive(Debug, Clone, PartialEq)]
pub enum FilterExpr {
    Condition(AppearanceCondition),
    And(Vec<FilterExpr>),
    Or(Vec<FilterExpr>),
    Not(Box<FilterExpr>),
}

impl FilterExpr {
    pub fn matches(&self, values: &BTreeMap<String, Value>) -> bool {
        match self {
            FilterExpr::Condition(condition) => condition.matches(values),
            FilterExpr::And(items) => items.iter().all(|item| item.matches(values)),
            FilterExpr::Or(items) => items.iter().any(|item| item.matches(values)),
            FilterExpr::Not(item) => !item.matches(values),
        }
    }

    /// True when the expression contains no conditions (empty filter).
    pub fn is_empty(&self) -> bool {
        match self {
            FilterExpr::Condition(_) => false,
            FilterExpr::And(items) | FilterExpr::Or(items) => {
                items.is_empty() || items.iter().all(FilterExpr::is_empty)
            }
            FilterExpr::Not(item) => item.is_empty(),
        }
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    a == b || compare_values(a, b) == Some(std::cmp::Ordering::Equal)
}

fn compare_values(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.partial_cmp(y),
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Date(x), Value::Date(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

/// 1C "Заполнено" for a value: not `Неопределено`/`NULL`, not an empty
/// string/collection, not `Ложь` and not zero.
pub fn is_filled(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => *n != 0.0,
        Value::String(s) => !s.is_empty(),
        Value::Date(d) => !d.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Structure(fields) => !fields.is_empty(),
        Value::Map(pairs) => !pairs.is_empty(),
        _ => true,
    }
}

/// Formatting applied by conditional appearance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppearanceFormat {
    pub text_color: Option<String>,
    pub back_color: Option<String>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub strikeout: Option<bool>,
    /// Font reference (`v8ui:Font/@ref`, e.g. `sys:DefaultGUIFont`).
    pub font_ref: Option<String>,
    pub visible: Option<bool>,
    pub available: Option<bool>,
    pub title: Option<String>,
    /// `Текст`: literal replacement text for the selected elements/cells.
    pub text: Option<String>,
    /// `Текст` bound to a data field (`dcscor:Field`).
    pub text_field: Option<String>,
    /// `Формат`: 1C number/date format string.
    pub format: Option<String>,
    /// `ТолькоПросмотр`: read-only flag.
    pub read_only: Option<bool>,
    /// `Отображать`: display flag (distinct from visibility for list rows).
    pub show: Option<bool>,
    /// `ОтметкаНезаполненного`.
    pub mark_unfilled: Option<bool>,
    /// `ГоризонтальноеПоложение` (`Left`/`Center`/`Right`).
    pub horizontal_align: Option<String>,
}

impl AppearanceFormat {
    /// Applies `other` over `self`; set fields of `other` win.
    pub fn merge(&mut self, other: &AppearanceFormat) {
        if other.text_color.is_some() {
            self.text_color = other.text_color.clone();
        }
        if other.back_color.is_some() {
            self.back_color = other.back_color.clone();
        }
        if other.bold.is_some() {
            self.bold = other.bold;
        }
        if other.italic.is_some() {
            self.italic = other.italic;
        }
        if other.underline.is_some() {
            self.underline = other.underline;
        }
        if other.strikeout.is_some() {
            self.strikeout = other.strikeout;
        }
        if other.font_ref.is_some() {
            self.font_ref = other.font_ref.clone();
        }
        if other.visible.is_some() {
            self.visible = other.visible;
        }
        if other.available.is_some() {
            self.available = other.available;
        }
        if other.title.is_some() {
            self.title = other.title.clone();
        }
        if other.text.is_some() {
            self.text = other.text.clone();
        }
        if other.text_field.is_some() {
            self.text_field = other.text_field.clone();
        }
        if other.format.is_some() {
            self.format = other.format.clone();
        }
        if other.read_only.is_some() {
            self.read_only = other.read_only;
        }
        if other.show.is_some() {
            self.show = other.show;
        }
        if other.mark_unfilled.is_some() {
            self.mark_unfilled = other.mark_unfilled;
        }
        if other.horizontal_align.is_some() {
            self.horizontal_align = other.horizontal_align.clone();
        }
    }
}

/// One conditional appearance rule: all conditions must match.
#[derive(Debug, Clone, PartialEq)]
pub struct AppearanceItem {
    pub name: String,
    /// User-facing description ("Просроченные заказы").
    pub presentation: String,
    /// Selected element names (`selection/field` in 1C DCS settings). Empty
    /// means the rule applies to the whole form (all elements).
    pub targets: Vec<String>,
    /// Conditions (legacy flat list, all must match).
    pub conditions: Vec<AppearanceCondition>,
    /// Full boolean filter tree from a real layout (`И`/`Или`/`Не`).
    pub filter: Option<FilterExpr>,
    pub format: AppearanceFormat,
    /// Disabled layout rules (`use=false`) never match.
    pub enabled: bool,
}

impl AppearanceItem {
    pub fn new(name: impl Into<String>, presentation: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            presentation: presentation.into(),
            targets: Vec::new(),
            conditions: Vec::new(),
            filter: None,
            format: AppearanceFormat::default(),
            enabled: true,
        }
    }

    pub fn with_condition(mut self, condition: AppearanceCondition) -> Self {
        self.conditions.push(condition);
        self
    }

    pub fn with_filter(mut self, filter: FilterExpr) -> Self {
        self.filter = Some(filter);
        self
    }

    pub fn with_target(mut self, target: impl Into<String>) -> Self {
        self.targets.push(target.into());
        self
    }

    pub fn with_targets<I, S>(mut self, targets: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.targets.extend(targets.into_iter().map(Into::into));
        self
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn with_format(mut self, format: AppearanceFormat) -> Self {
        self.format = format;
        self
    }

    pub fn matches(&self, values: &BTreeMap<String, Value>) -> bool {
        if !self.enabled {
            return false;
        }
        if !self.conditions.iter().all(|c| c.matches(values)) {
            return false;
        }
        match &self.filter {
            Some(filter) => filter.matches(values),
            None => true,
        }
    }

    /// Whether the rule selects an element whose names/paths are in `names`.
    /// A rule with an empty selection applies to every element.
    pub fn applies_to<S: AsRef<str>>(&self, names: &[S]) -> bool {
        if self.targets.is_empty() {
            return true;
        }
        self.targets.iter().any(|target| {
            let target = target.trim();
            let target_lower = target.to_lowercase();
            let target_tail = target.rsplit('.').next().unwrap_or(target).to_lowercase();
            names.iter().any(|name| {
                let name = name.as_ref().trim();
                if name.is_empty() {
                    return false;
                }
                let name_lower = name.to_lowercase();
                let name_tail = name.rsplit('.').next().unwrap_or(name).to_lowercase();
                name_lower == target_lower
                    || name_lower == target_tail
                    || name_tail == target_lower
            })
        })
    }
}

/// Ordered conditional appearance rules.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConditionalAppearance {
    items: Vec<AppearanceItem>,
}

impl ConditionalAppearance {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, item: AppearanceItem) -> &mut Self {
        self.items.push(item);
        self
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn items(&self) -> &[AppearanceItem] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Items whose conditions all match, in registration order (targets are
    /// ignored for backward compatibility; use [`Self::matching_for_names`]
    /// when formatting a concrete element).
    pub fn matching<'a>(
        &'a self,
        values: &BTreeMap<String, Value>,
    ) -> Vec<&'a AppearanceItem> {
        self.items.iter().filter(|i| i.matches(values)).collect()
    }

    /// Items matching both their conditions and the selected element names.
    pub fn matching_for_names<'a, S: AsRef<str>>(
        &'a self,
        names: &[S],
        values: &BTreeMap<String, Value>,
    ) -> Vec<&'a AppearanceItem> {
        self.items
            .iter()
            .filter(|i| i.matches(values) && i.applies_to(names))
            .collect()
    }

    /// Merged formatting of all matching items (later items win).
    pub fn format_for(&self, values: &BTreeMap<String, Value>) -> AppearanceFormat {
        let mut format = AppearanceFormat::default();
        for item in self.matching(values) {
            format.merge(&item.format);
        }
        format
    }

    /// Merged formatting of matching items that target one of `names`.
    pub fn format_for_names<S: AsRef<str>>(
        &self,
        names: &[S],
        values: &BTreeMap<String, Value>,
    ) -> AppearanceFormat {
        let mut format = AppearanceFormat::default();
        for item in self.matching_for_names(names, values) {
            format.merge(&item.format);
        }
        format
    }

    /// Merged formatting of matching items targeting a single element name.
    pub fn format_for_element(
        &self,
        element: &str,
        values: &BTreeMap<String, Value>,
    ) -> AppearanceFormat {
        self.format_for_names(&[element], values)
    }

    /// Merged formatting of rules that apply to the form as a whole (empty
    /// selection), without element-specific rules.
    pub fn format_for_form(&self, values: &BTreeMap<String, Value>) -> AppearanceFormat {
        let mut format = AppearanceFormat::default();
        for item in self.items.iter() {
            if item.matches(values) && item.targets.is_empty() {
                format.merge(&item.format);
            }
        }
        format
    }

    /// Element visibility from the merged formatting (default `true`).
    pub fn element_visible(&self, values: &BTreeMap<String, Value>) -> bool {
        self.format_for(values).visible.unwrap_or(true)
    }

    /// Element visibility considering selected elements (default `true`).
    pub fn element_visible_for(
        &self,
        element: &str,
        values: &BTreeMap<String, Value>,
    ) -> bool {
        let format = self.format_for_element(element, values);
        format.visible.unwrap_or(true) && format.show.unwrap_or(true)
    }
}

/// Summary of what a [`FormExtension`] changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExtensionReport {
    pub added_attributes: usize,
    pub added_elements: usize,
    pub added_commands: usize,
    pub overridden_events: usize,
    pub renamed_elements: usize,
    pub hidden_elements: usize,
    pub title_changed: bool,
}

/// Why a form extension could not be applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormExtensionError {
    DuplicateAttribute(String),
    DuplicateElement(String),
    DuplicateCommand(String),
    UnknownElement(String),
    /// Malformed form extension file payload.
    InvalidFormat(String),
}

impl fmt::Display for FormExtensionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FormExtensionError::DuplicateAttribute(name) => {
                write!(f, "duplicate form attribute '{}'", name)
            }
            FormExtensionError::DuplicateElement(name) => {
                write!(f, "duplicate form element '{}'", name)
            }
            FormExtensionError::DuplicateCommand(name) => {
                write!(f, "duplicate form command '{}'", name)
            }
            FormExtensionError::UnknownElement(name) => {
                write!(f, "unknown form element '{}'", name)
            }
            FormExtensionError::InvalidFormat(message) => {
                write!(f, "invalid form extension format: {}", message)
            }
        }
    }
}

impl std::error::Error for FormExtensionError {}

fn names_eq(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn find_element<'a>(elements: &'a [FormElement], name: &str) -> Option<&'a FormElement> {
    for element in elements {
        if names_eq(&element.name, name) {
            return Some(element);
        }
        if let Some(found) = find_element(&element.children, name) {
            return Some(found);
        }
    }
    None
}

fn find_element_mut<'a>(
    elements: &'a mut [FormElement],
    name: &str,
) -> Option<&'a mut FormElement> {
    for element in elements {
        if names_eq(&element.name, name) {
            return Some(element);
        }
        if let Some(found) = find_element_mut(&mut element.children, name) {
            return Some(found);
        }
    }
    None
}

fn find_in_groups<'a>(groups: &'a [FormGroup], name: &str) -> Option<&'a FormElement> {
    groups.iter().find_map(|group| {
        group
            .children
            .iter()
            .find(|e| names_eq(&e.name, name))
            .or_else(|| {
                group
                    .pages
                    .iter()
                    .flat_map(|page| page.children.iter())
                    .find(|e| names_eq(&e.name, name))
            })
            .or_else(|| {
                group.children.iter().find_map(|child| {
                    find_element(&child.children, name)
                })
            })
    })
}

fn find_in_groups_mut<'a>(
    groups: &'a mut [FormGroup],
    name: &str,
) -> Option<&'a mut FormElement> {
    for group in groups.iter_mut() {
        if let Some(found) = find_element_mut(&mut group.children, name) {
            return Some(found);
        }
        for page in &mut group.pages {
            if let Some(found) = find_element_mut(&mut page.children, name) {
                return Some(found);
            }
        }
    }
    None
}

fn find_any<'a>(model: &'a FormModel, name: &str) -> Option<&'a FormElement> {
    find_element(&model.elements, name).or_else(|| find_in_groups(&model.groups, name))
}

fn find_any_mut<'a>(model: &'a mut FormModel, name: &str) -> Option<&'a mut FormElement> {
    find_element_mut(&mut model.elements, name)
        .or_else(|| find_in_groups_mut(&mut model.groups, name))
}

/// Extension of a managed form: adds attributes/elements/commands and
/// overrides the title, event handlers, element titles or visibility.
///
/// [`FormExtension::apply`] validates everything first, so a failed extension
/// leaves the form unchanged.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FormExtension {
    pub name: String,
    /// Form the extension belongs to (informational, e.g. `ФормаЭлемента`).
    pub form: String,
    pub title: Option<String>,
    pub added_attributes: Vec<FormAttribute>,
    pub added_elements: Vec<FormElement>,
    pub added_commands: Vec<FormCommand>,
    /// Event name -> handler procedure override.
    pub event_overrides: BTreeMap<String, String>,
    /// Element name -> new title.
    pub element_titles: BTreeMap<String, String>,
    /// Element names hidden by the extension.
    pub hidden_elements: Vec<String>,
}

impl FormExtension {
    pub fn new(name: impl Into<String>, form: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            form: form.into(),
            ..Default::default()
        }
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn add_attribute(mut self, attribute: FormAttribute) -> Self {
        self.added_attributes.push(attribute);
        self
    }

    pub fn add_element(mut self, element: FormElement) -> Self {
        self.added_elements.push(element);
        self
    }

    pub fn add_command(mut self, command: FormCommand) -> Self {
        self.added_commands.push(command);
        self
    }

    pub fn override_event(
        mut self,
        event: impl Into<String>,
        handler: impl Into<String>,
    ) -> Self {
        self.event_overrides.insert(event.into(), handler.into());
        self
    }

    pub fn rename_element(
        mut self,
        name: impl Into<String>,
        title: impl Into<String>,
    ) -> Self {
        self.element_titles.insert(name.into(), title.into());
        self
    }

    pub fn hide_element(mut self, name: impl Into<String>) -> Self {
        self.hidden_elements.push(name.into());
        self
    }

    /// Whether this extension addresses `model`: an empty `form` matches any
    /// form, `"Объект.Форма"` matches the object and form/model title, and a
    /// plain name matches either `model.title` or `model.object`
    /// (case-insensitive).
    pub fn targets(&self, model: &FormModel) -> bool {
        let target = self.form.trim();
        if target.is_empty() {
            return true;
        }
        if let Some((object, form)) = target.split_once('.') {
            let form = form.trim();
            if !names_eq(object.trim(), &model.object) {
                return false;
            }
            if form.is_empty() || names_eq(form, &model.title) {
                return true;
            }
            let default_form = names_eq(&model.title, &model.object);
            let lower = form.to_lowercase();
            return default_form
                && (lower.starts_with("форма") || lower.starts_with("form"));
        }
        names_eq(target, &model.title) || names_eq(target, &model.object)
    }

    /// Applies the extension to `model`.
    pub fn apply(&self, model: &mut FormModel) -> Result<ExtensionReport, FormExtensionError> {
        self.validate(model)?;
        let mut report = ExtensionReport::default();

        for attribute in &self.added_attributes {
            model.attributes.push(attribute.clone());
            report.added_attributes += 1;
        }
        for element in &self.added_elements {
            model.elements.push(element.clone());
            report.added_elements += 1;
        }
        for command in &self.added_commands {
            model.commands.push(command.clone());
            report.added_commands += 1;
        }
        for (event, handler) in &self.event_overrides {
            model.events.insert(event.clone(), handler.clone());
            report.overridden_events += 1;
        }
        for (name, title) in &self.element_titles {
            find_any_mut(model, name).expect("validated").title = title.clone();
            report.renamed_elements += 1;
        }
        for name in &self.hidden_elements {
            find_any_mut(model, name).expect("validated").visible = false;
            report.hidden_elements += 1;
        }
        if let Some(title) = &self.title {
            model.title = title.clone();
            report.title_changed = true;
        }
        Ok(report)
    }

    fn validate(&self, model: &FormModel) -> Result<(), FormExtensionError> {
        let mut seen = Vec::new();
        for attribute in &self.added_attributes {
            if model
                .attributes
                .iter()
                .any(|a| names_eq(&a.name, &attribute.name))
                || seen.iter().any(|n: &String| names_eq(n, &attribute.name))
            {
                return Err(FormExtensionError::DuplicateAttribute(
                    attribute.name.clone(),
                ));
            }
            seen.push(attribute.name.clone());
        }

        let mut seen: Vec<&str> = Vec::new();
        for element in &self.added_elements {
            if find_any(model, &element.name).is_some()
                || seen.iter().any(|n| names_eq(n, &element.name))
            {
                return Err(FormExtensionError::DuplicateElement(
                    element.name.clone(),
                ));
            }
            seen.push(&element.name);
        }

        let mut seen = Vec::new();
        for command in &self.added_commands {
            if model
                .commands
                .iter()
                .any(|c| names_eq(&c.name, &command.name))
                || seen.iter().any(|n: &String| names_eq(n, &command.name))
            {
                return Err(FormExtensionError::DuplicateCommand(
                    command.name.clone(),
                ));
            }
            seen.push(command.name.clone());
        }

        for name in self.element_titles.keys().chain(self.hidden_elements.iter()) {
            if find_any(model, name).is_none() {
                return Err(FormExtensionError::UnknownElement(name.clone()));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Form extension V8 text file format
// ---------------------------------------------------------------------------

use crate::meta::v8text::{self, V8Value};
use crate::meta::TypeDef;

fn fx_list(value: &V8Value) -> Result<&[V8Value], FormExtensionError> {
    match value {
        V8Value::List(items) => Ok(items),
        _ => Err(FormExtensionError::InvalidFormat("expected list".into())),
    }
}

fn fx_text(value: &V8Value) -> Result<String, FormExtensionError> {
    match value {
        V8Value::String(text) | V8Value::Atom(text) => Ok(text.clone()),
        _ => Err(FormExtensionError::InvalidFormat("expected text".into())),
    }
}

fn fx_opt(value: &V8Value) -> Result<Option<String>, FormExtensionError> {
    let text = fx_text(value)?;
    Ok(if text.is_empty() { None } else { Some(text) })
}

fn fx_item<'a>(
    list: &'a [V8Value],
    index: usize,
) -> Result<&'a V8Value, FormExtensionError> {
    list.get(index)
        .ok_or_else(|| FormExtensionError::InvalidFormat("missing field".into()))
}

fn fx_type_to_v8(ty: &TypeDef) -> V8Value {
    match ty {
        TypeDef::String { length } => {
            V8Value::List(vec![V8Value::Atom("String".into()), V8Value::Atom(length.to_string())])
        }
        TypeDef::Number { length, precision } => V8Value::List(vec![
            V8Value::Atom("Number".into()),
            V8Value::Atom(length.to_string()),
            V8Value::Atom(precision.to_string()),
        ]),
        TypeDef::Date | TypeDef::DateOnly => V8Value::List(vec![V8Value::Atom("Date".into())]),
        TypeDef::Boolean => V8Value::List(vec![V8Value::Atom("Boolean".into())]),
        TypeDef::Uuid => V8Value::List(vec![V8Value::Atom("Uuid".into())]),
        TypeDef::Ref { object } => V8Value::List(vec![
            V8Value::Atom("Ref".into()),
            V8Value::String(object.clone()),
        ]),
        TypeDef::Any => V8Value::List(vec![V8Value::Atom("Any".into())]),
    }
}

fn fx_type_from_v8(value: &V8Value) -> Result<TypeDef, FormExtensionError> {
    let list = fx_list(value)?;
    let tag = fx_text(fx_item(list, 0)?)?;
    let num = |i: usize| -> Result<u32, FormExtensionError> {
        fx_text(fx_item(list, i)?)?
            .parse::<u32>()
            .map_err(|_| FormExtensionError::InvalidFormat("bad number".into()))
    };
    Ok(match tag.as_str() {
        "String" => TypeDef::String { length: num(1)? },
        "Number" => TypeDef::Number { length: num(1)?, precision: num(2)? },
        "Date" => TypeDef::Date,
        "Boolean" => TypeDef::Boolean,
        "Uuid" | "UUID" => TypeDef::Uuid,
        "Ref" => TypeDef::Ref { object: fx_text(fx_item(list, 1)?)? },
        "Any" => TypeDef::Any,
        other => {
            return Err(FormExtensionError::InvalidFormat(format!(
                "unknown type {}",
                other
            )))
        }
    })
}

fn fx_attribute_to_v8(attribute: &FormAttribute) -> V8Value {
    V8Value::List(vec![
        V8Value::String(attribute.name.clone()),
        V8Value::Atom(if attribute.main { "1" } else { "0" }.into()),
        attribute
            .ty
            .as_ref()
            .map(fx_type_to_v8)
            .unwrap_or_else(|| V8Value::Atom(String::new())),
    ])
}

fn fx_attribute_from_v8(value: &V8Value) -> Result<FormAttribute, FormExtensionError> {
    let list = fx_list(value)?;
    let ty = match fx_item(list, 2)? {
        V8Value::Atom(text) if text.is_empty() => None,
        other => Some(fx_type_from_v8(other)?),
    };
    Ok(FormAttribute {
        name: fx_text(fx_item(list, 0)?)?,
        main: fx_text(fx_item(list, 1)?)? == "1",
        ty,
    })
}

fn fx_element_to_v8(element: &FormElement) -> V8Value {
    let kind = match element.kind {
        super::ElementKind::Field => "Field",
        super::ElementKind::Table => "Table",
        super::ElementKind::Button => "Button",
        super::ElementKind::Label => "Label",
        super::ElementKind::Group => "Group",
        super::ElementKind::Page => "Page",
        super::ElementKind::CheckBox => "CheckBox",
    };
    V8Value::List(vec![
        V8Value::String(element.name.clone()),
        V8Value::Atom(kind.into()),
        V8Value::String(element.data_path.clone()),
        V8Value::String(element.title.clone()),
        V8Value::List(element.children.iter().map(fx_element_to_v8).collect()),
        V8Value::Atom(if element.visible { "1" } else { "0" }.into()),
    ])
}

fn fx_element_from_v8(value: &V8Value) -> Result<FormElement, FormExtensionError> {
    let list = fx_list(value)?;
    let kind = match fx_text(fx_item(list, 1)?)?.as_str() {
        "Field" => super::ElementKind::Field,
        "Table" => super::ElementKind::Table,
        "Button" => super::ElementKind::Button,
        "Label" => super::ElementKind::Label,
        "Group" => super::ElementKind::Group,
        "Page" => super::ElementKind::Page,
        "CheckBox" => super::ElementKind::CheckBox,
        other => {
            return Err(FormExtensionError::InvalidFormat(format!(
                "unknown element kind {}",
                other
            )))
        }
    };
    let children = fx_list(fx_item(list, 4)?)?
        .iter()
        .map(fx_element_from_v8)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(FormElement {
        name: fx_text(fx_item(list, 0)?)?,
        kind,
        data_path: fx_text(fx_item(list, 2)?)?,
        title: fx_text(fx_item(list, 3)?)?,
        children,
        visible: fx_text(fx_item(list, 5)?)? == "1",
    })
}

fn fx_command_to_v8(command: &FormCommand) -> V8Value {
    V8Value::List(vec![
        V8Value::String(command.name.clone()),
        V8Value::String(command.title.clone()),
        V8Value::String(command.action.clone()),
        V8Value::String(command.enabled_when.clone().unwrap_or_default()),
    ])
}

fn fx_command_from_v8(value: &V8Value) -> Result<FormCommand, FormExtensionError> {
    let list = fx_list(value)?;
    Ok(FormCommand {
        name: fx_text(fx_item(list, 0)?)?,
        title: fx_text(fx_item(list, 1)?)?,
        action: fx_text(fx_item(list, 2)?)?,
        enabled_when: fx_opt(fx_item(list, 3)?)?,
    })
}

fn fx_pairs(value: &V8Value) -> Result<Vec<(String, String)>, FormExtensionError> {
    fx_list(value)?
        .iter()
        .map(|pair| {
            let p = fx_list(pair)?;
            Ok((fx_text(fx_item(p, 0)?)?, fx_text(fx_item(p, 1)?)?))
        })
        .collect()
}

impl FormExtension {
    /// Serializes the form extension to a V8 value tree.
    pub fn to_v8(&self) -> V8Value {
        V8Value::List(vec![
            V8Value::Atom("1".into()),
            V8Value::String(self.name.clone()),
            V8Value::String(self.form.clone()),
            V8Value::String(self.title.clone().unwrap_or_default()),
            V8Value::List(self.added_attributes.iter().map(fx_attribute_to_v8).collect()),
            V8Value::List(self.added_elements.iter().map(fx_element_to_v8).collect()),
            V8Value::List(self.added_commands.iter().map(fx_command_to_v8).collect()),
            V8Value::List(
                self.event_overrides
                    .iter()
                    .map(|(e, h)| V8Value::List(vec![V8Value::String(e.clone()), V8Value::String(h.clone())]))
                    .collect(),
            ),
            V8Value::List(
                self.element_titles
                    .iter()
                    .map(|(n, t)| V8Value::List(vec![V8Value::String(n.clone()), V8Value::String(t.clone())]))
                    .collect(),
            ),
            V8Value::List(
                self.hidden_elements
                    .iter()
                    .map(|n| V8Value::String(n.clone()))
                    .collect(),
            ),
        ])
    }

    /// Parses a form extension from a V8 value tree.
    pub fn from_v8(value: &V8Value) -> Result<Self, FormExtensionError> {
        let list = fx_list(value)?;
        if fx_text(fx_item(list, 0)?)? != "1" {
            return Err(FormExtensionError::InvalidFormat(
                "unsupported form extension version".into(),
            ));
        }
        let added_attributes = fx_list(fx_item(list, 4)?)?
            .iter()
            .map(fx_attribute_from_v8)
            .collect::<Result<Vec<_>, _>>()?;
        let added_elements = fx_list(fx_item(list, 5)?)?
            .iter()
            .map(fx_element_from_v8)
            .collect::<Result<Vec<_>, _>>()?;
        let added_commands = fx_list(fx_item(list, 6)?)?
            .iter()
            .map(fx_command_from_v8)
            .collect::<Result<Vec<_>, _>>()?;
        let hidden_elements = fx_list(fx_item(list, 9)?)?
            .iter()
            .map(fx_text)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(FormExtension {
            name: fx_text(fx_item(list, 1)?)?,
            form: fx_text(fx_item(list, 2)?)?,
            title: fx_opt(fx_item(list, 3)?)?,
            added_attributes,
            added_elements,
            added_commands,
            event_overrides: fx_pairs(fx_item(list, 7)?)?.into_iter().collect(),
            element_titles: fx_pairs(fx_item(list, 8)?)?.into_iter().collect(),
            hidden_elements,
        })
    }

    /// Serializes the extension to the V8 text file format.
    pub fn to_file_text(&self) -> String {
        v8text::write(&self.to_v8())
    }

    /// Parses an extension from the V8 text file format.
    pub fn from_file_text(text: &str) -> Result<Self, FormExtensionError> {
        let value =
            v8text::parse(text).map_err(|e| FormExtensionError::InvalidFormat(e.to_string()))?;
        Self::from_v8(&value)
    }

    /// Saves the extension to `path`.
    pub fn save_to_file(&self, path: impl AsRef<std::path::Path>) -> Result<(), String> {
        std::fs::write(path, self.to_file_text()).map_err(|e| e.to_string())
    }

    /// Loads an extension from `path`.
    pub fn load_from_file(
        path: impl AsRef<std::path::Path>,
    ) -> Result<Self, FormExtensionError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| FormExtensionError::InvalidFormat(e.to_string()))?;
        Self::from_file_text(&text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::demo::demo_configuration;

    fn values(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    fn field(name: &str) -> FormElement {
        FormElement::field(name, name, name)
    }

    #[test]
    fn form_extension_targets_object_or_form_name() {
        let model =
            FormModel::build_item(&demo_configuration(), "Номенклатура").expect("item");
        assert!(FormExtension::new("E", "").targets(&model));
        assert!(FormExtension::new("E", "номенклатура").targets(&model));
        assert!(FormExtension::new("E", "Номенклатура.ФормаЭлемента").targets(&model));
        assert!(!FormExtension::new("E", "ДругойОбъект").targets(&model));
        assert!(!FormExtension::new("E", "Номенклатура.ДругаяФорма").targets(&model));
    }

    #[test]
    fn form_extension_file_round_trip() {
        let mut table = FormElement::field("Таблица", "Таблица", "Таблица");
        table.kind = crate::forms::ElementKind::Table;
        table.children.push(field("Колонка"));
        let extension = FormExtension::new("РасшФормы", "ФормаЭлемента")
            .with_title("Новый заголовок")
            .add_attribute(FormAttribute {
                name: "ДопРеквизит".into(),
                ty: Some(TypeDef::Number { length: 10, precision: 2 }),
                main: false,
            })
            .add_element(table)
            .add_command(FormCommand {
                name: "Команда".into(),
                title: "Команда".into(),
                action: "cmd".into(),
                enabled_when: Some("Истина".into()),
            })
            .override_event("ПриОткрытии", "ПриОткрытииРасш")
            .rename_element("Поле1", "Новое имя")
            .hide_element("Поле2");
        let text = extension.to_file_text();
        let parsed = FormExtension::from_file_text(&text).expect("parse form extension");
        assert_eq!(format!("{:?}", parsed), format!("{:?}", extension));
        let path = std::env::temp_dir().join(format!(
            "remove1c_form_extension_{}.fext",
            std::process::id()
        ));
        extension.save_to_file(&path).unwrap();
        let loaded = FormExtension::load_from_file(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(format!("{:?}", loaded), format!("{:?}", extension));
        assert!(matches!(
            FormExtension::from_file_text("{2}"),
            Err(FormExtensionError::InvalidFormat(_))
        ));
    }

    #[test]
    fn extension_adds_and_overrides_form_content() {
        let mut model = FormModel::build_item(&demo_configuration(), "Номенклатура")
            .expect("item form");
        let extension = FormExtension::new("Расширение", "ФормаЭлемента")
            .with_title("Новый заголовок")
            .add_attribute(FormAttribute {
                name: "Артикул".into(),
                ty: None,
                main: false,
            })
            .add_element(FormElement::field("Артикул", "Артикул", "Артикул"))
            .add_command(FormCommand {
                name: "Печать".into(),
                title: "Печать".into(),
                action: "print".into(),
                enabled_when: None,
            })
            .override_event("ПриОткрытии", "ПриОткрытииРасширение")
            .rename_element("Цена", "Стоимость")
            .hide_element("Еще");

        let report = extension.apply(&mut model).expect("apply extension");
        assert_eq!(
            report,
            ExtensionReport {
                added_attributes: 1,
                added_elements: 1,
                added_commands: 1,
                overridden_events: 1,
                renamed_elements: 1,
                hidden_elements: 1,
                title_changed: true,
            }
        );
        assert_eq!(model.title, "Новый заголовок");
        assert!(model.attributes.iter().any(|a| a.name == "Артикул"));
        assert!(model.commands.iter().any(|c| c.name == "Печать"));
        assert_eq!(model.events["ПриОткрытии"], "ПриОткрытииРасширение");
        assert_eq!(find_element(&model.elements, "Цена").unwrap().title, "Стоимость");
        assert!(!find_element(&model.elements, "Еще").unwrap().visible);
    }

    #[test]
    fn extension_edits_elements_inside_managed_groups() {
        let mut model = FormModel::build_item(&demo_configuration(), "Номенклатура").expect("item");
        let mut group = FormGroup::new("ГруппаСтраниц", GroupKind::Pages, "Страницы");
        let mut page = FormPage::new("Страница1", "Первая");
        page.add_child(field("ПолеГруппы"));
        group.add_page(page);
        model.add_group(group);

        let extension = FormExtension::new("E", "Форма")
            .rename_element("ПолеГруппы", "Новое имя")
            .hide_element("ПолеГруппы")
            .add_element(field("Добавлено"));
        let report = extension.apply(&mut model).expect("apply");
        assert_eq!(report.renamed_elements, 1);
        assert_eq!(report.hidden_elements, 1);
        assert_eq!(report.added_elements, 1);
        let element = model
            .find_element_named("ПолеГруппы")
            .expect("element in group");
        assert_eq!(element.title, "Новое имя");
        assert!(!element.visible);

        let duplicate = FormExtension::new("E", "Форма").add_element(field("ПолеГруппы"));
        assert_eq!(
            duplicate.apply(&mut model),
            Err(FormExtensionError::DuplicateElement("ПолеГруппы".into()))
        );
    }

    #[test]
    fn model_visibility_respects_group_pages_and_appearance() {
        let mut model = FormModel::build_item(&demo_configuration(), "Номенклатура").expect("item");
        let mut group = FormGroup::new("Г", GroupKind::Pages, "Г");
        let mut first = FormPage::new("П1", "П1");
        first.add_child(field("Эл1"));
        let mut second = FormPage::new("П2", "П2");
        second.add_child(field("Эл2"));
        group.add_page(first).add_page(second);
        model.add_group(group);

        let values = BTreeMap::new();
        assert!(model.element_visible("Эл1", &values));
        assert!(!model.element_visible("Эл2", &values));
        let visible: Vec<&str> = model
            .visible_elements()
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert!(visible.contains(&"Эл1"));
        assert!(!visible.contains(&"Эл2"));
        assert!(model.groups[0].show_page("П2"));
        assert!(!model.element_visible("Эл1", &values));
        assert!(model.element_visible("Эл2", &values));
        let rendered: Vec<String> = model
            .render_layout(400.0, 300.0)
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert!(!rendered.contains(&"Эл1".to_string()));
        assert!(rendered.contains(&"Эл2".to_string()));

        model.add_appearance(
            AppearanceItem::new("Скрыть", "Скрыть").with_format(AppearanceFormat {
                visible: Some(false),
                ..Default::default()
            }),
        );
        assert!(!model.element_visible("Эл2", &values));
    }

    #[test]
    fn failed_extension_leaves_the_model_unchanged() {
        let mut model = FormModel::build_item(&demo_configuration(), "Номенклатура")
            .expect("item form");
        let before = format!("{:?}", model);

        let duplicate_attribute = FormExtension::new("E", "Ф").add_attribute(FormAttribute {
            name: "Цена".into(),
            ty: None,
            main: false,
        });
        assert_eq!(
            duplicate_attribute.apply(&mut model),
            Err(FormExtensionError::DuplicateAttribute("Цена".into()))
        );
        assert_eq!(format!("{:?}", model), before);

        let duplicate_element =
            FormExtension::new("E", "Ф").add_element(FormElement::field("Цена", "Цена", "Цена"));
        assert_eq!(
            duplicate_element.apply(&mut model),
            Err(FormExtensionError::DuplicateElement("Цена".into()))
        );

        let duplicate_command = FormExtension::new("E", "Ф").add_command(FormCommand {
            name: "Записать".into(),
            ..Default::default()
        });
        assert_eq!(
            duplicate_command.apply(&mut model),
            Err(FormExtensionError::DuplicateCommand("Записать".into()))
        );

        let unknown = FormExtension::new("E", "Ф").hide_element("НетТакого");
        assert_eq!(
            unknown.apply(&mut model),
            Err(FormExtensionError::UnknownElement("НетТакого".into()))
        );
        assert_eq!(format!("{:?}", model), before);
    }

    #[test]
    fn group_children_pages_and_counts() {
        let mut group = FormGroup::new("Группа", GroupKind::Pages, "Страницы");
        let mut first = FormPage::new("Первая", "Первая");
        first.add_child(field("Поле1"));
        group.add_page(first);
        let mut second = FormPage::new("Вторая", "Вторая");
        second.add_child(field("Поле2")).add_child(field("Поле3"));
        group.add_page(second);

        assert_eq!(group.element_count(), 3);
        assert_eq!(group.current_page().unwrap().name, "Первая");
        assert_eq!(group.visible_children().len(), 1);
        assert!(group.show_page("Вторая"));
        assert!(!group.show_page("Нет"));
        assert_eq!(group.visible_children().len(), 2);

        group.visible = false;
        assert!(group.visible_children().is_empty());
    }

    #[test]
    fn group_children_are_filtered_by_visibility() {
        let mut group = FormGroup::new("Группа", GroupKind::Usual, "Группа");
        group.add_child(field("Виден"));
        let mut hidden = field("Скрыт");
        hidden.visible = false;
        group.add_child(hidden);
        assert_eq!(group.visible_children().len(), 1);
    }

    #[test]
    fn conditions_compare_values() {
        let values = values(&[
            ("Цена", Value::Number(150.0)),
            ("Наименование", Value::String("Товар А".into())),
            ("Пусто", Value::Undefined),
            ("Флаг", Value::Bool(true)),
        ]);
        assert!(AppearanceCondition::new("Цена", Comparison::Ge, Value::Number(100.0))
            .matches(&values));
        assert!(!AppearanceCondition::new("Цена", Comparison::Lt, Value::Number(100.0))
            .matches(&values));
        assert!(AppearanceCondition::new(
            "Наименование",
            Comparison::Contains,
            Value::String("товар".into())
        )
        .matches(&values));
        assert!(AppearanceCondition::is_null("Пусто").matches(&values));
        assert!(AppearanceCondition::is_null("НетПоля").matches(&values));
        assert!(AppearanceCondition::is_filled("Флаг").matches(&values));
        assert!(!AppearanceCondition::is_filled("Пусто").matches(&values));
    }

    #[test]
    fn matching_items_merge_in_order() {
        let mut appearance = ConditionalAppearance::new();
        appearance.add(
            AppearanceItem::new("Просрочен", "Просроченные")
                .with_condition(AppearanceCondition::new(
                    "Дни",
                    Comparison::Gt,
                    Value::Number(5.0),
                ))
                .with_format(AppearanceFormat {
                    text_color: Some("красный".into()),
                    bold: Some(true),
                    ..Default::default()
                }),
        );
        appearance.add(
            AppearanceItem::new("Скрыть", "Скрыть нулевые")
                .with_condition(AppearanceCondition::new(
                    "Сумма",
                    Comparison::Eq,
                    Value::Number(0.0),
                ))
                .with_format(AppearanceFormat {
                    visible: Some(false),
                    bold: Some(false),
                    ..Default::default()
                }),
        );

        let overdue = values(&[("Дни", Value::Number(10.0)), ("Сумма", Value::Number(5.0))]);
        let format = appearance.format_for(&overdue);
        assert_eq!(format.text_color.as_deref(), Some("красный"));
        assert_eq!(format.bold, Some(true));
        assert!(appearance.element_visible(&overdue));

        let zero = values(&[("Дни", Value::Number(1.0)), ("Сумма", Value::Number(0.0))]);
        let format = appearance.format_for(&zero);
        assert_eq!(format.text_color, None);
        assert_eq!(format.bold, Some(false));
        assert!(!appearance.element_visible(&zero));
        assert_eq!(appearance.matching(&zero).len(), 1);
    }

    #[test]
    fn targeted_rules_apply_only_to_selected_elements() {
        let mut appearance = ConditionalAppearance::new();
        appearance.add(
            AppearanceItem::new("Строка", "Недействующая строка")
                .with_targets(["Код", "Наименование"])
                .with_condition(AppearanceCondition::new(
                    "Проведен",
                    Comparison::Eq,
                    Value::Bool(false),
                ))
                .with_format(AppearanceFormat {
                    text_color: Some("#C02020".into()),
                    back_color: Some("#FFE0E0".into()),
                    ..Default::default()
                }),
        );
        appearance.add(
            AppearanceItem::new("СкрытьСумму", "Скрыть сумму")
                .with_target("Сумма")
                .with_condition(AppearanceCondition::new(
                    "Проведен",
                    Comparison::Eq,
                    Value::Bool(false),
                ))
                .with_format(AppearanceFormat {
                    visible: Some(false),
                    ..Default::default()
                }),
        );
        let values = values(&[("Проведен", Value::Bool(false))]);
        let code = appearance.format_for_element("код", &values);
        assert_eq!(code.text_color.as_deref(), Some("#C02020"));
        assert_eq!(code.back_color.as_deref(), Some("#FFE0E0"));
        assert!(appearance.element_visible_for("Код", &values));

        let sum = appearance.format_for_element("Сумма", &values);
        assert_eq!(sum.text_color, None);
        assert!(!appearance.element_visible_for("Сумма", &values));
        assert!(appearance.element_visible_for("ДругоеПоле", &values));
        // Backward-compatible global helpers still see all matching rules.
        assert!(appearance.format_for(&values).text_color.is_some());
        assert!(!appearance.element_visible(&values));
        // The form title only sees form-wide rules (empty selection).
        assert_eq!(appearance.format_for_form(&values).text_color, None);
    }

    #[test]
    fn filter_tree_groups_and_extra_comparisons() {
        let values = values(&[
            ("Статус", Value::String("В работе".into())),
            ("Количество", Value::Number(0.0)),
            ("Цена", Value::Number(15.0)),
            ("Ссылка", Value::Undefined),
            ("Список.Дата", Value::Date("01.02.2025 10:00:00".into())),
        ]);
        // NotFilled works for zero/empty/undefined, not just null.
        assert!(AppearanceCondition::is_not_filled("Количество").matches(&values));
        assert!(!AppearanceCondition::is_not_filled("Статус").matches(&values));
        assert!(AppearanceCondition::is_null("Ссылка").matches(&values));
        // InList / NotInList
        assert!(AppearanceCondition::new(
            "Статус",
            Comparison::InList,
            Value::Array(vec![
                Value::String("Закрыт".into()),
                Value::String("В работе".into())
            ])
        )
        .matches(&values));
        assert!(!AppearanceCondition::new(
            "Статус",
            Comparison::NotInList,
            Value::Array(vec![Value::String("В работе".into())])
        )
        .matches(&values));
        // Field-to-field comparison and data-path suffixes.
        assert!(AppearanceCondition::new_field(
            "Список.Цена",
            Comparison::Eq,
            "Объект.Цена"
        )
        .matches(&values));
        // Boolean tree: (Статус = В работе) AND (Цена > 100 OR Количество = 0)
        let filter = FilterExpr::And(vec![
            FilterExpr::Condition(AppearanceCondition::new(
                "Объект.Статус",
                Comparison::Eq,
                Value::String("В работе".into()),
            )),
            FilterExpr::Or(vec![
                FilterExpr::Condition(AppearanceCondition::new(
                    "Цена",
                    Comparison::Gt,
                    Value::Number(100.0),
                )),
                FilterExpr::Condition(AppearanceCondition::new(
                    "Количество",
                    Comparison::Eq,
                    Value::Number(0.0),
                )),
            ]),
        ]);
        assert!(filter.matches(&values));
        let negated = FilterExpr::Not(Box::new(filter));
        assert!(!negated.matches(&values));
        let item = AppearanceItem::new("Правило", "Правило")
            .with_filter(FilterExpr::And(vec![
                FilterExpr::Condition(AppearanceCondition::new(
                    "Список.Дата",
                    Comparison::IsFilled,
                    Value::Undefined,
                )),
                FilterExpr::Or(vec![]),
            ]))
            .with_format(AppearanceFormat {
                visible: Some(false),
                ..Default::default()
            });
        // OR of zero conditions is false -> whole AND is false.
        assert!(!item.matches(&values));
        let disabled = item.clone().with_enabled(false);
        assert!(!disabled.matches(&values));
    }

    #[test]
    fn format_merge_covers_extended_parameters() {
        let mut format = AppearanceFormat::default();
        format.merge(&AppearanceFormat {
            text_color: Some("web:Red".into()),
            back_color: Some("#FFF8CB".into()),
            bold: Some(true),
            italic: Some(true),
            underline: Some(true),
            strikeout: Some(false),
            font_ref: Some("sys:DefaultGUIFont".into()),
            visible: Some(false),
            available: Some(false),
            title: Some("Заголовок".into()),
            text: Some("∞".into()),
            text_field: Some("ДатаСтрокой".into()),
            format: Some("ЧДЦ=2".into()),
            read_only: Some(true),
            show: Some(false),
            mark_unfilled: Some(true),
            horizontal_align: Some("Center".into()),
        });
        assert_eq!(format.text_color.as_deref(), Some("web:Red"));
        assert_eq!(format.back_color.as_deref(), Some("#FFF8CB"));
        assert_eq!(format.bold, Some(true));
        assert_eq!(format.italic, Some(true));
        assert_eq!(format.underline, Some(true));
        assert_eq!(format.strikeout, Some(false));
        assert_eq!(format.font_ref.as_deref(), Some("sys:DefaultGUIFont"));
        assert_eq!(format.visible, Some(false));
        assert_eq!(format.available, Some(false));
        assert_eq!(format.text.as_deref(), Some("∞"));
        assert_eq!(format.text_field.as_deref(), Some("ДатаСтрокой"));
        assert_eq!(format.format.as_deref(), Some("ЧДЦ=2"));
        assert_eq!(format.read_only, Some(true));
        assert_eq!(format.show, Some(false));
        assert_eq!(format.mark_unfilled, Some(true));
        assert_eq!(format.horizontal_align.as_deref(), Some("Center"));
    }
}
