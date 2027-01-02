//! Parser for the managed-form layout JSON stored in CONFIG `<form>.0`.
//!
//! The layout is a V8 JSON tree. UAT/BP layouts come in several platform
//! generations; the parser understands both the new layout records (groups
//! 22, buttons 31, fields 35/37, tables 55, decorations 12, search controls
//! 5/4) and the older BP records (groups 21/22, buttons 28/29/31, fields
//! 33/34/35/37, tables 49/51/53/55, tooltips 10/11/12).
//!
//! Extracted data:
//! * form title (localized root synonym when present), attributes with their
//!   type hints/main flag and nested tabular columns, form parameters,
//!   commands and the embedded BSL module source;
//! * every UI element (groups/pages/command bars/context menus, buttons,
//!   fields/checkboxes, labels/decorations, tables, search controls and
//!   extended tooltips) with parent index, title, data path, command link,
//!   geometry (when explicit), element events and kind;
//! * event bindings from both the real `(event GUID, handler name, ...)`
//!   records (tags 1/2/3/4) and the legacy synthetic `{4, GUID, event, GUID}`
//!   record.

use super::loader::{parse_v8_json, V8Value};
use super::FormType;

const DYNAMIC_LIST_TYPE_GUID: &str = "65abad24-838b-4987-8b35-ed9e2bd4d9c8";
pub(crate) const FORM_COMMAND_NAMESPACE: &str = "409b9a53-7f7e-4178-86c1-33176c7c7a7a";

/// One event binding from the form layout.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FormEventBinding {
    /// Event name (or the stored handler event name in real layouts).
    pub event: String,
    /// Handler/action GUID stored next to the event name.
    pub handler_guid: String,
    /// Handler procedure name stored in the layout, when present.
    pub handler_name: Option<String>,
}

impl FormEventBinding {
    pub fn new(event: impl Into<String>, handler_guid: impl Into<String>) -> Self {
        Self {
            event: event.into(),
            handler_guid: handler_guid.into(),
            handler_name: None,
        }
    }
}

/// Semantic role of an element record in the form layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FormLayoutElementKind {
    #[default]
    Unknown,
    Group,
    ButtonGroup,
    Pages,
    Page,
    CommandBar,
    ContextMenu,
    Button,
    Field,
    CheckBox,
    Label,
    Decoration,
    Table,
    SearchString,
    ViewState,
    SearchControl,
    ExtendedTooltip,
}

impl FormLayoutElementKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "Unknown",
            Self::Group => "Group",
            Self::ButtonGroup => "ButtonGroup",
            Self::Pages => "Pages",
            Self::Page => "Page",
            Self::CommandBar => "CommandBar",
            Self::ContextMenu => "ContextMenu",
            Self::Button => "Button",
            Self::Field => "Field",
            Self::CheckBox => "CheckBox",
            Self::Label => "Label",
            Self::Decoration => "Decoration",
            Self::Table => "Table",
            Self::SearchString => "SearchString",
            Self::ViewState => "ViewState",
            Self::SearchControl => "SearchControl",
            Self::ExtendedTooltip => "ExtendedTooltip",
        }
    }

    /// Whether the control is normally displayed to the user (helper
    /// tooltips, context menus and search meta-controls are not).
    pub fn is_visual(self) -> bool {
        !matches!(
            self,
            Self::ExtendedTooltip | Self::ContextMenu | Self::SearchControl | Self::ViewState
        )
    }
}

/// Attribute (form item) extracted from the layout attribute table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FormLayoutAttribute {
    /// Layout-internal attribute id (used by element data paths).
    pub id: i64,
    pub name: String,
    pub title: Option<String>,
    pub ty_hint: Option<String>,
    pub main: bool,
    /// Columns of a tabular form attribute.
    pub columns: Vec<FormLayoutAttribute>,
}

/// Form command declared in the layout command table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FormLayoutCommand {
    pub id: i64,
    pub name: String,
    pub title: String,
    pub tooltip: Option<String>,
    pub action: Option<String>,
    pub visible: Option<bool>,
    pub enabled: Option<bool>,
}

/// Form parameter declared in the layout parameter table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FormLayoutParameter {
    pub name: String,
    pub title: Option<String>,
    pub ty_hint: Option<String>,
}

impl FormLayoutAttribute {
    /// Semantic type decoded from `ty_hint` (metadata references unresolved).
    pub fn form_type(&self) -> FormType {
        self.form_type_with_resolver(|_| None)
    }

    /// Semantic type decoded from `ty_hint`, resolving `#<guid>` metadata
    /// references through `resolve(guid_lowercase)` -> metadata object name.
    pub fn form_type_with_resolver<F: FnMut(&str) -> Option<String>>(
        &self,
        resolve: F,
    ) -> FormType {
        FormType::from_hint_with_resolver(self.ty_hint.as_deref().unwrap_or_default(), resolve)
    }
}

impl FormLayoutParameter {
    /// Semantic type decoded from `ty_hint` (metadata references unresolved).
    pub fn form_type(&self) -> FormType {
        self.form_type_with_resolver(|_| None)
    }

    /// Semantic type decoded from `ty_hint`, resolving `#<guid>` metadata
    /// references through `resolve(guid_lowercase)` -> metadata object name.
    pub fn form_type_with_resolver<F: FnMut(&str) -> Option<String>>(
        &self,
        resolve: F,
    ) -> FormType {
        FormType::from_hint_with_resolver(self.ty_hint.as_deref().unwrap_or_default(), resolve)
    }
}

/// One named control element found in the layout.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FormLayoutElement {
    /// Layout tag (`22`/`21` = group, `31`/`29`/`28` = button, `37`/`35`/
    /// `34`/`33` = field, `55`/`53`/`49` = table, `12` = decoration, ...).
    pub tag: i64,
    /// Element name string.
    pub name: String,
    /// Optional explicit geometry `(x, y, width, height)`.
    pub geometry: Option<(f64, f64, f64, f64)>,
    /// Index of the enclosing group element in `FormLayout::elements`.
    pub parent: Option<usize>,
    /// Semantic role decoded from the tag/subtype/name.
    pub kind: FormLayoutElementKind,
    /// Localized title/synonym (caption) when present.
    pub title: Option<String>,
    /// Readable data path (form attribute / object attribute / table).
    pub data_path: Option<String>,
    pub visible: Option<bool>,
    pub enabled: Option<bool>,
    /// Referenced form command name (or button fallback), if any.
    pub command: Option<String>,
    /// Event bindings attached to this element.
    pub events: Vec<FormEventBinding>,
}

impl FormLayoutElement {
    pub fn new(tag: i64, name: impl Into<String>) -> Self {
        Self {
            tag,
            name: name.into(),
            geometry: None,
            parent: None,
            kind: FormLayoutElementKind::Unknown,
            title: None,
            data_path: None,
            visible: None,
            enabled: None,
            command: None,
            events: Vec::new(),
        }
    }
}

/// One conditional appearance rule decoded from a form layout's base64
/// `<Settings><conditionalAppearance>` XML (`УсловноеОформление`).
#[derive(Debug, Clone, PartialEq)]
pub struct FormLayoutAppearanceRule {
    pub presentation: String,
    /// `use=false` rules stay in the layout but are not applied.
    pub enabled: bool,
    /// Selected element names (`selection/item/field`).
    pub selection: Vec<String>,
    pub filter: Option<FormLayoutFilter>,
    pub appearance: Vec<FormLayoutAppearanceParam>,
}

impl Default for FormLayoutAppearanceRule {
    fn default() -> Self {
        Self {
            presentation: String::new(),
            enabled: true,
            selection: Vec::new(),
            filter: None,
            appearance: Vec::new(),
        }
    }
}

/// Boolean condition tree of a layout conditional appearance rule.
#[derive(Debug, Clone, PartialEq)]
pub enum FormLayoutFilter {
    Comparison(FormLayoutComparison),
    And(Vec<FormLayoutFilter>),
    Or(Vec<FormLayoutFilter>),
    Not(Box<FormLayoutFilter>),
}

/// One comparison (`left <comparisonType> right...`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FormLayoutComparison {
    pub left: String,
    pub comparison: String,
    /// Right operands (`InList`/`NotInList` can have several `<right>` nodes).
    pub rights: Vec<FormLayoutAppearanceValue>,
}

/// Typed value from a DCS settings XML (`xsi:type` + text/content + attrs).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FormLayoutAppearanceValue {
    pub value_type: String,
    pub text: String,
    /// XML attributes of the value node (used by `v8ui:Font`: bold, italic...).
    pub attrs: Vec<(String, String)>,
}

impl FormLayoutAppearanceValue {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// One appearance parameter (`ЦветТекста`, `Видимость`, `Шрифт`, ...).
#[derive(Debug, Clone, PartialEq)]
pub struct FormLayoutAppearanceParam {
    pub parameter: String,
    pub value: FormLayoutAppearanceValue,
    pub enabled: bool,
}

impl Default for FormLayoutAppearanceParam {
    fn default() -> Self {
        Self {
            parameter: String::new(),
            value: FormLayoutAppearanceValue::default(),
            enabled: true,
        }
    }
}

/// Extracted structure of a form layout.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FormLayout {
    pub title: Option<String>,
    pub attributes: Vec<FormLayoutAttribute>,
    pub commands: Vec<FormLayoutCommand>,
    pub parameters: Vec<FormLayoutParameter>,
    pub elements: Vec<FormLayoutElement>,
    pub events: Vec<FormEventBinding>,
    pub module: String,
    /// Conditional appearance rules (`УсловноеОформление`) decoded from the
    /// base64 DCS `<Settings>` XML stored in the layout's attributes block.
    pub conditional_appearance: Vec<FormLayoutAppearanceRule>,
}

/// Parsed procedure/function name from a form module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleProcedure {
    pub name: String,
    pub is_function: bool,
}

impl FormLayout {
    /// Names of procedures/functions declared in the form module.
    pub fn module_procedures(&self) -> Vec<ModuleProcedure> {
        let mut out = Vec::new();
        for line in self.module.lines() {
            let trimmed = line.trim_start();
            let lower = trimmed.to_lowercase();
            for (keyword, is_function) in [
                ("процедура ", false),
                ("procedure ", false),
                ("функция ", true),
                ("function ", true),
            ] {
                if lower.starts_with(keyword) {
                    let rest = &trimmed[keyword.len()..];
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '_')
                        .collect();
                    if !name.is_empty() {
                        out.push(ModuleProcedure { name, is_function });
                    }
                    break;
                }
            }
        }
        out
    }

    /// Event name -> matching module procedure name for events that have an
    /// exact handler or standard-suffix (`НаСервере`/`НаКлиенте`) procedure.
    pub fn resolved_events(&self) -> Vec<(String, String)> {
        let procedures = self.module_procedures();
        let find_proc = |needle: &str| -> Option<&str> {
            if needle.is_empty() {
                return None;
            }
            procedures
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(needle))
                .or_else(|| {
                    procedures.iter().find(|p| {
                        let lower = p.name.to_lowercase();
                        lower == needle.to_lowercase()
                            || lower == format!("{}насервере", needle.to_lowercase())
                            || lower == format!("{}наклиенте", needle.to_lowercase())
                    })
                })
                .map(|p| p.name.as_str())
        };
        let mut out = Vec::new();
        for binding in &self.events {
            let found = binding
                .handler_name
                .as_deref()
                .and_then(find_proc)
                .or_else(|| find_proc(&binding.event));
            if let Some(handler) = found {
                out.push((binding.event.clone(), handler.to_string()));
            }
        }
        out
    }

    /// Fills `geometry` for elements that have no explicit coordinates using a
    /// deterministic auto-layout within `width`x`height`: buttons flow
    /// horizontally, groups/pages take a full row, other fields get one row.
    pub fn compute_auto_geometry(&mut self, width: f64, height: f64) {
        let width = width.max(80.0);
        let _ = height;
        let margin = 8.0;
        let len = self.elements.len();
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); len];
        let mut roots: Vec<usize> = Vec::new();
        for (index, element) in self.elements.iter().enumerate() {
            match element.parent {
                Some(parent) if parent < len && parent != index => children[parent].push(index),
                _ => roots.push(index),
            }
        }
        fn is_button_kind(element: &FormLayoutElement) -> bool {
            matches!(
                element.kind,
                FormLayoutElementKind::Button
            ) || matches!(element.tag, 28 | 29 | 30 | 31)
        }
        fn is_group_kind(element: &FormLayoutElement) -> bool {
            matches!(
                element.kind,
                FormLayoutElementKind::Group
                    | FormLayoutElementKind::ButtonGroup
                    | FormLayoutElementKind::Pages
                    | FormLayoutElementKind::Page
                    | FormLayoutElementKind::CommandBar
                    | FormLayoutElementKind::ContextMenu
            ) || matches!(element.tag, 17 | 18 | 19 | 20 | 21 | 22)
        }
        fn layout_level(
            indices: &[usize],
            children: &[Vec<usize>],
            elements: &mut [FormLayoutElement],
            x: f64,
            start_y: f64,
            width: f64,
        ) -> f64 {
            const ROW_H: f64 = 24.0;
            const GAP: f64 = 4.0;
            const BUTTON_W: f64 = 96.0;
            let mut cursor_x = x;
            let mut cursor_y = start_y;
            for &index in indices {
                if let Some((_, ey, _, eh)) = elements[index].geometry {
                    cursor_y = cursor_y.max(ey + eh + GAP);
                    cursor_x = x;
                    continue;
                }
                if is_button_kind(&elements[index]) {
                    if cursor_x + BUTTON_W > x + width {
                        cursor_x = x;
                        cursor_y += ROW_H + GAP;
                    }
                    elements[index].geometry = Some((cursor_x, cursor_y, BUTTON_W, ROW_H));
                    cursor_x += BUTTON_W + GAP;
                } else if is_group_kind(&elements[index]) {
                    if cursor_x > x {
                        cursor_x = x;
                        cursor_y += ROW_H + GAP;
                    }
                    let inner = &children[index];
                    let height = if inner.is_empty() {
                        ROW_H
                    } else {
                        let bottom = layout_level(
                            inner,
                            children,
                            elements,
                            x + 8.0,
                            cursor_y + 8.0,
                            (width - 16.0).max(40.0),
                        );
                        (bottom - cursor_y + 4.0).max(ROW_H)
                    };
                    elements[index].geometry = Some((x, cursor_y, width, height));
                    cursor_y += height + GAP;
                    cursor_x = x;
                } else {
                    if cursor_x > x {
                        cursor_x = x;
                        cursor_y += ROW_H + GAP;
                    }
                    let w = width.min(240.0);
                    elements[index].geometry = Some((x, cursor_y, w, ROW_H));
                    cursor_y += ROW_H + GAP;
                    cursor_x = x;
                }
            }
            cursor_y
        }
        let content_w = (width - 2.0 * margin).max(40.0);
        layout_level(
            &roots,
            &children,
            &mut self.elements,
            margin,
            margin,
            content_w,
        );
    }
}

/// Parses `<form>.0` layout text (V8 JSON with optional BOM).
pub fn parse_form_layout_text(text: &str) -> Result<FormLayout, String> {
    let value = parse_v8_json(text)?;
    Ok(parse_form_layout(&value))
}

/// Releases excess capacity of parsed layout collections before the layout is
/// retained in a [`crate::meta::FormMeta`] / [`crate::meta::CommonFormDef`].
fn shrink_layout(layout: &mut FormLayout) {
    fn shrink_attr(attr: &mut FormLayoutAttribute) {
        attr.name.shrink_to_fit();
        if let Some(title) = &mut attr.title {
            title.shrink_to_fit();
        }
        if let Some(hint) = &mut attr.ty_hint {
            hint.shrink_to_fit();
        }
        for column in &mut attr.columns {
            shrink_attr(column);
        }
        attr.columns.shrink_to_fit();
    }
    if let Some(title) = &mut layout.title {
        title.shrink_to_fit();
    }
    for attr in &mut layout.attributes {
        shrink_attr(attr);
    }
    layout.attributes.shrink_to_fit();
    for command in &mut layout.commands {
        command.name.shrink_to_fit();
        command.title.shrink_to_fit();
        if let Some(tooltip) = &mut command.tooltip {
            tooltip.shrink_to_fit();
        }
        if let Some(action) = &mut command.action {
            action.shrink_to_fit();
        }
    }
    layout.commands.shrink_to_fit();
    for parameter in &mut layout.parameters {
        parameter.name.shrink_to_fit();
        if let Some(title) = &mut parameter.title {
            title.shrink_to_fit();
        }
        if let Some(hint) = &mut parameter.ty_hint {
            hint.shrink_to_fit();
        }
    }
    layout.parameters.shrink_to_fit();
    for element in &mut layout.elements {
        element.name.shrink_to_fit();
        if let Some(title) = &mut element.title {
            title.shrink_to_fit();
        }
        if let Some(path) = &mut element.data_path {
            path.shrink_to_fit();
        }
        if let Some(command) = &mut element.command {
            command.shrink_to_fit();
        }
        for event in &mut element.events {
            event.event.shrink_to_fit();
            event.handler_guid.shrink_to_fit();
            if let Some(name) = &mut event.handler_name {
                name.shrink_to_fit();
            }
        }
        element.events.shrink_to_fit();
    }
    layout.elements.shrink_to_fit();
    for event in &mut layout.events {
        event.event.shrink_to_fit();
        event.handler_guid.shrink_to_fit();
        if let Some(name) = &mut event.handler_name {
            name.shrink_to_fit();
        }
    }
    layout.events.shrink_to_fit();
    layout.module.shrink_to_fit();
    layout.conditional_appearance.shrink_to_fit();
}

/// Extracts attributes, commands, parameters, controls, event bindings and
/// module source from a parsed layout.
pub fn parse_form_layout(value: &V8Value) -> FormLayout {
    if ordinary_form_version(value).is_some() {
        let mut layout = parse_ordinary_form_layout(value);
        shrink_layout(&mut layout);
        return layout;
    }
    let mut layout = FormLayout::default();
    let Some(top) = value.as_list() else {
        // A bare root/form item (synthetic layouts start directly with it).
        let ctx = AttrContext::default();
        let cmds = CommandContext::default();
        walk(value, &mut layout, None, &ctx, &cmds);
        shrink_layout(&mut layout);
        return layout;
    };

    layout.title = extract_layout_title(top);
    if let Some(attrs) = top.get(3) {
        layout.attributes = parse_attributes(attrs);
        layout.conditional_appearance = parse_conditional_appearance(attrs);
    }

    // Real layouts wrap attribute/parameter/command tables differently across
    // platform generations (and some legacy forms keep records nested); scan
    // the whole layout for the record shapes and merge what the fixed slots
    // did not yield.
    let mut nested_attrs = Vec::new();
    collect_attribute_records(value, &mut nested_attrs);
    for attr in nested_attrs {
        if !layout
            .attributes
            .iter()
            .any(|a| a.id == attr.id && a.name == attr.name)
        {
            layout.attributes.push(attr);
        }
    }
    if let Some(params) = top.get(4) {
        layout.parameters = parse_parameters(params);
    }
    if layout.parameters.is_empty() {
        let mut found = Vec::new();
        collect_parameters(value, &mut found);
        layout.parameters = found;
    }

    if let Some(cmds) = top.get(5) {
        layout.commands = parse_commands(cmds);
    }
    let mut nested_commands = Vec::new();
    collect_commands(value, &mut nested_commands);
    for command in nested_commands {
        if !layout
            .commands
            .iter()
            .any(|c| c.id == command.id && c.name == command.name)
        {
            layout.commands.push(command);
        }
    }
    let ctx = AttrContext::from_attributes(&layout.attributes);
    let cmds = CommandContext::from_commands(&layout.commands);
    walk(value, &mut layout, None, &ctx, &cmds);
    shrink_layout(&mut layout);
    layout
}

const ORDINARY_FORM_CONTAINER_GUID: &str = "09ccdc77-ea1a-4a6d-ab1c-3435eada2433";

/// Recognizes the legacy ordinary-form `form.frm` tree (root version 19..27,
/// `FormBlock16`/`FormBlock18` at index 1 and its `Container` at index 2).
fn ordinary_form_version(value: &V8Value) -> Option<i64> {
    let top = value.as_list()?;
    if top.len() < 5 {
        return None;
    }
    let version = ordinary_int(top.first()?)?;
    if !(19..=40).contains(&version) {
        return None;
    }
    let block = top.get(1)?.as_list()?;
    if !matches!(ordinary_int(block.first()?)?, 16 | 18) {
        return None;
    }
    let container = block.get(2)?.as_list()?;
    let guid = token(container.first()?)?;
    if !guid.eq_ignore_ascii_case(ORDINARY_FORM_CONTAINER_GUID) {
        return None;
    }
    // Attributes block `[u0, next_id, list, bindings]` must be present so
    // unrelated versioned lists are never mistaken for a form layout.
    let attrs = top.get(2)?.as_list()?;
    if attrs.len() < 3 {
        return None;
    }
    Some(version)
}

fn ordinary_int(value: &V8Value) -> Option<i64> {
    let n = value.as_f64()?;
    if n.is_finite() && n.fract() == 0.0 {
        Some(n as i64)
    } else {
        None
    }
}

fn ordinary_bool(value: &V8Value) -> Option<bool> {
    match value {
        V8Value::Bool(b) => Some(*b),
        V8Value::Num(n) => Some(*n != 0.0),
        _ => None,
    }
}

fn ordinary_first_i64(value: &V8Value) -> Option<i64> {
    match value {
        V8Value::Num(_) => ordinary_int(value),
        V8Value::List(items) => items.first().and_then(ordinary_first_i64),
        _ => None,
    }
}

/// Exact `LocalizedString` shape `{1,N,{lang,text},...}` -> Russian or first
/// non-empty text.
fn localized_text(value: &V8Value) -> Option<String> {
    let list = value.as_list()?;
    if list.len() < 2 {
        return None;
    }
    if ordinary_int(list.first()?)? != 1 {
        return None;
    }
    let count = ordinary_int(list.get(1)?)?;
    if count < 0 || list.len() != count as usize + 2 {
        return None;
    }
    let mut first = None;
    for entry in &list[2..] {
        let pair = entry.as_list()?;
        if pair.len() < 2 {
            return None;
        }
        let lang = token(pair.first()?)?;
        let text = token(pair.get(1)?)?;
        if lang.eq_ignore_ascii_case("ru") && !text.trim().is_empty() {
            return Some(text.to_string());
        }
        if first.is_none() && !text.trim().is_empty() {
            first = Some(text.to_string());
        }
    }
    first
}

/// Common element property block versions `Layout10..Layout16`: first number
/// is the layout version (10/13/15/16) and the second value is `enabled`.
fn ordinary_style_enabled(value: &V8Value) -> Option<bool> {
    let list = value.as_list()?;
    if !(11..=18).contains(&list.len()) {
        return None;
    }
    let version = ordinary_int(list.first()?)?;
    if !matches!(version, 10 | 13 | 15 | 16) {
        return None;
    }
    ordinary_bool(list.get(1)?)
}

fn find_ordinary_style_enabled(value: &V8Value) -> Option<bool> {
    if let Some(enabled) = ordinary_style_enabled(value) {
        return Some(enabled);
    }
    let list = value.as_list()?;
    for item in list {
        if let Some(enabled) = find_ordinary_style_enabled(item) {
            return Some(enabled);
        }
    }
    None
}

/// First localized string in an element content block, skipping style blocks
/// (their tooltips are localized too, but are not the element caption).
fn find_ordinary_caption(value: &V8Value) -> Option<String> {
    fn walk(value: &V8Value, out: &mut Option<String>) {
        if out.is_some() {
            return;
        }
        if ordinary_style_enabled(value).is_some() {
            return;
        }
        if let Some(text) = localized_text(value) {
            *out = Some(text);
            return;
        }
        if let Some(list) = value.as_list() {
            for item in list {
                walk(item, out);
                if out.is_some() {
                    return;
                }
            }
        }
    }
    let mut out = None;
    walk(value, &mut out);
    out
}

#[derive(Debug, Clone)]
struct OrdinaryEventRecord {
    code: i64,
    mark: String,
    handler: Option<String>,
}

