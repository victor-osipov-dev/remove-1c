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

const DYNAMIC_LIST_TYPE_GUID: &str = "65abad24-838b-4987-8b35-ed9e2bd4d9c8";
const FORM_COMMAND_NAMESPACE: &str = "409b9a53-7f7e-4178-86c1-33176c7c7a7a";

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

/// Extracts attributes, commands, parameters, controls, event bindings and
/// module source from a parsed layout.
pub fn parse_form_layout(value: &V8Value) -> FormLayout {
    let mut layout = FormLayout::default();
    let Some(top) = value.as_list() else {
        // A bare root/form item (synthetic layouts start directly with it).
        let ctx = AttrContext::default();
        let cmds = CommandContext::default();
        walk(value, &mut layout, None, &ctx, &cmds);
        return layout;
    };

    layout.title = extract_layout_title(top);
    if let Some(attrs) = top.get(3) {
        layout.attributes = parse_attributes(attrs);
    }
    if let Some(params) = top.get(4) {
        layout.parameters = parse_parameters(params);
    }
    if let Some(cmds) = top.get(5) {
        layout.commands = parse_commands(cmds);
    }
    let ctx = AttrContext::from_attributes(&layout.attributes);
    let cmds = CommandContext::from_commands(&layout.commands);
    walk(value, &mut layout, None, &ctx, &cmds);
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
            .get(&name.to_lowercase())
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

/// Parses a localized synonym list (`{1,1,{"ru","..."}}`,
/// `{1,2,{"ru","..."},{"en","..."}}`) into the Russian/first string.
/// Rejects unrelated records (e.g. event bindings) so it is safe for title
/// scanning.
fn parse_synonym(value: &V8Value) -> Option<String> {
    let list = value.as_list()?;
    if list.len() < 3 {
        return None;
    }
    match &list[1] {
        V8Value::Num(_) => {
            let mut first: Option<String> = None;
            for entry in list.iter().skip(2) {
                if let V8Value::List(pair) = entry {
                    if pair.len() >= 2 {
                        if let (Some(lang), Some(text)) =
                            (as_text(&pair[0]), as_text(&pair[1]))
                        {
                            if lang.eq_ignore_ascii_case("ru") {
                                return Some(text.to_string());
                            }
                            if first.is_none() && !text.is_empty() {
                                first = Some(text.to_string());
                            }
                        }
                    }
                }
            }
            if first.is_some() {
                return first;
            }
            list.get(2).and_then(as_text).map(str::to_string)
        }
        V8Value::Str(lang) if lang.eq_ignore_ascii_case("ru") || lang.eq_ignore_ascii_case("en") => {
            list.get(2).and_then(as_text).map(str::to_string)
        }
        _ => None,
    }
}

/// Human-readable type hint from a layout type pattern.
fn describe_type_pattern(value: &V8Value) -> Option<String> {
    let list = value.as_list()?;
    let spec = if list.first().and_then(|v| token(v)) == Some("Pattern") {
        list.get(1)?
    } else {
        value
    };
    let spec_list = spec.as_list()?;
    let code = spec_list.first().and_then(token)?;
    match code {
        "#" => {
            let guid = spec_list.get(1).and_then(token)?;
            if guid.eq_ignore_ascii_case(DYNAMIC_LIST_TYPE_GUID) {
                Some("DynamicList".to_string())
            } else if guid == "00000000-0000-0000-0000-000000000000" {
                Some("Object".to_string())
            } else {
                Some(format!("#{}", guid))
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
            if len > 0 {
                Some(format!("Number({})", len))
            } else {
                Some("Number".to_string())
            }
        }
        "B" => Some("Boolean".to_string()),
        "D" | "T" => Some("Date".to_string()),
        "U" => Some("UUID".to_string()),
        other => Some(other.to_string()),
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
    let Some(items) = value.as_list() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items.iter().skip(2) {
        if let Some(list) = item.as_list() {
            if list.first().and_then(|v| v.as_f64()) == Some(9.0) {
                if let Some(attr) = parse_attribute_record(list) {
                    out.push(attr);
                }
            }
        }
    }
    out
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

fn parse_parameters(value: &V8Value) -> Vec<FormLayoutParameter> {
    let Some(items) = value.as_list() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items.iter().skip(2) {
        if let Some(list) = item.as_list() {
            if let Some(name) = list.get(1).and_then(as_text) {
                if !name.is_empty() {
                    out.push(FormLayoutParameter {
                        name: name.to_string(),
                        title: list.get(3).and_then(parse_synonym),
                        ty_hint: list.get(2).and_then(describe_type_pattern),
                    });
                }
            }
        }
    }
    out
}

fn parse_commands(value: &V8Value) -> Vec<FormLayoutCommand> {
    let Some(items) = value.as_list() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items.iter().skip(2) {
        let Some(list) = item.as_list() else {
            continue;
        };
        if !matches!(
            list.first().and_then(|v| v.as_f64()),
            Some(8.0) | Some(9.0)
        ) {
            continue;
        }
        let Some(name) = list.get(2).and_then(as_text).filter(|s| !s.is_empty()) else {
            continue;
        };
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
            .or_else(|| Some(name.to_string()));
        out.push(FormLayoutCommand {
            id,
            name: name.to_string(),
            title,
            tooltip,
            action,
            visible: None,
            enabled: None,
        });
    }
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
            if code != 1 {
                if let Some(column_id) = path_column_id(raw) {
                    if let Some((column_name, _)) = ctx.column(id, column_id) {
                        return Some(format!("{}.{}", attr_name, column_name));
                    }
                }
            }
            if attr_name == field_name {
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
            | 34 | 35 | 37 | 47 | 48 | 49 | 50 | 51 | 53 | 54 | 55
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
            let name = name(6)?;
            let subtype = items.get(5).and_then(|v| v.as_f64()).map(|n| n as i64);
            let lower = name.to_lowercase();
            let kind = match subtype {
                Some(3) => FormLayoutElementKind::Pages,
                Some(4) => FormLayoutElementKind::Page,
                Some(8) => FormLayoutElementKind::ContextMenu,
                Some(9) => FormLayoutElementKind::CommandBar,
                Some(6) => FormLayoutElementKind::ButtonGroup,
                Some(0)
                    if lower.ends_with("команднаяпанель")
                        || lower.ends_with("компанель") =>
                {
                    FormLayoutElementKind::CommandBar
                }
                _ if lower.ends_with("контекстноеменю") => FormLayoutElementKind::ContextMenu,
                _ if lower.ends_with("команднаяпанель") || lower.ends_with("компанель") => {
                    FormLayoutElementKind::CommandBar
                }
                _ => FormLayoutElementKind::Group,
            };
            title_idx = Some(7);
            (name, kind)
        }
        3 | 4 | 5 => {
            let name = name(6)?;
            let lower = name.to_lowercase();
            let kind = if lower.ends_with("ресширеннаяподсказка")
                || lower.ends_with("расширеннаяподсказка")
                || lower.ends_with("extendedtooltip")
            {
                FormLayoutElementKind::ExtendedTooltip
            } else if lower.ends_with("строкапоиска") {
                FormLayoutElementKind::SearchString
            } else if lower.ends_with("состояниепросмотра") {
                FormLayoutElementKind::ViewState
            } else if lower.ends_with("управлениепоиском") {
                FormLayoutElementKind::SearchControl
            } else if matches!(tag, 3 | 4 | 5) {
                FormLayoutElementKind::SearchString
            } else {
                FormLayoutElementKind::Unknown
            };
            title_idx = Some(7);
            (name, kind)
        }
        8 | 10 | 11 | 12 => {
            let name = name(6)?;
            let lower = name.to_lowercase();
            let is_tooltip = lower.ends_with("расширеннаяподсказка")
                || lower.ends_with("extendedtooltip");
            let kind = if is_tooltip {
                FormLayoutElementKind::ExtendedTooltip
            } else if items.get(5).and_then(|v| v.as_f64()) == Some(1.0) {
                FormLayoutElementKind::Decoration
            } else {
                FormLayoutElementKind::Label
            };
            title_idx = Some(7);
            (name, kind)
        }
        32 | 33 | 34 | 35 | 37 => {
            let name = name(6)?;
            title_idx = Some(9);
            path_idx = Some(11);
            (name, FormLayoutElementKind::Field)
        }
        47 | 48 | 49 | 50 | 51 | 53 | 54 | 55 => {
            if let Some(table_name) = name(5) {
                path_idx = Some(11);
                (table_name, FormLayoutElementKind::Table)
            } else {
                let table_name = name(6)?;
                path_idx = Some(12);
                (table_name, FormLayoutElementKind::Table)
            }
        }
        28 | 29 | 30 | 31 => {
            let (name, title_pos, cmd_pos) = if let Some(n) = name(5) {
                (n, Some(6), Some(8))
            } else {
                (name(6)?, Some(7), Some(9))
            };
            title_idx = title_pos;
            command_idx = cmd_pos;
            (name, FormLayoutElementKind::Button)
        }
        _ => return None,
    };

    let mut element = FormLayoutElement::new(tag, name.clone());
    element.kind = kind;
    element.title = title_idx.and_then(|idx| items.get(idx).and_then(parse_synonym));
    element.geometry = find_geometry(&items[9.min(items.len())..]);

    match tag {
        32 | 33 | 34 | 35 | 37 => {
            let raw_path = path_idx.and_then(|idx| items.get(idx));
            let data_path = resolve_data_path(raw_path, &name, ctx);
            if field_is_boolean(raw_path, data_path.as_deref().unwrap_or(""), ctx) {
                element.kind = FormLayoutElementKind::CheckBox;
            }
            element.data_path = data_path;
        }
        47 | 48 | 49 | 50 | 51 | 53 | 54 | 55 => {
            let raw_path = path_idx.and_then(|idx| items.get(idx));
            element.data_path = resolve_data_path(raw_path, &name, ctx);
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
}