fn parse_ordinary_event_list(value: &V8Value) -> Option<Vec<OrdinaryEventRecord>> {
    let list = value.as_list()?;
    let count = ordinary_int(list.first()?)?;
    if count <= 0 || list.len() != count as usize + 1 {
        return None;
    }
    let mut out = Vec::new();
    for item in &list[1..] {
        let rec = item.as_list()?;
        if rec.len() != 3 {
            return None;
        }
        let code = ordinary_int(rec.first()?)?;
        let mark = token(rec.get(1)?)?;
        if !is_guid_like(mark) {
            return None;
        }
        let action = rec.get(2)?.as_list()?;
        let action_mark = ordinary_int(action.first()?)?;
        if !matches!(action_mark, 3 | 6) {
            return None;
        }
        let handler = if action_mark == 3 {
            action
                .get(1)
                .and_then(token)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        } else {
            None
        };
        out.push(OrdinaryEventRecord {
            code,
            mark: mark.to_string(),
            handler,
        });
    }
    Some(out)
}

fn collect_ordinary_events(value: &V8Value, out: &mut Vec<OrdinaryEventRecord>) {
    if let Some(records) = parse_ordinary_event_list(value) {
        out.extend(records);
        return;
    }
    if let Some(list) = value.as_list() {
        for item in list {
            collect_ordinary_events(item, out);
        }
    }
}

fn ordinary_form_event_name(code: i64) -> String {
    match code {
        70000 => "ПередОткрытием".to_string(),
        70001 => "ПриОткрытии".to_string(),
        70002 => "ПередЗакрытием".to_string(),
        70003 => "ПриЗакрытии".to_string(),
        70004 => "ОбработкаВыбора".to_string(),
        70005 => "ОбработкаАктивизацииОбъекта".to_string(),
        70006 => "ОбработкаЗаписиНовогоОбъекта".to_string(),
        70007 => "ОбработкаОповещения".to_string(),
        70008 => "ПриПовторномОткрытии".to_string(),
        70009 => "ОбновлениеОтображения".to_string(),
        70010 => "ВнешнееСобытие".to_string(),
        70011 => "ОтключениеВнешнейКомпонентыПриОшибке".to_string(),
        70012 => "ОбработкаПроверкиЗаполнения".to_string(),
        other => format!("Event{}", other),
    }
}

fn ordinary_element_event_name(kind: FormLayoutElementKind, code: i64) -> String {
    if code == i32::MAX as i64 {
        return "ПриИзменении".to_string();
    }
    let name = match kind {
        FormLayoutElementKind::Button | FormLayoutElementKind::Label | FormLayoutElementKind::Decoration => {
            match code {
                0 => "Нажатие",
                _ => "",
            }
        }
        FormLayoutElementKind::Pages | FormLayoutElementKind::Page => match code {
            0 => "ПриСменеСтраницы",
            _ => "",
        },
        FormLayoutElementKind::Field => match code {
            0 => "НачалоВыбора",
            1 => "НачалоВыбора",
            2 => "НачалоВыбора",
            3 => "Очистка",
            4 => "Регулировка",
            5 => "Открытие",
            7 => "ОбработкаВыбора",
            10 => "ОкончаниеВводаТекста",
            11 => "АвтоПодборТекста",
            _ => "",
        },
        FormLayoutElementKind::CheckBox => match code {
            0 => "Нажатие",
            _ => "",
        },
        FormLayoutElementKind::Table => match code {
            34 => "Выбор",
            35 => "ПриАктивизацииСтроки",
            36 => "ПриАктивизацииКолонки",
            37 => "ПриАктивизацииЯчейки",
            40 => "ПередДобавлениемСтроки",
            41 => "ПередИзменениемСтроки",
            42 => "ПередУдалениемСтроки",
            43 => "ПриНачалеРедактирования",
            44 => "ПередОкончаниемРедактирования",
            45 => "ПриИзмененииФлажка",
            46 => "ПриСменеРодителя",
            47 => "ПриВыводеСтроки",
            48 => "ВыборЗначения",
            49 => "ОкончаниеРедактирования",
            50 => "ОбработкаЗаписиНовогоОбъекта",
            51 => "ПослеУдаленияСтроки",
            52 => "ОбработкаВыбора",
            53 => "ПриПолученииДанных",
            _ => "",
        },
        _ => "",
    };
    if name.is_empty() {
        format!("Event{}", code)
    } else {
        name.to_string()
    }
}

fn push_ordinary_event(list: &mut Vec<FormEventBinding>, binding: FormEventBinding) {
    if !list.iter().any(|existing| {
        existing.event == binding.event
            && existing.handler_guid.eq_ignore_ascii_case(&binding.handler_guid)
            && existing.handler_name == binding.handler_name
    }) {
        list.push(binding);
    }
}

#[derive(Debug, Clone)]
enum OrdinaryPathStep {
    Attribute(i64),
    Field(String),
}

fn parse_ordinary_bindings(value: &V8Value) -> std::collections::HashMap<i64, Vec<OrdinaryPathStep>> {
    let mut out = std::collections::HashMap::new();
    let Some(list) = value.as_list() else {
        return out;
    };
    let Some(count) = list.first().and_then(ordinary_int) else {
        return out;
    };
    for entry in list.iter().skip(1).take(count.max(0) as usize) {
        let Some(entry) = entry.as_list() else {
            continue;
        };
        let Some(raw_index) = entry.first().and_then(ordinary_int) else {
            continue;
        };
        let Some(path) = entry.get(1).and_then(|v| v.as_list()) else {
            continue;
        };
        let Some(step_count) = path.first().and_then(ordinary_int) else {
            continue;
        };
        let mut steps = Vec::new();
        for step in path.iter().skip(1).take(step_count.max(0) as usize) {
            let Some(step_list) = step.as_list() else {
                continue;
            };
            let Some(code) = step_list.first().and_then(ordinary_int) else {
                continue;
            };
            if step_list.len() == 1 {
                if code >= 0 {
                    steps.push(OrdinaryPathStep::Attribute(code));
                }
            } else if code == 0 {
                let guid = step_list.get(1).and_then(|v| {
                    token(v)
                        .filter(|s| is_guid_like(s))
                        .map(str::to_string)
                        .or_else(|| {
                            v.as_list().and_then(|l| {
                                l.iter()
                                    .filter_map(token)
                                    .find(|s| is_guid_like(s))
                                    .map(str::to_string)
                            })
                        })
                });
                if let Some(guid) = guid {
                    steps.push(OrdinaryPathStep::Field(guid));
                }
            } else if code > 0 {
                steps.push(OrdinaryPathStep::Attribute(code));
            }
        }
        if !steps.is_empty() {
            out.insert(raw_index, steps);
        }
    }
    out
}

fn ordinary_type_hint(pattern: &V8Value) -> Option<String> {
    if let Some(hint) = describe_type_pattern(pattern) {
        return Some(hint);
    }
    let list = pattern.as_list()?;
    if list.first().and_then(token) != Some("Pattern") {
        return None;
    }
    for block in list.iter().skip(1) {
        if let Some(hint) = describe_type_pattern(block) {
            return Some(hint);
        }
        if let Some(blocks) = block.as_list() {
            for item in blocks {
                if let Some(hint) = describe_type_pattern(item) {
                    return Some(hint);
                }
            }
        }
    }
    None
}

fn parse_ordinary_attributes(
    top: &[V8Value],
) -> (Vec<FormLayoutAttribute>, std::collections::HashMap<i64, String>) {
    let mut out = Vec::new();
    let mut names = std::collections::HashMap::new();
    let Some(attrs) = top.get(2).and_then(|v| v.as_list()) else {
        return (out, names);
    };
    let main_id = attrs.first().and_then(ordinary_first_i64);
    let Some(list) = attrs.get(2).and_then(|v| v.as_list()) else {
        return (out, names);
    };
    let Some(count) = list.first().and_then(ordinary_int) else {
        return (out, names);
    };
    for item in list.iter().skip(1).take(count.max(0) as usize) {
        let Some(rec) = item.as_list() else {
            continue;
        };
        let Some(id) = rec.first().and_then(ordinary_first_i64) else {
            continue;
        };
        let pattern_idx = rec.iter().rposition(|v| {
            v.as_list()
                .map(|l| l.first().and_then(token) == Some("Pattern"))
                .unwrap_or(false)
        });
        let pattern = pattern_idx.map(|idx| &rec[idx]);
        let name = (1..pattern_idx.unwrap_or(rec.len()))
            .rev()
            .find_map(|idx| {
                let text = as_text(rec.get(idx)?)?;
                if text.is_empty()
                    || text == "Pattern"
                    || text == "ru"
                    || text == "en"
                    || is_guid_like(text)
                    || text.starts_with("#base64:")
                {
                    None
                } else {
                    Some(text.to_string())
                }
            });
        let Some(name) = name else {
            continue;
        };
        let ty_hint = pattern.and_then(ordinary_type_hint);
        names.insert(id, name.clone());
        out.push(FormLayoutAttribute {
            id,
            name,
            title: None,
            ty_hint,
            main: main_id == Some(id),
            columns: Vec::new(),
        });
    }
    (out, names)
}

#[derive(Debug, Default, Clone, Copy)]
struct OrdinaryCoords {
    geometry: Option<(f64, f64, f64, f64)>,
    visible: Option<bool>,
    page: i64,
}

fn parse_ordinary_coords(value: Option<&V8Value>) -> OrdinaryCoords {
    let Some(list) = value.and_then(|v| v.as_list()) else {
        return OrdinaryCoords::default();
    };
    let num = |idx: usize| list.get(idx).and_then(|v| v.as_f64());
    let (x, y, right, bottom) = (num(1), num(2), num(3), num(4));
    let geometry = match (x, y, right, bottom) {
        (Some(x), Some(y), Some(right), Some(bottom)) if right > x && bottom > y => {
            Some((x, y, right - x, bottom - y))
        }
        _ => None,
    };
    let visible = list.get(5).and_then(ordinary_bool);
    let mut page = 0i64;
    if list.len() > 12 {
        let mut pos = 12usize;
        let mut valid = true;
        for _ in 0..6 {
            let Some(count) = list.get(pos).and_then(ordinary_int) else {
                valid = false;
                break;
            };
            if count < 0 {
                valid = false;
                break;
            }
            match pos.checked_add(1 + count as usize) {
                Some(next) if next <= list.len() => pos = next,
                _ => {
                    valid = false;
                    break;
                }
            }
        }
        if valid {
            if let Some(page_num) = list.get(pos).and_then(ordinary_int) {
                page = page_num;
            }
        }
    }
    OrdinaryCoords {
        geometry,
        visible,
        page,
    }
}

fn ordinary_element_kind(guid: &str) -> FormLayoutElementKind {
    match guid {
        "0fc7e20d-f241-460c-bdf4-5ad88e5474a5" => FormLayoutElementKind::Label,
        "381ed624-9217-4e63-85db-c4c3cb87daae" => FormLayoutElementKind::Field,
        "35af3d93-d7c7-4a2e-a8eb-bac87a1a3f26" => FormLayoutElementKind::CheckBox,
        "6ff79819-710e-4145-97cd-1618da79e3e2" => FormLayoutElementKind::Button,
        "e69bf21d-97b2-4f37-86db-675aea9ec2cb" => FormLayoutElementKind::CommandBar,
        "ea83fe3a-ac3c-4cce-8045-3dddf35b28b1" => FormLayoutElementKind::Table,
        "09ccdc77-ea1a-4a6d-ab1c-3435eada2433" => FormLayoutElementKind::Group,
        "90db814a-c75f-4b54-bc96-df62e554d67d" => FormLayoutElementKind::Group,
        "236a17b3-7f44-46d9-a907-75f9cdc61ab5" => FormLayoutElementKind::Field,
        "64483e7f-3833-48e2-8c75-2c31aac49f6e" => FormLayoutElementKind::Field,
        "151ef23e-6bb2-4681-83d0-35bc2217230c" => FormLayoutElementKind::Decoration,
        "36e52348-5d60-4770-8e89-a16ed50a2006" => FormLayoutElementKind::Decoration,
        "782e569a-79a7-4a4f-a936-b48d013936ec" => FormLayoutElementKind::CheckBox,
        "19f8b798-314e-4b4e-8121-905b2a7a03f5" => FormLayoutElementKind::Field,
        "d92a805c-98ae-4750-9158-d9ce7cec2f20" => FormLayoutElementKind::Field,
        "14c4a229-bfc3-42fe-9ce1-2da049fd0109" => FormLayoutElementKind::Field,
        "b1db1f86-abbb-4cf0-8852-fe6ae21650c2" => FormLayoutElementKind::Field,
        "a8b97779-1a4b-4059-b09c-807f86d2a461" => FormLayoutElementKind::Decoration,
        "6c06cd5d-8481-4b6f-a90a-7a97a8bb8bef" => FormLayoutElementKind::Field,
        "e3c063d8-ef92-41be-9c89-b70290b5368b" => FormLayoutElementKind::Field,
        "e5fdc112-5c84-4a16-9728-72b85692b6e2" => FormLayoutElementKind::Decoration,
        "ad37194e-555e-4305-b718-5dca84baf145" => FormLayoutElementKind::Field,
        "42248403-7748-49da-b782-e4438fd7bff3" => FormLayoutElementKind::Field,
        "984981b1-622d-4ebc-94f7-885f0cdfb59a" => FormLayoutElementKind::Decoration,
        "a26da99e-184a-4823-b0d6-62816d38dc4e" => FormLayoutElementKind::Decoration,
        "48537cf6-4901-4b8f-9869-e4b1564af79c" => FormLayoutElementKind::Field,
        _ => FormLayoutElementKind::Unknown,
    }
}

fn ordinary_element_indices(record: &[V8Value], kind: FormLayoutElementKind, guid: &str) -> (usize, usize, usize) {
    let special = record.len() >= 7
        || (kind == FormLayoutElementKind::Decoration
            && matches!(
                guid,
                "a8b97779-1a4b-4059-b09c-807f86d2a461"
                    | "e5fdc112-5c84-4a16-9728-72b85692b6e2"
                    | "984981b1-622d-4ebc-94f7-885f0cdfb59a"
                    | "a26da99e-184a-4823-b0d6-62816d38dc4e"
                    | "ad37194e-555e-4305-b718-5dca84baf145"
            ));
    if special {
        (4, 5, 6)
    } else {
        (3, 4, 5)
    }
}

#[derive(Debug, Clone, Default)]
struct OrdinaryCommandAction {
    handler: Option<String>,
    title: Option<String>,
    name: Option<String>,
    tooltip: Option<String>,
}

#[derive(Debug, Clone)]
struct OrdinaryPageInfo {
    name: String,
    title: Option<String>,
    visible: Option<bool>,
    enabled: Option<bool>,
}

struct OrdinaryDecoder {
    attr_names: std::collections::HashMap<i64, String>,
    bindings: std::collections::HashMap<i64, Vec<OrdinaryPathStep>>,
    next_command_id: i64,
}

impl OrdinaryDecoder {
    fn resolve_data_path(&self, raw_index: Option<i64>, field_name: &str) -> Option<String> {
        let raw_index = raw_index?;
        let steps = self.bindings.get(&raw_index)?;
        let mut parts: Vec<String> = Vec::new();
        for (index, step) in steps.iter().enumerate() {
            match step {
                OrdinaryPathStep::Attribute(id) => {
                    if let Some(name) = self.attr_names.get(id) {
                        parts.push(name.clone());
                    } else if *id >= 0 {
                        parts.push(id.to_string());
                    }
                }
                OrdinaryPathStep::Field(guid) => {
                    if index + 1 == steps.len() && !field_name.is_empty() {
                        parts.push(field_name.to_string());
                    } else {
                        parts.push(guid.clone());
                    }
                }
            }
        }
        if parts.is_empty() {
            return None;
        }
        let path = parts.join(".");
        if path.trim().is_empty() {
            None
        } else {
            Some(path)
        }
    }

    fn register_command(
        &mut self,
        layout: &mut FormLayout,
        name: &str,
        title: Option<String>,
        tooltip: Option<String>,
        action: Option<String>,
        enabled: Option<bool>,
    ) {
        if name.trim().is_empty()
            || layout
                .commands
                .iter()
                .any(|command| command.name == name)
        {
            return;
        }
        let title = title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| name.to_string());
        layout.commands.push(FormLayoutCommand {
            id: self.next_command_id,
            name: name.to_string(),
            title,
            tooltip,
            action,
            visible: None,
            enabled,
        });
        self.next_command_id += 1;
    }
}

fn ordinary_panel_pages(content: &V8Value) -> Vec<OrdinaryPageInfo> {
    let Some(content_list) = content.as_list() else {
        return Vec::new();
    };
    let Some(body) = content_list.get(1).and_then(|v| v.as_list()) else {
        return Vec::new();
    };
    if body.len() < 4 {
        return Vec::new();
    }
    let mut pos = 2usize;
    for _ in 0..6 {
        let Some(count) = body.get(pos).and_then(ordinary_int) else {
            return Vec::new();
        };
        if count < 0 {
            return Vec::new();
        }
        match pos.checked_add(1 + count as usize) {
            Some(next) if next <= body.len() => pos = next,
            _ => return Vec::new(),
        }
    }
    let Some(pages_node) = body.get(pos + 3) else {
        return Vec::new();
    };
    let Some(pages) = pages_node.as_list() else {
        return Vec::new();
    };
    if pages.len() < 2 || pages.first().and_then(ordinary_int) != Some(1) {
        return Vec::new();
    }
    let Some(count) = pages.get(1).and_then(ordinary_int) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in pages.iter().skip(2).take(count.max(0) as usize) {
        let Some(page) = item.as_list() else {
            continue;
        };
        let name = page
            .get(6)
            .and_then(as_text)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        out.push(OrdinaryPageInfo {
            name,
            title: page.get(1).and_then(localized_text),
            visible: page.get(4).and_then(ordinary_bool),
            enabled: page.get(5).and_then(ordinary_bool),
        });
    }
    out
}

fn ordinary_column_head(column: &[V8Value]) -> Option<&[V8Value]> {
    if let Some(u1) = column.get(1).and_then(|v| v.as_list()) {
        if let Some(mid) = u1.get(1).and_then(|v| v.as_list()) {
            if let Some(head) = mid.get(1).and_then(|v| v.as_list()) {
                if head.len() >= 36 {
                    return Some(head);
                }
            }
        }
    }
    fn find<'a>(value: &'a V8Value, depth: usize) -> Option<&'a [V8Value]> {
        if depth > 8 {
            return None;
        }
        let list = value.as_list()?;
        if list.len() >= 36 {
            let has_name = list.get(30).and_then(as_text).is_some();
            let has_pattern = list
                .get(35)
                .and_then(|v| v.as_list())
                .map(|l| l.first().and_then(token) == Some("Pattern"))
                .unwrap_or(false);
            if has_name || has_pattern {
                return Some(list);
            }
        }
        for item in list {
            if let Some(found) = find(item, depth + 1) {
                return Some(found);
            }
        }
        None
    }
    for item in column {
        if let Some(found) = find(item, 0) {
            return Some(found);
        }
    }
    None
}

fn decode_ordinary_table_columns(table_idx: usize, content: &V8Value, layout: &mut FormLayout) {
    let Some(content_list) = content.as_list() else {
        return;
    };
    let Some(options) = content_list
        .get(2)
        .and_then(|v| v.as_list())
        .and_then(|u2| u2.get(1))
        .and_then(|v| v.as_list())
    else {
        return;
    };
    let Some(columns) = options.get(23).and_then(|v| v.as_list()) else {
        return;
    };
    let Some(count) = columns.first().and_then(ordinary_int) else {
        return;
    };
    for (position, column) in columns.iter().skip(1).take(count.max(0) as usize).enumerate() {
        let Some(column) = column.as_list() else {
            continue;
        };
        let Some(head) = ordinary_column_head(column) else {
            continue;
        };
        let name = head
            .get(30)
            .and_then(as_text)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .or_else(|| head.get(1).and_then(localized_text))
            .unwrap_or_else(|| format!("Колонка{}", position + 1));
        let title = head.get(1).and_then(localized_text);
        let flags = head.get(9).and_then(ordinary_int).unwrap_or(0);
        let width = head
            .get(4)
            .and_then(|v| v.as_f64())
            .filter(|w| *w > 0.0);
        let control_type = token(head.get(38).unwrap_or(&V8Value::Num(0.0)))
            .unwrap_or("")
            .to_ascii_lowercase();
        let mut element = FormLayoutElement::new(0, name.clone());
        element.kind = if control_type == "35af3d93-d7c7-4a2e-a8eb-bac87a1a3f26" {
            FormLayoutElementKind::CheckBox
        } else {
            FormLayoutElementKind::Field
        };
        element.parent = Some(table_idx);
        element.title = title;
        element.data_path = Some(name);
        element.visible = Some((flags & 0x400) != 0);
        element.enabled = Some((flags & 0x200) != 0);
        if let Some(width) = width {
            element.geometry = Some((0.0, 0.0, width, 19.0));
        }
        layout.elements.push(element);
    }
}

fn decode_ordinary_command_bar(
    cb_idx: usize,
    content: &V8Value,
    layout: &mut FormLayout,
    decoder: &mut OrdinaryDecoder,
) {
    let Some(content_list) = content.as_list() else {
        return;
    };
    let Some(body) = content_list.get(1).and_then(|v| v.as_list()) else {
        return;
    };
    let Some(actions_node) = body.get(7).and_then(|v| v.as_list()) else {
        return;
    };
    if actions_node.first().and_then(ordinary_int) != Some(5) {
        return;
    }
    let Some(action_count) = actions_node.get(4).and_then(ordinary_int) else {
        return;
    };
    let mut pos = 5usize;
    let mut actions: std::collections::HashMap<String, OrdinaryCommandAction> =
        std::collections::HashMap::new();
    for _ in 0..action_count.max(0) as usize {
        let Some(rec) = actions_node.get(pos).and_then(|v| v.as_list()) else {
            break;
        };
        let Some(mark) = rec.first().and_then(ordinary_int) else {
            break;
        };
        let Some(id) = rec.get(1).and_then(token) else {
            break;
        };
        let kind = rec.get(3).and_then(token).unwrap_or("").to_ascii_lowercase();
        let mut action = OrdinaryCommandAction::default();
        if let Some(spec) = rec.get(4).and_then(|v| v.as_list()) {
            if spec.first().and_then(ordinary_int) == Some(3) {
                action.handler = spec
                    .get(1)
                    .and_then(token)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if let Some(desc) = spec.get(2).and_then(|v| v.as_list()) {
                    action.name = desc
                        .get(1)
                        .and_then(token)
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_string);
                    action.title = desc.get(2).and_then(localized_text);
                }
            }
        }
        if !kind.is_empty() && kind != "e1692cc2-605b-4535-84dd-28440238746c" {
            // Non-module actions (standard action or reference) have no
            // module handler.
            action.handler = action.handler.filter(|_| false);
        }
        let flags = rec.get(5).and_then(ordinary_int).unwrap_or(0) as u64;
        let mut extra_pos = 6usize;
        if flags & 0x2 != 0 {
            if let Some(block) = rec.get(extra_pos) {
                action.tooltip = localized_text(block);
            }
            extra_pos += 1;
        }
        if flags & 0x4 != 0 {
            if action.title.is_none() {
                if let Some(block) = rec.get(extra_pos) {
                    action.title = localized_text(block);
                }
            }
            extra_pos += 1;
        }
        if flags & 0x1 != 0 {
            extra_pos += 1;
        }
        if flags & 0x8 != 0 {
            extra_pos += 1;
        }
        let _ = extra_pos;
        let extra_count = flags.count_ones() as usize;
        actions.insert(id.to_ascii_lowercase(), action);
        let _ = (mark, extra_count);
        pos += 1;
    }
    let Some(set_count) = actions_node.get(pos).and_then(ordinary_int) else {
        return;
    };
    pos += 1;
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for _ in 0..set_count.max(0) as usize {
        let Some(set) = actions_node.get(pos).and_then(|v| v.as_list()) else {
            break;
        };
        if set.first().and_then(ordinary_int) != Some(5) {
            break;
        }
        let Some(button_count) = set.get(4).and_then(ordinary_int) else {
            break;
        };
        let button_count = button_count.max(0) as usize;
        for button_index in 0..button_count {
            let Some(id_value) = set.get(5 + button_index * 2) else {
                break;
            };
            let Some(button) = set.get(6 + button_index * 2).and_then(|v| v.as_list()) else {
                break;
            };
            let id = token(id_value).unwrap_or("").to_ascii_lowercase();
            let name = button
                .get(1)
                .and_then(as_text)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string);
            let Some(name) = name else {
                continue;
            };
            let key = if id.is_empty() {
                name.to_ascii_lowercase()
            } else {
                id.clone()
            };
            if !seen.insert(key) {
                continue;
            }
            let button_type = button.get(9).and_then(ordinary_int).unwrap_or(0);
            if button_type == 2 {
                // Separator button: present in the ordinary layout but not an
                // actionable command.
                continue;
            }
            let action = actions.get(&id);
            let text = button.get(4).and_then(localized_text);
            let title = text
                .or_else(|| action.and_then(|a| a.title.clone()))
                .or_else(|| action.and_then(|a| a.name.clone()))
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| name.clone());
            let enabled = button.get(11).and_then(ordinary_bool);
            decoder.register_command(
                layout,
                &name,
                Some(title.clone()),
                action.and_then(|a| a.tooltip.clone()),
                action.and_then(|a| a.handler.clone()),
                enabled,
            );
            let mut element = FormLayoutElement::new(0, name.clone());
            element.kind = FormLayoutElementKind::Button;
            element.parent = Some(cb_idx);
            element.title = Some(title);
            element.command = Some(name);
            element.enabled = enabled;
            layout.elements.push(element);
        }
        pos += 1;
    }
}

fn decode_ordinary_elements_node(
    node: &V8Value,
    parent: Option<usize>,
    layout: &mut FormLayout,
    decoder: &mut OrdinaryDecoder,
) {
    let Some(list) = node.as_list() else {
        return;
    };
    let Some(count) = list.first().and_then(ordinary_int) else {
        return;
    };
    for item in list.iter().skip(1).take(count.max(0) as usize) {
        if let Some(record) = item.as_list() {
            decode_ordinary_element_record(record, parent, layout, decoder);
        }
    }
}

fn decode_ordinary_element_record(
    record: &[V8Value],
    parent: Option<usize>,
    layout: &mut FormLayout,
    decoder: &mut OrdinaryDecoder,
) {
    if record.len() < 5 {
        return;
    }
    let guid = token(record.first().unwrap_or(&V8Value::Num(0.0)))
        .unwrap_or("")
        .to_ascii_lowercase();
    let kind = ordinary_element_kind(&guid);
    let (coords_idx, name_idx, elements_idx) = ordinary_element_indices(record, kind, &guid);
    let raw_index = record.get(1).and_then(ordinary_int);
    let content = record
        .get(2)
        .cloned()
        .unwrap_or(V8Value::Num(0.0));
    let coords = parse_ordinary_coords(record.get(coords_idx));
    let Some(name) = record
        .get(name_idx)
        .and_then(|v| v.as_list())
        .and_then(|block| block.get(1))
        .and_then(as_text)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
    else {
        return;
    };
    let mut element = FormLayoutElement::new(0, name.clone());
    element.kind = kind;
    element.parent = parent;
    element.geometry = coords.geometry;
    element.visible = coords.visible;
    element.enabled = if guid == "236a17b3-7f44-46d9-a907-75f9cdc61ab5" {
        content
            .as_list()
            .and_then(|list| list.get(8))
            .and_then(ordinary_bool)
    } else {
        find_ordinary_style_enabled(&content)
    };
    element.data_path = decoder.resolve_data_path(raw_index, &name);
    element.title = match kind {
        FormLayoutElementKind::Label
        | FormLayoutElementKind::Button
        | FormLayoutElementKind::CheckBox => find_ordinary_caption(&content),
        _ => None,
    };
    let mut event_records = Vec::new();
    collect_ordinary_events(&content, &mut event_records);
    for record in event_records {
        let event = ordinary_element_event_name(kind, record.code);
        push_ordinary_event(
            &mut element.events,
            FormEventBinding {
                event,
                handler_guid: record.mark,
                handler_name: record.handler,
            },
        );
    }
    if kind == FormLayoutElementKind::Button {
        if let Some(handler) = element
            .events
            .iter()
            .find_map(|binding| binding.handler_name.clone())
        {
            decoder.register_command(
                layout,
                &name,
                element.title.clone(),
                None,
                Some(handler),
                element.enabled,
            );
            element.command = Some(name.clone());
        }
    }
    let idx = layout.elements.len();
    let element_events = element.events.clone();
    layout.elements.push(element);
    layout.events.extend(element_events);
    let is_panel = guid == ORDINARY_FORM_CONTAINER_GUID;
    if is_panel {
        let pages = ordinary_panel_pages(&content);
        if pages.len() > 1 {
            layout.elements[idx].kind = FormLayoutElementKind::Pages;
            let mut page_indices = Vec::with_capacity(pages.len());
            for page in pages {
                let page_idx = layout.elements.len();
                let mut page_element = FormLayoutElement::new(0, page.name);
                page_element.kind = FormLayoutElementKind::Page;
                page_element.parent = Some(idx);
                page_element.title = page.title;
                page_element.visible = page.visible;
                page_element.enabled = page.enabled;
                layout.elements.push(page_element);
                page_indices.push(page_idx);
            }
            if let Some(child_node) = record.get(elements_idx).and_then(|v| v.as_list()) {
                if let Some(count) = child_node.first().and_then(ordinary_int) {
                    for item in child_node.iter().skip(1).take(count.max(0) as usize) {
                        let Some(child) = item.as_list() else {
                            continue;
                        };
                        let (child_coords_idx, _, _) = ordinary_element_indices(
                            child,
                            ordinary_element_kind(
                                &token(child.first().unwrap_or(&V8Value::Num(0.0)))
                                    .unwrap_or("")
                                    .to_ascii_lowercase(),
                            ),
                            &token(child.first().unwrap_or(&V8Value::Num(0.0)))
                                .unwrap_or("")
                                .to_ascii_lowercase(),
                        );
                        let child_page = parse_ordinary_coords(child.get(child_coords_idx)).page;
                        let child_parent = page_indices
                            .get(child_page.max(0) as usize)
                            .copied()
                            .unwrap_or(idx);
                        decode_ordinary_element_record(child, Some(child_parent), layout, decoder);
                    }
                }
            }
        } else if let Some(child_node) = record.get(elements_idx) {
            decode_ordinary_elements_node(child_node, Some(idx), layout, decoder);
        }
        return;
    }
    if kind == FormLayoutElementKind::CommandBar {
        decode_ordinary_command_bar(idx, &content, layout, decoder);
        if let Some(child_node) = record.get(elements_idx) {
            decode_ordinary_elements_node(child_node, Some(idx), layout, decoder);
        }
        return;
    }
    if kind == FormLayoutElementKind::Table {
        decode_ordinary_table_columns(idx, &content, layout);
        if let Some(child_node) = record.get(elements_idx) {
            decode_ordinary_elements_node(child_node, Some(idx), layout, decoder);
        }
        return;
    }
    if let Some(child_node) = record.get(elements_idx) {
        decode_ordinary_elements_node(child_node, Some(idx), layout, decoder);
    }
}

fn parse_ordinary_form_layout(value: &V8Value) -> FormLayout {
    let mut layout = FormLayout::default();
    let Some(top) = value.as_list() else {
        return layout;
    };
    let Some(form_block) = top.get(1).and_then(|v| v.as_list()) else {
        return layout;
    };
    layout.title = form_block
        .get(1)
        .and_then(|v| v.as_list())
        .and_then(|title| title.first())
        .and_then(localized_text);
    let (attributes, attr_names) = parse_ordinary_attributes(top);
    let bindings = top
        .get(2)
        .and_then(|v| v.as_list())
        .and_then(|attrs| attrs.get(3))
        .map(parse_ordinary_bindings)
        .unwrap_or_default();
    layout.attributes = attributes;
    let mut decoder = OrdinaryDecoder {
        attr_names,
        bindings,
        next_command_id: 1,
    };
    if let Some(events) = top.get(4) {
        let mut records = Vec::new();
        if let Some(parsed) = parse_ordinary_event_list(events) {
            records.extend(parsed);
        } else {
            collect_ordinary_events(events, &mut records);
        }
        for record in records {
            let binding = FormEventBinding {
                event: ordinary_form_event_name(record.code),
                handler_guid: record.mark,
                handler_name: record.handler,
            };
            push_ordinary_event(&mut layout.events, binding);
        }
    }
    if let Some(elements_node) = form_block
        .get(2)
        .and_then(|v| v.as_list())
        .and_then(|container| container.get(2))
    {
        decode_ordinary_elements_node(elements_node, None, &mut layout, &mut decoder);
    }
    shrink_layout(&mut layout);
    layout
}

#[derive(Default)]
struct AttrContext {
    by_id: std::collections::HashMap<i64, (String, Option<String>)>,
    by_name: std::collections::HashMap<String, Option<String>>,
    columns: std::collections::HashMap<(i64, i64), (String, Option<String>)>,
}

impl AttrContext {
    fn from_attributes(attrs: &[FormLayoutAttribute]) -> Self {
        let mut ctx = Self::default();
        for attr in attrs {
            ctx.add(attr);
        }
        ctx
    }

    fn add(&mut self, attr: &FormLayoutAttribute) {
        if attr.id != 0 || !attr.name.is_empty() {
            self.by_id
                .insert(attr.id, (attr.name.clone(), attr.ty_hint.clone()));
        }
        if !attr.name.is_empty() {
            self.by_name
                .entry(attr.name.to_lowercase())
                .or_insert_with(|| attr.ty_hint.clone());
        }
        for column in &attr.columns {
            self.columns.insert(
                (attr.id, column.id),
                (column.name.clone(), column.ty_hint.clone()),
            );
        }
    }

    fn name_by_id(&self, id: i64) -> Option<&str> {
        self.by_id.get(&id).map(|(name, _)| name.as_str())
    }

    fn hint_by_id(&self, id: i64) -> Option<&str> {
        self.by_id
            .get(&id)
            .and_then(|(_, hint)| hint.as_deref())
    }

    fn column(&self, attr_id: i64, column_id: i64) -> Option<&(String, Option<String>)> {
        self.columns.get(&(attr_id, column_id))
    }

    fn hint_by_name(&self, name: &str) -> Option<&str> {
        self.by_name
            .get(name)
            .or_else(|| self.by_name.get(&name.to_lowercase()))
            .and_then(|hint| hint.as_deref())
    }
}

#[derive(Default)]
struct CommandContext {
    by_id: std::collections::HashMap<i64, FormLayoutCommand>,
}

impl CommandContext {
    fn from_commands(commands: &[FormLayoutCommand]) -> Self {
        let mut ctx = Self::default();
        for command in commands {
            ctx.by_id.insert(command.id, command.clone());
        }
        ctx
    }
}

fn token(value: &V8Value) -> Option<&str> {
    match value {
        V8Value::Str(s) | V8Value::Atom(s) => Some(s.as_str()),
        _ => None,
    }
}

fn as_text(value: &V8Value) -> Option<&str> {
    match value {
        V8Value::Str(s) => Some(s.as_str()),
        _ => None,
    }
}

fn char_eq_ignore_case(a: char, b: char) -> bool {
    if a == b {
        return true;
    }
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(&b);
    }
    let mut left = a.to_lowercase();
    let mut right = b.to_lowercase();
    loop {
        match (left.next(), right.next()) {
            (Some(x), Some(y)) if x == y => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

/// Case-insensitive suffix check without lowercasing the whole string.
fn ends_with_ignore_ascii_case(text: &str, suffix: &str) -> bool {
    if suffix.is_empty() {
        return true;
    }
    if text.len() < suffix.len() {
        return false;
    }
    if text.is_ascii() && suffix.is_ascii() {
        return text[text.len() - suffix.len()..]
            .eq_ignore_ascii_case(suffix);
    }
    let mut left = text.chars().rev();
    for right in suffix.chars().rev() {
        let Some(left_ch) = left.next() else {
            return false;
        };
        if !char_eq_ignore_case(left_ch, right) {
            return false;
        }
    }
    true
}

/// Borrowed form of [`parse_synonym`]: returns the stored text without
/// allocating so repeated title scans over layout records stay allocation-free.
fn synonym_text(value: &V8Value) -> Option<&str> {
    let list = value.as_list()?;
    if list.len() < 3 {
        return None;
    }
    match &list[1] {
        V8Value::Num(_) => {
            let mut first: Option<&str> = None;
            for entry in list.iter().skip(2) {
                if let V8Value::List(pair) = entry {
                    if pair.len() >= 2 {
                        if let (Some(lang), Some(text)) =
                            (as_text(&pair[0]), as_text(&pair[1]))
                        {
                            if lang.eq_ignore_ascii_case("ru") {
                                return Some(text);
                            }
                            if first.is_none() && !text.is_empty() {
                                first = Some(text);
                            }
                        }
                    }
                }
            }
            first.or_else(|| list.get(2).and_then(as_text))
        }
        V8Value::Str(lang) if lang.eq_ignore_ascii_case("ru") || lang.eq_ignore_ascii_case("en") => {
            list.get(2).and_then(as_text)
        }
        _ => None,
    }
}

/// Parses a localized synonym list (`{1,1,{"ru","..."}}`,
/// `{1,2,{"ru","..."},{"en","..."}}`) into the Russian/first string.
/// Rejects unrelated records (e.g. event bindings) so it is safe for title
/// scanning.
fn parse_synonym(value: &V8Value) -> Option<String> {
    synonym_text(value).map(str::to_string)
}

/// Decodes one type specification from a layout type pattern list
/// (`{"S",20}`, `{"#",<guid>}`, `{"B"}`, ...).
fn describe_type_spec(value: &V8Value) -> Option<String> {
    let spec_list = value.as_list()?;
    let code = spec_list.first().and_then(token)?;
    match code {
        "#" => {
            let guid = spec_list.get(1).and_then(token)?;
            if guid.eq_ignore_ascii_case(DYNAMIC_LIST_TYPE_GUID) {
                Some("DynamicList".to_string())
            } else if guid == "00000000-0000-0000-0000-000000000000" {
                Some("Object".to_string())
            } else {
                Some(format!("#{}", guid.to_ascii_lowercase()))
            }
        }
        "S" => {
            let len = spec_list.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0) as i64;
            if len > 0 {
                Some(format!("String({})", len))
            } else {
                Some("String".to_string())
            }
        }
        "N" => {
            let len = spec_list.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0) as i64;
            let precision = spec_list.get(2).and_then(|v| v.as_f64()).unwrap_or(0.0) as i64;
            if len > 0 && precision > 0 {
                Some(format!("Number({},{})", len, precision))
            } else if len > 0 {
                Some(format!("Number({})", len))
            } else {
                Some("Number".to_string())
            }
        }
        "B" | "L" => Some("Boolean".to_string()),
        "D" | "T" => Some("Date".to_string()),
        "U" => Some("UUID".to_string()),
        other => Some(other.to_string()),
    }
}

/// Human-readable type hint from a layout type pattern. Composite patterns
/// (`{"Pattern", t1, t2, ...}`) are preserved as `t1|t2|...` so callers can
/// distinguish a union from a single type instead of silently keeping only
/// the first alternative.
fn describe_type_pattern(value: &V8Value) -> Option<String> {
    let list = value.as_list()?;
    if list.first().and_then(|v| token(v)) == Some("Pattern") {
        let mut hints: Vec<String> = Vec::new();
        for spec in list.iter().skip(1) {
            if let Some(hint) = describe_type_spec(spec) {
                if !hints.contains(&hint) {
                    hints.push(hint);
                }
            }
        }
        if hints.is_empty() {
            Some("Any".to_string())
        } else {
            Some(hints.join("|"))
        }
    } else {
        describe_type_spec(value)
    }
}

fn parse_id(value: Option<&V8Value>) -> i64 {
    match value {
        Some(V8Value::List(list)) => list
            .iter()
            .find_map(|v| v.as_f64())
            .map(|n| n as i64)
            .unwrap_or(0),
        Some(V8Value::Num(n)) => *n as i64,
        Some(V8Value::Str(s)) | Some(V8Value::Atom(s)) => s.parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

/// Extracts the form title (root synonym) from the top-level list.
fn extract_layout_title(top: &[V8Value]) -> Option<String> {
    let root = top.get(1)?.as_list()?;
    for item in root.iter().take(40) {
        if let Some(candidate) = item.as_list() {
            if candidate.first().and_then(|v| v.as_f64()) == Some(1.0) {
                if let Some(title) = parse_synonym(item) {
                    if !title.trim().is_empty() {
                        return Some(title);
                    }
                }
            }
        }
    }
    None
}

fn parse_attributes(value: &V8Value) -> Vec<FormLayoutAttribute> {
    let mut out = Vec::new();
    collect_attribute_records(value, &mut out);
    out
}

/// Recursively collects `{9,{id},0,"Name",...}` form attribute records. The
/// record name is a string at index 3 (command records keep the name at index
/// 2 and are rejected by `parse_attribute_record`).
fn collect_attribute_records(value: &V8Value, out: &mut Vec<FormLayoutAttribute>) {
    let V8Value::List(items) = value else {
        return;
    };
    if items.first().and_then(|v| v.as_f64()) == Some(9.0)
        && items.get(1).and_then(|v| v.as_list()).is_some()
        && items.get(3).and_then(as_text).is_some()
    {
        if let Some(attr) = parse_attribute_record(items) {
            if !out
                .iter()
                .any(|existing| existing.id == attr.id && existing.name == attr.name)
            {
                out.push(attr);
            }
            return;
        }
    }
    for item in items {
        collect_attribute_records(item, out);
    }
}

fn parse_attribute_record(items: &[V8Value]) -> Option<FormLayoutAttribute> {
    let name = items.get(3).and_then(as_text)?.to_string();
    if name.is_empty() {
        return None;
    }
    let id = parse_id(items.get(1));
    let title = items.get(4).and_then(parse_synonym);
    let ty_hint = items.get(5).and_then(describe_type_pattern);
    let main = items.get(10).and_then(|v| v.as_f64()) == Some(1.0);
    let mut columns = Vec::new();
    for item in items.iter().skip(14) {
        if let Some(col) = item.as_list() {
            if col.first().and_then(|v| v.as_f64()) == Some(5.0) {
                if let Some(col_name) = col.get(3).and_then(as_text) {
                    if !col_name.is_empty() {
                        columns.push(FormLayoutAttribute {
                            id: parse_id(col.get(1)),
                            name: col_name.to_string(),
                            title: col.get(4).and_then(parse_synonym),
                            ty_hint: col.get(5).and_then(describe_type_pattern),
                            main: false,
                            columns: Vec::new(),
                        });
                    }
                }
            }
        }
    }
    Some(FormLayoutAttribute {
        id,
        name,
        title,
        ty_hint,
        main,
        columns,
    })
}

fn parse_parameter_record(items: &[V8Value]) -> Option<FormLayoutParameter> {
    if items.first().and_then(|v| v.as_f64()) != Some(0.0) {
        return None;
    }
    if let Some(name) = items.get(1).and_then(as_text).filter(|s| !s.is_empty()) {
        let hint = items.get(2).and_then(describe_type_pattern)?;
        return Some(FormLayoutParameter {
            name: name.to_string(),
            title: items.get(3).and_then(parse_synonym),
            ty_hint: Some(hint),
        });
    }
    // Alternate shape with an id list before the name: `{0,{id},"Name",...}`.
    if items.get(1).and_then(|v| v.as_list()).is_some() {
        let name = items.get(2).and_then(as_text).filter(|s| !s.is_empty())?;
        let hint = items
            .get(4)
            .and_then(describe_type_pattern)
            .or_else(|| items.get(3).and_then(describe_type_pattern));
        return Some(FormLayoutParameter {
            name: name.to_string(),
            title: items.get(3).and_then(parse_synonym),
            ty_hint: hint,
        });
    }
    None
}

fn collect_parameters(value: &V8Value, out: &mut Vec<FormLayoutParameter>) {
    let V8Value::List(items) = value else {
        return;
    };
    if let Some(param) = parse_parameter_record(items) {
        if !out.iter().any(|existing| existing.name == param.name) {
            out.push(param);
        }
        return;
    }
    for item in items {
        collect_parameters(item, out);
    }
}

fn parse_parameters(value: &V8Value) -> Vec<FormLayoutParameter> {
    let mut out = Vec::new();
    collect_parameters(value, &mut out);
    out
}

/// Decodes the `#base64:` payload of a V8 atom (whitespace is insignificant).
fn decode_layout_base64(input: &str) -> Option<Vec<u8>> {
    let input = input.trim();
    let input = input.strip_prefix("#base64:").unwrap_or(input);
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in input.bytes() {
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\r' | b'\n' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

#[derive(Debug, Clone)]
enum XmlChild {
    Element(XmlNode),
    Text(String),
}

#[derive(Debug, Clone, Default)]
struct XmlNode {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlChild>,
}

fn xml_local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

impl XmlNode {
    fn child(&self, name: &str) -> Option<&XmlNode> {
        self.children.iter().find_map(|child| match child {
            XmlChild::Element(node) if node.name.eq_ignore_ascii_case(name) => Some(node),
            _ => None,
        })
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlNode> + 'a {
        self.children.iter().filter_map(move |child| match child {
            XmlChild::Element(node) if node.name.eq_ignore_ascii_case(name) => Some(node),
            _ => None,
        })
    }

    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn direct_text(&self) -> String {
        let mut out = String::new();
        for child in &self.children {
            if let XmlChild::Text(text) = child {
                out.push_str(text);
            }
        }
        out
    }

    fn all_text(&self) -> String {
        let mut out = String::new();
        for child in &self.children {
            match child {
                XmlChild::Text(text) => out.push_str(text),
                XmlChild::Element(node) => out.push_str(&node.all_text()),
            }
        }
        out
    }

    fn text_trim(&self) -> String {
        self.all_text().trim().to_string()
    }
}

fn decode_xml_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        if let Some(end) = after.find(';').filter(|end| *end <= 12) {
            let entity = &after[1..end];
            let decoded = match entity {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

/// Minimal fail-closed XML reader for DCS settings embedded in layouts.
fn parse_xml_document(text: &str) -> Option<XmlNode> {
    let text = text.trim_start_matches('\u{feff}');
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut stack: Vec<XmlNode> = Vec::new();
    let mut root: Option<XmlNode> = None;
    let attach = |node: XmlNode, stack: &mut Vec<XmlNode>, root: &mut Option<XmlNode>| {
        if let Some(parent) = stack.last_mut() {
            parent.children.push(XmlChild::Element(node));
        } else if root.is_none() {
            *root = Some(node);
        }
    };
    while pos < len {
        if bytes[pos] != b'<' {
            let start = pos;
            while pos < len && bytes[pos] != b'<' {
                pos += 1;
            }
            if let Some(parent) = stack.last_mut() {
                parent
                    .children
                    .push(XmlChild::Text(decode_xml_entities(&text[start..pos])));
            }
            continue;
        }
        if text[pos..].starts_with("<!--") {
            match text[pos + 4..].find("-->") {
                Some(end) => pos = pos + 4 + end + 3,
                None => return None,
            }
            continue;
        }
        if text[pos..].starts_with("<![CDATA[") {
            match text[pos + 9..].find("]]>") {
                Some(end) => {
                    if let Some(parent) = stack.last_mut() {
                        parent
                            .children
                            .push(XmlChild::Text(text[pos + 9..pos + 9 + end].to_string()));
                    }
                    pos = pos + 9 + end + 3;
                }
                None => return None,
            }
            continue;
        }
        if text[pos..].starts_with("<?") {
            match text[pos + 2..].find("?>") {
                Some(end) => pos = pos + 2 + end + 2,
                None => return None,
            }
            continue;
        }
        if text[pos..].starts_with("<!") {
            match text[pos + 2..].find('>') {
                Some(end) => pos = pos + 2 + end + 1,
                None => return None,
            }
            continue;
        }
        if text[pos..].starts_with("</") {
            let start = pos + 2;
            let end = text[start..].find('>')? + start;
            let name = xml_local_name(text[start..end].trim()).to_string();
            pos = end + 1;
            if let Some(index) = stack
                .iter()
                .rposition(|node| node.name.eq_ignore_ascii_case(&name))
            {
                while stack.len() > index {
                    let node = stack.pop()?;
                    attach(node, &mut stack, &mut root);
                }
            }
            continue;
        }
        // Start tag.
        pos += 1;
        let name_start = pos;
        while pos < len
            && !matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')
        {
            pos += 1;
        }
        if pos == name_start {
            return None;
        }
        let mut node = XmlNode {
            name: xml_local_name(&text[name_start..pos]).to_string(),
            attrs: Vec::new(),
            children: Vec::new(),
        };
        let mut self_closing = false;
        loop {
            while pos < len && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
                pos += 1;
            }
            if pos >= len {
                return None;
            }
            if bytes[pos] == b'>' {
                pos += 1;
                break;
            }
            if bytes[pos] == b'/' {
                if pos + 1 < len && bytes[pos + 1] == b'>' {
                    pos += 2;
                    self_closing = true;
                    break;
                }
                return None;
            }
            let attr_start = pos;
            while pos < len
                && !matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n' | b'=' | b'>' | b'/')
            {
                pos += 1;
            }
            if pos == attr_start {
                return None;
            }
            let attr_name = xml_local_name(&text[attr_start..pos]).to_string();
            while pos < len && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
                pos += 1;
            }
            let mut value = String::new();
            if pos < len && bytes[pos] == b'=' {
                pos += 1;
                while pos < len && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
                    pos += 1;
                }
                if pos >= len {
                    return None;
                }
                if bytes[pos] == b'"' || bytes[pos] == b'\'' {
                    let quote = bytes[pos];
                    pos += 1;
                    let value_start = pos;
                    while pos < len && bytes[pos] != quote {
                        pos += 1;
                    }
                    if pos >= len {
                        return None;
                    }
                    value = decode_xml_entities(&text[value_start..pos]);
                    pos += 1;
                } else {
                    let value_start = pos;
                    while pos < len
                        && !matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n' | b'>')
                    {
                        pos += 1;
                    }
                    value = decode_xml_entities(&text[value_start..pos]);
                }
            }
            if !attr_name.is_empty() {
                node.attrs.push((attr_name, value));
            }
        }
        if self_closing {
            attach(node, &mut stack, &mut root);
        } else {
            stack.push(node);
        }
    }
    if !stack.is_empty() || root.is_none() {
        return None;
    }
    root
}

/// Extracts the Russian (or first) `<item><lang>..</lang><content>..`
/// localized string below `node`.
fn xml_localized_text(node: &XmlNode) -> Option<String> {
    fn walk(node: &XmlNode, first: &mut Option<String>) -> Option<String> {
        if node.name.eq_ignore_ascii_case("item") {
            if let Some(content) = node.child("content") {
                let text = content.all_text().trim().to_string();
                let lang = node
                    .child("lang")
                    .map(|lang| lang.all_text().trim().to_string())
                    .unwrap_or_default();
                if lang.eq_ignore_ascii_case("ru") {
                    return Some(text);
                }
                if first.is_none() && !text.is_empty() {
                    *first = Some(text);
                }
            }
        }
        for child in &node.children {
            if let XmlChild::Element(child) = child {
                if let Some(found) = walk(child, first) {
                    return Some(found);
                }
            }
        }
        None
    }
    let mut first = None;
    walk(node, &mut first).or(first)
}

fn xml_value_text(node: &XmlNode) -> String {
    if let Some(localized) = xml_localized_text(node) {
        return localized;
    }
    node.all_text().trim().to_string()
}

fn parse_layout_value_node(node: &XmlNode) -> FormLayoutAppearanceValue {
    let value_type = node.attr("type").unwrap_or("").to_string();
    let text = if value_type.to_ascii_lowercase().ends_with("standardbeginningdate") {
        node.child("date").map(|d| d.all_text().trim().to_string()).unwrap_or_default()
    } else {
        xml_value_text(node)
    };
    FormLayoutAppearanceValue {
        value_type,
        text,
        attrs: node.attrs.clone(),
    }
}

fn parse_layout_filter_item(node: &XmlNode) -> Option<FormLayoutFilter> {
    let value_type = node.attr("type").unwrap_or("");
    if value_type.to_ascii_lowercase().ends_with("filteritemgroup")
        || node.child("groupType").is_some()
    {
        let group = node
            .child("groupType")
            .map(|g| g.all_text().trim().to_ascii_lowercase())
            .unwrap_or_else(|| "andgroup".to_string());
        let items: Vec<FormLayoutFilter> = node
            .children_named("item")
            .filter_map(parse_layout_filter_item)
            .collect();
        if group.contains("not") {
            let inner = if items.len() == 1 {
                items.into_iter().next()?
            } else {
                FormLayoutFilter::And(items)
            };
            Some(FormLayoutFilter::Not(Box::new(inner)))
        } else if group.contains("or") {
            Some(FormLayoutFilter::Or(items))
        } else {
            Some(FormLayoutFilter::And(items))
        }
    } else if value_type.to_ascii_lowercase().ends_with("filteritemcomparison")
        || node.child("left").is_some()
    {
        let left = node
            .child("left")
            .map(xml_value_text)
            .unwrap_or_default();
        let comparison = node
            .child("comparisonType")
            .map(|c| c.all_text().trim().to_string())
            .unwrap_or_default();
        let rights = node
            .children_named("right")
            .map(parse_layout_value_node)
            .collect();
        Some(FormLayoutFilter::Comparison(FormLayoutComparison {
            left,
            comparison,
            rights,
        }))
    } else {
        None
    }
}

fn parse_layout_appearance_param(node: &XmlNode) -> Option<FormLayoutAppearanceParam> {
    let parameter = node
        .child("parameter")
        .map(|p| p.all_text().trim().to_string())
        .filter(|p| !p.is_empty())?;
    let enabled = node
        .child("use")
        .map(|u| !u.all_text().trim().eq_ignore_ascii_case("false"))
        .unwrap_or(true);
    let value = node
        .child("value")
        .map(parse_layout_value_node)
        .unwrap_or_default();
    Some(FormLayoutAppearanceParam {
        parameter,
        value,
        enabled,
    })
}

fn parse_layout_appearance_rule(node: &XmlNode) -> FormLayoutAppearanceRule {
    let enabled = node
        .child("use")
        .map(|u| !u.all_text().trim().eq_ignore_ascii_case("false"))
        .unwrap_or(true);
    let presentation = node
        .child("presentation")
        .map(xml_value_text)
        .unwrap_or_default();
    let selection = node
        .child("selection")
        .map(|selection| {
            selection
                .children_named("item")
                .filter_map(|item| item.child("field").map(xml_value_text))
                .map(|field| field.trim().to_string())
                .filter(|field| !field.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let filter = node.child("filter").and_then(|filter| {
        let items: Vec<FormLayoutFilter> = filter
            .children_named("item")
            .filter_map(parse_layout_filter_item)
            .collect();
        match items.len() {
            0 => None,
            1 => items.into_iter().next(),
            _ => Some(FormLayoutFilter::And(items)),
        }
    });
    let appearance = node
        .child("appearance")
        .map(|appearance| {
            appearance
                .children_named("item")
                .filter_map(parse_layout_appearance_param)
                .collect()
        })
        .unwrap_or_default();
    FormLayoutAppearanceRule {
        presentation,
        enabled,
        selection,
        filter,
        appearance,
    }
}

/// Parses decoded DCS `<Settings>` XML and returns its conditional appearance
/// rules. Returns an empty list when the XML has no conditional appearance.
fn parse_conditional_appearance_xml(xml: &str) -> Vec<FormLayoutAppearanceRule> {
    let Some(root) = parse_xml_document(xml) else {
        return Vec::new();
    };
    fn find_section<'a>(node: &'a XmlNode, out: &mut Vec<&'a XmlNode>) {
        if node.name.eq_ignore_ascii_case("conditionalAppearance") {
            out.push(node);
            return;
        }
        for child in &node.children {
            if let XmlChild::Element(child) = child {
                find_section(child, out);
            }
        }
    }
    let mut sections = Vec::new();
    find_section(&root, &mut sections);
    let mut rules = Vec::new();
    for section in sections {
        for item in section.children_named("item") {
            rules.push(parse_layout_appearance_rule(item));
        }
    }
    rules
}

/// Extracts conditional appearance rules from the direct base64 `<Settings>`
/// blobs stored inside the layout's attributes block (`top[3][N][0]`).
fn parse_conditional_appearance(attrs: &V8Value) -> Vec<FormLayoutAppearanceRule> {
    let Some(items) = attrs.as_list() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items.iter() {
        let encoded = match item {
            V8Value::List(list) if list.len() == 1 => match &list[0] {
                V8Value::Atom(s) if s.starts_with("#base64:") => Some(s.as_str()),
                _ => None,
            },
            V8Value::Atom(s) if s.starts_with("#base64:") => Some(s.as_str()),
            _ => None,
        };
        let Some(encoded) = encoded else { continue };
        let Some(bytes) = decode_layout_base64(encoded) else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        if !text.contains("conditionalAppearance") && !text.contains("ConditionalAppearance") {
            continue;
        }
        let rules = parse_conditional_appearance_xml(text);
        out.extend(rules);
    }
    out
}

fn parse_command_record(list: &[V8Value]) -> Option<FormLayoutCommand> {
    if !matches!(
        list.first().and_then(|v| v.as_f64()),
        Some(8.0) | Some(9.0)
    ) {
        return None;
    }
    // Event-handler dictionaries in real form layouts (`{8, <event guid>,
    // "<handler>", <event guid>, ...}`) share the leading tag/name shape but
    // are not commands. Command ids are list/number wrappers, never a bare
    // GUID token.
    if list
        .get(1)
        .and_then(token)
        .map(is_guid_like)
        .unwrap_or(false)
    {
        return None;
    }
    let name = list.get(2).and_then(as_text).filter(|s| !s.is_empty())?;
    let id = parse_id(list.get(1));
    let title = list
        .get(3)
        .and_then(parse_synonym)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| name.to_string());
    let tooltip = list.get(4).and_then(parse_synonym);
    let action = list
        .get(8)
        .and_then(as_text)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| {
            list.iter()
                .skip(5)
                .filter_map(as_text)
                .find(|s| looks_like_identifier(s))
                .map(str::to_string)
        });
    Some(FormLayoutCommand {
        id,
        name: name.to_string(),
        title,
        tooltip,
        action,
        visible: None,
        enabled: None,
    })
}

fn collect_commands(value: &V8Value, out: &mut Vec<FormLayoutCommand>) {
    let V8Value::List(items) = value else {
        return;
    };
    if let Some(command) = parse_command_record(items) {
        if !out
            .iter()
            .any(|existing| existing.id == command.id && existing.name == command.name)
        {
            out.push(command);
        }
        return;
    }
    for item in items {
        collect_commands(item, out);
    }
}

fn parse_commands(value: &V8Value) -> Vec<FormLayoutCommand> {
    let mut out = Vec::new();
    collect_commands(value, &mut out);
    out
}

fn is_guid_like(s: &str) -> bool {
    s.len() == 36
        && s.as_bytes().iter().enumerate().all(|(i, &b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn looks_like_identifier(s: &str) -> bool {
    if s.is_empty() || s.len() > 160 || is_guid_like(s) {
        return false;
    }
    let mut has_letter = false;
    for c in s.chars() {
        if c.is_alphabetic() {
            has_letter = true;
        } else if !(c.is_numeric() || c == '_') {
            return false;
        }
    }
    has_letter
}

fn has_element_id(items: &[V8Value]) -> bool {
    match items.get(1) {
        Some(V8Value::List(list)) => {
            list.first().and_then(|v| v.as_f64()).is_some()
        }
        Some(V8Value::Num(_)) => true, // legacy synthetic layout
        _ => false,
    }
}

/// Recognizes an event binding record: either the real layout shape
/// `{tag, guid, handlerName, guid, handlerName, ...}` (tag 1/2/3/4) or the
/// legacy synthetic `{4, guid, event, guid}` single record.
fn parse_event_record(items: &[V8Value]) -> Option<Vec<FormEventBinding>> {
    let tag = items.first()?.as_f64()?;
    if !matches!(tag, 1.0 | 2.0 | 3.0 | 4.0) {
        return None;
    }
    let first_guid = items.get(1).and_then(token)?;
    if !is_guid_like(first_guid) {
        return None;
    }
    let first_name = items.get(2).and_then(token)?;
    if !looks_like_identifier(first_name) {
        return None;
    }
    let legacy = items.len() == 4
        && items
            .get(3)
            .and_then(token)
            .map(is_guid_like)
            .unwrap_or(false);
    if legacy {
        return Some(vec![FormEventBinding {
            event: first_name.to_string(),
            handler_guid: token(&items[3]).unwrap_or_default().to_string(),
            handler_name: Some(first_name.to_string()),
        }]);
    }
    let mut out = Vec::new();
    let mut index = 1usize;
    while index + 1 < items.len() {
        let Some(guid) = token(&items[index]).filter(|s| is_guid_like(s)) else {
            break;
        };
        let Some(name) = token(&items[index + 1]).filter(|s| looks_like_identifier(s)) else {
            break;
        };
        out.push(FormEventBinding {
            event: name.to_string(),
            handler_guid: guid.to_string(),
            handler_name: Some(name.to_string()),
        });
        index += 2;
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn push_event_unique(list: &mut Vec<FormEventBinding>, binding: FormEventBinding) {
    if !list.iter().any(|e| {
        e.event == binding.event && e.handler_guid == binding.handler_guid
    }) {
        list.push(binding);
    }
}

fn find_geometry(items: &[V8Value]) -> Option<(f64, f64, f64, f64)> {
    for item in items {
        if let V8Value::List(list) = item {
            if list.len() == 4 {
                if let (Some(x), Some(y), Some(w), Some(h)) = (
                    list[0].as_f64(),
                    list[1].as_f64(),
                    list[2].as_f64(),
                    list[3].as_f64(),
                ) {
                    if w > 0.0 && h > 0.0 {
                        return Some((x, y, w, h));
                    }
                }
            }
        }
    }
    None
}

fn path_column_id(raw: Option<&V8Value>) -> Option<i64> {
    let list = raw?.as_list()?;
    let code = list.first()?.as_f64()? as i64;
    if !matches!(code, 2 | 3) {
        return None;
    }
    let segment = list.get(2)?.as_list()?;
    let id = segment.first()?.as_f64()? as i64;
    if id > 0 {
        Some(id)
    } else {
        None
    }
}

fn resolve_data_path(raw: Option<&V8Value>, field_name: &str, ctx: &AttrContext) -> Option<String> {
    // Explicit path records written by the configurator (`{"Path","..."}` and
    // the empty-path marker `{"NoPath"}`). Real 1C layouts encode paths via
    // attribute/column ids; these markers keep arbitrary edited data paths
    // lossless in generated layouts without changing how real records decode.
    if let Some(list) = raw.and_then(|v| v.as_list()) {
        match list.first().and_then(token) {
            Some("Path") => {
                return list
                    .get(1)
                    .and_then(as_text)
                    .filter(|path| !path.trim().is_empty())
                    .map(str::to_string);
            }
            Some("NoPath") => return None,
            _ => {}
        }
    }
    let attr_ref = raw.and_then(|v| v.as_list()).and_then(|list| {
        let code = list.first()?.as_f64()? as i64;
        if matches!(code, 1 | 2 | 3) {
            let id = parse_id(list.get(1));
            if id != 0 {
                Some((code, id))
            } else {
                None
            }
        } else {
            None
        }
    });
    let path = if let Some((code, id)) = attr_ref {
        if let Some(attr_name) = ctx.name_by_id(id) {
            if code == 1 {
                attr_name.to_string()
            } else if let Some(column_id) = path_column_id(raw) {
                if let Some((column_name, _)) = ctx.column(id, column_id) {
                    format!("{}.{}", attr_name, column_name)
                } else if attr_name == field_name {
                    attr_name.to_string()
                } else if let Some(suffix) = field_name.strip_prefix(attr_name) {
                    let suffix = suffix.trim_start_matches('_');
                    if suffix.is_empty() {
                        attr_name.to_string()
                    } else {
                        format!("{}.{}", attr_name, suffix)
                    }
                } else {
                    format!("{}.{}", attr_name, field_name)
                }
            } else if attr_name == field_name {
                attr_name.to_string()
            } else if let Some(suffix) = field_name.strip_prefix(attr_name) {
                let suffix = suffix.trim_start_matches('_');
                if suffix.is_empty() {
                    attr_name.to_string()
                } else {
                    format!("{}.{}", attr_name, suffix)
                }
            } else {
                format!("{}.{}", attr_name, field_name)
            }
        } else {
            field_name.to_string()
        }
    } else {
        field_name.to_string()
    };
    if path.trim().is_empty() {
        None
    } else {
        Some(path)
    }
}

fn hint_is_boolean(hint: Option<&str>) -> bool {
    hint.map(|hint| {
        hint.eq_ignore_ascii_case("Boolean") || hint.eq_ignore_ascii_case("Bool")
    })
    .unwrap_or(false)
}

fn field_is_boolean(raw: Option<&V8Value>, path: &str, ctx: &AttrContext) -> bool {
    if let Some(list) = raw.and_then(|v| v.as_list()) {
        let code = list.first().and_then(|v| v.as_f64()).unwrap_or(0.0) as i64;
        let attr_id = parse_id(list.get(1));
        if code == 1 && hint_is_boolean(ctx.hint_by_id(attr_id)) {
            return true;
        }
        if matches!(code, 2 | 3) {
            if let Some(column_id) = path_column_id(raw) {
                if let Some((_, hint)) = ctx.column(attr_id, column_id) {
                    if hint_is_boolean(hint.as_deref()) {
                        return true;
                    }
                }
            }
        }
    }
    hint_is_boolean(ctx.hint_by_name(path))
}

/// Recognizes an element record and decodes its name/title/data path/kind.
fn parse_element_record(
    items: &[V8Value],
    ctx: &AttrContext,
    cmds: &CommandContext,
) -> Option<FormLayoutElement> {
    let tag = items.first()?.as_f64()?;
    if tag.fract() != 0.0 {
        return None;
    }
    let tag = tag as i64;
    if !matches!(
        tag,
        3 | 4 | 5 | 8 | 10 | 11 | 12 | 17 | 18 | 19 | 20 | 21 | 22 | 28 | 29 | 30 | 31 | 32 | 33
            | 34 | 35 | 37 | 47 | 48 | 49 | 50 | 51 | 53 | 54 | 55 | 73
    ) {
        return None;
    }
    if !has_element_id(items) {
        return None;
    }

    let name = |idx: usize| -> Option<String> {
        items
            .get(idx)
            .and_then(as_text)
            .filter(|s| !s.is_empty() && *s != "Pattern")
            .map(str::to_string)
    };

    let mut title_idx: Option<usize> = None;
    let mut command_idx: Option<usize> = None;
    let mut path_idx: Option<usize> = None;
    let (name, kind) = match tag {
        17 | 18 | 19 | 20 | 21 | 22 => {
            let (name, shift) = if let Some(n) = name(6) {
                (n, 0usize)
            } else if let Some(n) = name(7) {
                (n, 1usize)
            } else {
                return None;
            };
            let subtype = items.get(5).and_then(|v| v.as_f64()).map(|n| n as i64);
            let kind = match subtype {
                Some(3) => FormLayoutElementKind::Pages,
                Some(4) => FormLayoutElementKind::Page,
                Some(8) => FormLayoutElementKind::ContextMenu,
                Some(9) => FormLayoutElementKind::CommandBar,
                Some(6) => FormLayoutElementKind::ButtonGroup,
                Some(0)
                    if ends_with_ignore_ascii_case(&name, "КоманднаяПанель")
                        || ends_with_ignore_ascii_case(&name, "КомПанель") =>
                {
                    FormLayoutElementKind::CommandBar
                }
                _ if ends_with_ignore_ascii_case(&name, "КонтекстноеМеню") => {
                    FormLayoutElementKind::ContextMenu
                }
                _ if ends_with_ignore_ascii_case(&name, "КоманднаяПанель")
                    || ends_with_ignore_ascii_case(&name, "КомПанель") =>
                {
                    FormLayoutElementKind::CommandBar
                }
                _ => FormLayoutElementKind::Group,
            };
            title_idx = Some(7 + shift);
            (name, kind)
        }
        3 | 4 | 5 => {
            let (name, shift) = if let Some(n) = name(6) {
                (n, 0usize)
            } else {
                (name(7)?, 1usize)
            };
            let kind = if ends_with_ignore_ascii_case(&name, "РесширеннаяПодсказка")
                || ends_with_ignore_ascii_case(&name, "РасширеннаяПодсказка")
                || ends_with_ignore_ascii_case(&name, "ExtendedTooltip")
            {
                FormLayoutElementKind::ExtendedTooltip
            } else if ends_with_ignore_ascii_case(&name, "СтрокаПоиска") {
                FormLayoutElementKind::SearchString
            } else if ends_with_ignore_ascii_case(&name, "СостояниеПросмотра") {
                FormLayoutElementKind::ViewState
            } else if ends_with_ignore_ascii_case(&name, "УправлениеПоиском") {
                FormLayoutElementKind::SearchControl
            } else if matches!(tag, 3 | 4 | 5) {
                FormLayoutElementKind::SearchString
            } else {
                FormLayoutElementKind::Unknown
            };
            title_idx = Some(7 + shift);
            (name, kind)
        }
        8 | 10 | 11 | 12 => {
            let (name, shift) = if let Some(n) = name(6) {
                (n, 0usize)
            } else {
                (name(7)?, 1usize)
            };
            let is_tooltip = ends_with_ignore_ascii_case(&name, "РасширеннаяПодсказка")
                || ends_with_ignore_ascii_case(&name, "ExtendedTooltip");
            let kind = if is_tooltip {
                FormLayoutElementKind::ExtendedTooltip
            } else if items.get(5).and_then(|v| v.as_f64()) == Some(1.0) {
                FormLayoutElementKind::Decoration
            } else {
                FormLayoutElementKind::Label
            };
            title_idx = Some(7 + shift);
            (name, kind)
        }
        32 | 33 | 34 | 35 | 37 | 48 => {
            // Field records have several observed layouts: some have the
            // subtype/name starting at index 5, others at index 6, and newer
            // configurations add one property slot (index 6 is `Num` or index
            // 5 is a list) so the name/title/path indices shift by one. Tag 48
            // is another field tag in current 8.3.27 layouts. Detect the slot
            // by the actual text position instead of assuming a fixed index.
            let (name, name_idx) = if let Some(n) = name(5) {
                (n, 5usize)
            } else if let Some(n) = name(6) {
                (n, 6usize)
            } else {
                (name(7)?, 7usize)
            };
            title_idx = match name_idx {
                5 => Some(6),
                6 => Some(9),
                _ => Some(10),
            };
            path_idx = match name_idx {
                5 => None,
                6 => Some(11),
                _ => Some(12),
            };
            (name, FormLayoutElementKind::Field)
        }
        47 | 49 | 50 | 51 | 53 | 54 | 55 | 73 => {
            let (table_name, name_idx) = if let Some(n) = name(5) {
                (n, 5usize)
            } else if let Some(n) = name(6) {
                (n, 6usize)
            } else {
                (name(7)?, 7usize)
            };
            path_idx = Some(name_idx + 6);
            (table_name, FormLayoutElementKind::Table)
        }
        28 | 29 | 30 | 31 => {
            let (name, name_idx) = if let Some(n) = name(5) {
                (n, 5usize)
            } else if let Some(n) = name(6) {
                (n, 6usize)
            } else {
                (name(7)?, 7usize)
            };
            title_idx = Some(name_idx + 1);
            command_idx = Some(name_idx + 3);
            (name, FormLayoutElementKind::Button)
        }
        _ => return None,
    };

    let mut element = FormLayoutElement::new(tag, name);
    element.kind = kind;
    element.title = title_idx.and_then(|idx| items.get(idx).and_then(parse_synonym));
    element.geometry = find_geometry(&items[9.min(items.len())..]);

    match tag {
        32 | 33 | 34 | 35 | 37 => {
            let raw_path = path_idx.and_then(|idx| items.get(idx));
            let data_path = resolve_data_path(raw_path, &element.name, ctx);
            if field_is_boolean(raw_path, data_path.as_deref().unwrap_or(""), ctx) {
                element.kind = FormLayoutElementKind::CheckBox;
            }
            element.data_path = data_path;
        }
        47 | 48 | 49 | 50 | 51 | 53 | 54 | 55 | 73 => {
            let raw_path = path_idx.and_then(|idx| items.get(idx));
            element.data_path = resolve_data_path(raw_path, &element.name, ctx);
            // Tables have no dedicated title slot in the observed layout
            // records; generated layouts store the caption as a direct
            // localized synonym entry (real records keep numeric placeholders).
            if element.title.is_none() {
                if let Some(title) = items
                    .iter()
                    .find_map(synonym_text)
                    .filter(|title| !title.trim().is_empty())
                {
                    element.title = Some(title.to_string());
                }
            }
        }
        28 | 29 | 30 | 31 => {
            if let Some(pos) = command_idx {
                if let Some(reference) = items.get(pos).and_then(|v| v.as_list()) {
                    let ns = reference.get(1).and_then(token);
                    let cmd_id = parse_id(reference.first());
                    if ns == Some(FORM_COMMAND_NAMESPACE) {
                        if let Some(command) = cmds.by_id.get(&cmd_id) {
                            element.command = Some(command.name.clone());
                            if element.title.is_none() {
                                element.title = Some(command.title.clone());
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }

    // A title equal to the element name adds no information for display.
    if element.title.as_deref() == Some(element.name.as_str()) {
        // keep it: it is a real synonym and distinguishes explicit captions
    }
    Some(element)
}

fn extract_module_candidate(s: &str, layout: &mut FormLayout) {
    let trimmed = s.trim_start_matches('\u{feff}').trim_start();
    let looks_bsl = (trimmed.contains("Процедура") || trimmed.contains("Procedure"))
        && (trimmed.contains("КонецПроцедуры")
            || trimmed.contains("EndProcedure")
            || trimmed.starts_with("#Область")
            || trimmed.starts_with("//"))
        || ((trimmed.contains("Функция") || trimmed.contains("Function"))
            && (trimmed.contains("КонецФункции") || trimmed.contains("EndFunction")));
    if looks_bsl && s.len() > layout.module.len() {
        layout.module = trimmed.to_string();
    }
}

fn walk(
    value: &V8Value,
    layout: &mut FormLayout,
    parent: Option<usize>,
    ctx: &AttrContext,
    cmds: &CommandContext,
) {
    match value {
        V8Value::Str(s) | V8Value::Atom(s) => {
            extract_module_candidate(s, layout);
        }
        V8Value::List(items) => {
            if let Some(bindings) = parse_event_record(items) {
                for binding in bindings {
                    push_event_unique(&mut layout.events, binding.clone());
                    if let Some(pidx) = parent {
                        if let Some(element) = layout.elements.get_mut(pidx) {
                            push_event_unique(&mut element.events, binding);
                        }
                    }
                }
                return;
            }
            if let Some(mut element) = parse_element_record(items, ctx, cmds) {
                element.parent = parent;
                let index = layout.elements.len();
                layout.elements.push(element);
                for item in items {
                    walk(item, layout, Some(index), ctx, cmds);
                }
                return;
            }
            for item in items {
                walk(item, layout, parent, ctx, cmds);
            }
        }
        _ => {}
    }
}

/// Cache namespace for decoded form layouts (used by [`parse_form_layout_text_cached`]).
pub const FORM_LAYOUT_CACHE_NAMESPACE: &str = "form_layout";
const FORM_LAYOUT_BINARY_MAGIC: &[u8; 8] = b"R1CFRM01";
const FORM_LAYOUT_BINARY_VERSION: u16 = 8;
const MAX_BINARY_VEC: usize = 4_000_000;
const MAX_FILTER_DEPTH: usize = 64;

struct LayoutWriter {
    buf: Vec<u8>,
}

impl LayoutWriter {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(256),
        }
    }
    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }
    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.buf.extend_from_slice(s.as_bytes());
    }
    fn opt_str(&mut self, s: &Option<String>) {
        match s {
            Some(s) => {
                self.u8(1);
                self.str(s);
            }
            None => self.u8(0),
        }
    }
    fn opt_bool(&mut self, b: Option<bool>) {
        match b {
            None => self.u8(0),
            Some(false) => self.u8(1),
            Some(true) => self.u8(2),
        }
    }
    fn opt_index(&mut self, index: Option<usize>) {
        match index {
            None => self.u8(0),
            Some(index) => {
                self.u8(1);
                self.u64(index as u64);
            }
        }
    }
    fn len(&mut self, len: usize) {
        self.u32(len as u32);
    }
}

struct LayoutReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> LayoutReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }
    fn bytes(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|end| *end <= self.data.len())
            .ok_or_else(|| "truncated form layout cache payload".to_string())?;
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.bytes(1)?[0])
    }
    fn bool(&mut self) -> Result<bool, String> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err("invalid boolean in form layout cache payload".to_string()),
        }
    }
    fn u32(&mut self) -> Result<u32, String> {
        let bytes: [u8; 4] = self.bytes(4)?.try_into().expect("4 bytes");
        Ok(u32::from_le_bytes(bytes))
    }
    fn u64(&mut self) -> Result<u64, String> {
        let bytes: [u8; 8] = self.bytes(8)?.try_into().expect("8 bytes");
        Ok(u64::from_le_bytes(bytes))
    }
    fn i64(&mut self) -> Result<i64, String> {
        let bytes: [u8; 8] = self.bytes(8)?.try_into().expect("8 bytes");
        Ok(i64::from_le_bytes(bytes))
    }
    fn f64(&mut self) -> Result<f64, String> {
        let bytes: [u8; 8] = self.bytes(8)?.try_into().expect("8 bytes");
        Ok(f64::from_le_bytes(bytes))
    }
    fn str(&mut self) -> Result<String, String> {
        let len = self.u32()? as usize;
        let bytes = self.bytes(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_string)
            .map_err(|_| "invalid UTF-8 in form layout cache payload".to_string())
    }
    fn opt_str(&mut self) -> Result<Option<String>, String> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.str()?)),
            _ => Err("invalid option tag in form layout cache payload".to_string()),
        }
    }
    fn opt_bool(&mut self) -> Result<Option<bool>, String> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(false)),
            2 => Ok(Some(true)),
            _ => Err("invalid option tag in form layout cache payload".to_string()),
        }
    }
    fn opt_index(&mut self) -> Result<Option<usize>, String> {
        match self.u8()? {
            0 => Ok(None),
            1 => {
                let value = self.u64()?;
                usize::try_from(value)
                    .map(Some)
                    .map_err(|_| "invalid index in form layout cache payload".to_string())
            }
            _ => Err("invalid option tag in form layout cache payload".to_string()),
        }
    }
    fn len(&mut self) -> Result<usize, String> {
        let len = self.u32()? as usize;
        // Every encoded element consumes at least one byte; reject lengths
        // that could not possibly fit in the remaining payload before
        // reserving memory.
        if len > MAX_BINARY_VEC || len > self.remaining().saturating_add(1) {
            return Err("implausible collection length in form layout cache payload".to_string());
        }
        Ok(len)
    }
}

fn encode_kind(kind: FormLayoutElementKind) -> u8 {
    match kind {
        FormLayoutElementKind::Unknown => 0,
        FormLayoutElementKind::Group => 1,
        FormLayoutElementKind::ButtonGroup => 2,
        FormLayoutElementKind::Pages => 3,
        FormLayoutElementKind::Page => 4,
        FormLayoutElementKind::CommandBar => 5,
        FormLayoutElementKind::ContextMenu => 6,
        FormLayoutElementKind::Button => 7,
        FormLayoutElementKind::Field => 8,
        FormLayoutElementKind::CheckBox => 9,
        FormLayoutElementKind::Label => 10,
        FormLayoutElementKind::Decoration => 11,
        FormLayoutElementKind::Table => 12,
        FormLayoutElementKind::SearchString => 13,
        FormLayoutElementKind::ViewState => 14,
        FormLayoutElementKind::SearchControl => 15,
        FormLayoutElementKind::ExtendedTooltip => 16,
    }
}

fn decode_kind(tag: u8) -> Result<FormLayoutElementKind, String> {
    Ok(match tag {
        0 => FormLayoutElementKind::Unknown,
        1 => FormLayoutElementKind::Group,
        2 => FormLayoutElementKind::ButtonGroup,
        3 => FormLayoutElementKind::Pages,
        4 => FormLayoutElementKind::Page,
        5 => FormLayoutElementKind::CommandBar,
        6 => FormLayoutElementKind::ContextMenu,
        7 => FormLayoutElementKind::Button,
        8 => FormLayoutElementKind::Field,
        9 => FormLayoutElementKind::CheckBox,
        10 => FormLayoutElementKind::Label,
        11 => FormLayoutElementKind::Decoration,
        12 => FormLayoutElementKind::Table,
        13 => FormLayoutElementKind::SearchString,
        14 => FormLayoutElementKind::ViewState,
        15 => FormLayoutElementKind::SearchControl,
        16 => FormLayoutElementKind::ExtendedTooltip,
        _ => return Err("unknown element kind in form layout cache payload".to_string()),
    })
}

fn encode_event(w: &mut LayoutWriter, event: &FormEventBinding) {
    w.str(&event.event);
    w.str(&event.handler_guid);
    w.opt_str(&event.handler_name);
}

fn decode_event(r: &mut LayoutReader<'_>) -> Result<FormEventBinding, String> {
    Ok(FormEventBinding {
        event: r.str()?,
        handler_guid: r.str()?,
        handler_name: r.opt_str()?,
    })
}

fn encode_attribute(w: &mut LayoutWriter, attr: &FormLayoutAttribute) {
    w.i64(attr.id);
    w.str(&attr.name);
    w.opt_str(&attr.title);
    w.opt_str(&attr.ty_hint);
    w.bool(attr.main);
    w.len(attr.columns.len());
    for column in &attr.columns {
        encode_attribute(w, column);
    }
}

fn decode_attribute(r: &mut LayoutReader<'_>) -> Result<FormLayoutAttribute, String> {
    let id = r.i64()?;
    let name = r.str()?;
    let title = r.opt_str()?;
    let ty_hint = r.opt_str()?;
    let main = r.bool()?;
    let count = r.len()?;
    let mut columns = Vec::with_capacity(count);
    for _ in 0..count {
        columns.push(decode_attribute(r)?);
    }
    Ok(FormLayoutAttribute {
        id,
        name,
        title,
        ty_hint,
        main,
        columns,
    })
}

fn encode_value(w: &mut LayoutWriter, value: &FormLayoutAppearanceValue) {
    w.str(&value.value_type);
    w.str(&value.text);
    w.len(value.attrs.len());
    for (key, val) in &value.attrs {
        w.str(key);
        w.str(val);
    }
}

fn decode_value(r: &mut LayoutReader<'_>) -> Result<FormLayoutAppearanceValue, String> {
    let value_type = r.str()?;
    let text = r.str()?;
    let count = r.len()?;
    let mut attrs = Vec::with_capacity(count);
    for _ in 0..count {
        attrs.push((r.str()?, r.str()?));
    }
    Ok(FormLayoutAppearanceValue {
        value_type,
        text,
        attrs,
    })
}

fn encode_filter(w: &mut LayoutWriter, filter: &FormLayoutFilter) {
    match filter {
        FormLayoutFilter::Comparison(comparison) => {
            w.u8(0);
            w.str(&comparison.left);
            w.str(&comparison.comparison);
            w.len(comparison.rights.len());
            for right in &comparison.rights {
                encode_value(w, right);
            }
        }
        FormLayoutFilter::And(items) => {
            w.u8(1);
            w.len(items.len());
            for item in items {
                encode_filter(w, item);
            }
        }
        FormLayoutFilter::Or(items) => {
            w.u8(2);
            w.len(items.len());
            for item in items {
                encode_filter(w, item);
            }
        }
        FormLayoutFilter::Not(inner) => {
            w.u8(3);
            encode_filter(w, inner);
        }
    }
}

fn decode_filter(r: &mut LayoutReader<'_>, depth: usize) -> Result<FormLayoutFilter, String> {
    if depth > MAX_FILTER_DEPTH {
        return Err("form layout filter nesting too deep in cache payload".to_string());
    }
    let tag = r.u8()?;
    match tag {
        0 => {
            let left = r.str()?;
            let comparison = r.str()?;
            let count = r.len()?;
            let mut rights = Vec::with_capacity(count);
            for _ in 0..count {
                rights.push(decode_value(r)?);
            }
            Ok(FormLayoutFilter::Comparison(FormLayoutComparison {
                left,
                comparison,
                rights,
            }))
        }
        1 | 2 => {
            let count = r.len()?;
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(decode_filter(r, depth + 1)?);
            }
            if tag == 1 {
                Ok(FormLayoutFilter::And(items))
            } else {
                Ok(FormLayoutFilter::Or(items))
            }
        }
        3 => Ok(FormLayoutFilter::Not(Box::new(decode_filter(r, depth + 1)?))),
        _ => Err("unknown filter tag in form layout cache payload".to_string()),
    }
}

impl FormLayout {
    /// Compact versioned binary encoding used by the disk cache.
    pub fn encode_binary(&self) -> Vec<u8> {
        let mut w = LayoutWriter::new();
        w.buf.extend_from_slice(FORM_LAYOUT_BINARY_MAGIC);
        w.u32(FORM_LAYOUT_BINARY_VERSION as u32);
        w.opt_str(&self.title);
        w.len(self.attributes.len());
        for attr in &self.attributes {
            encode_attribute(&mut w, attr);
        }
        w.len(self.commands.len());
        for command in &self.commands {
            w.i64(command.id);
            w.str(&command.name);
            w.str(&command.title);
            w.opt_str(&command.tooltip);
            w.opt_str(&command.action);
            w.opt_bool(command.visible);
            w.opt_bool(command.enabled);
        }
        w.len(self.parameters.len());
        for parameter in &self.parameters {
            w.str(&parameter.name);
            w.opt_str(&parameter.title);
            w.opt_str(&parameter.ty_hint);
        }
        w.len(self.elements.len());
        for element in &self.elements {
            w.i64(element.tag);
            w.str(&element.name);
            match element.geometry {
                Some((x, y, width, height)) => {
                    w.u8(1);
                    w.f64(x);
                    w.f64(y);
                    w.f64(width);
                    w.f64(height);
                }
                None => w.u8(0),
            }
            w.opt_index(element.parent);
            w.u8(encode_kind(element.kind));
            w.opt_str(&element.title);
            w.opt_str(&element.data_path);
            w.opt_bool(element.visible);
            w.opt_bool(element.enabled);
            w.opt_str(&element.command);
            w.len(element.events.len());
            for event in &element.events {
                encode_event(&mut w, event);
            }
        }
        w.len(self.events.len());
        for event in &self.events {
            encode_event(&mut w, event);
        }
        w.str(&self.module);
        w.len(self.conditional_appearance.len());
        for rule in &self.conditional_appearance {
            w.str(&rule.presentation);
            w.bool(rule.enabled);
            w.len(rule.selection.len());
            for item in &rule.selection {
                w.str(item);
            }
            match &rule.filter {
                Some(filter) => {
                    w.u8(1);
                    encode_filter(&mut w, filter);
                }
                None => w.u8(0),
            }
            w.len(rule.appearance.len());
            for param in &rule.appearance {
                w.str(&param.parameter);
                encode_value(&mut w, &param.value);
                w.bool(param.enabled);
            }
        }
        w.buf.shrink_to_fit();
        w.buf
    }

    /// Decodes [`Self::encode_binary`]; malformed/truncated payloads return an
    /// error and never panic.
    pub fn decode_binary(bytes: &[u8]) -> Result<FormLayout, String> {
        let mut r = LayoutReader::new(bytes);
        if r.bytes(FORM_LAYOUT_BINARY_MAGIC.len())? != FORM_LAYOUT_BINARY_MAGIC {
            return Err("bad form layout cache magic".to_string());
        }
        let version = r.u32()?;
        if version != FORM_LAYOUT_BINARY_VERSION as u32 {
            return Err(format!("unsupported form layout cache version {}", version));
        }
        let title = r.opt_str()?;
        let attr_count = r.len()?;
        let mut attributes = Vec::with_capacity(attr_count);
        for _ in 0..attr_count {
            attributes.push(decode_attribute(&mut r)?);
        }
        let command_count = r.len()?;
        let mut commands = Vec::with_capacity(command_count);
        for _ in 0..command_count {
            commands.push(FormLayoutCommand {
                id: r.i64()?,
                name: r.str()?,
                title: r.str()?,
                tooltip: r.opt_str()?,
                action: r.opt_str()?,
                visible: r.opt_bool()?,
                enabled: r.opt_bool()?,
            });
        }
        let parameter_count = r.len()?;
        let mut parameters = Vec::with_capacity(parameter_count);
        for _ in 0..parameter_count {
            parameters.push(FormLayoutParameter {
                name: r.str()?,
                title: r.opt_str()?,
                ty_hint: r.opt_str()?,
            });
        }
        let element_count = r.len()?;
        let mut elements = Vec::with_capacity(element_count);
        for _ in 0..element_count {
            let tag = r.i64()?;
            let name = r.str()?;
            let geometry = match r.u8()? {
                0 => None,
                1 => {
                    let x = r.f64()?;
                    let y = r.f64()?;
                    let width = r.f64()?;
                    let height = r.f64()?;
                    Some((x, y, width, height))
                }
                _ => return Err("invalid geometry tag in form layout cache payload".to_string()),
            };
            let parent = r.opt_index()?;
            let kind = decode_kind(r.u8()?)?;
            let title = r.opt_str()?;
            let data_path = r.opt_str()?;
            let visible = r.opt_bool()?;
            let enabled = r.opt_bool()?;
            let command = r.opt_str()?;
            let event_count = r.len()?;
            let mut events = Vec::with_capacity(event_count);
            for _ in 0..event_count {
                events.push(decode_event(&mut r)?);
            }
            elements.push(FormLayoutElement {
                tag,
                name,
                geometry,
                parent,
                kind,
                title,
                data_path,
                visible,
                enabled,
                command,
                events,
            });
        }
        let event_count = r.len()?;
        let mut events = Vec::with_capacity(event_count);
        for _ in 0..event_count {
            events.push(decode_event(&mut r)?);
        }
        let module = r.str()?;
        let rule_count = r.len()?;
        let mut conditional_appearance = Vec::with_capacity(rule_count);
        for _ in 0..rule_count {
            let presentation = r.str()?;
            let enabled = r.bool()?;
            let selection_count = r.len()?;
            let mut selection = Vec::with_capacity(selection_count);
            for _ in 0..selection_count {
                selection.push(r.str()?);
            }
            let filter = match r.u8()? {
                0 => None,
                1 => Some(decode_filter(&mut r, 0)?),
                _ => return Err("invalid filter tag in form layout cache payload".to_string()),
            };
            let appearance_count = r.len()?;
            let mut appearance = Vec::with_capacity(appearance_count);
            for _ in 0..appearance_count {
                appearance.push(FormLayoutAppearanceParam {
                    parameter: r.str()?,
                    value: decode_value(&mut r)?,
                    enabled: r.bool()?,
                });
            }
            conditional_appearance.push(FormLayoutAppearanceRule {
                presentation,
                enabled,
                selection,
                filter,
                appearance,
            });
        }
        if r.remaining() != 0 {
            return Err("trailing bytes in form layout cache payload".to_string());
        }
        Ok(FormLayout {
            title,
            attributes,
            commands,
            parameters,
            elements,
            events,
            module,
            conditional_appearance,
        })
    }
}

/// Parse a V8 layout text through [`crate::core::cache::Cache`], avoiding the
/// expensive V8 tree parse on a cache hit. Cache write failures and corrupt
/// entries are ignored (the parsed result is always returned).
///
/// Loader hook: call this from the CONFIG `.0` form-layout path with a key
/// derived from the entry name/GUID and a [`crate::core::cache::SourceFingerprint`]
/// built from the raw compressed entry bytes.
pub fn parse_form_layout_text_cached(
    cache: &crate::core::cache::Cache,
    namespace: &str,
    key: &str,
    source: &crate::core::cache::SourceFingerprint,
    text: &str,
) -> Result<FormLayout, String> {
    if let Some(bytes) = cache.get(namespace, key, source) {
        if let Ok(layout) = FormLayout::decode_binary(&bytes) {
            return Ok(layout);
        }
    }
    let layout = parse_form_layout_text(text)?;
    let bytes = layout.encode_binary();
    let _ = cache.put(namespace, key, source, &bytes);
    Ok(layout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_element_event_and_module_from_layout() {
        let text = r#"{3,
            {49,0,0,0,0,1,0,0,00000000-0000-0000-0000-000000000000,0,
                {1,1,{"ru","Форма"}},0,0,1,0,1,0,3,0,
                {4,3ccc650e-f631-4cae-8e33-3eaac610b5f9,"ПриОткрытии",52dbb775-1631-4fd5-8c55-c0f5e0b3b3a4},
                {29,{7,"02023637-7868-4a5f-8576-835a76e0c9ba"},0,0,0,"КомандаПоиск",
                    {1,0},1,{1,"409b9a53-7f7e-4178-86c1-33176c7c7a7a"},{0},2,1,0,0,2,2,
                    {0,0,0,0},{10,20,300,40}},
                "// Модуль
Процедура ПриОткрытии(Отказ)
КонецПроцедуры"
            },
            "", 0, {0,0}, {0,0}
        }"#;
        let layout = parse_form_layout_text(text).expect("layout");
        assert_eq!(layout.title.as_deref(), Some("Форма"));
        assert!(!layout.elements.is_empty());
        let button = layout
            .elements
            .iter()
            .find(|e| e.name == "КомандаПоиск")
            .expect("button");
        assert_eq!(button.tag, 29);
        assert_eq!(button.kind, FormLayoutElementKind::Button);
        assert_eq!(button.geometry, Some((10.0, 20.0, 300.0, 40.0)));
        assert!(layout
            .events
            .iter()
            .any(|e| e.event == "ПриОткрытии" && e.handler_guid.starts_with("52dbb775")));
        assert!(layout.module.contains("Процедура ПриОткрытии"));
        let resolved = layout.resolved_events();
        assert!(resolved
            .iter()
            .any(|(e, h)| e == "ПриОткрытии" && h == "ПриОткрытии"));
        let procs = layout.module_procedures();
        assert!(procs.iter().any(|p| p.name == "ПриОткрытии" && !p.is_function));
    }

    #[test]
    fn computes_auto_layout_geometry_for_elements_without_coordinates() {
        let text = r#"{3,{49,0,0,0,0,1,0,0,00000000-0000-0000-0000-000000000000,0,
            {1,1,{"ru","Форма"}},0,0,1,0,1,0,3,0,
            {22,0,0,0,0,0,"ГруппаКнопок1",{1,0},1,{0},{0},2,1},
            {29,0,0,0,0,"Команда1",{1,0},1,{0},{0},2,1},
            {29,0,0,0,0,"Команда2",{1,0},1,{0},{0},2,1}
        }}"#;
        let mut layout = parse_form_layout_text(text).expect("layout");
        assert!(layout.elements.iter().all(|e| e.geometry.is_none()));
        layout.compute_auto_geometry(400.0, 600.0);
        assert!(layout.elements.iter().all(|e| e.geometry.is_some()));
        let group = &layout.elements[0];
        assert_eq!(group.name, "ГруппаКнопок1");
        assert_eq!(group.geometry, Some((8.0, 8.0, 384.0, 24.0)));
        let b1 = &layout.elements[1];
        assert_eq!(b1.geometry, Some((8.0, 36.0, 96.0, 24.0)));
        let b2 = &layout.elements[2];
        assert_eq!(b2.geometry, Some((108.0, 36.0, 96.0, 24.0)));
    }

    #[test]
    fn auto_layout_places_nested_group_children_inside_parent() {
        let text = r#"{3,{22,0,0,0,0,0,"Группа",{1,0},1,{0},{0},2,1,
            {22,0,0,0,0,0,"Вложенная",{1,0},1,{0},{0},2,1}}}"#;
        let mut layout = parse_form_layout_text(text).expect("layout");
        assert_eq!(layout.elements.len(), 2);
        assert_eq!(layout.elements[0].name, "Группа");
        assert_eq!(layout.elements[1].name, "Вложенная");
        assert_eq!(layout.elements[1].parent, Some(0));
        layout.compute_auto_geometry(400.0, 600.0);
        let outer = layout.elements[0].geometry.unwrap();
        let inner = layout.elements[1].geometry.unwrap();
        assert_eq!((outer.0, outer.1, outer.2), (8.0, 8.0, 384.0));
        assert!(outer.3 > 24.0, "group must grow around its children");
        assert_eq!((inner.0, inner.1, inner.2, inner.3), (16.0, 16.0, 368.0, 24.0));
        assert!(inner.1 >= outer.1 && inner.1 + inner.3 <= outer.1 + outer.3);
    }

    #[test]
    fn event_handler_dictionary_is_not_parsed_as_form_commands() {
        let text = r#"{3,{49,0,0,0,0,1,0,0,00000000-0000-0000-0000-000000000000,0,
            {8,047d4d09-961c-4bdc-8519-eef10674c35b,"ПослеЗаписи",
             213d1900-dcad-4616-9f20-3f077156a40f,"ПослеЗаписиНаСервере",
             390d5e4b-e732-4c88-8748-9e211a416984,"ПриЧтенииНаСервере",1,0,
             047d4d09-961c-4bdc-8519-eef10674c35b,0,1}}}"#;
        let layout = parse_form_layout_text(text).expect("layout");
        assert!(
            layout.commands.is_empty(),
            "event dictionary must not create commands: {:?}",
            layout.commands
        );
    }

    #[test]
    fn parses_real_style_attributes_commands_events_and_elements() {
        // Shape mirrors a real UAT/BP managed form layout (tag 4 UAT schema).
        let text = r##"{4,
                    {50,0,0,0,0,1,0,0,00000000-0000-0000-0000-000000000000,1,
                        {1,0},0,0,1,1,1,0,1,0,{0,1,0},{0},1,
                        {4,213d1900-dcad-4616-9f20-3f077156a40f,"ПослеЗаписиНаСервере",
                         3699f6a3-9a2a-4c82-a775-6ff4824a08ca,"ОбработкаОповещения",1,0,
                         213d1900-dcad-4616-9f20-3f077156a40f,0,1,
                         3699f6a3-9a2a-4c82-a775-6ff4824a08ca,0,1},
                        {0},1,
                        {22,{-1,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,9,"ФормаКоманднаяПанель",
                            {1,0},{1,0},0,1,0,0,0,2,2,{3,4,{0}},{7,3,0,1,100},{0,0,0},1,{0,0,0},0,1,0,0,0,3,3,0},
                        2,"cd5394d0-7dda-4b56-8927-93ccbe967a01",
                        {22,{25,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,5,"ГруппаШапка",
                            {1,1,{"ru","Шапка документа"}},{1,0},0,1,0,0,0,2,2,{3,4,{0}},{7,3,0,1,100},{0,0,0},1,
                            {37,{50,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,1,"ПричинаОтклонения",0,0,{1,0},{1,0},
                                {1,{7}},{0},1,0,2,0,2,{1,0},{1,0},1,1,0,3,0,3,1,3,0,
                                {4,0,{0},"",-1,-1,1,0,""},
                                {3,4,{0}},{7,3,0,1,100},{0,0,0},1,{0,1,0},0,["Pattern"],
                                {22,{51,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,8,"ПричинаОтклоненияКонтекстноеМеню",
                                    {1,0},{1,0},0,1,0,0,0,2,2,{3,4,{0}},{7,3,0,1,100},{0,0,0},1,{1,1},0,1,0,0,0,3,3,0}},
                            {31,{255,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,"ОтправитьПовторно",{1,0},1,
                                {6,409b9a53-7f7e-4178-86c1-33176c7c7a7a},{0},3,0,0,0,2,2,0,0,0,
                                {3,4,{0}},{3,4,{0}},{3,4,{0}},{7,3,0,1,100},{0,0,0},0,
                                {4,0,{0},"",-1,-1,1,0,""},1,["Pattern"],"",2,0,1,
                                {12,{256,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,0,"ОтправитьПовторноРасширеннаяПодсказка",
                                    {1,0},{1,0},1,0,0,2,2,{3,4,{0}},{7,3,0,1,100},{0,0,0},1,
                                    {5,0,0,3,0,{0,1,0},{3,4,{0}},{3,4,{0}},{3,0,{0},0,1,0,"48312c09-257f-4b29-b280-284dd89efc1e"}},
                                    0,1,2,{1,{1,0},0},0,0,1,0,0,1,0,3,3,0,0},
                                ["U"],1},
                            {55,{33,02023637-7868-4a5f-8576-835a76e0c9ba},0,1,0,"Подписи",0,0,1,{1,0},{1,0},
                                {1,[10]},0,1,0,0,0,0,0,0,0,0,0,0,1,0,1,1,0,1,2,0,1,1,0,0,1,0,2,0,0,1,1,
                                {1,{10000000}},{4,0,{0},"",-1,-1,1,0,""},{3,4,{0}},{3,4,{0}},{3,4,{0}},
                                {7,3,0,1,100},{3,4,{0}},{7,3,0,1,100},{0,0,0},1,0,9,5,
                                {37,{46,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,1,"ПодписиВладелец",1,0,
                                    {1,1,{"ru","Владелец"}},{1,0},{2,{10},{1}},{0},1,0,2,0,2,{1,0},{1,0},1,1,0,3,0,3,1,3,0,
                                    {4,0,{0},"",-1,-1,1,0,""},{3,4,{0}},{7,3,0,1,100},{0,0,0},1,{0,1,0},0,["Pattern"]},
                                {37,{47,02023637-7868-4a5f-8576-835a76e0c9ba},0,0,0,1,"ПодписиОтсутствует",1,0,
                                    {1,1,{"ru","Отсутствует"}},{1,0},{2,{10},{2}},{0},1,0,2,0,2,{1,0},{1,0},1,1,0,3,0,3,1,3,0,
                                    {4,0,{0},"",-1,-1,1,0,""},{3,4,{0}},{7,3,0,1,100},{0,0,0},1,{0,1,0},0,["Pattern"]},
                                1,{3,1282f000-23b6-4887-87f4-9e8e79db3d32,"ПодписиВыбор",1,0},0,0,1,0,3,3,0},
                            1,"3d3cb80c-508b-41fa-8a18-680cdf5f1712",
                            {50,0}},
                        1},
                        "",
                        {4,3,
                            {9,{7},0,"ПричинаОтклонения",{1,1,{"ru","Причина отклонения"}},{"Pattern",{"S"}},
                                {0,0},{0,0},{0,0},{0,0},0,0,0,0,{0,0},{0,0}},
                            {9,{10},0,"Подписи",{1,1,{"ru","Подписи"}},{"Pattern",{"#",acf6192e-81ca-46ef-93a6-5a6968b78663}},
                                {0,0},{0,0},{0,0},{0,0},1,0,0,2,
                                {5,1,0,"Владелец",{1,1,{"ru","Владелец"}},{"Pattern",{"S"}},{0,0},{0,0},{0,0},0},
                                {5,2,0,"ОтсутствуетВСписке",{1,1,{"ru","Отсутствует в списке"}},{"Pattern",{"B"}},{0,0},{0,0},{0,0},0},
                                {0,0},{0,0}},
                            {9,{12},0,"Объект",{1,1,{"ru","Объект"}},{"Pattern",{"#",874d34da-1b74-4156-9dd4-fc4d0485b7fd}},
                                {0,0},{0,0},{0,0},{0,0},1,0,0,0,{0,0},{0,0}}},
                        {0,1,{0,"ЭлектронныйДокумент",{"Pattern",{"#",1d00c8ce-2f7a-4493-bf4c-760c5213a711}},0}},
                        {0,2,
                            {9,{6,409b9a53-7f7e-4178-86c1-33176c7c7a7a},"ОтправитьПовторно",{1,1,{"ru","Отправить повторно"}},
                                {1,1,{"ru","Повторить отправку"}},{0,0},{0,0,0},
                                {4,1,[0,guid],-1,-1,1,0,""},"ОтправитьПовторно",2,0,0,{0,0},1,0,1,0,0,1},
                            {9,{7,409b9a53-7f7e-4178-86c1-33176c7c7a7a},"Подписать",{1,1,{"ru","Подписать"}},
                                {1,0},{0,0},{0,0,0},{4,0,[0],-1,-1,1,0,""},"Подписать",2,0,0,{0,0},1,0,1,0,0,1}},
                        {0,0},0,0}"##;
        let layout = parse_form_layout_text(text).expect("real-style layout");
        assert_eq!(layout.attributes.len(), 3);
        let list_attr = layout
            .attributes
            .iter()
            .find(|a| a.name == "Подписи")
            .expect("tabular attr");
        assert!(list_attr.main);
        assert_eq!(list_attr.ty_hint.as_deref(), Some("#acf6192e-81ca-46ef-93a6-5a6968b78663"));
        assert_eq!(list_attr.title.as_deref(), Some("Подписи"));
        assert_eq!(list_attr.columns.len(), 2);
        assert_eq!(list_attr.columns[0].name, "Владелец");
        assert_eq!(list_attr.columns[1].title.as_deref(), Some("Отсутствует в списке"));
        assert_eq!(list_attr.columns[1].ty_hint.as_deref(), Some("Boolean"));

        let reason_attr = layout
            .attributes
            .iter()
            .find(|a| a.name == "ПричинаОтклонения")
            .unwrap();
        assert!(!reason_attr.main);
        assert_eq!(reason_attr.title.as_deref(), Some("Причина отклонения"));
        assert_eq!(reason_attr.ty_hint.as_deref(), Some("String"));

        assert_eq!(layout.parameters.len(), 1);
        assert_eq!(layout.parameters[0].name, "ЭлектронныйДокумент");

        assert_eq!(layout.commands.len(), 2);
        assert_eq!(layout.commands[0].name, "ОтправитьПовторно");
        assert_eq!(layout.commands[0].title, "Отправить повторно");
        assert_eq!(layout.commands[0].action.as_deref(), Some("ОтправитьПовторно"));
        assert_eq!(layout.commands[1].name, "Подписать");

        let group = layout
            .elements
            .iter()
            .find(|e| e.name == "ГруппаШапка")
            .expect("group");
        assert_eq!(group.kind, FormLayoutElementKind::Group);
        assert_eq!(group.title.as_deref(), Some("Шапка документа"));
        let group_index = layout
            .elements
            .iter()
            .position(|e| e.name == "ГруппаШапка")
            .unwrap();

        let field = layout
            .elements
            .iter()
            .find(|e| e.name == "ПричинаОтклонения")
            .expect("field");
        assert_eq!(field.kind, FormLayoutElementKind::Field);
        assert_eq!(field.parent, Some(group_index));
        assert_eq!(field.data_path.as_deref(), Some("ПричинаОтклонения"));
        assert_eq!(field.title, None);

        let menu = layout
            .elements
            .iter()
            .find(|e| e.name == "ПричинаОтклоненияКонтекстноеМеню")
            .expect("context menu");
        assert_eq!(menu.kind, FormLayoutElementKind::ContextMenu);
        assert_eq!(menu.parent, Some(layout.elements.iter().position(|e| e.name == "ПричинаОтклонения").unwrap()));

        let button = layout
            .elements
            .iter()
            .find(|e| e.name == "ОтправитьПовторно" && e.kind == FormLayoutElementKind::Button)
            .expect("button");
        assert_eq!(button.command.as_deref(), Some("ОтправитьПовторно"));
        assert_eq!(button.title.as_deref(), Some("Отправить повторно"));

        let tooltip = layout
            .elements
            .iter()
            .find(|e| e.name == "ОтправитьПовторноРасширеннаяПодсказка")
            .expect("tooltip");
        assert_eq!(tooltip.kind, FormLayoutElementKind::ExtendedTooltip);
        assert!(!tooltip.kind.is_visual());

        let table = layout
            .elements
            .iter()
            .find(|e| e.name == "Подписи")
            .expect("table");
        assert_eq!(table.kind, FormLayoutElementKind::Table);
        assert_eq!(table.data_path.as_deref(), Some("Подписи"));
        let table_index = layout.elements.iter().position(|e| e.name == "Подписи").unwrap();
        let columns: Vec<&FormLayoutElement> = layout
            .elements
            .iter()
            .filter(|e| e.parent == Some(table_index))
            .collect();
        assert_eq!(columns.len(), 2);
        assert_eq!(columns[0].name, "ПодписиВладелец");
        assert_eq!(columns[0].title.as_deref(), Some("Владелец"));
        assert_eq!(columns[0].data_path.as_deref(), Some("Подписи.Владелец"));
        assert_eq!(columns[1].kind, FormLayoutElementKind::CheckBox);
        assert!(table
            .events
            .iter()
            .any(|e| e.event == "ПодписиВыбор"));

        assert_eq!(layout.events.len(), 3);
        assert!(layout
            .events
            .iter()
            .any(|e| e.event == "ПослеЗаписиНаСервере"
                && e.handler_guid.starts_with("213d1900")));
        assert!(layout
            .events
            .iter()
            .any(|e| e.event == "ОбработкаОповещения"
                && e.handler_name.as_deref() == Some("ОбработкаОповещения")));
        assert!(layout.events.iter().any(|e| e.event == "ПодписиВыбор"));
    }

    #[test]
    fn parses_legacy_bp_element_tags() {
        let ctx = AttrContext::default();
        let cmds = CommandContext::default();
        let parse_one = |text: &str| {
            let value = parse_v8_json(text).expect("v8");
            parse_element_record(value.as_list().unwrap(), &ctx, &cmds).expect("element")
        };
        let group = parse_one(
            r##"{17,{0},0,0,0,7,"Navigator",{1,0},{1,0},0,1,0}"##,
        );
        assert_eq!(group.kind, FormLayoutElementKind::Group);
        assert_eq!(group.name, "Navigator");

        let field = parse_one(
            r##"{32,{1,"02023637-7868-4a5f-8576-835a76e0c9ba"},0,0,0,2,"Код",1,0,{1,0},{1,0},{2,{1},{-2}},{0},1}"##,
        );
        assert_eq!(field.kind, FormLayoutElementKind::Field);
        assert_eq!(field.name, "Код");
        assert_eq!(field.data_path.as_deref(), Some("Код"));

        let table = parse_one(
            r##"{47,{3,"02023637-7868-4a5f-8576-835a76e0c9ba"},0,0,0,"СтатьиЗатрат",0,0,1,{1,0},{1,0},{2,{1},{0,"451ee08f-50b2-4508-a936-e567c8ed252d"}},{0}}"##,
        );
        assert_eq!(table.kind, FormLayoutElementKind::Table);
        assert_eq!(table.data_path.as_deref(), Some("СтатьиЗатрат"));

        let search = parse_one(
            r##"{3,{17,"02023637-7868-4a5f-8576-835a76e0c9ba"},0,0,0,0,"СтатьиЗатратСтрокаПоиска",{1,0},{1,0},1,1,0}"##,
        );
        assert_eq!(search.kind, FormLayoutElementKind::SearchString);
        assert_eq!(search.name, "СтатьиЗатратСтрокаПоиска");

        let tooltip = parse_one(
            r##"{8,{0},0,0,0,0,"NavigatorРасширеннаяПодсказка",{1,0},{1,0},1,0,0}"##,
        );
        assert_eq!(tooltip.kind, FormLayoutElementKind::ExtendedTooltip);
        assert!(!tooltip.kind.is_visual());
    }

    #[test]
    fn extracts_conditional_appearance_rules_from_base64_settings_xml() {
        const B64: &str = "PD94bWwgdmVyc2lvbj0iMS4wIiBlbmNvZGluZz0iVVRGLTgiPz4KPFNldHRpbmdzIHhtbG5zPSJodHRwOi8vdjguMWMucnUvOC4xL2RhdGEtY29tcG9zaXRpb24tc3lzdGVtL3NldHRpbmdzIiB4bWxuczpkY3Njb3I9Imh0dHA6Ly92OC4xYy5ydS84LjEvZGF0YS1jb21wb3NpdGlvbi1zeXN0ZW0vY29yZSIgeG1sbnM6djg9Imh0dHA6Ly92OC4xYy5ydS84LjEvZGF0YS9jb3JlIiB4bWxuczp2OHVpPSJodHRwOi8vdjguMWMucnUvOC4xL2RhdGEvdWkiIHhtbG5zOnhzPSJodHRwOi8vd3d3LnczLm9yZy8yMDAxL1hNTFNjaGVtYSIgeG1sbnM6eHNpPSJodHRwOi8vd3d3LnczLm9yZy8yMDAxL1hNTFNjaGVtYS1pbnN0YW5jZSI+Cjxjb25kaXRpb25hbEFwcGVhcmFuY2U+CjxpdGVtPgo8c2VsZWN0aW9uPjxpdGVtPjxmaWVsZD7QodC/0LjRgdC+0LrQndC+0LzQtdGAPC9maWVsZD48L2l0ZW0+PGl0ZW0+PGZpZWxkPtCh0L/QuNGB0L7QutCh0YLQsNGC0YPRgTwvZmllbGQ+PC9pdGVtPjwvc2VsZWN0aW9uPgo8ZmlsdGVyPjxpdGVtIHhzaTp0eXBlPSJGaWx0ZXJJdGVtR3JvdXAiPjxncm91cFR5cGU+QW5kR3JvdXA8L2dyb3VwVHlwZT4KPGl0ZW0geHNpOnR5cGU9IkZpbHRlckl0ZW1Db21wYXJpc29uIj48bGVmdCB4c2k6dHlwZT0iZGNzY29yOkZpZWxkIj7QodC/0LjRgdC+0Lou0KHRgtCw0YLRg9GBPC9sZWZ0Pjxjb21wYXJpc29uVHlwZT5Ob3RFcXVhbDwvY29tcGFyaXNvblR5cGU+PHJpZ2h0IHhzaTp0eXBlPSJkY3Njb3I6RGVzaWduVGltZVZhbHVlIj7Qn9C10YDQtdGH0LjRgdC70LXQvdC40LUu0KHRgtCw0YLRg9GB0Ysu0JfQsNC60YDRi9GCPC9yaWdodD48L2l0ZW0+CjxpdGVtIHhzaTp0eXBlPSJGaWx0ZXJJdGVtQ29tcGFyaXNvbiI+PGxlZnQgeHNpOnR5cGU9ImRjc2NvcjpGaWVsZCI+0KHQv9C40YHQvtC6LtCh0YPQvNC80LA8L2xlZnQ+PGNvbXBhcmlzb25UeXBlPkluTGlzdDwvY29tcGFyaXNvblR5cGU+PHJpZ2h0IHhzaTp0eXBlPSJ4czpkZWNpbWFsIj4wPC9yaWdodD48cmlnaHQgeHNpOnR5cGU9InhzOmRlY2ltYWwiPjEwPC9yaWdodD48L2l0ZW0+CjxpdGVtIHhzaTp0eXBlPSJGaWx0ZXJJdGVtR3JvdXAiPjxncm91cFR5cGU+T3JHcm91cDwvZ3JvdXBUeXBlPgo8aXRlbSB4c2k6dHlwZT0iRmlsdGVySXRlbUNvbXBhcmlzb24iPjxsZWZ0IHhzaTp0eXBlPSJkY3Njb3I6RmllbGQiPtCh0L/QuNGB0L7Qui7QlNCw0YLQsDwvbGVmdD48Y29tcGFyaXNvblR5cGU+Tm90RmlsbGVkPC9jb21wYXJpc29uVHlwZT48L2l0ZW0+CjxpdGVtIHhzaTp0eXBlPSJGaWx0ZXJJdGVtR3JvdXAiPjxncm91cFR5cGU+Tm90R3JvdXA8L2dyb3VwVHlwZT48aXRlbSB4c2k6dHlwZT0iRmlsdGVySXRlbUNvbXBhcmlzb24iPjxsZWZ0IHhzaTp0eXBlPSJkY3Njb3I6RmllbGQiPtCh0L/QuNGB0L7Qui7QpNC70LDQszwvbGVmdD48Y29tcGFyaXNvblR5cGU+RXF1YWw8L2NvbXBhcmlzb25UeXBlPjxyaWdodCB4c2k6dHlwZT0ieHM6Ym9vbGVhbiI+dHJ1ZTwvcmlnaHQ+PC9pdGVtPjwvaXRlbT4KPC9pdGVtPgo8L2l0ZW0+CjwvZmlsdGVyPgo8YXBwZWFyYW5jZT4KPGRjc2NvcjppdGVtIHhzaTp0eXBlPSJTZXR0aW5nc1BhcmFtZXRlclZhbHVlIj48ZGNzY29yOnBhcmFtZXRlcj7QptCy0LXRgtCk0L7QvdCwPC9kY3Njb3I6cGFyYW1ldGVyPjxkY3Njb3I6dmFsdWUgeHNpOnR5cGU9InY4dWk6Q29sb3IiPiNGRkY4Q0I8L2Rjc2Nvcjp2YWx1ZT48L2Rjc2NvcjppdGVtPgo8ZGNzY29yOml0ZW0geHNpOnR5cGU9IlNldHRpbmdzUGFyYW1ldGVyVmFsdWUiPjxkY3Njb3I6cGFyYW1ldGVyPtCm0LLQtdGC0KLQtdC60YHRgtCwPC9kY3Njb3I6cGFyYW1ldGVyPjxkY3Njb3I6dmFsdWUgeHNpOnR5cGU9InY4dWk6Q29sb3IiPndlYjpEYXJrR3JlZW48L2Rjc2Nvcjp2YWx1ZT48L2Rjc2NvcjppdGVtPgo8ZGNzY29yOml0ZW0geHNpOnR5cGU9IlNldHRpbmdzUGFyYW1ldGVyVmFsdWUiPjxkY3Njb3I6cGFyYW1ldGVyPtCS0LjQtNC40LzQvtGB0YLRjDwvZGNzY29yOnBhcmFtZXRlcj48ZGNzY29yOnZhbHVlIHhzaTp0eXBlPSJ4czpib29sZWFuIj5mYWxzZTwvZGNzY29yOnZhbHVlPjwvZGNzY29yOml0ZW0+CjxkY3Njb3I6aXRlbSB4c2k6dHlwZT0iU2V0dGluZ3NQYXJhbWV0ZXJWYWx1ZSI+PGRjc2NvcjpwYXJhbWV0ZXI+0KLQvtC70YzQutC+0J/RgNC+0YHQvNC+0YLRgDwvZGNzY29yOnBhcmFtZXRlcj48ZGNzY29yOnZhbHVlIHhzaTp0eXBlPSJ4czpib29sZWFuIj50cnVlPC9kY3Njb3I6dmFsdWU+PC9kY3Njb3I6aXRlbT4KPGRjc2NvcjppdGVtIHhzaTp0eXBlPSJTZXR0aW5nc1BhcmFtZXRlclZhbHVlIj48ZGNzY29yOnBhcmFtZXRlcj7QqNGA0LjRhNGCPC9kY3Njb3I6cGFyYW1ldGVyPjxkY3Njb3I6dmFsdWUgeHNpOnR5cGU9InY4dWk6Rm9udCIgcmVmPSJzeXM6RGVmYXVsdEdVSUZvbnQiIGJvbGQ9InRydWUiIGl0YWxpYz0idHJ1ZSIgdW5kZXJsaW5lPSJmYWxzZSIgc3RyaWtlb3V0PSJ0cnVlIi8+PC9kY3Njb3I6aXRlbT4KPGRjc2NvcjppdGVtIHhzaTp0eXBlPSJTZXR0aW5nc1BhcmFtZXRlclZhbHVlIj48ZGNzY29yOnVzZT5mYWxzZTwvZGNzY29yOnVzZT48ZGNzY29yOnBhcmFtZXRlcj7QlNC+0YHRgtGD0L/QvdC+0YHRgtGMPC9kY3Njb3I6cGFyYW1ldGVyPjxkY3Njb3I6dmFsdWUgeHNpOnR5cGU9InhzOmJvb2xlYW4iPmZhbHNlPC9kY3Njb3I6dmFsdWU+PC9kY3Njb3I6aXRlbT4KPGRjc2NvcjppdGVtIHhzaTp0eXBlPSJTZXR0aW5nc1BhcmFtZXRlclZhbHVlIj48ZGNzY29yOnBhcmFtZXRlcj7QotC10LrRgdGCPC9kY3Njb3I6cGFyYW1ldGVyPjxkY3Njb3I6dmFsdWUgeHNpOnR5cGU9InY4OkxvY2FsU3RyaW5nVHlwZSI+PHY4Oml0ZW0+PHY4Omxhbmc+cnU8L3Y4Omxhbmc+PHY4OmNvbnRlbnQ+0JfQsNC60YDRi9GCPC92ODpjb250ZW50Pjwvdjg6aXRlbT48L2Rjc2Nvcjp2YWx1ZT48L2Rjc2NvcjppdGVtPgo8L2FwcGVhcmFuY2U+CjxwcmVzZW50YXRpb24geHNpOnR5cGU9InY4OkxvY2FsU3RyaW5nVHlwZSI+PHY4Oml0ZW0+PHY4Omxhbmc+cnU8L3Y4Omxhbmc+PHY4OmNvbnRlbnQ+0JfQsNC60YDRi9GC0YvQtSDQt9Cw0LrQsNC30Ys8L3Y4OmNvbnRlbnQ+PC92ODppdGVtPjwvcHJlc2VudGF0aW9uPgo8L2l0ZW0+CjxpdGVtPgo8dXNlPmZhbHNlPC91c2U+CjxzZWxlY3Rpb24+PGl0ZW0+PGZpZWxkPtCh0L/QuNGB0L7QutCf0L7QvNC10YLQutCwPC9maWVsZD48L2l0ZW0+PC9zZWxlY3Rpb24+CjxmaWx0ZXI+PGl0ZW0geHNpOnR5cGU9IkZpbHRlckl0ZW1Db21wYXJpc29uIj48bGVmdCB4c2k6dHlwZT0iZGNzY29yOkZpZWxkIj7QodC/0LjRgdC+0Lou0J/QvtC80LXRgtC60LDQo9C00LDQu9C10L3QuNGPPC9sZWZ0Pjxjb21wYXJpc29uVHlwZT5FcXVhbDwvY29tcGFyaXNvblR5cGU+PHJpZ2h0IHhzaTp0eXBlPSJ4czpib29sZWFuIj50cnVlPC9yaWdodD48L2l0ZW0+PC9maWx0ZXI+CjxhcHBlYXJhbmNlPjxkY3Njb3I6aXRlbSB4c2k6dHlwZT0iU2V0dGluZ3NQYXJhbWV0ZXJWYWx1ZSI+PGRjc2NvcjpwYXJhbWV0ZXI+0KbQstC10YLQotC10LrRgdGC0LA8L2Rjc2NvcjpwYXJhbWV0ZXI+PGRjc2Nvcjp2YWx1ZSB4c2k6dHlwZT0idjh1aTpDb2xvciI+d2ViOlJlZDwvZGNzY29yOnZhbHVlPjwvZGNzY29yOml0ZW0+PC9hcHBlYXJhbmNlPgo8L2l0ZW0+CjxpdGVtPgo8c2VsZWN0aW9uPjxpdGVtPjxmaWVsZD7QodC/0LjRgdC+0LrQptC10L3QsDwvZmllbGQ+PC9pdGVtPjwvc2VsZWN0aW9uPgo8ZmlsdGVyPjxpdGVtIHhzaTp0eXBlPSJGaWx0ZXJJdGVtQ29tcGFyaXNvbiI+PGxlZnQgeHNpOnR5cGU9ImRjc2NvcjpGaWVsZCI+0J7QsdGK0LXQutGCLtCm0LXQvdCwPC9sZWZ0Pjxjb21wYXJpc29uVHlwZT5HcmVhdGVyT3JFcXVhbDwvY29tcGFyaXNvblR5cGU+PHJpZ2h0IHhzaTp0eXBlPSJkY3Njb3I6RmllbGQiPtCe0LHRitC10LrRgi7QnNC40L3QptC10L3QsDwvcmlnaHQ+PC9pdGVtPjwvZmlsdGVyPgo8YXBwZWFyYW5jZT48ZGNzY29yOml0ZW0geHNpOnR5cGU9IlNldHRpbmdzUGFyYW1ldGVyVmFsdWUiPjxkY3Njb3I6cGFyYW1ldGVyPtCk0L7RgNC80LDRgjwvZGNzY29yOnBhcmFtZXRlcj48ZGNzY29yOnZhbHVlIHhzaTp0eXBlPSJ2ODpMb2NhbFN0cmluZ1R5cGUiPjx2ODppdGVtPjx2ODpsYW5nPnJ1PC92ODpsYW5nPjx2ODpjb250ZW50PtCn0JTQpj0yPC92ODpjb250ZW50Pjwvdjg6aXRlbT48L2Rjc2Nvcjp2YWx1ZT48L2Rjc2NvcjppdGVtPjwvYXBwZWFyYW5jZT4KPC9pdGVtPgo8L2NvbmRpdGlvbmFsQXBwZWFyYW5jZT4KPG91dHB1dFBhcmFtZXRlcnMvPgo8L1NldHRpbmdzPg==";
        let text = format!(
            r##"{{4,
                {{50,0,0,0,0,1,0,0,00000000-0000-0000-0000-000000000000,0,
                    {{1,0}},0,0,1,1,1,0,0,0,{{0}},1,0,1,0}},
                "",
                {{4,1,
                    {{9,{{1}},0,"Список",{{1,0}},{{"Pattern",{{"#",65abad24-838b-4987-8b35-ed9e2bd4d9c8}}}},
                        {{0,0}},{{0,0}},{{0,0}},{{0,0}},1,0}},
                    0,0,{{#base64:{}}}}},
                {{0,0}},{{0,0}},{{0,0}},{{0,0}},0,0}}"##,
            B64
        );
        let layout = parse_form_layout_text(&text).expect("layout with CA");
        assert_eq!(layout.conditional_appearance.len(), 3);
        let first = &layout.conditional_appearance[0];
        assert!(first.enabled);
        assert_eq!(first.presentation, "Закрытые заказы");
        assert_eq!(first.selection, vec!["СписокНомер", "СписокСтатус"]);
        let Some(FormLayoutFilter::And(and_items)) = &first.filter else {
            panic!("expected AND filter, got {:?}", first.filter);
        };
        assert_eq!(and_items.len(), 3);
        let FormLayoutFilter::Comparison(neq) = &and_items[0] else {
            panic!("expected comparison");
        };
        assert_eq!(neq.left, "Список.Статус");
        assert_eq!(neq.comparison, "NotEqual");
        assert_eq!(neq.rights[0].value_type, "dcscor:DesignTimeValue");
        assert_eq!(neq.rights[0].text, "Перечисление.Статусы.Закрыт");
        let FormLayoutFilter::Comparison(in_list) = &and_items[1] else {
            panic!("expected InList comparison");
        };
        assert_eq!(in_list.comparison, "InList");
        assert_eq!(in_list.rights.len(), 2);
        assert_eq!(in_list.rights[0].text, "0");
        assert_eq!(in_list.rights[1].text, "10");
        let FormLayoutFilter::Or(or_items) = &and_items[2] else {
            panic!("expected OR group");
        };
        assert_eq!(or_items.len(), 2);
        let FormLayoutFilter::Not(not_item) = &or_items[1] else {
            panic!("expected NOT group");
        };
        let FormLayoutFilter::Comparison(not_eq) = not_item.as_ref() else {
            panic!("expected comparison inside NOT");
        };
        assert_eq!(not_eq.left, "Список.Флаг");
        assert_eq!(not_eq.rights[0].value_type, "xs:boolean");
        assert_eq!(not_eq.rights[0].text, "true");

        let params: std::collections::BTreeMap<_, _> = first
            .appearance
            .iter()
            .map(|p| (p.parameter.as_str(), p))
            .collect();
        assert_eq!(params["ЦветФона"].value.text, "#FFF8CB");
        assert_eq!(params["ЦветТекста"].value.text, "web:DarkGreen");
        assert_eq!(params["Видимость"].value.text, "false");
        assert_eq!(params["ТолькоПросмотр"].value.text, "true");
        assert!(params["Доступность"].enabled == false);
        assert_eq!(params["Текст"].value.text, "Закрыт");
        let font = &params["Шрифт"].value;
        assert_eq!(font.attr("bold"), Some("true"));
        assert_eq!(font.attr("italic"), Some("true"));
        assert_eq!(font.attr("underline"), Some("false"));
        assert_eq!(font.attr("strikeout"), Some("true"));
        assert_eq!(font.attr("ref"), Some("sys:DefaultGUIFont"));

        let second = &layout.conditional_appearance[1];
        assert!(!second.enabled);
        assert_eq!(second.selection, vec!["СписокПометка"]);

        let third = &layout.conditional_appearance[2];
        assert!(third.enabled);
        let Some(FormLayoutFilter::Comparison(field_cmp)) = &third.filter else {
            panic!("expected comparison");
        };
        assert_eq!(field_cmp.comparison, "GreaterOrEqual");
        assert_eq!(field_cmp.rights[0].value_type, "dcscor:Field");
        assert_eq!(field_cmp.rights[0].text, "Объект.МинЦена");
        assert_eq!(third.appearance[0].parameter, "Формат");
        assert_eq!(third.appearance[0].value.text, "ЧДЦ=2");
    }

    #[test]
    fn malformed_conditional_appearance_blobs_are_ignored_fail_closed() {
        let bad_b64 = "{4,{50,0,0,0,0,1,0,0,00000000-0000-0000-0000-000000000000,0,{1,0},0,0,1,1,1,0,0,0,{0},1,0,1,0},\"\",{4,0,{#base64:not-base64!!},0},0,0,0,0,0,0}";
        let layout = parse_form_layout_text(bad_b64).expect("layout");
        assert!(layout.conditional_appearance.is_empty());
        // Truncated XML inside valid base64 must not panic either.
        let xml_b64 = "PGRjczpzZXR0aW5ncz48Y29uZGl0aW9uYWxBcHBlYXJhbmNlPjxpdGVtPjxmaWVsZD4=";
        let broken_xml = format!(
            "{{4,{{50,0,0,0,0,1,0,0,00000000-0000-0000-0000-000000000000,0,{{1,0}},0,0,1,1,1,0,0,0,{{0}},1,0,1,0}},\"\",{{4,0,{{#base64:{}}},0}},0,0,0,0,0,0}}",
            xml_b64
        );
        let layout = parse_form_layout_text(&broken_xml).expect("layout");
        assert!(layout.conditional_appearance.is_empty());
    }

    #[test]
    fn decodes_nested_attributes_parameters_and_commands() {
        let text = r##"{4,
            {49,0,0,0,0,1,0,0,00000000-0000-0000-0000-000000000000,0,{1,0},0},
            "",
            {4,2,
                {4,1,
                    {9,{1},0,"ВладелецФормы",{1,1,{"ru","Владелец формы"}},{"Pattern",{"S"}},
                        {0,0},{0,0},{0,0},{0,0},0,0,0,0,{0,0},{0,0}},
                    {9,{2},0,"КлючУникальности",{1,1,{"ru","Ключ уникальности"}},{"Pattern",{"S"}},
                        {0,0},{0,0},{0,0},{0,0},0,0,0,0,{0,0},{0,0}}
                },
                {9,{3},0,"Отбор",{1,1,{"ru","Отбор"}},{"Pattern",{"S"}},
                    {0,0},{0,0},{0,0},{0,0},0,0,0,0,{0,0},{0,0}}
            },
            {0,2,
                {0,{10},"Период",{"Pattern",{"S"}},{1,1,{"ru","Период"}}},
                {0,11,{0,"Настройки",{"Pattern",{"S"}},{1,1,{"ru","Настройки"}}}}
            },
            {0,2,
                {4,1,
                    {9,{6,409b9a53-7f7e-4178-86c1-33176c7c7a7a},"Сформировать",{1,1,{"ru","Сформировать"}},
                        {1,0},{0,0},{0,0,0},0,{4,0,{0},"",-1,-1,1,0,""},"Печать",2,0,0,{0,0},1}
                }
            },
            0,0}"##;
        let layout = parse_form_layout_text(text).expect("layout");
        let names: Vec<&str> = layout.attributes.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["ВладелецФормы", "КлючУникальности", "Отбор"]);
        let owner = &layout.attributes[0];
        assert_eq!(owner.title.as_deref(), Some("Владелец формы"));
        assert_eq!(owner.ty_hint.as_deref(), Some("String"));
        assert_eq!(layout.parameters.len(), 2);
        let param_names: Vec<&str> = layout
            .parameters
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(param_names, vec!["Период", "Настройки"]);
        assert_eq!(layout.parameters[0].ty_hint.as_deref(), Some("String"));
        assert_eq!(layout.parameters[1].title.as_deref(), Some("Настройки"));
        assert_eq!(layout.commands.len(), 1);
        assert_eq!(layout.commands[0].name, "Сформировать");
        assert_eq!(layout.commands[0].title, "Сформировать");
        assert_eq!(layout.commands[0].action.as_deref(), Some("Печать"));
    }

    #[test]
    fn parses_ordinary_v25_layout_attributes_commands_and_events() {
        let text = r##"{25,
            {16,
                {{1,1,{"ru","Тестовая форма"}},2,4294967295},
                {09ccdc77-ea1a-4a6d-ab1c-3435eada2433,
                    {1,{0},{0}},
                    {2,
                        {35af3d93-d7c7-4a2e-a8eb-bac87a1a3f26,1,
                            {1,{1,1,{"ru","Флажок"}},
                                {1,{2147483647,e1692cc2-605b-4535-84dd-28440238746c,{3,"ФлажокПриИзменении",{1,0}}}}},
                            {8,10,20,110,40,1},
                            {14,"Флажок",4294967295,0,0,0},
                            {0}},
                        {e69bf21d-97b2-4f37-86db-675aea9ec2cb,2,
                            {2,
                                {{0},8,0,1,0,1,1,
                                    {5,e4c0b02e-a9cb-49c5-bd66-6d673e917938,10,1,
                                        1,
                                        {6,11111111-1111-1111-1111-111111111111,1,e1692cc2-605b-4535-84dd-28440238746c,{3,"Действие",{1,0}},0},
                                        1,
                                        {5,b78f2e80-ec68-11d4-9dcf-0050bae2bc79,4,0,
                                            1,
                                            11111111-1111-1111-1111-111111111111,
                                            {7,"Кнопка1",0,1,{1,1,{"ru","Кнопка"}},1,e4c0b02e-a9cb-49c5-bd66-6d673e917938,1,100,0,0,1,0},
                                            {2,0,{0}}},
                                        {0}
                                    },
                                    {0}}},
                            {8,0,0,500,25,1},
                            {14,"ПанельДействий",0,0,0,0},
                            {0}}
                    }},
                500,300,1,0,1,4,4,10},
            {{1},2,
                {2,
                    {{1},0,1,"Список",{"Pattern",{"#",9e78fac9-d57c-43c2-9c8e-727cab869b25}}},
                    {{2},0,1,"Флажок",{"Pattern",{"B"}}}
                },
                {1,{1,{1,{1}}}}},
            {8d9c2110-ed81-11d5-b9b6-0050bae0a95d,0},
            {1,{70001,e1692cc2-605b-4535-84dd-28440238746c,{3,"ПриОткрытии",{1,0}}}},
            1,0,1,0,0,0,{0},{0},{3,0,{0},"",-1,-1,1,0},1,2,0,0}"##;
        let layout = parse_form_layout_text(text).expect("ordinary layout");
        assert_eq!(layout.title.as_deref(), Some("Тестовая форма"));
        assert_eq!(layout.attributes.len(), 2);
        let main_attr = layout
            .attributes
            .iter()
            .find(|a| a.id == 1)
            .expect("main attr");
        assert_eq!(main_attr.name, "Список");
        assert!(main_attr.main);
        assert_eq!(
            main_attr.ty_hint.as_deref(),
            Some("#9e78fac9-d57c-43c2-9c8e-727cab869b25")
        );
        let bool_attr = layout
            .attributes
            .iter()
            .find(|a| a.id == 2)
            .expect("bool attr");
        assert_eq!(bool_attr.name, "Флажок");
        assert_eq!(bool_attr.ty_hint.as_deref(), Some("Boolean"));
        assert!(!bool_attr.main);

        let checkbox = layout
            .elements
            .iter()
            .find(|e| e.name == "Флажок")
            .expect("checkbox");
        assert_eq!(checkbox.kind, FormLayoutElementKind::CheckBox);
        assert_eq!(checkbox.title.as_deref(), Some("Флажок"));
        assert_eq!(checkbox.data_path.as_deref(), Some("Список"));
        assert_eq!(checkbox.geometry, Some((10.0, 20.0, 100.0, 20.0)));
        assert_eq!(checkbox.visible, Some(true));
        assert_eq!(checkbox.events.len(), 1);
        assert_eq!(checkbox.events[0].event, "ПриИзменении");
        assert_eq!(
            checkbox.events[0].handler_name.as_deref(),
            Some("ФлажокПриИзменении")
        );

        assert_eq!(layout.commands.len(), 1);
        let command = &layout.commands[0];
        assert_eq!(command.name, "Кнопка1");
        assert_eq!(command.title, "Кнопка");
        assert_eq!(command.action.as_deref(), Some("Действие"));
        let button = layout
            .elements
            .iter()
            .find(|e| e.name == "Кнопка1" && e.kind == FormLayoutElementKind::Button)
            .expect("command bar button");
        assert_eq!(button.command.as_deref(), Some("Кнопка1"));
        assert_eq!(button.title.as_deref(), Some("Кнопка"));
        assert_eq!(button.enabled, Some(true));
        let command_bar = layout
            .elements
            .iter()
            .find(|e| e.kind == FormLayoutElementKind::CommandBar)
            .expect("command bar");
        let bar_index = layout
            .elements
            .iter()
            .position(|e| e.kind == FormLayoutElementKind::CommandBar)
            .unwrap();
        assert_eq!(button.parent, Some(bar_index));
        assert_eq!(command_bar.name, "ПанельДействий");

        assert_eq!(layout.events.len(), 2);
        assert!(layout
            .events
            .iter()
            .any(|e| e.event == "ПриОткрытии" && e.handler_name.as_deref() == Some("ПриОткрытии")));
    }

    #[test]
    fn parses_ordinary_v27_panel_pages_attributes_and_button_commands() {
        let text = r##"{27,
            {16,
                {{1,1,{"ru","4а-ФСС"}},1,4294967295},
                {09ccdc77-ea1a-4a6d-ab1c-3435eada2433,
                    {1,{0},{0}},
                    {2,
                        {09ccdc77-ea1a-4a6d-ab1c-3435eada2433,24,
                            {1,
                                {{0},10,0,0,0,0,0,0,{0},0,1,
                                    {1,2,
                                        {3,{1,1,{"ru","Страница1"}},{0},-1,1,1,"Страница1",1},
                                        {3,{1,1,{"ru","Страница два"}},{0},-1,1,1,"Страница2",1}},
                                    0,0,0},
                                {0}},
                            {8,8,10,660,420,1},
                            {14,"ОсновнаяПанель",0,0,0,0},
                            {2,
                                {381ed624-9217-4e63-85db-c4c3cb87daae,22,
                                    {9,{0}},
                                    {8,0,5,220,24,1},
                                    {14,"Поле1",0,0,0,0},
                                    {0}},
                                {381ed624-9217-4e63-85db-c4c3cb87daae,31,
                                    {9,{0}},
                                    {8,0,5,220,24,1,{0},{0},{0},{0},{0},{0},0,0,0,0,0,0,1,0,1,0,0},
                                    {14,"Поле2",0,0,0,0},
                                    {0}}}},
                        {6ff79819-710e-4145-97cd-1618da79e3e2,5,
                            {1,{1,1,{"ru","Кнопка"}},
                                {1,{0,e1692cc2-605b-4535-84dd-28440238746c,{3,"КнопкаНажатие",{1,0}}}}},
                            {8,10,10,110,40,1},
                            {14,"Кнопка1",0,0,0,0},
                            {0}}}},
                660,421,1,0,1,4,4,10},
            {{19},20,
                {1,
                    {{19},0,0,1,"ОбработкаОбъект",{"Pattern",{"#",aabad9f0-de52-47aa-bc7a-a32065d13f32}}}
                },
                {1,{22,{2,{19},{0,218f7530-e0ae-40b9-99d6-fa0940878b61}}}}},
            {343b4e00-29f0-11d6-a3c7-0050bae0a776,1},
            {1,{70001,e1692cc2-605b-4535-84dd-28440238746c,{3,"ПриОткрытии",{1,0}}}},
            1,0,1,0,0,0,{0},{0},{0},1,2,0,0}"##;
        let layout = parse_form_layout_text(text).expect("ordinary v27 layout");
        assert_eq!(layout.title.as_deref(), Some("4а-ФСС"));
        assert_eq!(layout.attributes.len(), 1);
        let attr = &layout.attributes[0];
        assert_eq!(attr.id, 19);
        assert_eq!(attr.name, "ОбработкаОбъект");
        assert!(attr.main);
        assert_eq!(
            attr.ty_hint.as_deref(),
            Some("#aabad9f0-de52-47aa-bc7a-a32065d13f32")
        );

        let panel_index = layout
            .elements
            .iter()
            .position(|e| e.name == "ОсновнаяПанель")
            .unwrap();
        assert_eq!(layout.elements[panel_index].kind, FormLayoutElementKind::Pages);
        let page1 = layout
            .elements
            .iter()
            .position(|e| e.name == "Страница1")
            .unwrap();
        let page2 = layout
            .elements
            .iter()
            .position(|e| e.name == "Страница2")
            .unwrap();
        assert_eq!(layout.elements[page1].kind, FormLayoutElementKind::Page);
        assert_eq!(layout.elements[page1].parent, Some(panel_index));
        assert_eq!(layout.elements[page2].kind, FormLayoutElementKind::Page);
        assert_eq!(
            layout.elements[page2].title.as_deref(),
            Some("Страница два")
        );
        let field1 = layout
            .elements
            .iter()
            .find(|e| e.name == "Поле1")
            .expect("field on page 1");
        assert_eq!(field1.kind, FormLayoutElementKind::Field);
        assert_eq!(field1.parent, Some(page1));
        assert_eq!(field1.data_path.as_deref(), Some("ОбработкаОбъект.Поле1"));
        let field2 = layout
            .elements
            .iter()
            .find(|e| e.name == "Поле2")
            .expect("field on page 2");
        assert_eq!(field2.parent, Some(page2));

        let button_index = layout
            .elements
            .iter()
            .position(|e| e.name == "Кнопка1")
            .unwrap();
        assert_eq!(layout.elements[button_index].kind, FormLayoutElementKind::Button);
        assert_eq!(
            layout.elements[button_index].title.as_deref(),
            Some("Кнопка")
        );
        assert_eq!(
            layout.elements[button_index].command.as_deref(),
            Some("Кнопка1")
        );
        assert_eq!(layout.commands.len(), 1);
        assert_eq!(layout.commands[0].name, "Кнопка1");
        assert_eq!(layout.commands[0].action.as_deref(), Some("КнопкаНажатие"));
        assert_eq!(layout.events.len(), 2);
        assert!(layout
            .events
            .iter()
            .any(|e| e.event == "Нажатие" && e.handler_name.as_deref() == Some("КнопкаНажатие")));
        assert!(layout
            .events
            .iter()
            .any(|e| e.event == "ПриОткрытии" && e.handler_name.as_deref() == Some("ПриОткрытии")));
    }

    #[test]
    fn parses_ordinary_tablebox_columns() {
        let num = |n: f64| V8Value::Num(n);
        let text = |s: &str| V8Value::Str(s.to_string());
        let atom = |s: &str| V8Value::Atom(s.to_string());
        let list = |items: Vec<V8Value>| V8Value::List(items);
        let localized = |s: &str| {
            list(vec![
                num(1.0),
                num(1.0),
                list(vec![text("ru"), text(s)]),
            ])
        };
        let mut head = vec![V8Value::Num(0.0); 39];
        head[0] = num(16.0);
        head[1] = localized("Дата документа");
        head[2] = list(vec![num(1.0), num(0.0)]);
        head[3] = list(vec![num(1.0), num(0.0)]);
        head[4] = num(80.0);
        head[9] = num(1536.0); // visible (0x400) + enabled (0x200)
        head[30] = text("Дата");
        head[35] = list(vec![
            text("Pattern"),
            list(vec![text("D")]),
        ]);
        head[38] = atom("00000000-0000-0000-0000-000000000000");
        let column = list(vec![
            atom("48a6ebc3-fcc8-4f8f-b399-459fb32aa46b"),
            list(vec![
                num(4.0),
                list(vec![
                    num(8.0),
                    list(head),
                    list(vec![num(-1.0)]),
                    list(vec![num(-1.0)]),
                    list(vec![num(-1.0)]),
                ]),
                num(1.0),
            ]),
        ]);
        let mut options = vec![V8Value::Num(0.0); 24];
        options[23] = list(vec![num(1.0), column]);
        let content = list(vec![
            num(5.0),
            list(vec![
                text("Pattern"),
                list(vec![text("#"), atom("9e78fac9-d57c-43c2-9c8e-727cab869b25")]),
            ]),
            list(vec![list(vec![]), list(options)]),
            list(vec![]),
            list(vec![num(0.0)]),
        ]);
        let table = list(vec![
            atom("ea83fe3a-ac3c-4cce-8045-3dddf35b28b1"),
            num(1.0),
            content,
            list(vec![
                num(8.0),
                num(8.0),
                num(33.0),
                num(652.0),
                num(413.0),
                num(1.0),
            ]),
            list(vec![
                num(14.0),
                text("ДокументСписок"),
                num(4294967295.0),
                num(0.0),
                num(0.0),
                num(0.0),
            ]),
            list(vec![num(0.0)]),
        ]);
        let title = list(vec![
            localized("Документ"),
            num(1.0),
            num(4294967295.0),
        ]);
        let container = list(vec![
            atom("09ccdc77-ea1a-4a6d-ab1c-3435eada2433"),
            list(vec![
                num(1.0),
                list(vec![num(0.0)]),
                list(vec![num(0.0)]),
            ]),
            list(vec![num(1.0), table]),
        ]);
        let block = list(vec![
            num(16.0),
            title,
            container,
            num(660.0),
            num(421.0),
            num(1.0),
            num(0.0),
            num(1.0),
            num(4.0),
            num(4.0),
            num(1.0),
        ]);
        let attrs = list(vec![
            list(vec![num(1.0)]),
            num(2.0),
            list(vec![
                num(1.0),
                list(vec![
                    list(vec![num(1.0)]),
                    num(0.0),
                    num(1.0),
                    text("ДокументСписок"),
                    list(vec![
                        text("Pattern"),
                        list(vec![text("#"), atom("9e78fac9-d57c-43c2-9c8e-727cab869b25")]),
                    ]),
                ]),
            ]),
            list(vec![
                num(1.0),
                list(vec![
                    num(1.0),
                    list(vec![num(1.0), list(vec![num(1.0)])]),
                ]),
            ]),
        ]);
        let top = list(vec![
            num(25.0),
            block,
            attrs,
            list(vec![atom("8d9c2110-ed81-11d5-b9b6-0050bae0a95d"), num(0.0)]),
            list(vec![num(0.0)]),
        ]);
        let layout = parse_form_layout(&top);
        assert_eq!(layout.title.as_deref(), Some("Документ"));
        assert_eq!(layout.attributes.len(), 1);
        assert!(layout.attributes[0].main);
        assert_eq!(layout.elements.len(), 2);
        let table = &layout.elements[0];
        assert_eq!(table.kind, FormLayoutElementKind::Table);
        assert_eq!(table.name, "ДокументСписок");
        assert_eq!(table.data_path.as_deref(), Some("ДокументСписок"));
        let column = &layout.elements[1];
        assert_eq!(column.kind, FormLayoutElementKind::Field);
        assert_eq!(column.name, "Дата");
        assert_eq!(column.title.as_deref(), Some("Дата документа"));
        assert_eq!(column.parent, Some(0));
        assert_eq!(column.data_path.as_deref(), Some("Дата"));
        assert_eq!(column.geometry, Some((0.0, 0.0, 80.0, 19.0)));
        assert_eq!(column.visible, Some(true));
        assert_eq!(column.enabled, Some(true));
    }


    fn find_config_file(dir: &std::path::Path, filename: &str) -> Option<std::path::PathBuf> {
        let entries = std::fs::read_dir(dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.file_name().and_then(|n| n.to_str()) == Some(filename) {
                return Some(path);
            }
            if path.is_dir() {
                if let Some(found) = find_config_file(&path, filename) {
                    return Some(found);
                }
            }
        }
        None
    }

    #[test]
    fn decodes_real_ordinary_form_layouts_guarded() {
        if std::env::var("REMOVE1C_REAL_BASE_TEST").ok().as_deref() != Some("1") {
            return;
        }
        let root = std::path::Path::new(r"C:\Users\victor\Desktop\Projects\1c\configs");
        let cases = [
            ("UATProf_2.2.31.1.cf", false),
            ("HRM_3_1_40_24_cf.cf", false),
            ("Enterprise_1_3_290_1_cf.cf", true),
        ];
        for (filename, expect_ordinary) in cases {
            let Some(path) = find_config_file(root, filename) else {
                continue;
            };
            let config =
                crate::meta::loader::load_configuration_from_cf(&path).expect("load real cf");
            let mut ordinary_layouts = 0usize;
            let mut ordinary_elements = 0usize;
            let mut ordinary_attributes = 0usize;
            let mut ordinary_commands = 0usize;
            let mut ordinary_events = 0usize;
            let mut forms_with_layout = 0usize;
            let mut guid_hints = 0usize;
            let mut resolved_guid_hints = 0usize;
            let mut inspect_layout = |layout: &FormLayout| {
                forms_with_layout += 1;
                for attr in &layout.attributes {
                    if let Some(hint) = &attr.ty_hint {
                        if hint.split('|').any(|p| p.trim().starts_with('#')) {
                            guid_hints += 1;
                            if attr
                                .form_type_with_resolver(|g| {
                                    config.resolve_form_type_guid(g).map(str::to_string)
                                })
                                .unresolved_guid()
                                .is_none()
                            {
                                resolved_guid_hints += 1;
                            }
                        }
                    }
                }
                for param in &layout.parameters {
                    if let Some(hint) = &param.ty_hint {
                        if hint.split('|').any(|p| p.trim().starts_with('#')) {
                            guid_hints += 1;
                            if param
                                .form_type_with_resolver(|g| {
                                    config.resolve_form_type_guid(g).map(str::to_string)
                                })
                                .unresolved_guid()
                                .is_none()
                            {
                                resolved_guid_hints += 1;
                            }
                        }
                    }
                }
                if !layout.elements.iter().any(|element| element.tag == 0) {
                    return;
                }
                ordinary_layouts += 1;
                ordinary_elements += layout.elements.len();
                ordinary_attributes += layout.attributes.len();
                ordinary_commands += layout.commands.len();
                ordinary_events += layout.events.len();
                assert!(
                    layout.attributes.iter().filter(|attr| attr.main).count() <= 1,
                    "at most one main attribute"
                );
                assert!(layout
                    .elements
                    .iter()
                    .all(|element| element.parent.map_or(true, |parent| {
                        parent < layout.elements.len()
                    })));
            };
            for object in &config.objects {
                for form in &object.forms {
                    if let Some(layout) = form.layout.as_ref() {
                        inspect_layout(layout);
                    }
                }
            }
            for form in config.common_forms() {
                if let Some(layout) = form.layout.as_ref() {
                    inspect_layout(layout);
                }
            }
            assert!(forms_with_layout > 0);
            assert!(guid_hints > 0, "expected #guid hints in {}", filename);
            assert!(
                config.form_type_guids().is_some_and(|m| !m.is_empty()),
                "metadata type-GUID map must be exposed for {}",
                filename
            );
            assert!(
                resolved_guid_hints * 2 > guid_hints,
                "metadata type GUIDs must resolve most #guid hints in {} ({}/{})",
                filename,
                resolved_guid_hints,
                guid_hints
            );
            if expect_ordinary {
                assert!(ordinary_layouts > 0, "expected ordinary layouts in {}", filename);
                assert!(ordinary_attributes > 0);
                assert!(ordinary_elements > 0);
                assert!(ordinary_commands > 0);
                assert!(ordinary_events > 0);
            } else {
                assert_eq!(ordinary_layouts, 0, "no ordinary layouts in {}", filename);
            }
            eprintln!(
                "{}: layouts={} ordinary_layouts={} elements={} attributes={} commands={} events={} type_map={} guid_hints={} resolved_guid_hints={}",
                filename,
                forms_with_layout,
                ordinary_layouts,
                ordinary_elements,
                ordinary_attributes,
                ordinary_commands,
                ordinary_events,
                config.form_type_guids().map(|m| m.len()).unwrap_or(0),
                guid_hints,
                resolved_guid_hints
            );
        }
    }

    #[test]
    fn binary_round_trip_preserves_layout() {
        let layout = FormLayout {
            title: Some("Форма".into()),
            attributes: vec![FormLayoutAttribute {
                id: 7,
                name: "Таблица".into(),
                title: Some("Таблица".into()),
                ty_hint: Some("DynamicList".into()),
                main: true,
                columns: vec![FormLayoutAttribute {
                    id: 8,
                    name: "Колонка".into(),
                    title: Some("Колонка".into()),
                    ty_hint: Some("String(20)".into()),
                    main: false,
                    columns: Vec::new(),
                }],
            }],
            commands: vec![FormLayoutCommand {
                id: 1,
                name: "Команда".into(),
                title: "Команда".into(),
                tooltip: Some("Подсказка".into()),
                action: Some("Действие".into()),
                visible: Some(true),
                enabled: Some(false),
            }],
            parameters: vec![FormLayoutParameter {
                name: "Параметр".into(),
                title: Some("Параметр".into()),
                ty_hint: Some("String".into()),
            }],
            elements: vec![FormLayoutElement {
                tag: 37,
                name: "Поле".into(),
                geometry: Some((10.5, 20.25, 300.0, 40.0)),
                parent: Some(0),
                kind: FormLayoutElementKind::CheckBox,
                title: Some("Заголовок".into()),
                data_path: Some("Таблица.Колонка".into()),
                visible: Some(true),
                enabled: Some(false),
                command: Some("Команда".into()),
                events: vec![FormEventBinding {
                    event: "ПриИзменении".into(),
                    handler_guid: "52dbb775-1631-4fd5-8c55-c0f5e0b3b3a4".into(),
                    handler_name: Some("ПриИзменении".into()),
                }],
            }],
            events: vec![FormEventBinding::new(
                "ПриОткрытии",
                "52dbb775-1631-4fd5-8c55-c0f5e0b3b3a4",
            )],
            module: "Процедура ПриОткрытии()\nКонецПроцедуры".into(),
            conditional_appearance: vec![FormLayoutAppearanceRule {
                presentation: "Оформление".into(),
                enabled: true,
                selection: vec!["Поле".into()],
                filter: Some(FormLayoutFilter::And(vec![
                    FormLayoutFilter::Comparison(FormLayoutComparison {
                        left: "Поле".into(),
                        comparison: "Equal".into(),
                        rights: vec![FormLayoutAppearanceValue {
                            value_type: "String".into(),
                            text: "x".into(),
                            attrs: vec![("k".into(), "v".into())],
                        }],
                    }),
                    FormLayoutFilter::Or(vec![FormLayoutFilter::Not(Box::new(
                        FormLayoutFilter::Comparison(FormLayoutComparison {
                            left: "Флаг".into(),
                            comparison: "Equal".into(),
                            rights: Vec::new(),
                        }),
                    ))]),
                ])),
                appearance: vec![FormLayoutAppearanceParam {
                    parameter: "ЦветТекста".into(),
                    value: FormLayoutAppearanceValue {
                        value_type: "Color".into(),
                        text: "#112233".into(),
                        attrs: Vec::new(),
                    },
                    enabled: false,
                }],
            }],
        };
        let bytes = layout.encode_binary();
        assert!(bytes.starts_with(FORM_LAYOUT_BINARY_MAGIC));
        assert_eq!(FormLayout::decode_binary(&bytes).unwrap(), layout);
        assert!(FormLayout::decode_binary(&bytes[..bytes.len() - 1]).is_err());
        let mut corrupted = bytes.clone();
        corrupted[3] ^= 0xff;
        assert!(FormLayout::decode_binary(&corrupted).is_err());
        assert!(FormLayout::decode_binary(b"").is_err());
        assert!(FormLayout::decode_binary(b"R1CFRM01\xff\xff\xff\xff").is_err());
    }

    #[test]
    fn cached_parse_round_trip_and_invalidation() {
        use crate::core::cache::{Cache, CachePolicy, SourceFingerprint};
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "remove1c-form-layout-cache-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cache = Cache::with_policy(
            &dir,
            CachePolicy {
                compression: true,
                max_bytes: 0,
                max_entries: 0,
                max_age: None,
            },
        );
        let text = r#"{3,{49,0,0,0,0,1,0,0,00000000-0000-0000-0000-000000000000,0,
            {1,1,{"ru","Форма"}},0,0,1,0,1,0,3,0,
            {29,0,0,0,0,"Команда",{1,0},1,{0},{0},2,1},
            "Процедура ПриОткрытии()\nКонецПроцедуры"
        }}"#;
        let source = SourceFingerprint::from_bytes(
            std::path::Path::new("test.layout"),
            text.as_bytes(),
        );
        let parsed = parse_form_layout_text_cached(
            &cache,
            FORM_LAYOUT_CACHE_NAMESPACE,
            "form-guid.0",
            &source,
            text,
        )
        .unwrap();
        assert!(cache.contains(FORM_LAYOUT_CACHE_NAMESPACE, "form-guid.0"));
        let cached = parse_form_layout_text_cached(
            &cache,
            FORM_LAYOUT_CACHE_NAMESPACE,
            "form-guid.0",
            &source,
            text,
        )
        .unwrap();
        assert_eq!(cached, parsed);
        assert!(!cached.module.is_empty());
        let other = SourceFingerprint::from_bytes(std::path::Path::new("test.layout"), b"changed");
        let reparsed = parse_form_layout_text_cached(
            &cache,
            FORM_LAYOUT_CACHE_NAMESPACE,
            "form-guid.0",
            &other,
            text,
        )
        .unwrap();
        assert_eq!(reparsed, parsed);
        cache
            .put(
                FORM_LAYOUT_CACHE_NAMESPACE,
                "form-guid.0",
                &other,
                b"not-a-layout",
            )
            .unwrap();
        let recovered = parse_form_layout_text_cached(
            &cache,
            FORM_LAYOUT_CACHE_NAMESPACE,
            "form-guid.0",
            &other,
            text,
        )
        .unwrap();
        assert_eq!(recovered, parsed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn case_insensitive_suffix_without_lowercase_allocation() {
        assert!(ends_with_ignore_ascii_case(
            "КоманднаяПанель",
            "команднаяпанель"
        ));
        assert!(ends_with_ignore_ascii_case(
            "ExtendedTooltip",
            "ExtendedTooltip"
        ));
        assert!(!ends_with_ignore_ascii_case("Форма", "КоманднаяПанель"));
        assert!(ends_with_ignore_ascii_case("abc", ""));
    }

    #[test]
    fn standard_form_type_guids_and_composites_decode() {
        use crate::meta::{FormType, TypeDef};
        let cases = [
            (
                "#acf6192e-81ca-46ef-93a6-5a6968b78663",
                FormType::ValueTable,
            ),
            (
                "#4772b3b4-f4a3-49c0-a1a5-8cb5961511a3",
                FormType::ValueList,
            ),
            (
                "#e603c0f2-92fb-4d47-8f38-a44a381cf235",
                FormType::ValueTree,
            ),
            (
                "#e603103e-a318-4edc-a014-b1c6cf94d49f",
                FormType::SpreadsheetDocument,
            ),
            ("#fc01b5df-97fe-449b-83d4-218a090e681e", FormType::Uuid),
            ("#9cd510c7-abfc-11d4-9434-004095e12fc7", FormType::Color),
            ("#9cd510c8-abfc-11d4-9434-004095e12fc7", FormType::Font),
            (
                "#140b5ff4-37b1-4df5-b5ec-a0bfd2b94f8f",
                FormType::FormattedString,
            ),
            (
                "#f5c65050-3bbb-11d5-b988-0050bae0a95d",
                FormType::TypeDescription,
            ),
            (
                "#151f8778-e2d0-496a-9f02-d9ffd93b57ec",
                FormType::FormattedDocument,
            ),
            (
                "#ebf766b1-f32c-11d3-9851-008048da1252",
                FormType::TextDocument,
            ),
            (
                "#2fdc88ec-7c9b-43cd-8ba5-873f043bdd88",
                FormType::StandardPeriod,
            ),
            (
                "#cab0d12b-3c88-4993-8edc-8c3827cadc7d",
                FormType::SettingsComposer,
            ),
            (
                "#e61ef7b8-f3e1-4f4b-8ac7-676e90524997",
                FormType::CatalogRef,
            ),
            (
                "#38bfd075-3e63-4aaa-a93e-94521380d579",
                FormType::DocumentRef,
            ),
            (
                "#280f5f0e-9c8a-49cc-bf6d-4d296cc17a63",
                FormType::ObjectRef,
            ),
        ];
        for (guid, expected) in cases {
            assert_eq!(
                crate::meta::standard_form_type_guid(guid),
                Some(expected.clone())
            );
            assert_eq!(
                FormType::from_hint(guid),
                expected,
                "hint {} must decode",
                guid
            );
            assert_eq!(
                FormType::from_hint(&guid.to_ascii_uppercase()),
                expected,
                "GUID case is insignificant"
            );
        }
        assert_eq!(
            FormType::from_hint("String(20)"),
            FormType::String { length: 20 }
        );
        assert_eq!(FormType::from_hint("String"), FormType::String { length: 0 });
        assert_eq!(
            FormType::from_hint("Number(10,2)"),
            FormType::Number {
                length: 10,
                precision: 2
            }
        );
        assert_eq!(FormType::from_hint("Date"), FormType::Date);
        assert_eq!(FormType::from_hint("Boolean"), FormType::Boolean);
        assert_eq!(FormType::from_hint("UUID"), FormType::Uuid);
        assert_eq!(FormType::from_hint("DynamicList"), FormType::DynamicList);
        assert_eq!(FormType::from_hint("Structure"), FormType::Structure);
        assert_eq!(FormType::from_hint("Array"), FormType::Array);
        assert_eq!(FormType::from_hint("Map"), FormType::Map);

        let composite_hint = "#bea591d6-913b-4aee-b85c-ce26d4a90e31|String(200)";
        let unresolved = FormType::from_hint(composite_hint);
        assert_eq!(
            unresolved,
            FormType::Composite(vec![
                FormType::UnknownRef {
                    guid: "bea591d6-913b-4aee-b85c-ce26d4a90e31".into()
                },
                FormType::String { length: 200 },
            ])
        );
        assert!(unresolved.is_composite());
        assert_eq!(
            unresolved.unresolved_guid(),
            Some("bea591d6-913b-4aee-b85c-ce26d4a90e31")
        );
        let resolved = FormType::from_hint_with_resolver(composite_hint, |guid| {
            (guid == "bea591d6-913b-4aee-b85c-ce26d4a90e31").then(|| "Организации".to_string())
        });
        assert_eq!(
            resolved,
            FormType::Composite(vec![
                FormType::Ref {
                    object: "Организации".into()
                },
                FormType::String { length: 200 },
            ])
        );

        // Layout attribute/parameter methods share the same decoder.
        let attr = FormLayoutAttribute {
            ty_hint: Some(composite_hint.into()),
            ..Default::default()
        };
        assert_eq!(attr.form_type(), unresolved);
        let param = FormLayoutParameter {
            name: "Организация".into(),
            ty_hint: Some("#bea591d6-913b-4aee-b85c-ce26d4a90e31".into()),
            ..Default::default()
        };
        assert_eq!(
            param.form_type(),
            FormType::UnknownRef {
                guid: "bea591d6-913b-4aee-b85c-ce26d4a90e31".into()
            }
        );
        assert_eq!(
            param.form_type_with_resolver(|_| Some("Организации".into())),
            FormType::Ref {
                object: "Организации".into()
            }
        );
        // Configuration-specific metadata reference type GUIDs resolve to a
        // typed reference through the metadata type-GUID resolver.
        let metadata_guid = "aabbcccc-cccc-cccc-cccc-cccccccccccc";
        let metadata_hint = format!("#{metadata_guid}");
        let resolved_meta = FormType::from_hint_with_resolver(&metadata_hint, |guid| {
            (guid == metadata_guid).then(|| "Номенклатура".to_string())
        });
        assert_eq!(
            resolved_meta,
            FormType::Ref {
                object: "Номенклатура".into()
            }
        );
        assert_eq!(
            resolved_meta.to_type_def(),
            Some(TypeDef::Ref {
                object: "Номенклатура".into()
            })
        );
        assert!(resolved_meta.unresolved_guid().is_none());
        let metadata_param = FormLayoutParameter {
            name: "Перечисление".into(),
            ty_hint: Some(metadata_hint),
            ..Default::default()
        };
        assert_eq!(
            metadata_param.form_type_with_resolver(|guid| {
                (guid == metadata_guid).then(|| "ВидыТуров".to_string())
            }),
            FormType::Ref {
                object: "ВидыТуров".into()
            }
        );

        // TypeDef is the lossy schema view; complex/composite types stay None
        // and callers can choose the explicit `TypeDef::Any` fallback.
        assert_eq!(
            FormType::String { length: 20 }.to_type_def(),
            Some(TypeDef::String { length: 20 })
        );
        assert_eq!(
            FormType::Number {
                length: 10,
                precision: 2
            }
            .to_type_def(),
            Some(TypeDef::Number {
                length: 10,
                precision: 2
            })
        );
        assert_eq!(FormType::ValueTable.to_type_def(), None);
        assert_eq!(unresolved.to_type_def(), None);
        assert_eq!(FormType::Color.bsl_name(), "Цвет");
        assert_eq!(
            FormType::SettingsComposer.bsl_name(),
            "КомпоновщикНастроекКомпоновкиДанных"
        );
    }

    #[test]
    fn composite_layout_pattern_keeps_every_alternative() {
        let pattern = V8Value::List(vec![
            V8Value::Str("Pattern".into()),
            V8Value::List(vec![
                V8Value::Str("#".into()),
                V8Value::Atom("bea591d6-913b-4aee-b85c-ce26d4a90e31".into()),
            ]),
            V8Value::List(vec![
                V8Value::Str("S".into()),
                V8Value::Num(200.0),
                V8Value::Num(1.0),
            ]),
        ]);
        assert_eq!(
            describe_type_pattern(&pattern).as_deref(),
            Some("#bea591d6-913b-4aee-b85c-ce26d4a90e31|String(200)")
        );
        let number = V8Value::List(vec![
            V8Value::Str("Pattern".into()),
            V8Value::List(vec![
                V8Value::Str("N".into()),
                V8Value::Num(10.0),
                V8Value::Num(2.0),
            ]),
        ]);
        assert_eq!(
            describe_type_pattern(&number).as_deref(),
            Some("Number(10,2)")
        );
    }
}
