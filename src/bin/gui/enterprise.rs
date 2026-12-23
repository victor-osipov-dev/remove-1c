use super::*;
use remove_1c::forms::managed::FormGroup;
use std::collections::BTreeMap;

// ---- User list-view settings & filter panel state -------------------------
//
// Kept in a thread-local (same approach as `report_ui`) so the shared
// `App::blank` initializer in `app_lifecycle.rs` does not have to change.
// Settings are keyed by `(current user, metadata object)` and survive closing
// and reopening a list within the session; different users never see each
// other's filters/sorts/columns.

#[derive(Debug, Clone)]
pub(super) struct FilterPanelUi {
    pub field_idx: usize,
    pub op_idx: usize,
    pub value: String,
    pub value_focus: bool,
    pub error: Option<String>,
    pub filter_scroll: usize,
    pub col_scroll: usize,
}

impl Default for FilterPanelUi {
    fn default() -> Self {
        FilterPanelUi {
            field_idx: 0,
            op_idx: 0,
            value: String::new(),
            value_focus: true,
            error: None,
            filter_scroll: 0,
            col_scroll: 0,
        }
    }
}

#[derive(Default)]
struct ListViewStore {
    settings: std::collections::HashMap<(String, String), ListSettings>,
    applied: std::collections::HashMap<(String, String), u64>,
    panel: FilterPanelUi,
    /// Whether `settings` has been loaded from the configured file.
    loaded: bool,
    /// Path from which `settings` was last loaded (None = memory only).
    loaded_path: Option<PathBuf>,
}

thread_local! {
    static LIST_VIEW_STORE: std::cell::RefCell<ListViewStore> =
        std::cell::RefCell::new(ListViewStore::default());
    static LAST_FILTER_PANEL_LAYOUT: std::cell::RefCell<Option<FilterPanelLayout>> =
        const { std::cell::RefCell::new(None) };
    /// Explicit file path override for tests / portable use.
    static LIST_SETTINGS_PATH_OVERRIDE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Resolve the file used to persist list settings.
///
/// Precedence: explicit thread-local override (tests), environment variable
/// `REMOVE1C_LIST_SETTINGS_PATH`, then the default `%APPDATA%\remove-1c\
/// list-settings.txt`. In unit-test builds the default profile path is never
/// used: tests must inject a temporary path (or set the environment variable).
fn configured_list_settings_path() -> Option<PathBuf> {
    if let Some(path) = LIST_SETTINGS_PATH_OVERRIDE.with(|cell| cell.borrow().clone()) {
        return Some(path);
    }
    if let Ok(value) = std::env::var(remove_1c::forms::runtime::LIST_SETTINGS_ENV) {
        let value = value.trim();
        if !value.is_empty() {
            return Some(PathBuf::from(value));
        }
    }
    #[cfg(not(test))]
    {
        remove_1c::forms::runtime::default_list_settings_path()
    }
    #[cfg(test)]
    {
        None
    }
}

/// Explicitly set (or clear, with `None`) the list-settings persistence file.
/// Used by tests to point persistence at a temporary directory; clears the
/// load marker so the next access reloads from the new path.
#[allow(dead_code)]
pub(super) fn set_list_settings_path(path: Option<PathBuf>) {
    LIST_SETTINGS_PATH_OVERRIDE.with(|cell| {
        *cell.borrow_mut() = path;
    });
    LIST_VIEW_STORE.with(|cell| {
        let mut store = cell.borrow_mut();
        store.loaded = false;
        store.loaded_path = None;
    });
}

/// Load persisted settings once per configured path (fail-safe: missing or
/// corrupt files behave like an empty store).
fn ensure_list_settings_loaded() {
    let path = configured_list_settings_path();
    let need = LIST_VIEW_STORE.with(|cell| {
        let store = cell.borrow();
        !store.loaded || store.loaded_path != path
    });
    if !need {
        return;
    }
    let disk = match &path {
        Some(path) => remove_1c::forms::ListSettingsStore::load(path),
        None => remove_1c::forms::ListSettingsStore::new(),
    };
    let mut map = std::collections::HashMap::new();
    for ((user, object), settings) in disk.iter() {
        map.insert((user.clone(), object.clone()), settings.clone());
    }
    LIST_VIEW_STORE.with(|cell| {
        let mut store = cell.borrow_mut();
        store.settings = map;
        store.loaded = true;
        store.loaded_path = path;
    });
}

/// Persist the whole in-memory settings map to the configured file
/// atomically. Write failures are non-fatal (the session keeps working).
fn persist_list_settings() {
    let Some(path) = configured_list_settings_path() else {
        return;
    };
    let snapshot = LIST_VIEW_STORE.with(|cell| {
        let store = cell.borrow();
        let mut out = remove_1c::forms::ListSettingsStore::new();
        for ((user, object), settings) in &store.settings {
            out.insert(user.clone(), object.clone(), settings.clone());
        }
        out
    });
    let _ = snapshot.save(path);
}

#[derive(Debug, Clone)]
pub(super) struct FilterPanelLayout {
    pub rect: egui::Rect,
    pub close: egui::Rect,
    pub field: egui::Rect,
    pub op: egui::Rect,
    pub value: egui::Rect,
    pub add: egui::Rect,
    pub filter_remove: Vec<egui::Rect>,
    pub filters_prev: Option<egui::Rect>,
    pub filters_next: Option<egui::Rect>,
    pub col_toggle: Vec<(egui::Rect, String)>,
    pub col_up: Vec<(egui::Rect, String)>,
    pub col_down: Vec<(egui::Rect, String)>,
    pub cols_prev: Option<egui::Rect>,
    pub cols_next: Option<egui::Rect>,
    pub clear_filters: egui::Rect,
    pub reset_sort: egui::Rect,
    pub reset_all: egui::Rect,
}

const FILTER_PANEL_ROWS: usize = 4;
const FILTER_PANEL_ROW_H: f32 = 23.0;

pub(super) fn filter_panel_rect(base: egui::Pos2, w: f32) -> egui::Rect {
    let cmd_y = base.y + CONTENT_Y + 52.0;
    let panel_w = (w - 24.0).clamp(360.0, 560.0);
    let x = base.x + (w - panel_w - 12.0).max(12.0);
    egui::Rect::from_min_size(egui::pos2(x, cmd_y + 34.0), egui::vec2(panel_w, 410.0))
}

/// Search field rectangle of the read-only register list toolbar.
pub(super) fn register_list_search_rect(base: egui::Pos2, w: f32) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(base.x + (w - 216.0).max(12.0), base.y + CONTENT_Y + 52.0),
        egui::vec2(200.0, 26.0),
    )
}

fn build_filter_panel_layout(
    base: egui::Pos2,
    w: f32,
    filters_len: usize,
    cols_len: usize,
    filter_scroll: usize,
    col_scroll: usize,
    visible_cols: &[String],
) -> FilterPanelLayout {
    let rect = filter_panel_rect(base, w);
    let inner_l = rect.left() + 10.0;
    let inner_r = rect.right() - 10.0;
    let inner_w = (inner_r - inner_l).max(20.0);
    let top = rect.top();
    let close = egui::Rect::from_min_size(
        egui::pos2(inner_r - 22.0, top + 6.0),
        egui::vec2(22.0, 20.0),
    );
    let field_w = ((inner_w - 6.0) / 2.0).max(20.0);
    let field = egui::Rect::from_min_size(egui::pos2(inner_l, top + 38.0), egui::vec2(field_w, 26.0));
    let op = egui::Rect::from_min_size(
        egui::pos2(inner_l + field_w + 6.0, top + 38.0),
        egui::vec2(field_w, 26.0),
    );
    let add_w = 88.0;
    let add = egui::Rect::from_min_size(
        egui::pos2(inner_r - add_w, top + 70.0),
        egui::vec2(add_w, 26.0),
    );
    let value = egui::Rect::from_min_size(
        egui::pos2(inner_l, top + 70.0),
        egui::vec2((inner_r - add_w - 6.0 - inner_l).max(20.0), 26.0),
    );
    // active filters section
    let mut filters_prev = None;
    let mut filters_next = None;
    if filters_len > FILTER_PANEL_ROWS {
        filters_prev = Some(egui::Rect::from_min_size(
            egui::pos2(inner_r - 48.0, top + 121.0),
            egui::vec2(22.0, 18.0),
        ));
        filters_next = Some(egui::Rect::from_min_size(
            egui::pos2(inner_r - 24.0, top + 121.0),
            egui::vec2(22.0, 18.0),
        ));
    }
    let mut filter_remove = Vec::new();
    let shown_filters = filters_len
        .saturating_sub(filter_scroll)
        .min(FILTER_PANEL_ROWS);
    for row in 0..shown_filters {
        let y = top + 143.0 + row as f32 * FILTER_PANEL_ROW_H;
        filter_remove.push(egui::Rect::from_min_size(
            egui::pos2(inner_r - 20.0, y + 1.0),
            egui::vec2(20.0, 20.0),
        ));
    }
    // columns section
    let mut cols_prev = None;
    let mut cols_next = None;
    if cols_len > FILTER_PANEL_ROWS {
        cols_prev = Some(egui::Rect::from_min_size(
            egui::pos2(inner_r - 48.0, top + 241.0),
            egui::vec2(22.0, 18.0),
        ));
        cols_next = Some(egui::Rect::from_min_size(
            egui::pos2(inner_r - 24.0, top + 241.0),
            egui::vec2(22.0, 18.0),
        ));
    }
    let mut col_toggle = Vec::new();
    let mut col_up = Vec::new();
    let mut col_down = Vec::new();
    let shown_cols = cols_len
        .saturating_sub(col_scroll)
        .min(FILTER_PANEL_ROWS);
    for row in 0..shown_cols {
        let y = top + 262.0 + row as f32 * FILTER_PANEL_ROW_H;
        if let Some(key) = visible_cols.get(col_scroll + row) {
            let down = egui::Rect::from_min_size(
                egui::pos2(inner_r - 22.0, y + 1.0),
                egui::vec2(21.0, 20.0),
            );
            let up = egui::Rect::from_min_size(
                egui::pos2(inner_r - 46.0, y + 1.0),
                egui::vec2(21.0, 20.0),
            );
            let toggle = egui::Rect::from_min_size(
                egui::pos2(inner_l, y),
                egui::vec2((inner_r - 50.0 - inner_l).max(20.0), 22.0),
            );
            col_toggle.push((toggle, key.clone()));
            col_up.push((up, key.clone()));
            col_down.push((down, key.clone()));
        }
    }
    // footer buttons
    let btn_w = ((inner_w - 12.0) / 3.0).max(20.0);
    let fy = top + 368.0;
    let clear_filters =
        egui::Rect::from_min_size(egui::pos2(inner_l, fy), egui::vec2(btn_w, 26.0));
    let reset_sort = egui::Rect::from_min_size(
        egui::pos2(inner_l + btn_w + 6.0, fy),
        egui::vec2(btn_w, 26.0),
    );
    let reset_all = egui::Rect::from_min_size(
        egui::pos2(inner_l + 2.0 * (btn_w + 6.0), fy),
        egui::vec2(btn_w, 26.0),
    );
    FilterPanelLayout {
        rect,
        close,
        field,
        op,
        value,
        add,
        filter_remove,
        filters_prev,
        filters_next,
        col_toggle,
        col_up,
        col_down,
        cols_prev,
        cols_next,
        clear_filters,
        reset_sort,
        reset_all,
    }
}

/// Layout computed by the last filter-panel frame (tests use it to click).
#[allow(dead_code)]
pub(super) fn filter_panel_layout() -> Option<FilterPanelLayout> {
    LAST_FILTER_PANEL_LAYOUT.with(|cell| cell.borrow().clone())
}

/// Current draft state of the filter panel.
#[allow(dead_code)]
pub(super) fn filter_panel_state() -> FilterPanelUi {
    LIST_VIEW_STORE.with(|cell| cell.borrow().panel.clone())
}

/// Test/helper API: set the draft field/operator/value of the filter panel.
#[allow(dead_code)]
pub(super) fn set_filter_panel_draft(field_idx: usize, op_idx: usize, value: &str) {
    LIST_VIEW_STORE.with(|cell| {
        let mut store = cell.borrow_mut();
        store.panel.field_idx = field_idx;
        store.panel.op_idx = op_idx;
        store.panel.value = value.to_string();
        store.panel.error = None;
    });
}

/// Stored settings for a `(user, object)` pair (tests / inspection).
#[allow(dead_code)]
pub(super) fn stored_list_settings(user: &str, object: &str) -> Option<ListSettings> {
    ensure_list_settings_loaded();
    LIST_VIEW_STORE.with(|cell| {
        cell.borrow()
            .settings
            .get(&(user.to_string(), object.to_string()))
            .cloned()
    })
}

/// Clear all in-memory settings and panel state but keep the configured file
/// path (simulates an application restart in persistence tests).
#[allow(dead_code)]
pub(super) fn clear_list_view_memory() {
    LIST_VIEW_STORE.with(|cell| {
        let mut store = cell.borrow_mut();
        store.settings.clear();
        store.applied.clear();
        store.panel = FilterPanelUi::default();
        store.loaded = false;
        store.loaded_path = None;
    });
    LAST_FILTER_PANEL_LAYOUT.with(|cell| {
        *cell.borrow_mut() = None;
    });
}

/// Clear all in-memory settings, panel state and the path override
/// (test isolation helper).
#[allow(dead_code)]
pub(super) fn reset_list_view_store() {
    LIST_SETTINGS_PATH_OVERRIDE.with(|cell| {
        *cell.borrow_mut() = None;
    });
    clear_list_view_memory();
}

/// Text displayed for an element/cell after conditional appearance:
/// `Текст`/`Текст = поле` (via `appearance_display_text`) followed by a
/// numeric `Формат` pattern (`ЧДЦ=2; ЧРГ=1` or an MXL descriptor/mask).
pub(super) fn enterprise_appearance_text(
    format: &AppearanceFormat,
    values: &BTreeMap<String, Value>,
    original: &str,
) -> String {
    let base = appearance_display_text(format, values, original);
    if let Some(pattern) = format.format.as_deref() {
        if let Some(formatted) =
            remove_1c::forms::runtime::apply_number_format_pattern(pattern, &base)
        {
            return formatted;
        }
    }
    base
}

fn name_eq_ci(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
}

fn column_matches_key(column: &ListColumn, key: &str) -> bool {
    name_eq_ci(&column.key, key)
        || name_eq_ci(&column.name, key)
        || name_eq_ci(&column.title, key)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterFieldKind {
    Bool,
    Number,
    Date,
    String,
}

fn gui_parse_bool(text: &str) -> Option<bool> {
    match text.trim().to_lowercase().as_str() {
        "да" | "истина" | "true" | "1" | "yes" | "+" => Some(true),
        "нет" | "ложь" | "false" | "0" | "no" | "-" => Some(false),
        _ => None,
    }
}

fn gui_date_valid(text: &str) -> bool {
    let s = text.trim();
    if s.is_empty() {
        return false;
    }
    let (date_part, time_part) = if let Some((d, t)) = s.split_once(' ') {
        (d, t)
    } else if let Some((d, t)) = s.split_once('T') {
        (d, t)
    } else {
        (s, "")
    };
    let (day, month, year) = if date_part.contains('.') {
        let mut parts = date_part.split('.');
        let (Some(d), Some(m), Some(y)) = (parts.next(), parts.next(), parts.next()) else {
            return false;
        };
        if parts.next().is_some() {
            return false;
        }
        let (Ok(d), Ok(m), Ok(y)) = (
            d.parse::<u32>(),
            m.parse::<u32>(),
            y.parse::<u32>(),
        ) else {
            return false;
        };
        (d, m, y)
    } else if date_part.contains('-') {
        let mut parts = date_part.split('-');
        let (Some(y), Some(m), Some(d)) = (parts.next(), parts.next(), parts.next()) else {
            return false;
        };
        if parts.next().is_some() {
            return false;
        }
        let (Ok(y), Ok(m), Ok(d)) = (
            y.parse::<u32>(),
            m.parse::<u32>(),
            d.parse::<u32>(),
        ) else {
            return false;
        };
        (d, m, y)
    } else {
        return false;
    };
    if !(1..=31).contains(&day) || !(1..=12).contains(&month) || year == 0 {
        return false;
    }
    if !time_part.trim().is_empty() {
        let mut parts = time_part.trim().split(':');
        let h = parts.next().and_then(|p| p.parse::<u32>().ok());
        let m = parts.next().map(|p| p.parse::<u32>().ok()).unwrap_or(Some(0));
        let sec = parts.next().map(|p| p.parse::<u32>().ok()).unwrap_or(Some(0));
        let (Some(h), Some(m), Some(sec)) = (h, m, sec) else {
            return false;
        };
        if parts.next().is_some() || h > 23 || m > 59 || sec > 59 {
            return false;
        }
    }
    true
}

fn filter_field_kind(list: &ListForm, column: &ListColumn) -> FilterFieldKind {
    if column.checkbox {
        return FilterFieldKind::Bool;
    }
    for idx in 0..list.rows.len().min(8) {
        match list.field_value(idx, &column.key) {
            Some(Value::Number(_)) => return FilterFieldKind::Number,
            Some(Value::Date(_)) => return FilterFieldKind::Date,
            Some(Value::Bool(_)) => return FilterFieldKind::Bool,
            Some(Value::String(_)) | Some(Value::Ref(_)) => return FilterFieldKind::String,
            _ => {}
        }
    }
    match column.key.to_lowercase().as_str() {
        "проведен" | "posted" | "пометкаудаления" | "deletionmark" | "marked" => {
            FilterFieldKind::Bool
        }
        "дата" | "date" | "период" => FilterFieldKind::Date,
        _ => FilterFieldKind::String,
    }
}

/// One command button of a generic (layout-driven) item form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GenericButton {
    pub name: String,
    pub title: String,
    pub action: String,
}

/// Collects every visible button of a form model in layout order and resolves
/// its command title/action (falling back to the button name when the model has
/// no declared command).
pub(super) fn generic_button_infos(model: &FormModel) -> Vec<GenericButton> {
    let mut out = Vec::new();
    collect_generic_button_infos(&model.elements, model, &mut out);
    for group in &model.groups {
        if !group.visible {
            continue;
        }
        let children: &[remove_1c::forms::FormElement] =
            if group.kind == GroupKind::Pages {
                group
                    .current_page()
                    .map(|p| p.children.as_slice())
                    .unwrap_or(&[])
            } else {
                group.children.as_slice()
            };
        collect_generic_button_infos(children, model, &mut out);
    }
    out
}

fn collect_generic_button_infos(
    elements: &[remove_1c::forms::FormElement],
    model: &FormModel,
    out: &mut Vec<GenericButton>,
) {
    for element in elements {
        if !element.visible {
            continue;
        }
        if element.kind == ElementKind::Button {
            push_generic_button_info(element, model, out);
        }
        collect_generic_button_infos(&element.children, model, out);
    }
}

fn push_generic_button_info(
    element: &remove_1c::forms::FormElement,
    model: &FormModel,
    out: &mut Vec<GenericButton>,
) {
    let cmd = model
        .commands
        .iter()
        .find(|c| {
            c.name.eq_ignore_ascii_case(&element.name)
                || (!element.title.is_empty()
                    && (c.title.eq_ignore_ascii_case(&element.title)
                        || c.name.eq_ignore_ascii_case(&element.title)))
        });
    let action = cmd
        .map(|c| c.action.clone())
        .filter(|a| !a.trim().is_empty())
        .unwrap_or_else(|| element.name.to_lowercase());
    let title = if !element.title.trim().is_empty() {
        element.title.clone()
    } else if let Some(cmd) = cmd {
        cmd.title.clone()
    } else {
        element.name.clone()
    };
    out.push(GenericButton {
        name: element.name.clone(),
        title,
        action,
    });
}

/// Lays out buttons in wrapping rows inside `[left, left + width]`.
pub(super) fn flow_layout_buttons(
    buttons: &[GenericButton],
    left: f32,
    top: f32,
    width: f32,
) -> Vec<(egui::Rect, GenericButton)> {
    let width = width.max(72.0);
    let gap = 6.0;
    let row_h = 26.0;
    let mut x = left;
    let mut y = top;
    let mut out = Vec::with_capacity(buttons.len());
    for button in buttons {
        let w = ((button.title.chars().count() as f32) * 7.0 + 24.0).clamp(72.0, width);
        if x > left && x + w > left + width {
            x = left;
            y += row_h + gap;
        }
        let rect = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, row_h));
        out.push((rect, button.clone()));
        x += w + gap;
    }
    out
}

fn element_in_tree<'a>(
    elements: &'a [remove_1c::forms::FormElement],
    name: &str,
) -> Option<&'a remove_1c::forms::FormElement> {
    for element in elements {
        if element.name.eq_ignore_ascii_case(name) {
            return Some(element);
        }
        if let Some(found) = element_in_tree(&element.children, name) {
            return Some(found);
        }
    }
    None
}

/// Resolves a layout field element to the actual key used in `ItemForm::fields`
/// (form data path, element name, or the trailing segment of a dotted path).
fn resolve_item_field_key(
    name: &str,
    data_path: &str,
    values: &BTreeMap<String, String>,
) -> String {
    let mut candidates: Vec<&str> = Vec::new();
    if !data_path.trim().is_empty() {
        candidates.push(data_path.trim());
    }
    if !name.trim().is_empty() {
        candidates.push(name.trim());
    }
    let mut expanded: Vec<String> = Vec::new();
    for candidate in &candidates {
        if let Some(last) = candidate.rsplit('.').next() {
            if !last.is_empty() && last != *candidate {
                expanded.push(last.to_string());
            }
        }
    }
    for candidate in &candidates {
        if let Some((key, _)) = values
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(candidate))
        {
            return key.clone();
        }
    }
    for suffix in &expanded {
        if let Some((key, _)) = values
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(suffix))
        {
            return key.clone();
        }
    }
    if !data_path.trim().is_empty() {
        data_path.trim().to_string()
    } else {
        name.to_string()
    }
}

/// Planned field/checkbox inside a group panel.
#[derive(Clone, Debug)]
pub(super) struct GroupFieldLayout {
    /// Editable input-box rect (or checkbox square for checkboxes).
    pub rect: egui::Rect,
    pub label_pos: egui::Pos2,
    pub name: String,
    pub title: String,
    pub data_path: String,
    pub checkbox: bool,
}

/// Rows visible in an interactive group table before wheel scrolling.
pub(super) const GROUP_TABLE_VISIBLE_ROWS: usize = 5;

/// Planned table preview inside a group panel.
#[derive(Clone, Debug)]
pub(super) struct GroupTableLayout {
    pub rect: egui::Rect,
    pub name: String,
    pub data_path: String,
    /// `(column name, column title)`.
    pub columns: Vec<(String, String)>,
    /// `(layout element name, data path)` for each column, used for
    /// conditional-appearance selection matching.
    pub column_elements: Vec<(String, String)>,
}

/// Planned geometry of one form group/panel (buttons, fields, tables, texts,
/// tabs, nested panels) used to draw and hit-test generic item form groups.
pub(super) struct GroupPanelLayout {
    pub rect: egui::Rect,
    pub title: String,
    /// `(rect, page name, page title, active)`
    pub tabs: Vec<(egui::Rect, String, String, bool)>,
    pub buttons: Vec<(egui::Rect, String, String, String)>,
    pub texts: Vec<(egui::Pos2, String)>,
    pub nested: Vec<(egui::Rect, String)>,
    pub fields: Vec<GroupFieldLayout>,
    pub tables: Vec<GroupTableLayout>,
}

/// Candidate form-module handler names for a 1C change event
/// (`ПриИзменении` / `OnChange`) of the given form element or attribute.
fn change_event_candidates(names: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in names {
        let n = name.trim();
        if n.is_empty() {
            continue;
        }
        for suffix in ["ПриИзменении", "OnChange"] {
            let c = format!("{}{}", n, suffix);
            if !out.iter().any(|x| x.eq_ignore_ascii_case(&c)) {
                out.push(c);
            }
        }
    }
    out
}

/// Candidate handler names after a tabular-section cell edit: row-change
/// handlers of the section/table element and change handlers of the column.
fn row_change_event_candidates(section: &str, column: &str) -> Vec<String> {
    let mut out = vec![
        format!("{}ПриИзмененииСтроки", section),
        format!("{}OnRowChange", section),
        format!("{}ПриИзменении", section),
    ];
    if !column.trim().is_empty() {
        out.extend(change_event_candidates(&[column]));
    }
    out
}

fn layout_group_children(
    children: &[remove_1c::forms::FormElement],
    info: &BTreeMap<String, (String, String)>,
    left: f32,
    top: f32,
    width: f32,
    buttons: &mut Vec<(egui::Rect, String, String, String)>,
    texts: &mut Vec<(egui::Pos2, String)>,
    nested: &mut Vec<(egui::Rect, String)>,
    fields: &mut Vec<GroupFieldLayout>,
    tables: &mut Vec<GroupTableLayout>,
) -> f32 {
    let gap = 6.0;
    let row_h = 26.0;
    let mut x = left;
    let mut y = top;
    let mut in_row = false;
    for child in children {
        if !child.visible {
            continue;
        }
        if child.kind == ElementKind::Button {
            let fallback_title = if child.title.trim().is_empty() {
                child.name.clone()
            } else {
                child.title.clone()
            };
            let fallback_action = child.name.to_lowercase();
            let (map_title, map_action) = info
                .get(&child.name.to_lowercase())
                .cloned()
                .unwrap_or((fallback_title, fallback_action));
            let title = if child.title.trim().is_empty() {
                map_title
            } else {
                child.title.clone()
            };
            let w = ((title.chars().count() as f32) * 7.0 + 24.0).clamp(72.0, width.max(72.0));
            if in_row && x + w > left + width {
                x = left;
                y += row_h + gap;
            }
            let rect = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, row_h));
            buttons.push((rect, child.name.clone(), title, map_action));
            x += w + gap;
            in_row = true;
        } else if matches!(child.kind, ElementKind::Field | ElementKind::CheckBox) {
            if in_row {
                x = left;
                y += row_h + gap;
                in_row = false;
            }
            let title = if child.title.trim().is_empty() {
                child.name.clone()
            } else {
                child.title.clone()
            };
            if child.kind == ElementKind::CheckBox {
                let box_rect =
                    egui::Rect::from_min_size(egui::pos2(left + 8.0, y + 3.0), egui::vec2(18.0, 18.0));
                fields.push(GroupFieldLayout {
                    rect: box_rect,
                    label_pos: egui::pos2(left + 32.0, y + 4.0),
                    name: child.name.clone(),
                    title,
                    data_path: child.data_path.clone(),
                    checkbox: true,
                });
                y += 26.0;
            } else {
                let label_w = ((title.chars().count() as f32) * 7.0 + 10.0).clamp(70.0, 150.0);
                let box_w = (width - label_w - 12.0).clamp(90.0, 260.0);
                let rect =
                    egui::Rect::from_min_size(egui::pos2(left + 8.0 + label_w, y + 1.0), egui::vec2(box_w, 24.0));
                fields.push(GroupFieldLayout {
                    rect,
                    label_pos: egui::pos2(left + 8.0, y + 5.0),
                    name: child.name.clone(),
                    title,
                    data_path: child.data_path.clone(),
                    checkbox: false,
                });
                y += 28.0;
            }
        } else if child.kind == ElementKind::Table {
            if in_row {
                x = left;
                y += row_h + gap;
                in_row = false;
            }
            let title = if child.title.trim().is_empty() {
                child.name.clone()
            } else {
                child.title.clone()
            };
            let mut columns: Vec<(String, String)> = Vec::new();
            let mut column_elements: Vec<(String, String)> = Vec::new();
            for c in child.children.iter().filter(|c| c.visible) {
                // Layout column elements may be named after the element
                // (`ТоварыНоменклатура`) while the data path points to the
                // tabular-section attribute (`Товары.Номенклатура`). Use
                // the data-path tail as the row-map key.
                let name = c
                    .data_path
                    .rsplit('.')
                    .next()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(c.name.as_str())
                    .to_string();
                let title = if c.title.trim().is_empty() {
                    name.clone()
                } else {
                    c.title.clone()
                };
                column_elements.push((c.name.clone(), c.data_path.clone()));
                columns.push((name, title));
            }
            let table_top = y + 22.0;
            let table_h = 22.0
                + 22.0 * GROUP_TABLE_VISIBLE_ROWS as f32
                + 26.0;
            tables.push(GroupTableLayout {
                rect: egui::Rect::from_min_size(
                    egui::pos2(left + 8.0, table_top),
                    egui::vec2((width - 16.0).max(120.0), table_h),
                ),
                name: child.name.clone(),
                data_path: child.data_path.clone(),
                columns,
                column_elements,
            });
            texts.push((egui::pos2(left + 8.0, y + 2.0), title));
            y = table_top + table_h + 8.0;
        } else if !child.children.is_empty() {
            if in_row {
                x = left;
                y += row_h + gap;
                in_row = false;
            }
            let inner_width = (width - 16.0).max(40.0);
            let inner_top = y + 24.0;
            let bottom = layout_group_children(
                &child.children,
                info,
                left + 8.0,
                inner_top,
                inner_width,
                buttons,
                texts,
                nested,
                fields,
                tables,
            );
            let title = if child.title.trim().is_empty() {
                child.name.clone()
            } else {
                child.title.clone()
            };
            let rect = egui::Rect::from_min_size(
                egui::pos2(left, y),
                egui::vec2(width, (bottom - y + 6.0).max(26.0)),
            );
            nested.push((rect, title));
            y = rect.bottom() + gap;
            x = left;
        } else {
            if in_row {
                x = left;
                y += row_h + gap;
                in_row = false;
            }
            let title = if child.title.trim().is_empty() {
                child.name.clone()
            } else {
                child.title.clone()
            };
            if child.kind == ElementKind::Label {
                texts.push((egui::pos2(left + 8.0, y + 4.0), title));
            } else {
                texts.push((egui::pos2(left + 8.0, y + 4.0), format!("• {}", title)));
            }
            y += 22.0;
        }
    }
    if in_row {
        y += row_h;
    }
    y
}

pub(super) fn layout_group_panel(
    group: &FormGroup,
    info: &BTreeMap<String, (String, String)>,
    left: f32,
    top: f32,
    width: f32,
) -> GroupPanelLayout {
    let title = if group.title.trim().is_empty() {
        group.name.clone()
    } else {
        group.title.clone()
    };
    let mut cy = top + 28.0;
    let mut tabs = Vec::new();
    if group.kind == GroupKind::Pages {
        let mut cx = left + 8.0;
        for (pi, page) in group.pages.iter().enumerate() {
            let page_title = if page.title.trim().is_empty() {
                page.name.clone()
            } else {
                page.title.clone()
            };
            let tw = ((page_title.chars().count() as f32) * 7.0 + 18.0)
                .clamp(60.0, width.max(60.0));
            let rect = egui::Rect::from_min_size(egui::pos2(cx, cy), egui::vec2(tw, 22.0));
            tabs.push((rect, page.name.clone(), page_title, pi == group.current_page));
            cx += tw + 4.0;
        }
        cy += 26.0;
    }
    let empty: Vec<remove_1c::forms::FormElement> = Vec::new();
    let children = if group.kind == GroupKind::Pages {
        group
            .current_page()
            .map(|p| p.children.as_slice())
            .unwrap_or(empty.as_slice())
    } else {
        group.children.as_slice()
    };
    let mut buttons = Vec::new();
    let mut texts = Vec::new();
    let mut nested = Vec::new();
    let mut fields = Vec::new();
    let mut tables = Vec::new();
    let bottom = layout_group_children(
        children,
        info,
        left + 8.0,
        cy,
        (width - 16.0).max(40.0),
        &mut buttons,
        &mut texts,
        &mut nested,
        &mut fields,
        &mut tables,
    );
    let height = (bottom - top + 6.0).max(34.0);
    let rect = egui::Rect::from_min_size(egui::pos2(left, top), egui::vec2(width, height));
    GroupPanelLayout {
        rect,
        title,
        tabs,
        buttons,
        texts,
        nested,
        fields,
        tables,
    }
}

/// Conditional appearance of a whole list row (rules selecting the list/table
/// element or a rule with an empty selection).
pub(super) fn list_row_appearance(
    model: &FormModel,
    table_names: &[String],
    values: &BTreeMap<String, Value>,
) -> AppearanceFormat {
    let mut names = table_names.to_vec();
    if names.is_empty() {
        names.push("Список".to_string());
    }
    model.appearance_format_for_names(&names, values)
}

/// Conditional appearance of one list cell: matches rules selecting the
/// column (key/name/title/data path), its table/list element, or form-wide
/// rules.
pub(super) fn list_cell_appearance(
    model: &FormModel,
    table_names: &[String],
    column: &ListColumn,
    values: &BTreeMap<String, Value>,
) -> AppearanceFormat {
    let mut names: Vec<String> = Vec::new();
    for name in [
        column.key.as_str(),
        column.name.as_str(),
        column.title.as_str(),
        column.data_path.as_str(),
    ] {
        let name = name.trim();
        if !name.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            names.push(name.to_string());
        }
        if let Some((_, tail)) = name.split_once('.') {
            let tail = tail.trim();
            if !tail.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(tail)) {
                names.push(tail.to_string());
            }
        }
    }
    for table in table_names {
        if !table.trim().is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(table)) {
            names.push(table.clone());
        }
    }
    model.appearance_format_for_names(&names, values)
}

/// Confirmation text of the catalog list Delete command. The dialog really
/// deletes the item (`ListForm::delete_selected`), so it must not claim that
/// the item is only marked for deletion.
pub(super) fn catalog_delete_prompt(name: &str) -> String {
    format!("Удалить \"{}\"?", name)
}

fn right_label_ru(right: Right) -> &'static str {
    match right {
        Right::Read => "Чтение",
        Right::Insert => "Добавление",
        Right::Update => "Изменение",
        Right::Delete => "Удаление",
        Right::Post => "Проведение",
        Right::Administration => "Администрирование",
    }
}

// ---- Reference choice forms in item forms ---------------------------------

/// Target edited when the user confirms a choice form: an item field or one
/// tabular-section cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ChoiceTarget {
    Field(String),
    Cell {
        section: String,
        row: usize,
        col: String,
    },
}

impl ChoiceTarget {
    #[allow(dead_code)]
    pub(super) fn describe(&self) -> String {
        match self {
            ChoiceTarget::Field(name) => format!("поле «{}»", name),
            ChoiceTarget::Cell { section, row, col } => {
                format!("ячейка «{}.{}» (строка {})", section, col, row + 1)
            }
        }
    }
}

struct ChoiceDialogState {
    form: ChoiceForm,
    target: ChoiceTarget,
    object: String,
    search: String,
    error: Option<String>,
}

/// Snapshot of the open choice dialog (used by tests and inspection).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChoiceDialogInfo {
    pub target: ChoiceTarget,
    pub object: String,
    pub search: String,
    pub rows: Vec<(String, String)>,
    pub selected: Option<String>,
    pub error: Option<String>,
}

thread_local! {
    static CHOICE_DIALOG: std::cell::RefCell<Option<ChoiceDialogState>> =
        const { std::cell::RefCell::new(None) };
    static LAST_CHOICE_BUTTON_HITS: std::cell::RefCell<Vec<(egui::Rect, ChoiceTarget, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

pub(super) fn choice_dialog_is_open() -> bool {
    CHOICE_DIALOG.with(|cell| cell.borrow().is_some())
}

pub(super) fn close_choice_dialog() {
    CHOICE_DIALOG.with(|cell| {
        *cell.borrow_mut() = None;
    });
}

#[allow(dead_code)]
pub(super) fn choice_dialog_info() -> Option<ChoiceDialogInfo> {
    CHOICE_DIALOG.with(|cell| {
        cell.borrow().as_ref().map(|st| ChoiceDialogInfo {
            target: st.target.clone(),
            object: st.object.clone(),
            search: st.search.clone(),
            rows: st
                .form
                .visible_rows()
                .iter()
                .map(|r| (r.key.clone(), r.description.clone()))
                .collect(),
            selected: st.form.selected_row().map(|r| r.key.clone()),
            error: st.error.clone(),
        })
    })
}

/// Choice buttons painted by the last generic item form frame:
/// `(button rect, target, referenced metadata object)`.
#[allow(dead_code)]
pub(super) fn last_choice_button_hits() -> Vec<(egui::Rect, ChoiceTarget, String)> {
    LAST_CHOICE_BUTTON_HITS.with(|cell| cell.borrow().clone())
}

fn sync_choice_selection(form: &mut ChoiceForm) {
    let visible = form.filtered_indices_view();
    if let Some(sel) = form.list.selected {
        if visible.contains(&sel) {
            return;
        }
    }
    match visible.first().copied() {
        Some(first) => form.list.select(first),
        None => form.list.selected = None,
    }
}

fn ref_target_from_type(config: &Configuration, ty: Option<&TypeDef>) -> Option<String> {
    let TypeDef::Ref { object } = ty? else {
        return None;
    };
    let target = config.object(object)?;
    if matches!(target.kind, ObjectKind::Catalog | ObjectKind::Document) {
        Some(target.name.clone())
    } else {
        None
    }
}

fn form_field_ref_target(
    config: &Configuration,
    model: &FormModel,
    object: &str,
    field: &str,
) -> Option<String> {
    if let Some(obj) = config.object(object) {
        if let Some(attr) = obj
            .attributes
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(field))
        {
            if let Some(target) = ref_target_from_type(config, Some(&attr.ty)) {
                return Some(target);
            }
        }
    }
    model
        .attributes
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(field))
        .and_then(|a| ref_target_from_type(config, a.ty.as_ref()))
}

fn tabular_field_ref_target(
    config: &Configuration,
    object: &str,
    section: &str,
    column: &str,
) -> Option<String> {
    let obj = config.object(object)?;
    let ts = obj
        .tabular_sections
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(section))?;
    let attr = ts
        .attributes
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(column))?;
    ref_target_from_type(config, Some(&attr.ty))
}

// ---- Legacy (demo) enterprise shell title-bar search ----------------------

#[derive(Default)]
struct LegacySearchUi {
    active: bool,
    query: String,
    selected: usize,
}

thread_local! {
    static LEGACY_SEARCH: std::cell::RefCell<LegacySearchUi> =
        std::cell::RefCell::new(LegacySearchUi::default());
    static LEGACY_SEARCH_LAYOUT: std::cell::RefCell<Option<LegacySearchLayout>> =
        const { std::cell::RefCell::new(None) };
}

/// Title-bar search box geometry of the legacy enterprise shell.
pub(super) fn legacy_title_search_rect(base: egui::Pos2, w: f32) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(base.x + w - 237.0 - 298.0, base.y + 4.0),
        egui::vec2(298.0, 22.0),
    )
}

pub(super) fn legacy_search_is_active() -> bool {
    LEGACY_SEARCH.with(|cell| cell.borrow().active)
}

pub(super) fn legacy_search_query() -> String {
    LEGACY_SEARCH.with(|cell| cell.borrow().query.clone())
}

pub(super) fn reset_legacy_search() {
    LEGACY_SEARCH.with(|cell| {
        *cell.borrow_mut() = LegacySearchUi::default();
    });
    LEGACY_SEARCH_LAYOUT.with(|cell| {
        *cell.borrow_mut() = None;
    });
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LegacySearchLayout {
    pub popup: egui::Rect,
    pub rows: Vec<(egui::Rect, usize)>,
}

#[allow(dead_code)]
pub(super) fn legacy_search_layout() -> Option<LegacySearchLayout> {
    LEGACY_SEARCH_LAYOUT.with(|cell| cell.borrow().clone())
}

/// Ranked indices into `enterprise_commands` matching `query` (exact, prefix,
/// then substring over title/name, at most 10 rows).
pub(super) fn legacy_search_hits(commands: &[EnterpriseCommand], query: &str) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(u8, usize)> = Vec::new();
    for (idx, cmd) in commands.iter().enumerate() {
        let title = cmd.title.to_lowercase();
        let name = cmd.name.to_lowercase();
        let score = if title == q || name == q {
            Some(0)
        } else if title.starts_with(&q) || name.starts_with(&q) {
            Some(1)
        } else if title.contains(&q) || name.contains(&q) {
            Some(2)
        } else {
            None
        };
        if let Some(s) = score {
            scored.push((s, idx));
        }
    }
    scored.sort_by_key(|(score, idx)| (*score, *idx));
    scored.into_iter().take(10).map(|(_, idx)| idx).collect()
}

fn legacy_command_kind_label(kind: EnterpriseObjectKind) -> &'static str {
    match kind {
        EnterpriseObjectKind::Catalog => "Справочник",
        EnterpriseObjectKind::Document => "Документ",
        EnterpriseObjectKind::Register => "Регистр",
    }
}

pub(super) fn draw_legacy_title_search(p: &egui::Painter, r: egui::Rect) {
    let active = legacy_search_is_active();
    let query = legacy_search_query();
    if !active && query.is_empty() {
        searchbox_title(p, r);
        return;
    }
    p.rect_filled(r, 0.0, TITLE_SEARCH_FILL);
    p.rect_stroke(
        r,
        0.0,
        egui::Stroke::new(1.0, TITLE_SEARCH_BORDER),
        egui::StrokeKind::Inside,
    );
    text(p, r.left() + 6.0, r.top() + 4.0, "⌕", 12.0, egui::Color32::BLACK);
    if query.is_empty() {
        text(
            p,
            r.left() + 14.0,
            r.top() + 4.0,
            "Поиск Ctrl+Shift+F",
            12.0,
            TITLE_SEARCH_PH,
        );
    } else {
        let shown = fit_text_ellipsis(p, &format!("{}|", query), (r.width() - 40.0).max(20.0));
        text(p, r.left() + 24.0, r.top() + 4.0, &shown, 12.0, egui::Color32::BLACK);
    }
    text(
        p,
        r.right() - 18.0,
        r.top() + 4.0,
        "✕",
        12.0,
        if query.is_empty() {
            TITLE_SEARCH_PH
        } else {
            egui::Color32::BLACK
        },
    );
}

/// Prepared display data of the open generic item form, cached behind the
/// item's content fingerprint and screen width. Building it converts every
/// field value to a string, evaluates conditional appearance, resolves
/// reference pickers and lays out command buttons/group panels once instead
/// of doing that on every repaint.
pub(super) struct ItemViewCache {
    pub fingerprint: u64,
    pub width_bits: u32,
    pub title: String,
    pub appearance_text: egui::Color32,
    pub appearance_back: egui::Color32,
    pub is_doc: bool,
    pub number: String,
    pub date: String,
    pub fields: Vec<ItemFieldDisplay>,
    pub field_values: BTreeMap<String, String>,
    pub appearance_values: BTreeMap<String, Value>,
    pub groups: Vec<FormGroup>,
    pub panels: Vec<GroupPanelLayout>,
    pub root_buttons: Vec<GenericButton>,
    pub root_flow: Vec<(egui::Rect, usize)>,
    pub buttons_height: f32,
    pub tables: Vec<ItemTableCache>,
}

pub(super) struct ItemFieldDisplay {
    pub name: String,
    pub title: String,
    pub value: String,
    pub ref_object: Option<String>,
    pub field_text: egui::Color32,
    pub field_back: egui::Color32,
    pub shown_value: String,
}

pub(super) struct ItemTableCache {
    pub section: String,
    pub label: String,
    pub cols: Vec<String>,
    pub col_refs: Vec<Option<String>>,
}

pub(super) fn build_item_view_cache(db: &remove_1c::core::Db, item: &ItemForm, w: f32) -> ItemViewCache {
    let fingerprint = item.view_fingerprint();
    let mut appearance_values = item.fields.to_btree_map();
    appearance_values
        .entry("Номер".to_string())
        .or_insert_with(|| Value::String(item.number.clone()));
    appearance_values
        .entry("Дата".to_string())
        .or_insert_with(|| Value::Date(item.date.clone()));
    appearance_values
        .entry("Проведен".to_string())
        .or_insert_with(|| Value::Bool(item.posted));
    let appearance = item.model.appearance_format_form(&appearance_values);
    let title = appearance
        .title
        .clone()
        .unwrap_or_else(|| item.title());
    let appearance_text = appearance_text_color(&appearance).unwrap_or(egui::Color32::BLACK);
    let appearance_back = appearance_back_color(&appearance).unwrap_or(egui::Color32::WHITE);
    let is_doc = item.model.object_kind == ObjectKind::Document;
    let number = item.number.clone();
    let date = item.date.clone();

    let mut fields: Vec<ItemFieldDisplay> = Vec::new();
    for (k, v) in &item.fields {
        let Some(_) = element_in_tree(&item.model.elements, k) else {
            continue;
        };
        if !item.model.element_visible(k, &appearance_values) {
            continue;
        }
        let title = item
            .model
            .find_element_named(k)
            .map(|e| e.title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| k.to_string());
        let ref_object = form_field_ref_target(&db.config, &item.model, &item.object, k);
        let mut names = vec![k.to_string()];
        if let Some(el) = item.model.find_element_named(k) {
            if !el.name.eq_ignore_ascii_case(k) {
                names.push(el.name.clone());
            }
            if !el.data_path.trim().is_empty() {
                names.push(el.data_path.clone());
            }
        }
        let element_appearance = item
            .model
            .appearance_format_for_names(&names, &appearance_values);
        let field_text =
            appearance_text_color(&element_appearance).unwrap_or(appearance_text);
        let field_back = appearance_back_color(&element_appearance).unwrap_or(appearance_back);
        let value = v.to_1c_string();
        let shown_value =
            enterprise_appearance_text(&element_appearance, &appearance_values, &value);
        fields.push(ItemFieldDisplay {
            name: k.to_string(),
            title,
            value,
            ref_object,
            field_text,
            field_back,
            shown_value,
        });
    }

    let mut field_values: BTreeMap<String, String> = item
        .fields
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_1c_string()))
        .collect();
    field_values
        .entry("Номер".to_string())
        .or_insert_with(|| item.number.clone());
    field_values
        .entry("Дата".to_string())
        .or_insert_with(|| item.date.clone());
    field_values.entry("Проведен".to_string()).or_insert_with(|| {
        if item.posted { "Да".to_string() } else { "Нет".to_string() }
    });

    let obj = db.config.object(&item.object);
    let tables: Vec<ItemTableCache> = item
        .tables
        .iter()
        .map(|(section, rows)| {
            let cols = report_ui::table_section_columns(item, db, section);
            let label = obj
                .and_then(|o| o.tabular_section(section))
                .map(|s| s.synonym.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| section.to_string());
            let col_refs = cols
                .iter()
                .map(|c| tabular_field_ref_target(&db.config, &item.object, section, c))
                .collect();
            let _ = rows;
            ItemTableCache {
                section: section.to_string(),
                label,
                cols,
                col_refs,
            }
        })
        .collect();

    let groups: Vec<FormGroup> = item.model.groups.clone();
    let all_infos = generic_button_infos(&item.model);
    let root_names: HashSet<String> = item
        .model
        .elements
        .iter()
        .filter(|e| e.visible && e.kind == ElementKind::Button)
        .map(|e| e.name.to_lowercase())
        .collect();
    let root_buttons: Vec<GenericButton> = all_infos
        .iter()
        .filter(|b| root_names.contains(&b.name.to_lowercase()))
        .cloned()
        .collect();
    let info_map: BTreeMap<String, (String, String)> = all_infos
        .iter()
        .map(|b| (b.name.to_lowercase(), (b.title.clone(), b.action.clone())))
        .collect();
    let flow = flow_layout_buttons(&root_buttons, 0.0, 0.0, (w - 24.0).max(80.0));
    let buttons_height = flow
        .iter()
        .map(|(r, _)| r.bottom())
        .fold(0.0f32, f32::max)
        + if flow.is_empty() { 0.0 } else { 8.0 };
    let root_flow: Vec<(egui::Rect, usize)> = flow
        .iter()
        .enumerate()
        .map(|(idx, (rect, _))| (*rect, idx))
        .collect();
    let group_width = (w - 16.0).max(120.0);
    let panels: Vec<GroupPanelLayout> = groups
        .iter()
        .map(|group| layout_group_panel(group, &info_map, 0.0, 0.0, group_width))
        .collect();

    ItemViewCache {
        fingerprint,
        width_bits: w.to_bits(),
        title,
        appearance_text,
        appearance_back,
        is_doc,
        number,
        date,
        fields,
        field_values,
        appearance_values,
        groups,
        panels,
        root_buttons,
        root_flow,
        buttons_height,
        tables,
    }
}

impl App {
    /// Show an error to the user. Inside a paint frame `now` starts the toast
    /// immediately; outside one (startup, tests) the `save_notice` slot is
    /// filled so the next frame shows it with the real frame time.
    pub(super) fn report_error(&mut self, message: impl Into<String>, now: Option<f64>) {
        let message = message.into();
        match now {
            Some(t) => self.show_error(message, t),
            None => {
                self.toast_lines = Some(("Ошибка".to_string(), message.clone(), 0.0));
                self.save_notice = Some(("Ошибка".to_string(), message));
            }
        }
    }

    /// Check `object`/`right` for the session user; when denied show a clear
    /// Russian message with the right and object and return `true`.
    pub(super) fn deny_right(&mut self, object: &str, right: Right, now: Option<f64>) -> bool {
        if self.session.has_right(object, right) {
            return false;
        }
        self.report_error(
            format!(
                "Нет прав: {} ({}) на {}",
                right_label_ru(right),
                right.as_str(),
                object
            ),
            now,
        );
        true
    }

    /// Whether writing the open item (`Insert` for a new item, `Update` for an
    /// existing one) is denied; reports the refusal.
    pub(super) fn deny_item_write(&mut self, now: Option<f64>) -> bool {
        let Some(item) = self.session.item.as_ref() else {
            return false;
        };
        let right = if item.is_new {
            Right::Insert
        } else {
            Right::Update
        };
        let object = item.object.clone();
        self.deny_right(&object, right, now)
    }

    /// Whether posting the open document is denied; reports the refusal.
    pub(super) fn deny_item_post(&mut self, now: Option<f64>) -> bool {
        let Some(item) = self.session.item.as_ref() else {
            return false;
        };
        let object = item.object.clone();
        self.deny_right(&object, Right::Post, now)
    }

    /// `right` check on the open item object.
    pub(super) fn deny_item_right(&mut self, right: Right, now: Option<f64>) -> bool {
        let Some(item) = self.session.item.as_ref() else {
            return false;
        };
        let object = item.object.clone();
        self.deny_right(&object, right, now)
    }

    /// Adding a tabular row needs the item write right (`Insert` for a new
    /// item, `Update` for an existing one) and the `Insert` right itself.
    pub(super) fn deny_row_add(&mut self, now: Option<f64>) -> bool {
        self.deny_item_write(now) || self.deny_item_right(Right::Insert, now)
    }

    /// Deleting a tabular row needs the item write right and `Delete`.
    pub(super) fn deny_row_delete(&mut self, now: Option<f64>) -> bool {
        self.deny_item_write(now) || self.deny_item_right(Right::Delete, now)
    }

    pub(super) fn item_line_count(&self) -> usize {
        self.session
            .item
            .as_ref()
            .map(|i| i.table_rows("Товары").len())
            .unwrap_or(0)
    }

    pub(super) fn item_line(&self, line_idx: usize) -> GuiLine {
        let Some(item) = &self.session.item else {
            return GuiLine::default();
        };
        let Some(row) = item.table_rows("Товары").get(line_idx) else {
            return GuiLine::default();
        };
        let nom = match row.get("Номенклатура") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Ref(r)) => r.key.clone(),
            Some(Value::Undefined) | Some(Value::Null) | None => String::new(),
            Some(other) => other.to_1c_string(),
        };
        let num = |key: &str| {
            row.get(key)
                .and_then(|v| v.as_number())
                .unwrap_or(0.0)
        };
        GuiLine {
            nom,
            price: num("Цена"),
            qty: num("Количество"),
            discount: num("Скидка"),
            sum: num("Сумма"),
        }
    }

    pub(super) fn item_number(&self) -> String {
        self.session.item_number()
    }

    pub(super) fn item_date(&self) -> String {
        self.session.item_date()
    }

    pub(super) fn doc_rows(&self) -> Vec<DocRowView> {
        self.session
            .list
            .as_ref()
            .map(|list| {
                list.rows
                    .iter()
                    .map(|r| DocRowView {
                        date: r.date.clone(),
                        number: r.key.clone(),
                        posted: r.posted,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn catalog_rows(&self) -> Vec<(String, String)> {
        if let Some(list) = &self.session.list {
            if list.object_kind == ObjectKind::Catalog {
                return list
                    .rows
                    .iter()
                    .map(|r| (r.description.clone(), r.key.clone()))
                    .collect();
            }
        }
        self.session
            .db
            .catalog_items("Номенклатура")
            .iter()
            .map(|i| (i.description.clone(), i.code.clone()))
            .collect()
    }


    /// Object of the open list (catalog or document), if any.
    pub(super) fn current_list_object(&self) -> Option<(String, ObjectKind)> {
        self.session
            .list
            .as_ref()
            .map(|l| (l.object.clone(), l.object_kind.clone()))
    }

    /// Display title of a configuration object: synonym when present, else name.
    pub(super) fn object_display_title(&self, name: &str) -> String {
        self.session
            .db
            .config
            .object(name)
            .map(|o| {
                let syn = o.synonym.trim();
                if syn.is_empty() {
                    o.name.clone()
                } else {
                    syn.to_string()
                }
            })
            .unwrap_or_else(|| name.to_string())
    }

    /// Header title for list/register screens: in the data-driven enterprise
    /// shell generic default titles («ФормаСписка») and metadata names are
    /// replaced by the object's synonym; the legacy shell keeps its titles.
    pub(super) fn list_display_title(&self, fallback: &str) -> String {
        if self.enterprise_shell.is_none() && !self.enterprise_shell_drawing {
            return fallback.to_string();
        }
        let name = self
            .session
            .list
            .as_ref()
            .map(|l| l.object.clone())
            .or_else(|| self.register_list.as_ref().map(|r| r.list.object.clone()));
        match name {
            Some(n) => self.object_display_title(&n),
            None => fallback.to_string(),
        }
    }

    pub(super) fn sync_dirty(&mut self) {
        self.doc_dirty = self
            .session
            .item
            .as_ref()
            .map(|i| i.dirty)
            .unwrap_or(false);
    }

    pub(super) fn set_tab_cell(&mut self, idx: usize, field: &str, val: &str) {
        let (col, value) = match field {
            "nom" => ("Номенклатура", Value::String(val.to_string())),
            "price" => ("Цена", Value::Number(remove_1c::parse_num(val))),
            "qty" => ("Количество", Value::Number(remove_1c::parse_num(val))),
            "discount" => ("Скидка", Value::Number(remove_1c::parse_num(val))),
            _ => ("Сумма", Value::Number(remove_1c::parse_num(val))),
        };
        let _ = self.session.item_set_cell("Товары", idx, col, value);
        self.sync_dirty();
    }


    /// Startup navigation used by screenshots/automation: open the named
    /// object of the running configuration and optionally its item form.
    pub(super) fn apply_startup_navigation(&mut self) {
        let Some(name) = std::env::var("REMOVE1C_GUI_OPEN")
            .ok()
            .filter(|s| !s.trim().is_empty())
        else {
            return;
        };
        let Some(cmd) = self
            .enterprise_commands
            .iter()
            .find(|c| c.name == name.trim())
            .cloned()
        else {
            return;
        };
        self.session.sel_tab = 1;
        self.open_enterprise_object(&cmd);
        if std::env::var("REMOVE1C_GUI_ITEM").is_ok() {
            match cmd.kind {
                EnterpriseObjectKind::Document => self.create_doc_gui(),
                EnterpriseObjectKind::Catalog => {
                    self.begin_catalog_gui(None);
                }
                EnterpriseObjectKind::Register => {}
            }
        }
    }

    pub(super) fn create_doc_gui(&mut self) {
        let object = self
            .current_list_object()
            .filter(|(_, k)| *k == ObjectKind::Document)
            .map(|(name, _)| name)
            .unwrap_or_else(|| "Заказы".to_string());
        if self.deny_right(&object, Right::Insert, None) {
            return;
        }
        match ItemForm::new_document(&self.session.db, &object) {
            Ok(form) => self.session.item = Some(form),
            Err(e) => {
                let (ok, detail) = self.session.apply_op("enterprise.createDoc", "", "");
                if !ok {
                    let msg = if detail.is_empty() {
                        e.to_string()
                    } else {
                        detail
                    };
                    self.report_error(format!("Не удалось создать документ: {}", msg), None);
                    return;
                }
            }
        }
        if let Some(err) = self
            .session
            .item
            .as_ref()
            .and_then(|i| i.model.module_error.clone())
        {
            self.report_error(format!("Ошибка модуля формы: {}", err), None);
        }
        self.list_scroll = 0.0;
        self.doc_dirty = false;
        self.close_confirm = false;
        self.editing = false;
        self.picker_open = false;
        self.field_focus = 0;
        self.field_buf.clear();
        self.focus_col = 1;
        self.line_sel = 0;
    }

    pub(super) fn open_doc_gui(&mut self, key: &str) -> bool {
        let object = self
            .current_list_object()
            .filter(|(_, k)| *k == ObjectKind::Document)
            .map(|(name, _)| name)
            .unwrap_or_else(|| "Заказы".to_string());
        if self.deny_right(&object, Right::Read, None) {
            return false;
        }
        match ItemForm::open_document(&self.session.db, &object, key) {
            Ok(form) => {
                self.session.item = Some(form);
                self.doc_dirty = false;
                self.close_confirm = false;
                self.editing = false;
                self.picker_open = false;
                self.focus_col = 1;
                self.line_sel = 0;
                self.field_focus = 0;
                self.field_buf.clear();
                self.list_scroll = 0.0;
                if let Some(err) = self
                    .session
                    .item
                    .as_ref()
                    .and_then(|i| i.model.module_error.clone())
                {
                    self.report_error(format!("Ошибка модуля формы: {}", err), None);
                }
                true
            }
            Err(e) => {
                self.report_error(format!("Не удалось открыть документ: {}", e), None);
                false
            }
        }
    }

    pub(super) fn begin_catalog_gui(&mut self, code: Option<&str>) -> bool {
        let catalog = self
            .current_list_object()
            .filter(|(_, k)| *k == ObjectKind::Catalog)
            .map(|(name, _)| name)
            .unwrap_or_else(|| "Номенклатура".to_string());
        let right = if code.is_some() {
            Right::Read
        } else {
            Right::Insert
        };
        if self.deny_right(&catalog, right, None) {
            return false;
        }
        match self.session.begin_catalog_item(&catalog, code) {
            Ok(()) => {
                self.field_focus = 3;
                self.generic_field = None;
                self.field_buf = code
                    .map(|c| {
                        self.session
                            .db
                            .catalog_item(&catalog, c)
                            .map(|i| i.description.clone())
                            .unwrap_or_default()
                    })
                    .unwrap_or_default();
                self.editing = false;
                self.picker_open = false;
                self.list_scroll = 0.0;
                if let Some(err) = self
                    .session
                    .item
                    .as_ref()
                    .and_then(|i| i.model.module_error.clone())
                {
                    self.report_error(format!("Ошибка модуля формы: {}", err), None);
                }
                true
            }
            Err(e) => {
                self.report_error(format!("Не удалось открыть элемент: {}", e), None);
                false
            }
        }
    }


    /// Whether the global F2 shortcut (query constructor) owns F2 right now.
    /// In the enterprise the active list/form screen handles F2 itself
    /// (edit selected item, edit cell, ...) to avoid a double action.
    pub(super) fn f2_opens_query_constructor(&self) -> bool {
        if self.mode_designer {
            return true;
        }
        if self.register_list.is_some() || self.session.item.is_some() {
            return false;
        }
        self.session.list.is_none()
    }

    /// Directory used by the report preview's CSV/HTML save buttons.
    pub(super) fn report_export_dir(&self) -> PathBuf {
        let fallback = self
            .data_snapshot_path
            .as_ref()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(std::env::temp_dir);
        report_ui::export_dir_with_override(fallback)
    }

    /// Builds a report table from the currently visible data:
    /// register list, item form fields, or catalog/document list rows
    /// (respecting the search text and the catalog "marked only" filter).
    pub(super) fn current_report_table(
        &mut self,
    ) -> Option<(String, remove_1c::report::ReportTable)> {
        self.sync_current_list_settings();
        if let Some(reg) = self.register_list.as_ref() {
            let object = reg.list.object.clone();
            let indices: Vec<usize> = (*reg.list.filtered_indices()).clone();
            let table = report_ui::table_from_list_rows(&reg.list, &indices);
            let title = self.object_display_title(&object);
            return Some((title, table));
        }
        if self.session.item.is_some() {
            let object = self
                .session
                .item
                .as_ref()
                .map(|i| i.object.clone())
                .unwrap_or_default();
            let title = self.object_display_title(&object);
            let item = self.session.item.as_ref()?;
            let table = report_ui::table_from_item_fields(item);
            return Some((title, table));
        }
        let (object_name, kind) = self.current_list_object()?;
        let title = self.object_display_title(&object_name);
        let search = self.doc_search.clone();
        let marked_only = self.catalog_filter_marked;
        let list = self.session.list.as_mut()?;
        list.search = search;
        let base = list.filtered_indices();
        let indices: Vec<usize> = if kind == ObjectKind::Catalog && marked_only {
            base.iter()
                .copied()
                .filter(|&i| list.rows.get(i).map(|r| r.marked).unwrap_or(false))
                .collect()
        } else {
            (*base).clone()
        };
        let table = report_ui::table_from_list_rows(list, &indices);
        Some((title, table))
    }

    /// Builds a report table from the current item's tabular section (the
    /// demo «Товары» or the first section of a generic item form).
    pub(super) fn current_table_report(
        &mut self,
    ) -> Option<(String, remove_1c::report::ReportTable)> {
        let item = self.session.item.as_ref()?;
        let section = if item.tables.contains_key("Товары") {
            "Товары".to_string()
        } else {
            item.tables.keys().next()?.to_string()
        };
        let title = self.object_display_title(&item.object);
        let table =
            report_ui::table_from_tabular_section(item, &self.session.db, &section);
        Some((format!("{} — {}", title, section), table))
    }

    /// Opens the report preview for the current list/register/item.
    pub(super) fn open_report_preview(&mut self) -> bool {
        let Some((title, table)) = self.current_report_table() else {
            return false;
        };
        let dir = self.report_export_dir();
        report_ui::open_with_dir(title, table, dir);
        true
    }

    /// Opens the report preview for the current item's tabular section.
    pub(super) fn open_table_report_preview(&mut self) -> bool {
        let Some((title, table)) = self.current_table_report() else {
            return false;
        };
        let dir = self.report_export_dir();
        report_ui::open_with_dir(title, table, dir);
        true
    }

    /// Tabular sections of the open item form with their columns. Empty
    /// sections are kept so their «Добавить» button and header stay visible.
    #[allow(dead_code)]
    pub(super) fn generic_item_tables(
        &self,
    ) -> Vec<(String, Vec<remove_1c::core::TabularRow>, Vec<String>)> {
        let Some(item) = self.session.item.as_ref() else {
            return Vec::new();
        };
        item.tables
            .iter()
            .map(|(section, rows)| {
                let cols =
                    report_ui::table_section_columns(item, &self.session.db, section);
                (section.to_string(), rows.clone(), cols)
            })
            .collect()
    }

    /// Open one command of the interface: catalog/document list through the
    /// forms runtime, registers as a read-only register list.
    pub(super) fn open_enterprise_object(&mut self, cmd: &EnterpriseCommand) {
        self.doc_filter_menu = false;
        reset_legacy_search();
        close_choice_dialog();
        LIST_VIEW_STORE.with(|cell| {
            cell.borrow_mut().panel.value_focus = false;
        });
        self.editing = false;
        self.picker_open = false;
        self.close_confirm = false;
        self.doc_dirty = false;
        self.field_focus = 0;
        self.field_buf.clear();
        self.calendar_open = false;
        self.cal_year_list = false;
        self.register_list = None;
        self.doc_search.clear();
        self.doc_search_focus = false;
        self.catalog_filter_marked = false;
        self.list_scroll = 0.0;
        if self.deny_right(&cmd.name, Right::Read, None) {
            self.close_ent_screen();
            return;
        }
        match cmd.kind {
            EnterpriseObjectKind::Register => {
                match RegisterListForm::open(&self.session.db, &cmd.name) {
                    Ok(form) => {
                        self.session.go_home();
                        self.session.sel_tab = 1;
                        self.register_list = Some(form);
                        self.list_scroll = 0.0;
                    }
                    Err(e) => {
                        self.close_ent_screen();
                        self.report_error(
                            format!("Не удалось открыть регистр «{}»: {}", cmd.title, e),
                            None,
                        );
                    }
                }
            }
            EnterpriseObjectKind::Catalog | EnterpriseObjectKind::Document => {
                let (ok, detail) = self
                    .session
                    .apply_op("enterprise.openSection", "", &cmd.name);
                if !ok {
                    self.close_ent_screen();
                    self.report_error(
                        format!("Не удалось открыть «{}»: {}", cmd.title, detail),
                        None,
                    );
                    return;
                }
                self.doc_sel = 0;
                self.cat_sel = 0;
                self.list_scroll = 0.0;
                self.doc_search.clear();
                self.doc_search_focus = false;
            }
        }
    }

    /// Command buttons declared by the parsed layout of the open list form
    /// (empty for generated/default list forms with no layout).
    pub(super) fn list_layout_buttons(&self) -> Vec<GenericButton> {
        let Some(list) = self.session.list.as_ref() else {
            return Vec::new();
        };
        if list.model.layout_geometry.is_empty() {
            return Vec::new();
        }
        generic_button_infos(&list.model)
    }

    /// Executes a layout command button of the open list form.
    pub(super) fn invoke_list_layout_command(
        &mut self,
        name: &str,
        title: &str,
        action: &str,
        now: f64,
    ) -> bool {
        let (resolved, has_handler, object_kind, module_error) = match self.session.list.as_ref() {
            Some(list) => {
                let resolved = list
                    .model
                    .command(name)
                    .map(|c| c.action.clone())
                    .filter(|a| !a.trim().is_empty())
                    .or_else(|| {
                        list.model
                            .command(title)
                            .map(|c| c.action.clone())
                            .filter(|a| !a.trim().is_empty())
                    })
                    .unwrap_or_else(|| action.to_string());
                let handler = list.model.command_handler(&resolved).is_some()
                    || list.model.command_handler(name).is_some();
                (
                    resolved,
                    handler,
                    list.object_kind.clone(),
                    list.model.module_error.clone(),
                )
            }
            None => return false,
        };
        let key = resolved.trim().to_lowercase();
        let display = if title.trim().is_empty() { name } else { title };
        let standard = matches!(
            key.as_str(),
            "create" | "copy" | "edit" | "delete" | "post" | "unpost" | "refresh" | "more" | "close"
        );
        if !standard && !has_handler {
            if let Some(err) = module_error {
                self.show_error(format!("Ошибка модуля формы: {}", err), now);
            } else {
                self.show_error(
                    format!("У команды «{}» нет обработчика в модуле формы", display),
                    now,
                );
            }
            return true;
        }
        if has_handler {
            if let Some(right) = match key.as_str() {
                "create" => Some(Right::Insert),
                "delete" => Some(Right::Delete),
                "post" | "unpost" => Some(Right::Post),
                "edit" => Some(Right::Update),
                _ => None,
            } {
                let object = self
                    .session
                    .list
                    .as_ref()
                    .map(|l| l.object.clone())
                    .unwrap_or_default();
                if self.deny_right(&object, right, Some(now)) {
                    return true;
                }
            }
            let res = match self.session.list.as_mut() {
                Some(list) => list
                    .apply_command(&resolved, &mut self.session.db)
                    .map_err(|e| e.to_string()),
                None => return false,
            };
            match res {
                Ok(()) => {
                    self.persist_data_snapshot();
                    self.toast_lines =
                        Some(("Команда выполнена".to_string(), display.to_string(), now));
                }
                Err(e) => self.show_error(
                    format!("Не удалось выполнить команду «{}»: {}", display, e),
                    now,
                ),
            }
            return true;
        }
        match key.as_str() {
            "create" => self.activate_menu_item(MAct::Create, now),
            "copy" => self.activate_menu_item(MAct::CopyDoc, now),
            "edit" => self.activate_menu_item(MAct::EditDoc, now),
            "delete" => self.activate_menu_item(MAct::DeleteDoc, now),
            "post" => self.activate_menu_item(MAct::Post, now),
            "unpost" => self.activate_menu_item(MAct::Unpost, now),
            "refresh" => self.activate_menu_item(MAct::RefreshList, now),
            "more" => {
                self.menu = Some(if object_kind == ObjectKind::Catalog { 3 } else { 0 });
                self.menu_scroll = 0.0;
                self.menu_hover = None;
            }
            "close" => {
                self.session.go_home();
                self.list_scroll = 0.0;
            }
            _ => {}
        }
        true
    }

    /// Executes a generic item-form command button: checks rights for standard
    /// actions, runs the form module handler or built-in action, persists the
    /// snapshot and reports success/error to the user as a toast.
    pub(super) fn invoke_item_command(
        &mut self,
        name: &str,
        title: &str,
        action: &str,
        now: f64,
    ) -> bool {
        let (resolved_action, has_handler, _) = match self.session.item.as_ref() {
            Some(item) => {
                let by_name = item.model.command(name).map(|c| c.action.clone());
                let by_title = item
                    .model
                    .command(title)
                    .map(|c| c.action.clone())
                    .filter(|a| !a.is_empty());
                let resolved = by_name
                    .filter(|a| !a.trim().is_empty())
                    .or(by_title)
                    .unwrap_or_else(|| action.to_string());
                let handler = item.model.command_handler(&resolved).is_some()
                    || item.model.command_handler(name).is_some();
                (resolved, handler, item.closed)
            }
            None => return false,
        };
        let key = resolved_action.trim().to_lowercase();
        let display = if title.trim().is_empty() { name } else { title };
        let standard = matches!(
            key.as_str(),
            "write"
                | "save"
                | "write_close"
                | "writeandclose"
                | "post"
                | "post_close"
                | "postandclose"
                | "unpost"
                | "create"
                | "delete"
                | "edit"
                | "открыть"
                | "close"
                | "закрыть"
                | "refresh"
                | "обновить"
                | "more"
                | "еще"
        );
        if matches!(
            key.as_str(),
            "write" | "save" | "write_close" | "writeandclose" | "create" | "delete"
        ) && self.deny_item_write(Some(now))
        {
            return true;
        }
        if matches!(key.as_str(), "post" | "post_close" | "postandclose" | "unpost")
            && (self.deny_item_write(Some(now)) || self.deny_item_post(Some(now)))
        {
            return true;
        }
        if key == "delete" && self.deny_item_right(Right::Delete, Some(now)) {
            return true;
        }
        if key == "create" && self.deny_item_right(Right::Insert, Some(now)) {
            return true;
        }
        if matches!(key.as_str(), "more" | "еще") {
            self.menu = Some(1);
            self.menu_scroll = 0.0;
            self.menu_hover = None;
            return true;
        }
        if matches!(key.as_str(), "close" | "закрыть") {
            self.session.close_item_without_save();
            self.field_focus = 0;
            self.field_buf.clear();
            self.generic_field = None;
            return true;
        }
        if matches!(key.as_str(), "refresh" | "обновить") && !has_handler {
            self.toast_lines = Some((
                "Форма обновлена".to_string(),
                display.to_string(),
                now,
            ));
            return true;
        }
        if matches!(key.as_str(), "create" | "delete") && !has_handler {
            self.show_error(
                format!("Команда «{}» недоступна в форме элемента", display),
                now,
            );
            return true;
        }
        if !standard && !has_handler {
            let module_error = self
                .session
                .item
                .as_ref()
                .and_then(|i| i.model.module_error.clone());
            if let Some(err) = module_error {
                self.show_error(format!("Ошибка модуля формы: {}", err), now);
            } else {
                self.show_error(
                    format!("У команды «{}» нет обработчика в модуле формы", display),
                    now,
                );
            }
            return true;
        }
        let result = match self.session.item.as_mut() {
            Some(item) => item
                .apply_command(&resolved_action, &mut self.session.db)
                .map_err(|e| e.to_string()),
            None => return false,
        };
        match result {
            Ok(()) => {
                self.persist_data_snapshot();
                self.sync_dirty();
                let closed = self
                    .session
                    .item
                    .as_ref()
                    .map(|i| i.closed)
                    .unwrap_or(false);
                if closed {
                    self.session.close_item_without_save();
                    self.field_focus = 0;
                    self.field_buf.clear();
                    self.generic_field = None;
                }
                self.toast_lines = Some((
                    "Команда выполнена".to_string(),
                    display.to_string(),
                    now,
                ));
            }
            Err(e) => {
                self.show_error(
                    format!("Не удалось выполнить команду «{}»: {}", display, e),
                    now,
                );
            }
        }
        true
    }

    pub(super) fn cell_text(&self, line_idx: usize, col: usize) -> String {
        if line_idx >= self.item_line_count() {
            return String::new();
        }
        let l = self.item_line(line_idx);
        match col {
            1 => l.nom,
            2 => if l.price == 0.0 { String::new() } else { remove_1c::num(l.price) },
            3 => if l.qty == 0.0 { String::new() } else { remove_1c::num(l.qty) },
            4 => if l.discount == 0.0 { String::new() } else { remove_1c::num(l.discount) },
            _ => if l.sum == 0.0 { String::new() } else { remove_1c::num(l.sum) },
        }
    }

    pub(super) fn picker_matches(&self) -> Vec<String> {
        let q = self.edit_buf.to_lowercase();
        self.catalog_rows()
            .into_iter()
            .filter(|c| q.is_empty() || c.0.to_lowercase().contains(&q))
            .map(|c| format!("{} ({})", c.0, c.1))
            .collect()
    }

    // docList search: real row indices whose rendered Дата/Номер text contains
    // the query (case-insensitive substring).

    #[allow(dead_code)]
    pub(super) fn doc_search_matches(&self) -> Vec<usize> {
        let q = self.doc_search.to_lowercase();
        self.doc_rows()
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                q.is_empty()
                    || r.date.to_lowercase().contains(&q)
                    || r.number.to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect()
    }

    // tabular search: real line indices where any cell text contains the query.

    pub(super) fn tab_search_matches(&self) -> Vec<usize> {
        let q = self.tab_search.to_lowercase();
        (0..self.item_line_count())
            .filter(|&i| {
                q.is_empty() || (1..=5).any(|c| self.cell_text(i, c).to_lowercase().contains(&q))
            })
            .collect()
    }

    // Keep line_sel pointing at a visible line after the tabular filter changes.

    pub(super) fn clamp_line_sel(&mut self) {
        let vis = self.tab_search_matches();
        if vis.is_empty() {
            self.line_sel = -1;
        } else if !vis.contains(&(self.line_sel.max(0) as usize)) {
            self.line_sel = vis[0] as i32;
        }
    }

    pub(super) fn apply_pick(&mut self, name: &str) {
        let plain = match name.rfind(" (") {
            Some(at) if name.ends_with(')') => &name[..at],
            _ => name,
        };
        let idx = self.line_sel.max(0) as usize;
        if idx < self.item_line_count() {
            let _ = self.session.item_set_cell(
                "Товары",
                idx,
                "Номенклатура",
                Value::String(plain.to_string()),
            );
            self.sync_dirty();
        }
        self.nom_highlight = false;
        self.picker_open = false;
    }

    // Open the Дата calendar popup, initialised from the field value (or today).

    pub(super) fn open_calendar(&mut self) {
        let src = if self.field_focus == 2 {
            self.field_buf.clone()
        } else {
            self.item_date()
        };
        let (y, m, _) = date_parts(&src).unwrap_or_else(today_ymd);
        self.cal_year = y;
        self.cal_month = m;
        self.cal_year_list = false;
        self.cal_month_focus = false;
        self.calendar_open = true;
        self.picker_open = false;
        self.editing = false;
    }

    // Advance focus after Tab/Enter (shared by commit_edit and focus-only Tab).
    // Live (agent-b): Tab into a numeric cell lands in edit mode (white interior,
    // value blue-selected); Tab wrapping to col1 of the next row is focus-only.

    pub(super) fn advance_focus(&mut self) {
        self.picker_open = false;
        self.nom_highlight = false;
        if self.focus_col < 5 {
            self.focus_col += 1;
            if self.focus_col == 1 {
                self.editing = false;
            } else {
                self.editing = true;
            }
            let idx = self.line_sel.max(0) as usize;
            self.edit_buf = self.cell_text(idx, self.focus_col);
        } else {
            let cur = self.line_sel.max(0) as usize;
            if cur + 1 < self.item_line_count() {
                self.line_sel += 1;
                self.focus_col = 1;
                self.editing = false;
                self.edit_buf = self.cell_text(self.line_sel as usize, 1);
            } else {
                // last cell of last row: stay put, focus-only
                self.editing = false;
                self.edit_buf = self.cell_text(cur, 5);
            }
        }
    }

    pub(super) fn commit_edit(&mut self, advance: bool) {
        let idx = self.line_sel.max(0) as usize;
        if idx < self.item_line_count() {
            // NO auto-recalc (live verified): Цена/Количество/Скидка commit writes
            // only that field; Сумма is a plain editable field, never recomputed.
            let before = self.cell_text(idx, self.focus_col);
            let changed = if self.focus_col >= 2 {
                remove_1c::parse_num(&self.edit_buf) != remove_1c::parse_num(&before)
            } else {
                self.edit_buf != before
            };
            if self.focus_col == 1 && self.picker_open {
                let m = self.picker_matches();
                if let Some(name) = m.get(self.picker_sel).cloned() {
                    self.apply_pick(&name);
                } else {
                    let v = self.edit_buf.clone();
                    self.set_tab_cell(idx, "nom", &v);
                }
            } else {
                let field = match self.focus_col {
                    1 => "nom", 2 => "price", 3 => "qty", 4 => "discount", _ => "sum",
                };
                let v = self.edit_buf.clone();
                self.set_tab_cell(idx, field, &v);
                if self.focus_col == 1 {
                    self.nom_highlight = false;
                }
            }
            if changed {
                self.sync_dirty();
            }
        }
        self.picker_open = false;
        if advance {
            self.advance_focus();
        } else {
            self.editing = false;
            let idx2 = self.line_sel.max(0) as usize;
            self.edit_buf = self.cell_text(idx2, self.focus_col);
        }
    }

    pub(super) fn handle_keys(&mut self, ctx: &egui::Context, now: f64) {
        // Modal «Выбор пользователя» dialog of the data-driven enterprise shell.
        if self.handle_ent_login_keys(ctx) {
            return;
        }
        // Title-bar global search overlay (Ctrl+Shift+F).
        if self.handle_ent_search_keys(ctx) {
            return;
        }
        // Report preview window is modal: Esc closes it, other keys are ignored.
        if report_ui::handle_escape(ctx) {
            return;
        }
        // Modal reference choice form: its egui window owns search/Enter; Esc
        // closes it without changing the item.
        if choice_dialog_is_open() {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                close_choice_dialog();
            }
            return;
        }
        // Legacy (demo) shell title-bar search owns keys while active.
        if self.enterprise_shell.is_none() && self.handle_legacy_search_keys(ctx, now) {
            return;
        }
        if self.menu.is_some() {
            // menu is modal: only Esc (close) is handled, all other keys ignored
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                if let egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } = ev {
                    self.menu = None;
                }
            }
            return;
        }
        if self.doc_filter_menu {
            // filter/settings panel is modal: it owns the keyboard while open
            self.handle_filter_panel_keys(ctx);
            return;
        }
        if self.close_confirm {
            // Esc = Отмена (dialog only; live untested for this dialog — chosen behaviour)
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                if let egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } = ev {
                    self.close_confirm = false;
                }
            }
            return;
        }
        if self.del_confirm {
            return; // live: Esc does not close delete-confirm; only Да/Нет clicks
        }
        if self.calendar_open {
            // calendar popup swallows keys; Esc closes the year list first,
            // otherwise the popup itself
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                if let egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } = ev {
                    if self.cal_year_list {
                        self.cal_year_list = false;
                    } else {
                        self.calendar_open = false;
                    }
                }
            }
            return;
        }
        if self.register_list.is_some() {
            // Read-only register list: search + Ctrl+F/Ctrl+P; Esc returns
            // (clearing a focused non-empty search first).
            let events = ctx.input(|i| i.events.clone());
            let mut close = false;
            let mut changed = false;
            for ev in events {
                match ev {
                    egui::Event::Text(t) => {
                        if self.doc_search_focus && !t.chars().any(|c| c.is_control()) {
                            self.doc_search.push_str(&t);
                            changed = true;
                        }
                    }
                    egui::Event::Paste(t) => {
                        if self.doc_search_focus {
                            self.doc_search.push_str(&t);
                            changed = true;
                        }
                    }
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } => match key {
                        egui::Key::F if modifiers.command || modifiers.ctrl => {
                            self.doc_search_focus = true;
                        }
                        egui::Key::Backspace if self.doc_search_focus => {
                            self.doc_search.pop();
                            changed = true;
                        }
                        egui::Key::Escape => {
                            if self.doc_search_focus && !self.doc_search.is_empty() {
                                self.doc_search.clear();
                                changed = true;
                            } else {
                                close = true;
                            }
                        }
                        egui::Key::P
                            if (modifiers.command || modifiers.ctrl)
                                && !self.doc_search_focus =>
                        {
                            if !self.open_report_preview() {
                                self.notify("Нет данных для вывода списка", now);
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            if close {
                self.register_list = None;
                self.doc_search_focus = false;
                return;
            }
            if changed {
                self.list_scroll = 0.0;
                self.save_current_list_settings();
            }
            return;
        }
        let kind = self.session.kind().to_string();
        if kind == "catalogList" {
            let events = ctx.input(|i| i.events.clone());
            let mut selected_code = None;
            if let Some((name, _)) = self.current_list_object() {
                selected_code = self
                    .session
                    .list
                    .as_ref()
                    .and_then(|l| l.rows.get(self.cat_sel))
                    .map(|r| (name, r.key.clone()));
            }
            for ev in events {
                match ev {
                    egui::Event::Text(t) => {
                        if self.doc_search_focus && !t.chars().any(|c| c.is_control()) {
                            self.doc_search.push_str(&t);
                        }
                    }
                    egui::Event::Paste(t) => {
                        if self.doc_search_focus {
                            self.doc_search.push_str(&t);
                        }
                    }
                    egui::Event::Key { key, pressed: true, modifiers, .. } => match key {
                        egui::Key::F if modifiers.command || modifiers.ctrl => {
                            self.doc_search_focus = true;
                        }
                        egui::Key::Backspace if self.doc_search_focus => {
                            self.doc_search.pop();
                        }
                        egui::Key::Escape if self.doc_search_focus => {
                            self.doc_search.clear();
                        }
                        egui::Key::Insert if !self.doc_search_focus => {
                            if self.begin_catalog_gui(None) {
                                self.field_focus = 3;
                                self.field_buf.clear();
                            }
                        }
                        egui::Key::F2 if !self.doc_search_focus => {
                            if let Some((_, code)) = selected_code.clone() {
                                self.begin_catalog_gui(Some(&code));
                            }
                        }
                        egui::Key::Delete if !self.doc_search_focus => {
                            if let Some((obj, _)) = self.current_list_object() {
                                if !self.deny_right(&obj, Right::Delete, Some(now)) {
                                    self.del_confirm = true;
                                }
                            }
                        }
                        egui::Key::F5 if !self.doc_search_focus => {
                            self.reload_current_list();
                        }
                        egui::Key::P
                            if (modifiers.command || modifiers.ctrl)
                                && !self.doc_search_focus =>
                        {
                            if !self.open_report_preview() {
                                self.notify("Нет данных для печати", now);
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            self.save_current_list_settings();
            return;
        }
        if kind == "docList" {
            // interactive search field in the command bar (editable, live filter)
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                match ev {
                    egui::Event::Text(t) => {
                        if self.doc_search_focus && !t.chars().any(|c| c.is_control()) {
                            self.doc_search.push_str(&t);
                        }
                    }
                    egui::Event::Paste(t) => {
                        if self.doc_search_focus {
                            self.doc_search.push_str(&t);
                        }
                    }
                    egui::Event::Key { key, pressed: true, modifiers, .. } => match key {
                        egui::Key::F if modifiers.command || modifiers.ctrl => {
                            self.doc_search_focus = true;
                        }
                        egui::Key::Backspace if self.doc_search_focus => {
                            self.doc_search.pop();
                        }
                        egui::Key::Escape if self.doc_search_focus => {
                            self.doc_search.clear();
                        }
                        egui::Key::Insert if !self.doc_search_focus => {
                            self.create_doc_gui();
                        }
                        egui::Key::F2 if !self.doc_search_focus => {
                            self.activate_menu_item(MAct::EditDoc, now);
                        }
                        egui::Key::F9 if !self.doc_search_focus => {
                            self.activate_menu_item(MAct::CopyDoc, now);
                        }
                        egui::Key::Delete if !self.doc_search_focus => {
                            let act = if modifiers.shift {
                                MAct::DeleteDoc
                            } else {
                                MAct::ToggleMark
                            };
                            self.activate_menu_item(act, now);
                        }
                        egui::Key::F5 if !self.doc_search_focus => {
                            self.activate_menu_item(MAct::RefreshList, now);
                        }
                        egui::Key::P
                            if (modifiers.command || modifiers.ctrl)
                                && !self.doc_search_focus =>
                        {
                            if !self.open_report_preview() {
                                self.notify("Нет данных для печати", now);
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            self.save_current_list_settings();
            return;
        }
        if kind != "docItem" && kind != "catalogItem" {
            return;
        }
        // Ctrl+F in the demo document form focuses the tabular-part search.
        if kind == "docItem"
            && !self.tab_search_focus
            && self.field_focus == 0
            && self.is_demo_item(ObjectKind::Document)
        {
            let ctrl_f = ctx.input(|i| {
                i.events.iter().any(|ev| {
                    matches!(
                        ev,
                        egui::Event::Key {
                            key: egui::Key::F,
                            pressed: true,
                            modifiers,
                            ..
                        } if modifiers.command || modifiers.ctrl
                    )
                })
            });
            if ctrl_f {
                self.tab_search_focus = true;
                self.editing = false;
                self.picker_open = false;
                self.nom_highlight = false;
                return;
            }
        }
        if kind == "docItem" && self.tab_search_focus && self.is_demo_item(ObjectKind::Document) {
            // tabular-part search field: live filter of the table lines
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                match ev {
                    egui::Event::Text(t) => {
                        if !t.chars().any(|c| c.is_control()) {
                            self.tab_search.push_str(&t);
                        }
                    }
                    egui::Event::Paste(t) => self.tab_search.push_str(&t),
                    egui::Event::Key { key, pressed: true, .. } => match key {
                        egui::Key::Backspace => {
                            self.tab_search.pop();
                        }
                        egui::Key::Escape => {
                            self.tab_search.clear();
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            self.clamp_line_sel();
            return;
        }
        if self.field_focus != 0 {
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                match ev {
                    egui::Event::Text(t) => {
                        if !t.chars().any(|c| c.is_control()) {
                            self.field_buf.push_str(&t);
                        }
                    }
                    egui::Event::Key { key, pressed: true, .. } => match key {
                        egui::Key::Backspace => {
                            self.field_buf.pop();
                        }
                        egui::Key::Enter => {
                            if self.field_focus == 1 {
                                let buf = self.field_buf.clone();
                                let _ = self
                                    .session
                                    .item_set_field("Номер", Value::String(buf));
                                let candidates = change_event_candidates(&["Номер"]);
                                if let Err(e) =
                                    self.session.item_run_change_handlers(&candidates)
                                {
                                    self.show_error(
                                        format!("Ошибка обработчика изменения: {}", e),
                                        now,
                                    );
                                }
                                self.sync_dirty();
                            } else if self.field_focus == 2 {
                                let buf = self.field_buf.clone();
                                let _ = self
                                    .session
                                    .item_set_field("Дата", Value::String(buf));
                                let candidates = change_event_candidates(&["Дата"]);
                                if let Err(e) =
                                    self.session.item_run_change_handlers(&candidates)
                                {
                                    self.show_error(
                                        format!("Ошибка обработчика изменения: {}", e),
                                        now,
                                    );
                                }
                                self.sync_dirty();
                            } else if self.field_focus == 3 {
                                let buf = self.field_buf.clone();
                                let field = self
                                    .generic_field
                                    .clone()
                                    .unwrap_or_else(|| "Наименование".to_string());
                                if let Some(rest) = field.strip_prefix("table:") {
                                    let mut parts = rest.splitn(3, ':');
                                    let parsed = (
                                        parts.next().map(str::to_string),
                                        parts.next().and_then(|r| r.parse::<usize>().ok()),
                                        parts.next().map(str::to_string),
                                    );
                                    if let (Some(section), Some(row), Some(col)) = parsed {
                                        let existing = self
                                            .session
                                            .item
                                            .as_ref()
                                            .and_then(|i| {
                                                i.tables
                                                    .get(&section)
                                                    .and_then(|rows| rows.get(row))
                                                    .and_then(|r| r.get(&col))
                                            })
                                            .cloned();
                                        let value = match existing {
                                            Some(Value::Number(_)) => {
                                                Value::Number(remove_1c::parse_num(&buf))
                                            }
                                            Some(Value::Bool(_)) => Value::Bool(matches!(
                                                buf.trim().to_lowercase().as_str(),
                                                "да" | "true" | "1"
                                            )),
                                            _ => Value::String(buf),
                                        };
                                        match self.session.item_set_cell(
                                            &section, row, &col, value,
                                        ) {
                                            Ok(()) => {
                                                let candidates =
                                                    row_change_event_candidates(
                                                        &section, &col,
                                                    );
                                                if let Err(e) = self
                                                    .session
                                                    .item_run_change_handlers(&candidates)
                                                {
                                                    self.show_error(
                                                        format!(
                                                            "Ошибка обработчика изменения: {}",
                                                            e
                                                        ),
                                                        now,
                                                    );
                                                }
                                            }
                                            Err(e) => {
                                                self.show_error(
                                                    format!(
                                                        "Не удалось изменить ячейку: {}",
                                                        e
                                                    ),
                                                    now,
                                                );
                                            }
                                        }
                                    }
                                } else {
                                    let _ = self
                                        .session
                                        .item_set_field(&field, Value::String(buf));
                                    let candidates =
                                        change_event_candidates(&[field.as_str()]);
                                    if let Err(e) =
                                        self.session.item_run_change_handlers(&candidates)
                                    {
                                        self.show_error(
                                            format!("Ошибка обработчика изменения: {}", e),
                                            now,
                                        );
                                    }
                                }
                                self.sync_dirty();
                            }
                            self.field_focus = 0;
                            self.field_buf.clear();
                        }
                        egui::Key::Escape => {
                            self.field_focus = 0;
                            self.field_buf.clear();
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            return;
        }
        // Ctrl+P: печать/предпросмотр текущей формы (табличная часть, если
        // она есть, иначе реквизиты формы).
        if self.field_focus == 0 {
            let ctrl_p = ctx.input(|i| {
                i.events.iter().any(|ev| {
                    matches!(
                        ev,
                        egui::Event::Key {
                            key: egui::Key::P,
                            pressed: true,
                            modifiers,
                            ..
                        } if modifiers.command || modifiers.ctrl
                    )
                })
            });
            if ctrl_p {
                if !self.open_table_report_preview() && !self.open_report_preview() {
                    self.notify("Нет данных для печати", now);
                }
                return;
            }
        }
        if kind != "docItem" {
            if !self.editing {
                return;
            }
        }
        if kind == "docItem" && self.field_focus == 0 && !self.tab_search_focus {
            let mut act: Option<MAct> = None;
            for ev in ctx.input(|i| i.events.clone()) {
                if let egui::Event::Key { key, pressed: true, modifiers, .. } = ev {
                    match key {
                        egui::Key::F5 => act = Some(MAct::RefreshItem),
                        egui::Key::F1 => act = Some(MAct::Help),
                        egui::Key::S if modifiers.command || modifiers.ctrl => {
                            act = Some(MAct::Write)
                        }
                        egui::Key::ArrowUp
                            if !self.editing
                                && modifiers.ctrl
                                && modifiers.shift
                                && self.is_demo_item(ObjectKind::Document) =>
                        {
                            act = Some(MAct::MoveRowUp)
                        }
                        egui::Key::ArrowDown
                            if !self.editing
                                && modifiers.ctrl
                                && modifiers.shift
                                && self.is_demo_item(ObjectKind::Document) =>
                        {
                            act = Some(MAct::MoveRowDown)
                        }
                        egui::Key::Insert
                            if !self.editing && self.is_demo_item(ObjectKind::Document) =>
                        {
                            act = Some(MAct::Add)
                        }
                        egui::Key::F9 if !self.editing && self.is_demo_item(ObjectKind::Document) => {
                            act = Some(MAct::CopyRow)
                        }
                        egui::Key::Delete
                            if !self.editing && self.is_demo_item(ObjectKind::Document) =>
                        {
                            act = Some(MAct::DeleteRow)
                        }
                        _ => {}
                    }
                }
            }
            if let Some(a) = act {
                self.activate_menu_item(a, now);
                return;
            }
        }
        // Live edit model: click = focus only. Edit starts on F2 / first typed
        // char (replace) / Backspace (cell text minus last char) / double-click.
        let events = ctx.input(|i| i.events.clone());
        for ev in events {
            match ev {
                egui::Event::Text(t) => {
                    if !t.chars().any(|c| c.is_control()) {
                        if !self.editing {
                            // starting to type in a focused cell: replace contents
                            self.editing = true;
                            self.edit_buf = t.clone();
                        } else {
                            self.edit_buf.push_str(&t);
                        }
                        self.nom_highlight = false;
                        if self.focus_col == 1 {
                            self.picker_open = true;
                            self.picker_sel = 0;
                        }
                    }
                }
                egui::Event::Key { key, pressed: true, .. } => match key {
                    egui::Key::F2 => {
                        if !self.editing {
                            self.editing = true;
                            let idx = self.line_sel.max(0) as usize;
                            self.edit_buf = self.cell_text(idx, self.focus_col);
                            // picker stays closed until typing (live)
                            self.picker_open = false;
                        }
                    }
                    egui::Key::Backspace => {
                        if !self.editing {
                            self.editing = true;
                            let idx = self.line_sel.max(0) as usize;
                            self.edit_buf = self.cell_text(idx, self.focus_col);
                        }
                        self.edit_buf.pop();
                        if self.focus_col == 1 {
                            self.picker_open = !self.edit_buf.is_empty();
                            self.picker_sel = 0;
                        }
                    }
                    egui::Key::Enter | egui::Key::Tab => {
                        if self.editing {
                            self.commit_edit(true);
                        } else {
                            self.advance_focus();
                        }
                    }
                    egui::Key::Escape => {
                        self.editing = false;
                        self.picker_open = false;
                        let idx = self.line_sel.max(0) as usize;
                        self.edit_buf = self.cell_text(idx, self.focus_col);
                    }
                    egui::Key::ArrowDown => {
                        if self.picker_open {
                            let n = self.picker_matches().len();
                            if n > 0 && self.picker_sel + 1 < n {
                                self.picker_sel += 1;
                            }
                        }
                    }
                    egui::Key::ArrowUp => {
                        if self.picker_open && self.picker_sel > 0 {
                            self.picker_sel -= 1;
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }


    /// Switch this window from the Configurator to the enterprise client and
    /// reset transient designer/dialog state (the session is already set).
    pub(super) fn enter_enterprise_mode(&mut self) {
        self.mode_designer = false;
        self.file_menu_open = false;
        self.path_dialog = None;
        self.apply_confirm = false;
        self.apply_destructive_confirm = false;
        self.designer_focus = None;
        self.designer_edit.clear();
        self.designer_type_menu = None;
        self.designer_kind_menu = None;
        self.editing = false;
        self.picker_open = false;
        self.close_confirm = false;
        self.del_confirm = false;
        self.field_focus = 0;
        self.field_buf.clear();
        self.calendar_open = false;
        self.cal_year_list = false;
        self.menu = None;
        self.doc_filter_menu = false;
        self.register_list = None;
        self.refresh_enterprise_commands();
        self.session.go_home();
        reset_legacy_search();
        close_choice_dialog();
        self.reset_enterprise_shell();
    }

    /// Rebuild `enterprise_commands` only when the configuration's command
    /// interface (objects/names/synonyms/kinds) changed since the last build.
    pub(super) fn refresh_enterprise_commands(&mut self) {
        let sig = enterprise_commands_signature(&self.session.db.config);
        if sig != self.enterprise_commands_sig || self.enterprise_commands.is_empty() {
            self.enterprise_commands = enterprise_commands(&self.session.db.config);
            self.enterprise_commands_sig = sig;
            self.enterprise_commands_rev = self.enterprise_commands_rev.wrapping_add(1);
        }
    }


    /// «Главное» start page: infobase title, object counts and clickable
    /// section links for documents, catalogs and registers of the running
    /// configuration. Returns the link hit rectangles.
    pub(super) fn draw_home_page(
        &self,
        p: &egui::Painter,
        x: f32,
        y: f32,
        w: f32,
        bottom: f32,
    ) -> Vec<(egui::Rect, EnterpriseCommand)> {
        let mut links: Vec<(egui::Rect, EnterpriseCommand)> = Vec::new();
        let top = y + CONTENT_Y;
        let bg = egui::Rect::from_min_max(egui::pos2(x, top), egui::pos2(x + w, bottom));
        p.rect_filled(bg, 0.0, egui::Color32::from_rgb(0xF7, 0xF7, 0xF7));
        let cfg = &self.session.db.config;
        let cfg_title = if cfg.synonym.trim().is_empty() {
            &cfg.name
        } else {
            &cfg.synonym
        };
        text(p, x + 24.0, top + 18.0, "Главное", 22.0, egui::Color32::from_rgb(0x1A, 0x1A, 0x1A));
        text(
            p,
            x + 24.0,
            top + 52.0,
            &format!("Конфигурация: {}  ({})", cfg_title, cfg.name),
            14.0,
            egui::Color32::from_rgb(0x40, 0x40, 0x40),
        );
        let docs: Vec<&EnterpriseCommand> = self
            .enterprise_commands
            .iter()
            .filter(|c| c.kind == EnterpriseObjectKind::Document)
            .collect();
        let cats: Vec<&EnterpriseCommand> = self
            .enterprise_commands
            .iter()
            .filter(|c| c.kind == EnterpriseObjectKind::Catalog)
            .collect();
        let regs: Vec<&EnterpriseCommand> = self
            .enterprise_commands
            .iter()
            .filter(|c| c.kind == EnterpriseObjectKind::Register)
            .collect();
        text(
            p,
            x + 24.0,
            top + 74.0,
            &format!(
                "Документов: {}   Справочников: {}   Регистров: {}",
                docs.len(),
                cats.len(),
                regs.len()
            ),
            13.0,
            egui::Color32::from_rgb(0x66, 0x66, 0x66),
        );
        let panel_top = top + 102.0;
        let col_w = ((w - 72.0) / 2.0).max(240.0);
        let col1_x = x + 24.0;
        let col2_x = col1_x + col_w + 24.0;
        let max_rows = (((bottom - panel_top - 30.0) / 26.0).floor() as usize).max(4);
        if docs.is_empty() && cats.is_empty() && regs.is_empty() {
            text(
                p,
                col1_x,
                panel_top,
                "В конфигурации нет документов, справочников и регистров для ввода данных.",
                14.0,
                egui::Color32::from_rgb(0x70, 0x70, 0x70),
            );
            return links;
        }
        let mut y1 = panel_top;
        y1 = draw_home_group(p, col1_x, y1, col_w, "Документы", &docs, &mut links, max_rows);
        let _ = draw_home_group(p, col1_x, y1, col_w, "Справочники", &cats, &mut links, max_rows);
        draw_home_group(p, col2_x, panel_top, col_w, "Регистры", &regs, &mut links, max_rows);
        links
    }

    pub(super) fn draw_doc_list(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, bottom: f32, pointer: Option<egui::Pos2>, clicked: bool, dbl_clicked: bool, now: f64) {
        self.sync_current_list_settings();
        let x = base.x;
        let top = base.y + CONTENT_Y;
        let model_title = self
            .session
            .list
            .as_ref()
            .map(|l| l.model.title.clone())
            .unwrap_or_else(|| "Заказы".to_string());
        let title = if (self.enterprise_shell.is_some() || self.enterprise_shell_drawing)
            && (model_title == "ФормаСписка" || model_title.is_empty())
        {
            self.list_display_title(&model_title)
        } else {
            model_title
        };
        form_header(p, x, top, w, &title);
        let cmd_y = top + 52.0;
        let create = egui::Rect::from_min_size(egui::pos2(x + 12.0, cmd_y), egui::vec2(77.0, 26.0));
        btn(p, create, "Создать", egui::Color32::WHITE, BTN_BORDER, false);
        let post = egui::Rect::from_min_size(egui::pos2(x + 98.0, cmd_y), egui::vec2(30.0, 26.0));
        btn(p, post, "", egui::Color32::WHITE, BTN_BORDER_A0, false);
        p.line_segment(
            [egui::pos2(post.left() + 8.0, post.top() + 14.0), egui::pos2(post.left() + 13.0, post.top() + 19.0)],
            egui::Stroke::new(2.0, GREEN),
        );
        p.line_segment(
            [egui::pos2(post.left() + 13.0, post.top() + 19.0), egui::pos2(post.left() + 22.0, post.top() + 8.0)],
            egui::Stroke::new(2.0, GREEN),
        );
        // right-side command area (measured relative to right edge)
        let search_rect = egui::Rect::from_min_size(egui::pos2(x + w - 400.0, cmd_y), egui::vec2(238.0, 26.0));
        let search_clear = search_field(p, search_rect, &self.doc_search, "поиск (Ctrl+F)");
        btn(p, egui::Rect::from_min_size(egui::pos2(x + w - 162.0, cmd_y), egui::vec2(21.0, 26.0)), "⌕", egui::Color32::WHITE, BTN_BORDER_A0, false);
        let filter_btn = egui::Rect::from_min_size(egui::pos2(x + w - 131.0, cmd_y), egui::vec2(41.0, 26.0));
        let filter_active = self.doc_filter_menu
            || self
                .current_list_ref()
                .map(|l| !l.filters.is_empty())
                .unwrap_or(false);
        btn(
            p,
            filter_btn,
            "▽▾",
            if filter_active {
                SEL_FILL
            } else {
                egui::Color32::WHITE
            },
            BTN_BORDER_A0,
            false,
        );
        let more = egui::Rect::from_min_size(egui::pos2(x + w - 80.0, cmd_y), egui::vec2(60.0, 26.0));
        btn(p, more, "Еще ▾", egui::Color32::WHITE, BTN_BORDER_A0, false);

        // Layout command buttons of a configured list form (all buttons,
        // wrapped into rows); generated default forms have no layout here.
        let list_layout_buttons = self.list_layout_buttons();
        let list_layout_flow = flow_layout_buttons(
            &list_layout_buttons,
            x + 12.0,
            cmd_y + 30.0,
            (w - 24.0).max(80.0),
        );
        let layout_extra_h = if list_layout_flow.is_empty() {
            0.0
        } else {
            list_layout_flow
                .iter()
                .map(|(r, _)| r.bottom())
                .fold(cmd_y + 30.0, f32::max)
                - (cmd_y + 30.0)
                + 8.0
        };
        for (rect, button) in &list_layout_flow {
            btn(p, *rect, &button.title, egui::Color32::WHITE, BTN_BORDER, false);
        }

        // table: columns/titles come from the list form model (layout columns
        // for configured forms, generated identity columns for defaults).
        // Column geometry is cached per list instance/revision/width and the
        // filtered index list is shared (never cloned as a whole per frame).
        let table_w = (w - 16.0).max(80.0);
        if let Some(list) = self.session.list.as_mut() {
            list.search = self.doc_search.clone();
        }
        let (layout, visible, sort_dirs) = match self.session.list.as_ref() {
            Some(list) => {
                let key = (list.instance_id(), list.layout_revision(), table_w.to_bits());
                let layout = self
                    .list_layout_cache
                    .get_or_build(key, || view_cache::build_list_table_layout(&list.model, table_w));
                let visible = list.filtered_indices_view();
                let dirs: Vec<(String, Option<bool>)> = layout
                    .columns
                    .iter()
                    .map(|c| (c.key.clone(), list.sort_direction(&c.key)))
                    .collect();
                (layout, visible, dirs)
            }
            None => {
                let columns = standard_list_column_specs();
                let widths = list_column_widths(&columns, table_w);
                let offsets: Vec<f32> = widths
                    .iter()
                    .scan(0.0f32, |acc, width| {
                        let at = *acc;
                        *acc += *width;
                        Some(at)
                    })
                    .collect();
                let layout = std::sync::Arc::new(view_cache::ListTableLayout {
                    columns,
                    widths,
                    offsets,
                    table_names: Vec::new(),
                });
                (layout, std::sync::Arc::new(Vec::new()), Vec::new())
            }
        };
        let columns = &layout.columns;
        let widths = &layout.widths;
        let offsets = &layout.offsets;
        let table_names = &layout.table_names;
        let ty = cmd_y + 30.0 + layout_extra_h;
        let header_hits = paint_list_header(
            p,
            x,
            ty,
            table_w,
            columns,
            widths,
            |key| {
                sort_dirs
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(key))
                    .and_then(|(_, dir)| *dir)
            },
        );

        // Virtualized rows with a scroll offset: only rows in the viewport
        // are drawn.
        let visible_top = ty + 28.0 + 4.0;
        let view_bottom = (bottom - 6.0).max(visible_top + 29.0);
        let view_h = view_bottom - visible_top;
        let content_h = visible.len() as f32 * 29.0;
        let max_scroll = (content_h - view_h).max(0.0);
        if let Some(pt) = pointer {
            if pt.x >= x && pt.x < x + w && pt.y >= ty && pt.y < view_bottom {
                let dy = p.ctx().input(|i| i.smooth_scroll_delta.y);
                if dy != 0.0 {
                    self.list_scroll -= dy;
                }
            }
        }
        self.list_scroll = self.list_scroll.clamp(0.0, max_scroll);
        let first = (self.list_scroll / 29.0).floor().max(0.0) as usize;
        let shown_count = (view_h / 29.0).ceil() as usize + 1;
        let last = (first + shown_count).min(visible.len());
        let table_clip = egui::Rect::from_min_max(
            egui::pos2(x, visible_top),
            egui::pos2(x + w - 16.0, view_bottom),
        );
        let tp = p.with_clip_rect(table_clip);
        let first_w = widths.first().copied().unwrap_or(table_w);
        let doc_sel = self.doc_sel;
        for vi in first..last {
            let ri = visible[vi];
            let ry = visible_top + (vi as f32) * 29.0 - self.list_scroll;
            let list = self.session.list.as_ref();
            let row_opt = list.and_then(|l| l.rows.get(ri));
            let (row_appearance, cell_appearances) = match (list, row_opt) {
                (Some(list), Some(row)) => (
                    list_row_appearance(&list.model, table_names, &row.values),
                    columns
                        .iter()
                        .map(|column| {
                            list_cell_appearance(
                                &list.model,
                                table_names,
                                column,
                                &row.values,
                            )
                        })
                        .collect(),
                ),
                _ => (AppearanceFormat::default(), Vec::<AppearanceFormat>::new()),
            };
            let row_hidden = appearance_hidden(&row_appearance);
            if ri == doc_sel {
                let date_cell = egui::Rect::from_min_size(egui::pos2(x + 1.0, ry), egui::vec2(first_w - 1.0, 29.0));
                tp.rect_filled(date_cell, 0.0, SEL_DATE);
                tp.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(x + first_w, ry), egui::vec2((w - first_w - 1.0).max(0.0), 29.0)),
                    0.0, SEL_FILL,
                );
                // focused first cell border #FACC1F (top/right/bottom edges)
                let bc = egui::Color32::from_rgb(0xFA, 0xCC, 0x1F);
                tp.line_segment([date_cell.left_top(), date_cell.right_top()], egui::Stroke::new(1.0, bc));
                tp.line_segment([date_cell.right_top(), date_cell.right_bottom()], egui::Stroke::new(1.0, bc));
                tp.line_segment([date_cell.left_bottom(), date_cell.right_bottom()], egui::Stroke::new(1.0, bc));
            } else {
                let zebra = if vi % 2 == 0 {
                    egui::Color32::WHITE
                } else {
                    egui::Color32::from_rgb(0xFA, 0xFA, 0xFA)
                };
                tp.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(x, ry), egui::vec2(w, 29.0)),
                    0.0,
                    appearance_back_color(&row_appearance).unwrap_or(zebra),
                );
            }
            let posted = row_opt.map(|r| r.posted).unwrap_or(false);
            if !row_hidden {
                // doc icon (drawn, measured geometry)
                let icon = egui::Rect::from_min_size(egui::pos2(x + 10.0, ry + 3.0), egui::vec2(16.0, 14.0));
                tp.rect_filled(icon, 0.0, egui::Color32::WHITE);
                tp.rect_stroke(icon, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0x9D, 0xA9, 0xB3)), egui::StrokeKind::Inside);
                if posted {
                    tp.line_segment(
                        [egui::pos2(icon.right() - 1.0, icon.bottom() - 2.0), egui::pos2(icon.right() + 2.0, icon.bottom() + 1.0)],
                        egui::Stroke::new(2.0, GREEN),
                    );
                    tp.line_segment(
                        [egui::pos2(icon.right() + 2.0, icon.bottom() + 1.0), egui::pos2(icon.right() + 7.0, icon.bottom() - 5.0)],
                        egui::Stroke::new(2.0, GREEN),
                    );
                }
            }
            if let Some(row) = row_opt.filter(|_| !row_hidden) {
                for (ci, column) in columns.iter().enumerate() {
                    let cx = x + offsets.get(ci).copied().unwrap_or(0.0);
                    let cw = widths.get(ci).copied().unwrap_or(0.0);
                    let cell_appearance = cell_appearances.get(ci);
                    if cell_appearance.map(appearance_hidden).unwrap_or(false) {
                        continue;
                    }
                    if ri != doc_sel {
                        if let Some(back) = cell_appearance.and_then(appearance_back_color) {
                            tp.rect_filled(
                                egui::Rect::from_min_size(
                                    egui::pos2(cx, ry),
                                    egui::vec2(cw, 29.0),
                                ),
                                0.0,
                                back,
                            );
                        }
                    }
                    let left_pad = if ci == 0 { 36.0 } else { 8.0 };
                    let cell_text = list_row_cell(row, column);
                    if cell_text.is_empty() || cw <= left_pad + 4.0 {
                        continue;
                    }
                    let shown_text = cell_appearance
                        .map(|fmt| enterprise_appearance_text(fmt, &row.values, &cell_text))
                        .unwrap_or_else(|| cell_text.clone());
                    let text_color = cell_appearance
                        .and_then(appearance_text_color)
                        .unwrap_or(egui::Color32::BLACK);
                    let clip = tp.with_clip_rect(egui::Rect::from_min_max(
                        egui::pos2(cx, ry),
                        egui::pos2(cx + cw - 2.0, ry + 29.0),
                    ));
                    let label = super::fit_text_ellipsis(
                        &clip,
                        &shown_text,
                        (cw - left_pad - 6.0).max(8.0),
                    );
                    text(&clip, cx + left_pad, ry + 2.0, &label, 13.0, text_color);
                }
            }
            // separator
            tp.line_segment(
                [egui::pos2(x + 1.0, ry + 28.0), egui::pos2(x + w - 1.0, ry + 28.0)],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE6, 0xE6, 0xE6)),
            );
        }
        if visible.is_empty() {
            let has_filters = self
                .current_list_ref()
                .map(|l| !l.filters.is_empty())
                .unwrap_or(false);
            text(
                p,
                x + 12.0,
                visible_top + 8.0,
                if self.doc_search.trim().is_empty() && !has_filters {
                    "Список пуст"
                } else {
                    "Ничего не найдено"
                },
                13.0,
                egui::Color32::from_rgb(0x80, 0x80, 0x80),
            );
        }
        // vertical scrollbar in the right gutter
        let sb_x = x + w - 15.0;
        let track = egui::Rect::from_min_size(egui::pos2(sb_x, visible_top), egui::vec2(13.0, view_h));
        p.rect_filled(track, 0.0, egui::Color32::from_rgb(0xF0, 0xF0, 0xF0));
        if max_scroll > 0.0 && content_h > 0.0 {
            let thumb_h = (view_h * view_h / content_h).clamp(24.0, view_h);
            let thumb_y = visible_top + (self.list_scroll / max_scroll) * (view_h - thumb_h);
            let thumb = egui::Rect::from_min_size(egui::pos2(sb_x + 2.0, thumb_y), egui::vec2(9.0, thumb_h));
            p.rect_filled(thumb, egui::CornerRadius::same(2), egui::Color32::from_rgb(0xC2, 0xC2, 0xC2));
        }

        if clicked {
            if let Some(pos) = pointer {
                for (rect, key) in &header_hits {
                    if rect.contains(pos) {
                        let multi = p.ctx().input(|i| i.modifiers.shift);
                        if let Some(list) = self.session.list.as_mut() {
                            if multi {
                                list.toggle_sort_multi(key);
                            } else {
                                list.toggle_sort(key);
                            }
                        }
                        self.save_current_list_settings();
                        self.list_scroll = 0.0;
                        return;
                    }
                }
                if let Some(cr) = search_clear {
                    if cr.contains(pos) {
                        self.doc_search.clear();
                        self.doc_search_focus = true;
                        self.save_current_list_settings();
                        return;
                    }
                }
                if search_rect.contains(pos) {
                    self.doc_search_focus = true;
                    return;
                }
                self.doc_search_focus = false;
                if filter_btn.contains(pos) {
                    self.open_filter_panel();
                    return;
                }
                if more.contains(pos) {
                    self.menu = Some(0);
                    self.menu_scroll = 0.0;
                    self.menu_hover = None;
                    return;
                }
                if create.contains(pos) {
                    self.create_doc_gui();
                    return;
                }
                if post.contains(pos) {
                    if let Some((obj, _)) = self.current_list_object() {
                        if self.deny_right(&obj, Right::Post, Some(now)) {
                            return;
                        }
                    }
                    let res = match self.session.list.as_mut() {
                        Some(list) if list.object_kind == ObjectKind::Document => {
                            list.select(self.doc_sel);
                            list.post_selected(&mut self.session.db)
                                .map_err(|e| e.to_string())
                        }
                        _ => Err("нет списка документов".to_string()),
                    };
                    match res {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.reload_current_list();
                            if let Some(name) = self.current_list_object().map(|(n, _)| n) {
                                self.toast_lines =
                                    Some(("Документ проведён".to_string(), name, now));
                            }
                        }
                        Err(e) => {
                            self.show_error(format!("Не удалось провести документ: {}", e), now)
                        }
                    }
                    let n = self.doc_rows().len();
                    if n > 0 && self.doc_sel >= n {
                        self.doc_sel = n - 1;
                    }
                    return;
                }
                for (rect, button) in &list_layout_flow {
                    if rect.contains(pos) {
                        self.invoke_list_layout_command(
                            &button.name,
                            &button.title,
                            &button.action,
                            now,
                        );
                        return;
                    }
                }
                let vidx = if pos.y >= visible_top && pos.y < view_bottom {
                    ((pos.y - visible_top + self.list_scroll) / 29.0).floor() as i32
                } else {
                    -1
                };
                if vidx >= 0 && (vidx as usize) < visible.len() {
                    let idx = visible[vidx as usize] as i32;
                    let dbl = dbl_clicked || (idx == self.last_row && (now - self.last_click) < 1.0);
                    if std::env::var("REMOVE1C_DEBUG").is_ok() {
                        use std::io::Write as _;
                        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(r"C:\tmp\rea-tools\iso\gui_debug.log") {
                            let _ = writeln!(f, "rowclick idx={} dbl_clicked={} dbl={} now={:.3} last={:.3} lastrow={}", idx, dbl_clicked, dbl, now, self.last_click, self.last_row);
                        }
                    }
                    self.last_click = now;
                    self.last_row = idx;
                    self.doc_sel = idx as usize;
                    if dbl {
                        let rows = self.doc_rows();
                        if let Some(row) = rows.get(idx as usize) {
                            let key = row.number.clone();
                            self.open_doc_gui(&key);
                        }
                    }
                }
            }
        }
    }

    pub(super) fn draw_doc_item(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, pointer: Option<egui::Pos2>, clicked: bool, dbl_clicked: bool, now: f64) {
        self.clamp_line_sel();
        let x = base.x;
        let top = base.y + CONTENT_Y;
        let title = self.session.title();
        form_header(p, x, top, w, &title);
        // header ✕ (form_header glyph at x+w-16, top+12): close / close-confirm
        let close_rect = egui::Rect::from_min_size(egui::pos2(x + w - 28.0, top + 8.0), egui::vec2(28.0, 28.0));
        let cmd_y = top + 44.0;
        // measured live @1024: buttons h27 incl 1px shadow #D2D2D2 (rect 26 + shadow line)
        let b_postclose = egui::Rect::from_min_size(egui::pos2(x + 12.0, cmd_y), egui::vec2(160.0, 26.0));
        let b_write = egui::Rect::from_min_size(egui::pos2(x + 182.0, cmd_y), egui::vec2(83.0, 26.0));
        let b_post = egui::Rect::from_min_size(egui::pos2(x + 286.0, cmd_y), egui::vec2(83.0, 26.0));
        for r in [b_postclose, b_write, b_post] {
            p.line_segment(
                [egui::pos2(r.left(), r.bottom() + 1.0), egui::pos2(r.right(), r.bottom() + 1.0)],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xD2, 0xD2, 0xD2)),
            );
        }
        let b_more = egui::Rect::from_min_size(egui::pos2(x + w - 80.0, cmd_y), egui::vec2(60.0, 26.0));
        btn(p, b_postclose, "Провести и закрыть", PRIMARY_YELLOW, PRIMARY_BORDER, true);
        btn(p, b_write, "Записать", egui::Color32::WHITE, BTN_BORDER_A0, false);
        btn(p, b_post, "Провести", egui::Color32::WHITE, BTN_BORDER_A0, false);
        btn(p, b_more, "Еще ▾", egui::Color32::WHITE, BTN_BORDER_A0, false);

        // fields: Номер (top+82) and Дата (top+115) on separate lines, pitch 33
        text(p, x + 12.0, top + 86.0, "Номер:", 13.0, egui::Color32::BLACK);
        let nf1 = egui::Rect::from_min_size(egui::pos2(x + 60.0, top + 82.0), egui::vec2(101.0, 25.0));
        p.rect_filled(nf1, 0.0, egui::Color32::WHITE);
        p.rect_stroke(nf1, 0.0, egui::Stroke::new(1.0, BTN_BORDER_A0), egui::StrokeKind::Inside);
        if self.field_focus == 1 {
            p.rect_filled(egui::Rect::from_min_size(egui::pos2(nf1.left() + 1.0, nf1.top() + 1.0), egui::vec2(nf1.width() - 2.0, nf1.height() - 2.0)), 0.0, egui::Color32::from_rgb(0x53, 0x6A, 0xC2));
            text(p, nf1.left() + 6.0, nf1.top() + 4.0, &self.field_buf.clone(), 13.0, egui::Color32::WHITE);
        } else {
            let number = self.item_number();
            if !number.is_empty() {
                text(p, nf1.left() + 6.0, nf1.top() + 4.0, &number, 13.0, egui::Color32::BLACK);
            }
        }
        text(p, x + 12.0, top + 119.0, "Дата:", 13.0, egui::Color32::BLACK);
        // measured live: Дата field unfocused (57,266 rel) 188x25 1px #A0A0A0; focused expands to h31 with 2px #FACC1F (top-3)
        let nf2 = if self.field_focus == 2 {
            egui::Rect::from_min_size(egui::pos2(x + 57.0, top + 113.0), egui::vec2(188.0, 31.0))
        } else {
            egui::Rect::from_min_size(egui::pos2(x + 57.0, top + 116.0), egui::vec2(188.0, 25.0))
        };
        p.rect_filled(nf2, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            nf2,
            0.0,
            egui::Stroke::new(
                if self.field_focus == 2 { 2.0 } else { 1.0 },
                if self.field_focus == 2 { FOCUS_YELLOW } else { BTN_BORDER_A0 },
            ),
            egui::StrokeKind::Inside,
        );
        if self.field_focus == 2 {
            p.rect_filled(egui::Rect::from_min_size(egui::pos2(nf2.left() + 1.0, nf2.top() + 1.0), egui::vec2(nf2.width() - 2.0, nf2.height() - 2.0)), 0.0, egui::Color32::from_rgb(0x53, 0x6A, 0xC2));
            text(p, nf2.left() + 6.0, nf2.top() + 4.0, &self.field_buf.clone(), 13.0, egui::Color32::WHITE);
        } else {
            text(p, nf2.left() + 6.0, nf2.top() + 4.0, &self.item_date(), 13.0, egui::Color32::BLACK);
        }
        // calendar glyph at right of date field (measured live: 9x10 glyph,
        // field right edge 243 → glyph x+226..234)
        let cal = egui::Rect::from_min_size(egui::pos2(nf2.right() - 20.0, nf2.top() + 5.0), egui::vec2(10.0, 10.0));
        p.rect_stroke(cal, 0.0, egui::Stroke::new(1.0, egui::Color32::from_gray(90)), egui::StrokeKind::Inside);
        p.line_segment(
            [cal.left_top(), egui::pos2(cal.right(), cal.top() + 3.0)],
            egui::Stroke::new(1.0, egui::Color32::from_gray(90)),
        );

        // tabular toolbar
        let tb_y = top + 148.0;
        let b_add = egui::Rect::from_min_size(egui::pos2(x + 12.0, tb_y), egui::vec2(83.0, 26.0));
        btn(p, b_add, "Добавить", egui::Color32::WHITE, BTN_BORDER_A0, false);
        let b_add2 = egui::Rect::from_min_size(egui::pos2(x + 96.0, tb_y), egui::vec2(21.0, 26.0));
        btn(p, b_add2, "+", egui::Color32::WHITE, BTN_BORDER_A0, false);
        let b_up = egui::Rect::from_min_size(egui::pos2(x + 117.0, tb_y), egui::vec2(30.0, 26.0));
        let b_down = egui::Rect::from_min_size(egui::pos2(x + 147.0, tb_y), egui::vec2(29.0, 26.0));
        btn(p, b_up, "↑", egui::Color32::WHITE, BTN_BORDER_A0, false);
        btn(p, b_down, "↓", egui::Color32::WHITE, BTN_BORDER_A0, false);
        let tab_search_rect = egui::Rect::from_min_size(egui::pos2(x + w - 349.0, tb_y), egui::vec2(238.0, 26.0));
        let tab_search_clear = search_field(p, tab_search_rect, &self.tab_search, "поиск (Ctrl+F)");
        // magnifier button right after the search box (measured live by VM agent-b)
        btn(p, egui::Rect::from_min_size(egui::pos2(x + w - 111.0, tb_y), egui::vec2(21.0, 26.0)), "⌕", egui::Color32::WHITE, BTN_BORDER_A0, false);
        let t_more = egui::Rect::from_min_size(egui::pos2(x + w - 80.0, tb_y), egui::vec2(60.0, 26.0));
        btn(p, t_more, "Еще ▾", egui::Color32::WHITE, BTN_BORDER_A0, false);

        // table
        // measured live @1024: fixed px widths (N96, Цена137, Количество116, Скидка116, Сумма137), Номенклатура = remainder
        let cw: Vec<f32> = vec![96.0, 0.0, 137.0, 116.0, 116.0, 137.0];
        let mut widths = cw.clone();
        let sum_known: f32 = widths.iter().sum();
        widths[1] = w - sum_known; // Номенклатура absorbs remainder (fixed px for other columns)
        let ty = tb_y + 30.0;
        let cols = ["N", "Номенклатура", "Цена", "Количество", "Скидка", "Сумма"];
        p.rect_filled(
            egui::Rect::from_min_size(egui::pos2(x, ty), egui::vec2(w, 28.0)),
            0.0, HDR_FILL,
        );
        p.line_segment(
            [egui::pos2(x, ty + 27.0), egui::pos2(x + w, ty + 27.0)],
            egui::Stroke::new(1.0, BTN_BORDER_A0),
        );
        let mut colx: Vec<f32> = Vec::new();
        let mut acc = x;
        for wd in &widths {
            colx.push(acc);
            acc += *wd;
        }
        for (i, cname) in cols.iter().enumerate() {
            text(p, colx[i] + 8.0, ty + 6.0, cname, 13.0, egui::Color32::BLACK);
        }
        // vertical dividers 2px #CCCCCC in header (measured live @1024)
        for i in 1..6usize {
            let dx = colx[i];
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(dx, ty), egui::vec2(2.0, 28.0)),
                0.0,
                egui::Color32::from_rgb(0xCC, 0xCC, 0xCC),
            );
        }
        let vis = self.tab_search_matches();
        let table_bottom = ty + 28.0 + ((vis.len().max(1)) as f32) * 28.0;
        for (vi, &ri) in vis.iter().enumerate() {
            let ry = ty + 28.0 + (vi as f32) * 28.0;
            if ri as i32 == self.line_sel {
                // measured live: row fill #FEF2C7, focused cell fill #FDE68F (focus col while editing, else N column) — unchanged
                p.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(x + 1.0, ry), egui::vec2(w - 2.0, 28.0)),
                    0.0, SEL_FILL,
                );
                let fc = if self.editing { self.focus_col.min(5) } else { 0 };
                p.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(colx[fc], ry), egui::vec2(widths[fc], 28.0)),
                    0.0, SEL_DATE,
                );
                if self.editing {
                    // edit mode: focused cell interior white
                    let efc = self.focus_col.min(5).max(1);
                    p.rect_filled(
                        egui::Rect::from_min_size(egui::pos2(colx[efc], ry), egui::vec2(widths[efc], 28.0)),
                        0.0, egui::Color32::WHITE,
                    );
                }
            }
            let l = self.item_line(ri);
            let is_sel_line = ri as i32 == self.line_sel;
            text_right(p, colx[0] + widths[0] - 8.0, ry + 5.0, &(ri + 1).to_string(), 13.0);
            if is_sel_line && self.nom_highlight && !self.picker_open && !(self.editing && self.focus_col == 1) {
                // blue selected-text highlight like C# clone (measured text width approximated by char count)
                let tw = (l.nom.chars().count() as f32) * 7.5 + 10.0;
                p.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(colx[1] + 6.0, ry + 4.0), egui::vec2(tw, 18.0)),
                    0.0,
                    egui::Color32::from_rgb(0x00, 0x78, 0xD7),
                );
                text(p, colx[1] + 8.0, ry + 5.0, &l.nom, 13.0, egui::Color32::WHITE);
            } else if is_sel_line && self.editing && self.focus_col == 1 {
                // edit mode: value blue-selected rgb(83,106,194), white text
                let shown = self.edit_buf.clone();
                if !shown.is_empty() {
                    let tw = ((shown.chars().count() as f32) * 7.5 + 10.0).min(widths[1] - 4.0);
                    p.rect_filled(
                        egui::Rect::from_min_size(egui::pos2(colx[1] + 6.0, ry + 4.0), egui::vec2(tw, 18.0)),
                        0.0,
                        egui::Color32::from_rgb(83, 106, 194),
                    );
                    text(p, colx[1] + 8.0, ry + 5.0, &shown, 13.0, egui::Color32::WHITE);
                }
            } else {
                text(p, colx[1] + 8.0, ry + 5.0, &l.nom, 13.0, egui::Color32::BLACK);
            }
            let mut nums = [
                if l.price == 0.0 { String::new() } else { fmt_money(l.price) },
                if l.qty == 0.0 { String::new() } else { fmt_num(l.qty) },
                if l.discount == 0.0 { String::new() } else { fmt_num(l.discount) },
                if l.sum == 0.0 { String::new() } else { fmt_money(l.sum) },
            ];
            if is_sel_line && self.editing && self.focus_col >= 2 {
                nums[self.focus_col - 2] = self.edit_buf.clone();
            }
            for c in 2..6usize {
                if is_sel_line && self.editing && self.focus_col == c {
                    // edit mode numeric: blue-selected value, white text, right-aligned
                    let shown = nums[c - 2].clone();
                    if !shown.is_empty() {
                        let tw = ((shown.chars().count() as f32) * 7.5 + 10.0).min(widths[c] - 4.0);
                        let right = colx[c] + widths[c] - 8.0;
                        p.rect_filled(
                            egui::Rect::from_min_size(egui::pos2(right - tw, ry + 4.0), egui::vec2(tw, 18.0)),
                            0.0,
                            egui::Color32::from_rgb(83, 106, 194),
                        );
                        p.text(
                            egui::pos2(right, ry + 5.0),
                            egui::Align2::RIGHT_TOP,
                            &shown,
                            egui::FontId::proportional(13.0),
                            egui::Color32::WHITE,
                        );
                    }
                } else {
                    text_right(p, colx[c] + widths[c] - 8.0, ry + 5.0, &nums[c - 2], 13.0);
                }
            }
            if is_sel_line && self.field_focus == 0 {
                // focused cell gold border #FACC1F — in edit mode and focus-only alike
                let fc = self.focus_col.min(5).max(1);
                p.rect_stroke(
                    egui::Rect::from_min_size(
                        egui::pos2(colx[fc], ry + 1.0),
                        egui::vec2(widths[fc] - 1.0, 26.0),
                    ),
                    0.0,
                    egui::Stroke::new(1.0, FOCUS_YELLOW),
                    egui::StrokeKind::Inside,
                );
            }
            p.line_segment(
                [egui::pos2(x + 1.0, ry + 27.0), egui::pos2(x + w - 1.0, ry + 27.0)],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE6, 0xE6, 0xE6)),
            );
        }
        p.rect_stroke(
            egui::Rect::from_min_max(egui::pos2(x, ty), egui::pos2(x + w, table_bottom)),
            0.0,
            egui::Stroke::new(1.0, BTN_BORDER_A0),
            egui::StrokeKind::Inside,
        );
        // picker popup (measured live agent-b, vm_agent_b_picker1/2.png):
        // opens UPWARD above the cell, fixed width 318, border #666666;
        // empty-on-entry: blank 31px section + footer 50 (no hints, no items);
        // with text: hint lines (only when text not exactly in list) + item rows 33px (white, dark text, NO yellow/green highlight in live);
        // footer: separator #B3B3B3, "Показать все" #0071BC underlined at left+17, "+" button right (border #B2B2B2, glyph #009245)
        let mut picker_rect: Option<egui::Rect> = None;
        let mut picker_item_rects: Vec<egui::Rect> = Vec::new();
        let mut picker_link_rect: Option<egui::Rect> = None;
        if self.editing && self.focus_col == 1 && self.picker_open && !self.pickall_open {
            // visual y of the selected line (filter may hide lines above it)
            let ry_sel = vis
                .iter()
                .position(|&ri| ri == self.line_sel.max(0) as usize)
                .map(|vp| ty + 28.0 + vp as f32 * 28.0)
                .unwrap_or(ty + 28.0);
            let matches: Vec<String> = if self.edit_buf.is_empty() {
                Vec::new()
            } else {
                self.picker_matches()
            };
            // live: hints only when filtered list is empty (partial match "Демо" shows item highlighted, no hints)
            let has_hints = !self.edit_buf.is_empty() && matches.is_empty();
            let hints_h: f32 = if has_hints { 94.0 } else if self.edit_buf.is_empty() { 31.0 } else { 0.0 };
            let ph = hints_h + (matches.len() as f32) * 29.0 + 50.0 + 2.0;
            let pr = egui::Rect::from_min_size(
                egui::pos2(colx[1], ry_sel - ph),
                egui::vec2(318.0, ph),
            );
            picker_rect = Some(pr);
            p.rect_filled(pr, 0.0, egui::Color32::WHITE);
            p.rect_stroke(pr, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0x66, 0x66, 0x66)), egui::StrokeKind::Inside);
            let dark = egui::Color32::from_rgb(0x33, 0x33, 0x33);
            let blue = egui::Color32::from_rgb(0x00, 0x71, 0xBC);
            let green = egui::Color32::from_rgb(0x00, 0x92, 0x45);
            let mut cy = pr.top() + 1.0;
            if has_hints {
                text(p, pr.left() + 17.0, cy + 18.0, &format!("\"{}\" нет в списке.", self.edit_buf), 13.0, dark);
                // line 2: Нажмите <blue underlined Показать все> для выбора
                let l2y = cy + 40.0;
                text(p, pr.left() + 17.0, l2y, "Нажмите ", 13.0, dark);
                let x1 = pr.left() + 17.0 + 8.0 * 7.2;
                text(p, x1, l2y, "Показать все", 13.0, blue);
                p.line_segment(
                    [egui::pos2(x1, l2y + 15.0), egui::pos2(x1 + 12.0 * 7.2, l2y + 15.0)],
                    egui::Stroke::new(1.0, blue),
                );
                text(p, x1 + 12.0 * 7.2 + 7.2, l2y, "для выбора", 13.0, dark);
                // line 3: Нажмите <green +> <blue underlined (создать)> для добавления
                let l3y = cy + 62.0;
                text(p, pr.left() + 17.0, l3y, "Нажмите ", 13.0, dark);
                let x2 = pr.left() + 17.0 + 8.0 * 7.2;
                text(p, x2, l3y, "+", 13.0, green);
                text(p, x2 + 14.0, l3y, "(создать)", 13.0, blue);
                p.line_segment(
                    [egui::pos2(x2 + 14.0, l3y + 15.0), egui::pos2(x2 + 14.0 + 9.0 * 7.2, l3y + 15.0)],
                    egui::Stroke::new(1.0, blue),
                );
                text(p, x2 + 14.0 + 9.0 * 7.2 + 7.2, l3y, "для добавления", 13.0, dark);
                cy += hints_h;
            } else {
                cy += hints_h;
            }
            // separator before items (only when items exist; live picker2 has sep y569 above item)
            if !matches.is_empty() {
                p.line_segment(
                    [egui::pos2(pr.left() + 1.0, cy), egui::pos2(pr.right() - 1.0, cy)],
                    egui::Stroke::new(1.0, egui::Color32::from_rgb(0xB3, 0xB3, 0xB3)),
                );
                cy += 1.0;
            }
            for (mi, name) in matches.iter().enumerate() {
                let ir = egui::Rect::from_min_size(egui::pos2(pr.left() + 1.0, cy), egui::vec2(pr.width() - 2.0, 29.0));
                picker_item_rects.push(ir);
                if mi == self.picker_sel {
                    // live filtered picker: selected row solid FACC1F (vm_agent_b_pickall2)
                    p.rect_filled(ir, 0.0, FOCUS_YELLOW);
                }
                text(p, ir.left() + 10.0, ir.top() + 6.0, name, 13.0, dark);
                cy += 29.0;
            }
            // footer separator + link + plus button
            let foot_top = pr.bottom() - 50.0;
            p.line_segment(
                [egui::pos2(pr.left() + 1.0, foot_top), egui::pos2(pr.right() - 1.0, foot_top)],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xB3, 0xB3, 0xB3)),
            );
            picker_link_rect = Some(egui::Rect::from_min_size(egui::pos2(pr.left() + 17.0, foot_top + 16.0), egui::vec2(92.0, 22.0)));
            text(p, pr.left() + 17.0, foot_top + 19.0, "Показать все", 13.0, blue);
            p.line_segment(
                [egui::pos2(pr.left() + 17.0, foot_top + 34.0), egui::pos2(pr.left() + 17.0 + 12.0 * 7.2, foot_top + 34.0)],
                egui::Stroke::new(1.0, blue),
            );
            let plus = egui::Rect::from_min_size(egui::pos2(pr.right() - 50.0, foot_top + 11.0), egui::vec2(36.0, 25.0));
            p.rect_filled(plus, 0.0, egui::Color32::WHITE);
            p.rect_stroke(plus, 0.0, egui::Stroke::new(1.0, BTN_BORDER), egui::StrokeKind::Inside);
            p.text(plus.center(), egui::Align2::CENTER_CENTER, "+", egui::FontId::proportional(16.0), green);
        }

        // ---- date calendar popup (measured live in 1C by VM agent-a) ----------
        // 361x249 at (x+76, top+154): 8 bands of 31px; left pane 108 (2x54 month
        // columns), 1px dividers at 108/115 with a 6px white gap, right pane
        // 245 = 7x35 day columns. Year list geometry is modeled (not measured).
        let cal_popup = calendar_rect(base);
        let mut cal_day_rects: Vec<(egui::Rect, i32, u32, u32)> = Vec::new();
        let mut cal_month_rects: Vec<(egui::Rect, u32)> = Vec::new();
        let mut cal_year_rects: Vec<(egui::Rect, i32)> = Vec::new();
        let mut cal_today_rect: Option<egui::Rect> = None;
        let cal_hdr_l = egui::Rect::from_min_size(cal_popup.min, egui::vec2(108.0, 31.0));
        let cal_hdr_r = egui::Rect::from_min_size(
            egui::pos2(cal_popup.left() + 116.0, cal_popup.top()),
            egui::vec2(245.0, 31.0),
        );
        if self.calendar_open {
            let lp = cal_popup.left();
            let tp = cal_popup.top();
            p.rect_filled(cal_popup, 0.0, egui::Color32::WHITE);
            p.rect_stroke(cal_popup, 0.0, egui::Stroke::new(1.0, CAL_BORDER), egui::StrokeKind::Inside);
            for dx in [108.0f32, 115.0] {
                p.line_segment(
                    [egui::pos2(lp + dx, tp + 1.0), egui::pos2(lp + dx, cal_popup.bottom() - 1.0)],
                    egui::Stroke::new(1.0, CAL_BORDER),
                );
            }
            let tri = |px: f32, py: f32| {
                p.add(egui::Shape::convex_polygon(
                    vec![egui::pos2(px, py), egui::pos2(px + 4.0, py), egui::pos2(px + 2.0, py + 4.0)],
                    CAL_TEXT,
                    egui::Stroke::NONE,
                ));
            };
            // header: YEAR (left) and MONTH NAME (right), each with a 4x4 triangle
            let ys = self.cal_year.to_string();
            text(p, lp + 34.0, tp + 9.0, &ys, 13.0, egui::Color32::BLACK);
            tri(lp + 34.0 + ys.chars().count() as f32 * 7.2 + 4.0, tp + 15.0);
            let mname = MONTH_FULL[(self.cal_month.clamp(1, 12) - 1) as usize];
            let mtw = mname.chars().count() as f32 * 7.2;
            let mcx = cal_hdr_r.center().x;
            p.text(
                egui::pos2(mcx - 4.0, tp + 9.0),
                egui::Align2::CENTER_TOP,
                mname,
                egui::FontId::proportional(13.0),
                egui::Color32::BLACK,
            );
            tri(mcx - 4.0 + mtw / 2.0 + 3.0, tp + 15.0);
            // left pane: 2 columns x 6 rows of 54x31 month cells
            for col in 0..2usize {
                for row in 0..6usize {
                    let m = (col * 6 + row + 1) as u32;
                    let mr = egui::Rect::from_min_size(
                        egui::pos2(lp + col as f32 * 54.0, tp + 31.0 + row as f32 * 31.0),
                        egui::vec2(54.0, 31.0),
                    );
                    cal_month_rects.push((mr, m));
                    let label = MONTH_SHORT[(m - 1) as usize];
                    if m == self.cal_month {
                        p.rect_filled(mr, 0.0, CAL_SEL_FILL);
                        p.text(mr.center(), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(13.0), egui::Color32::WHITE);
                        if self.cal_month_focus {
                            p.rect_stroke(mr, 0.0, egui::Stroke::new(2.0, FOCUS_YELLOW), egui::StrokeKind::Inside);
                        }
                    } else {
                        p.text(mr.center(), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(13.0), CAL_TEXT);
                    }
                }
            }
            // weekday row (Пн..Вс), weekends orange
            for (i, wd) in ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"].iter().enumerate() {
                let wr = egui::Rect::from_min_size(
                    egui::pos2(lp + 116.0 + i as f32 * 35.0, tp + 31.0),
                    egui::vec2(35.0, 31.0),
                );
                p.text(
                    wr.center(),
                    egui::Align2::CENTER_CENTER,
                    *wd,
                    egui::FontId::proportional(13.0),
                    if i >= 5 { CAL_WEEKEND } else { CAL_TEXT },
                );
            }
            // day grid: 5 rows in the 155px band, 6th row in the bottom band
            let (today_y, today_m, today_d) = today_ymd();
            let sel = date_parts(&self.item_date());
            let first = weekday_mon0(self.cal_year, self.cal_month, 1) as i32;
            let ndays = days_in_month(self.cal_year, self.cal_month) as i32;
            let weeks = ((first + ndays + 6) / 7).clamp(5, 6);
            let (prev_y, prev_m) = if self.cal_month == 1 {
                (self.cal_year - 1, 12)
            } else {
                (self.cal_year, self.cal_month - 1)
            };
            let (next_y, next_m) = if self.cal_month == 12 {
                (self.cal_year + 1, 1)
            } else {
                (self.cal_year, self.cal_month + 1)
            };
            for r in 0..weeks {
                for c in 0..7i32 {
                    let idx = r * 7 + c - first + 1;
                    let (yy, mm, dd) = if idx < 1 {
                        (prev_y, prev_m, (days_in_month(prev_y, prev_m) as i32 + idx) as u32)
                    } else if idx > ndays {
                        (next_y, next_m, (idx - ndays) as u32)
                    } else {
                        (self.cal_year, self.cal_month, idx as u32)
                    };
                    let dr = egui::Rect::from_min_size(
                        egui::pos2(lp + 116.0 + c as f32 * 35.0, tp + 62.0 + r as f32 * 31.0),
                        egui::vec2(35.0, 31.0),
                    );
                    cal_day_rects.push((dr, yy, mm, dd));
                    p.rect_stroke(dr, 0.0, egui::Stroke::new(1.0, CAL_BORDER), egui::StrokeKind::Inside);
                    let is_sel = sel == Some((yy, mm, dd));
                    if is_sel {
                        p.rect_filled(dr, 0.0, CAL_SEL_FILL);
                    }
                    let is_adj = idx < 1 || idx > ndays;
                    let tcol = if is_sel {
                        egui::Color32::WHITE
                    } else if is_adj {
                        CAL_ADJ
                    } else if c >= 5 {
                        CAL_WEEKEND
                    } else {
                        CAL_TEXT
                    };
                    p.text(
                        dr.center(),
                        egui::Align2::CENTER_CENTER,
                        dd.to_string(),
                        egui::FontId::proportional(13.0),
                        tcol,
                    );
                    if (yy, mm, dd) == (today_y, today_m, today_d) {
                        p.rect_stroke(dr, 0.0, egui::Stroke::new(2.0, CAL_TODAY), egui::StrokeKind::Inside);
                    }
                    if is_sel {
                        p.rect_stroke(dr, 0.0, egui::Stroke::new(2.0, FOCUS_YELLOW), egui::StrokeKind::Inside);
                    }
                }
            }
            // bottom band: «Сегодня» link (left pane)
            cal_today_rect = Some(egui::Rect::from_min_size(egui::pos2(lp + 4.0, tp + 217.0), egui::vec2(100.0, 31.0)));
            text(p, lp + 8.0, tp + 226.0, "Сегодня", 13.0, CAL_LINK);
            // year list (measured live by VM agent-a): floating 109x238 list
            // vertically centered on the year header cell (extends 103px above
            // the popup), 3px #E6E6E6 halo, 7 rows of 31px + 10px padding.
            if self.cal_year_list {
                let yr = year_list_rect(cal_popup);
                p.rect_filled(yr.expand(3.0), 0.0, CAL_HALO);
                p.rect_filled(yr, 0.0, egui::Color32::WHITE);
                p.rect_stroke(yr, 0.0, egui::Stroke::new(1.0, CAL_YEAR_BORDER), egui::StrokeKind::Inside);
                let rows_top = yr.top() + 1.0 + 10.0;
                for i in 0..7 {
                    let yy = self.cal_year - 3 + i;
                    let row = egui::Rect::from_min_size(
                        egui::pos2(yr.left() + 1.0, rows_top + i as f32 * 31.0),
                        egui::vec2(yr.width() - 2.0, 31.0),
                    );
                    cal_year_rects.push((row, yy));
                    if i < 6 {
                        p.line_segment(
                            [egui::pos2(row.left(), row.bottom()), egui::pos2(row.right(), row.bottom())],
                            egui::Stroke::new(1.0, CAL_BORDER),
                        );
                    }
                    let tx = yr.center().x;
                    if yy == self.cal_year {
                        // measured: fill #606060 over 79..181 rel, 2px #FFD75C
                        // frame around the row cell 76..184 rel
                        p.rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(yr.left() + 3.0, row.top() + 2.0),
                                egui::pos2(yr.left() + 105.0, row.bottom() - 2.0),
                            ),
                            0.0,
                            CAL_SEL_FILL,
                        );
                        p.rect_stroke(
                            egui::Rect::from_min_size(egui::pos2(yr.left(), row.top()), egui::vec2(108.0, 31.0)),
                            0.0,
                            egui::Stroke::new(2.0, CAL_YEAR_FRAME),
                            egui::StrokeKind::Inside,
                        );
                        p.text(
                            egui::pos2(tx, row.center().y),
                            egui::Align2::CENTER_CENTER,
                            yy.to_string(),
                            egui::FontId::proportional(13.0),
                            egui::Color32::WHITE,
                        );
                    } else {
                        p.text(
                            egui::pos2(tx, row.center().y),
                            egui::Align2::CENTER_CENTER,
                            yy.to_string(),
                            egui::FontId::proportional(13.0),
                            CAL_TEXT,
                        );
                    }
                }
            }
        }
        if clicked {
            if let Some(pos) = pointer {
                // calendar popup is on top: it handles its own clicks and
                // swallows everything inside it
                if self.calendar_open {
                    if self.cal_year_list {
                        for (yr, yy) in &cal_year_rects {
                            if yr.contains(pos) {
                                self.cal_year = *yy;
                                self.cal_year_list = false;
                                return;
                            }
                        }
                        self.cal_year_list = false;
                        return;
                    }
                    if cal_hdr_l.contains(pos) {
                        self.cal_year_list = true;
                        self.cal_month_focus = false;
                        return;
                    }
                    if cal_hdr_r.contains(pos) {
                        self.cal_month_focus = !self.cal_month_focus;
                        return;
                    }
                    for (mr, m) in &cal_month_rects {
                        if mr.contains(pos) {
                            self.cal_month = *m;
                            return;
                        }
                    }
                    for (dr, yy, mm, dd) in &cal_day_rects {
                        if dr.contains(pos) {
                            // measured live: day click writes DD.MM.YYYY 0:00:00,
                            // marks the form dirty and closes the popup
                            let new_date = fmt_date_1c(*yy, *mm, *dd);
                            let _ = self
                                .session
                                .item_set_field("Дата", Value::String(new_date));
                            self.sync_dirty();
                            self.calendar_open = false;
                            self.cal_year_list = false;
                            self.field_focus = 0;
                            self.field_buf.clear();
                            return;
                        }
                    }
                    if let Some(tr) = cal_today_rect {
                        if tr.contains(pos) {
                            // modeled: «Сегодня» sets today and closes
                            let (ty, tm, td) = today_ymd();
                            let new_date = fmt_date_1c(ty, tm, td);
                            let _ = self
                                .session
                                .item_set_field("Дата", Value::String(new_date));
                            self.sync_dirty();
                            self.calendar_open = false;
                            self.cal_year_list = false;
                            self.field_focus = 0;
                            self.field_buf.clear();
                            return;
                        }
                    }
                    return;
                }
                if close_rect.contains(pos) {
                    if self.doc_dirty {
                        self.close_confirm = true;
                    } else {
                        self.session.close_item_without_save();
                        self.editing = false;
                        self.picker_open = false;
                        self.field_focus = 0;
                        self.field_buf.clear();
                    }
                    return;
                }
                if b_more.contains(pos) {
                    self.menu = Some(1);
                    self.menu_scroll = 0.0;
                    self.menu_hover = Some(0); // first item highlighted on open (live)
                    return;
                }
                if b_postclose.contains(pos) {
                    if self.deny_item_write(Some(now)) || self.deny_item_post(Some(now)) {
                        return;
                    }
                    let res = if self.session.item.is_some() {
                        self.session.post_item_and_close().map(|_| ())
                    } else {
                        let (ok, detail) = self
                            .session
                            .apply_op("enterprise.docPostClose", "", "");
                        if ok {
                            Ok(())
                        } else {
                            Err(detail)
                        }
                    };
                    match res {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.doc_dirty = false;
                            self.close_confirm = false;
                            self.editing = false;
                            self.picker_open = false;
                        }
                        Err(e) => self.show_error(format!("Не удалось провести документ: {}", e), now),
                    }
                    return;
                }
                if b_write.contains(pos) {
                    if self.deny_item_write(Some(now)) {
                        return;
                    }
                    match self.session.write_item() {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.sync_dirty();
                        }
                        Err(e) => self.show_error(format!("Не удалось записать документ: {}", e), now),
                    }
                    return;
                }
                if b_post.contains(pos) {
                    if self.deny_item_write(Some(now)) || self.deny_item_post(Some(now)) {
                        return;
                    }
                    match self.session.post_item() {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.sync_dirty();
                        }
                        Err(e) => self.show_error(format!("Не удалось провести документ: {}", e), now),
                    }
                    return;
                }
                if b_add.contains(pos) || b_add2.contains(pos) {
                    if self.deny_item_write(Some(now)) {
                        return;
                    }
                    match self.session.item_add_row("Товары") {
                        Ok(_) => self.sync_dirty(),
                        Err(e) => {
                            self.show_error(format!("Не удалось добавить строку: {}", e), now)
                        }
                    }
                    return;
                }
                if b_up.contains(pos) {
                    self.activate_menu_item(MAct::MoveRowUp, now);
                    return;
                }
                if b_down.contains(pos) {
                    self.activate_menu_item(MAct::MoveRowDown, now);
                    return;
                }
                if t_more.contains(pos) {
                    self.menu = Some(2);
                    self.menu_scroll = 0.0;
                    self.menu_hover = None;
                    return;
                }
                // The clear ✕ sits inside the search rect, so it must be
                // checked before the field itself.
                if let Some(cr) = tab_search_clear {
                    if cr.contains(pos) {
                        self.tab_search.clear();
                        self.tab_search_focus = true;
                        self.clamp_line_sel();
                        return;
                    }
                }
                if tab_search_rect.contains(pos) {
                    self.tab_search_focus = true;
                    self.field_focus = 0;
                    self.field_buf.clear();
                    self.editing = false;
                    self.picker_open = false;
                    return;
                }
                self.tab_search_focus = false;
                if nf1.contains(pos) {
                    self.field_focus = 1;
                    self.field_buf = self.item_number();
                    self.editing = false;
                    self.picker_open = false;
                    return;
                }
                if cal.contains(pos) {
                    if self.calendar_open {
                        self.calendar_open = false;
                        self.cal_year_list = false;
                    } else {
                        self.open_calendar();
                    }
                    return;
                }
                if nf2.contains(pos) {
                    self.field_focus = 2;
                    self.field_buf = self.item_date();
                    self.editing = false;
                    self.picker_open = false;
                    return;
                }
                if let Some(lr) = picker_link_rect {
                    if lr.contains(pos) {
                        self.pickall_open = true;
                        self.pickall_sel = self.picker_sel;
                        self.picker_open = false;
                        return;
                    }
                }
                if let Some(pr) = picker_rect {
                    if pr.contains(pos) {
                        for (mi, ir) in picker_item_rects.iter().enumerate() {
                            if ir.contains(pos) {
                                let m = self.picker_matches();
                                if let Some(name) = m.get(mi).cloned() {
                                    self.apply_pick(&name);
                                }
                                break;
                            }
                        }
                        return;
                    }
                }
                let vidx = ((pos.y - (ty + 28.0)) / 28.0).floor() as i32;
                if vidx >= 0 && (vidx as usize) < vis.len() {
                    let idx = vis[vidx as usize] as i32;
                    self.line_sel = idx;
                    // column by x
                    let mut col = 1usize;
                    for c in 0..6usize {
                        if pos.x < colx[c] + widths[c] {
                            col = c.max(1);
                            break;
                        }
                        col = (c + 1).max(1);
                    }
                    if col > 5 { col = 5; }
                    self.focus_col = col;
                    self.field_focus = 0;
                    self.field_buf.clear();
                    // live: single click = FOCUS ONLY (gold border); edit mode on
                    // F2 / typing / double-click. Picker opens only on typing.
                    self.editing = dbl_clicked;
                    self.edit_buf = self.cell_text(idx as usize, col);
                    self.picker_sel = 0;
                    self.nom_highlight = false;
                    self.picker_open = false;
                }
            }
        }
    }

    pub(super) fn draw_close_confirm(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, h: f32, pointer: Option<egui::Pos2>, clicked: bool, now: f64) {
        // live agent-b: ~340x150, "Данные были изменены. Сохранить изменения?",
        // Да yellow w69 h27 (solid #FCE41E, border #AA9600, halo #FACC1F) / Нет, Отмена white w69
        let dw = 340.0f32;
        let dh = 150.0f32;
        let dx = base.x + ((w - dw) / 2.0).max(0.0);
        let dy = base.y + ((h - dh) / 2.0).max(0.0);
        let dlg = egui::Rect::from_min_size(egui::pos2(dx, dy), egui::vec2(dw, dh));
        p.rect_filled(dlg, 0.0, egui::Color32::WHITE);
        p.rect_stroke(dlg, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0xA5, 0xA5, 0xA5)), egui::StrokeKind::Inside);
        text(p, dx + 16.0, dy + 22.0, "Данные были изменены. Сохранить изменения?", 13.0, egui::Color32::BLACK);
        let by = dy + dh - 40.0;
        let b_cancel = egui::Rect::from_min_size(egui::pos2(dlg.right() - 12.0 - 69.0, by), egui::vec2(69.0, 27.0));
        let b_no = egui::Rect::from_min_size(egui::pos2(b_cancel.left() - 8.0 - 69.0, by), egui::vec2(69.0, 27.0));
        let b_yes = egui::Rect::from_min_size(egui::pos2(b_no.left() - 8.0 - 69.0, by), egui::vec2(69.0, 27.0));
        p.rect_stroke(egui::Rect::from_min_size(egui::pos2(b_yes.left() - 3.0, by - 3.0), egui::vec2(b_yes.width() + 6.0, b_yes.height() + 6.0)), 0.0, egui::Stroke::new(1.0, FOCUS_YELLOW), egui::StrokeKind::Inside);
        btn(p, b_yes, "Да", egui::Color32::from_rgb(0xFC, 0xE4, 0x1E), egui::Color32::from_rgb(0xAA, 0x96, 0x00), false);
        btn(p, b_no, "Нет", egui::Color32::WHITE, BTN_BORDER, false);
        btn(p, b_cancel, "Отмена", egui::Color32::WHITE, BTN_BORDER, false);
        if clicked {
            if let Some(pos) = pointer {
                if b_yes.contains(pos) {
                    if self.deny_item_write(Some(now)) {
                        return;
                    }
                    if self.session.item.is_some() {
                        match self.session.write_item_and_close() {
                            Ok(_) => self.persist_data_snapshot(),
                            Err(e) => {
                                self.show_error(format!("Не удалось записать: {}", e), now);
                                return;
                            }
                        }
                    }
                    self.doc_dirty = false;
                    self.close_confirm = false;
                    self.editing = false;
                    self.picker_open = false;
                    self.field_focus = 0;
                    self.field_buf.clear();
                    return;
                }
                if b_no.contains(pos) {
                    // discard edits and reload the list from Db
                    self.session.close_item_without_save();
                    self.doc_dirty = false;
                    self.close_confirm = false;
                    self.editing = false;
                    self.picker_open = false;
                    self.field_focus = 0;
                    self.field_buf.clear();
                    return;
                }
                if b_cancel.contains(pos) {
                    self.close_confirm = false;
                }
            }
        }
    }

    pub(super) fn draw_delete_confirm(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, h: f32, pointer: Option<egui::Pos2>, clicked: bool, now: f64) {
        // measured live agent-b: 371x156 border #A5A5A5, blue ? circle #4C8CD3, message, buttons y+116 h27: Да yellow w69 (halo #FACC1F) / Нет white w69
        let dw = 371.0f32;
        let dh = 156.0f32;
        let dx = base.x + ((w - dw) / 2.0).max(0.0);
        let dy = base.y + ((h - dh) / 2.0).max(0.0);
        let dlg = egui::Rect::from_min_size(egui::pos2(dx, dy), egui::vec2(dw, dh));
        p.rect_filled(dlg, 0.0, egui::Color32::WHITE);
        p.rect_stroke(dlg, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0xA5, 0xA5, 0xA5)), egui::StrokeKind::Inside);
        let center = egui::pos2(dx + 57.0, dy + 63.0);
        p.circle_filled(center, 30.0, egui::Color32::from_rgb(0x4C, 0x8C, 0xD3));
        p.text(center, egui::Align2::CENTER_CENTER, "?", egui::FontId::proportional(28.0), egui::Color32::WHITE);
        let catalog_rows = self.catalog_rows();
        let name = if self.cat_sel < catalog_rows.len() { catalog_rows[self.cat_sel].0.clone() } else { String::new() };
        text(p, dx + 95.0, dy + 57.0, &catalog_delete_prompt(&name), 14.0, egui::Color32::BLACK);
        let by = dy + 116.0;
        let b_yes = egui::Rect::from_min_size(egui::pos2(dlg.right() - 167.0, by), egui::vec2(69.0, 27.0));
        let b_no = egui::Rect::from_min_size(egui::pos2(dlg.right() - 88.0, by), egui::vec2(69.0, 27.0));
        // focus halo around Да
        p.rect_stroke(egui::Rect::from_min_size(egui::pos2(b_yes.left() - 3.0, by - 3.0), egui::vec2(b_yes.width() + 6.0, b_yes.height() + 6.0)), 0.0, egui::Stroke::new(1.0, FOCUS_YELLOW), egui::StrokeKind::Inside);
        for (i, col) in [egui::Color32::from_rgb(0xFF, 0xE6, 0x2D), egui::Color32::from_rgb(0xFD, 0xDF, 0x00), egui::Color32::from_rgb(0xEC, 0xD0, 0x00)].iter().enumerate() {
            let hh = 27.0 / 3.0;
            p.rect_filled(egui::Rect::from_min_size(egui::pos2(b_yes.left(), by + (i as f32) * hh), egui::vec2(b_yes.width(), hh + 1.0)), 0.0, *col);
        }
        p.rect_stroke(b_yes, 0.0, egui::Stroke::new(1.0, PRIMARY_BORDER), egui::StrokeKind::Inside);
        p.text(b_yes.center(), egui::Align2::CENTER_CENTER, "Да", egui::FontId::proportional(13.0), egui::Color32::BLACK);
        btn(p, b_no, "Нет", egui::Color32::WHITE, BTN_BORDER, false);
        if clicked {
            if let Some(pos) = pointer {
                if b_yes.contains(pos) {
                    if let Some((obj, _)) = self.current_list_object() {
                        if self.deny_right(&obj, Right::Delete, Some(now)) {
                            self.del_confirm = false;
                            return;
                        }
                    }
                    // Mark the selected catalog item for deletion (or delete
                    // it, per ListForm::delete_selected) and refresh the list.
                    let res = if let Some(list) = self.session.list.as_mut() {
                        list.select(self.cat_sel);
                        list.delete_selected(&mut self.session.db)
                            .map_err(|e| e.to_string())
                    } else {
                        Ok(())
                    };
                    match res {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            let n = self.catalog_rows().len();
                            if n == 0 {
                                self.cat_sel = 0;
                            } else if self.cat_sel >= n {
                                self.cat_sel = n - 1;
                            }
                        }
                        Err(e) => self.show_error(
                            format!("Не удалось удалить элемент: {}", e),
                            now,
                        ),
                    }
                    self.del_confirm = false;
                } else if b_no.contains(pos) {
                    self.del_confirm = false;
                }
            }
        }
    }

    pub(super) fn draw_pickall(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, h: f32, pointer: Option<egui::Pos2>, clicked: bool) {
        // measured live agent-b (1024): dialog 546x598 border #A5A5A5, title Номенклатура, TOP toolbar (Выбрать primary yellow / Создать / doc+ / search / magnifier / Еще), table Наименование|Код divider rel417, rows pitch29 zebra, selected #FDE68F + #FACC1F top/bottom, bottom border + 4 nav buttons right
        let dw = 546.0f32;
        let dh = 598.0f32.min(h - 8.0);
        let dx = base.x + ((w - dw) / 2.0).max(0.0);
        let dy = base.y + ((h - dh) / 2.0).max(0.0);
        let dlg = egui::Rect::from_min_size(egui::pos2(dx, dy), egui::vec2(dw, dh));
        p.rect_filled(dlg, 0.0, egui::Color32::WHITE);
        p.rect_stroke(dlg, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0xA5, 0xA5, 0xA5)), egui::StrokeKind::Inside);
        text(p, dx + 26.0, dy + 9.0, "Номенклатура", 16.0, egui::Color32::BLACK);
        for (off, glyph) in [(-121.0, "\u{1f517}"), (-82.0, "⋮"), (-51.0, "▢"), (-21.0, "✕")] {
            p.text(egui::pos2(dx + dw + off, dy + 18.0), egui::Align2::CENTER_CENTER, glyph, egui::FontId::proportional(14.0), egui::Color32::BLACK);
        }
        let ty = dy + 44.0;
        let b_choose = egui::Rect::from_min_size(egui::pos2(dx + 13.0, ty), egui::vec2(86.0, 27.0));
        for (i, col) in [egui::Color32::from_rgb(0xFF, 0xE8, 0x3C), egui::Color32::from_rgb(0xF2, 0xD6, 0x00), egui::Color32::from_rgb(0xEC, 0xD0, 0x00)].iter().enumerate() {
            let hh = 27.0 / 3.0;
            p.rect_filled(egui::Rect::from_min_size(egui::pos2(b_choose.left(), ty + (i as f32) * hh), egui::vec2(b_choose.width(), hh + 1.0)), 0.0, *col);
        }
        p.rect_stroke(b_choose, 0.0, egui::Stroke::new(1.0, PRIMARY_BORDER), egui::StrokeKind::Inside);
        p.text(b_choose.center(), egui::Align2::CENTER_CENTER, "Выбрать", egui::FontId::proportional(13.0), egui::Color32::BLACK);
        let b_create = egui::Rect::from_min_size(egui::pos2(dx + 108.0, ty), egui::vec2(77.0, 27.0));
        btn(p, b_create, "Создать", egui::Color32::from_rgb(0xF2, 0xF2, 0xF2), BTN_BORDER, false);
        let b_doc = egui::Rect::from_min_size(egui::pos2(dx + 194.0, ty), egui::vec2(30.0, 27.0));
        btn(p, b_doc, "+", egui::Color32::from_rgb(0xF2, 0xF2, 0xF2), BTN_BORDER, false);
        searchbox(p, egui::Rect::from_min_size(egui::pos2(dx + 233.0, ty), egui::vec2(151.0, 27.0)));
        btn(p, egui::Rect::from_min_size(egui::pos2(dx + 404.0, ty), egui::vec2(51.0, 27.0)), "⌕", egui::Color32::from_rgb(0xF2, 0xF2, 0xF2), BTN_BORDER, false);
        btn(p, egui::Rect::from_min_size(egui::pos2(dx + 465.0, ty), egui::vec2(60.0, 27.0)), "Еще ▾", egui::Color32::from_rgb(0xF2, 0xF2, 0xF2), BTN_BORDER, false);
        // table
        let tx = dx + 13.0;
        let tw = dw - 26.0;
        let thy = dy + 80.0;
        p.rect_filled(egui::Rect::from_min_size(egui::pos2(tx, thy), egui::vec2(tw, 30.0)), 0.0, HDR_FILL);
        p.line_segment([egui::pos2(tx, thy + 29.0), egui::pos2(tx + tw, thy + 29.0)], egui::Stroke::new(1.0, egui::Color32::from_rgb(0xCC, 0xCC, 0xCC)));
        p.line_segment([egui::pos2(tx + 404.0, thy), egui::pos2(tx + 404.0, thy + 30.0)], egui::Stroke::new(1.0, egui::Color32::from_rgb(0xCC, 0xCC, 0xCC)));
        text(p, tx + 8.0, thy + 7.0, "Наименование", 13.0, egui::Color32::BLACK);
        text(p, tx + 399.0, thy + 6.0, "↓", 13.0, egui::Color32::BLACK);
        text(p, tx + 417.0, thy + 7.0, "Код", 13.0, egui::Color32::BLACK);
        let mut row_rects: Vec<egui::Rect> = Vec::new();
        let items: Vec<(String, String)> = self.catalog_rows();
        for (i, (name, code)) in items.iter().enumerate() {
            let ry = thy + 30.0 + (i as f32) * 29.0;
            let rrow = egui::Rect::from_min_size(egui::pos2(tx, ry), egui::vec2(tw, 29.0));
            row_rects.push(rrow);
            let fill = if i == self.pickall_sel {
                SEL_DATE
            } else if i % 2 == 0 {
                egui::Color32::WHITE
            } else {
                egui::Color32::from_rgb(0xFA, 0xFA, 0xFA)
            };
            p.rect_filled(rrow, 0.0, fill);
            if i == self.pickall_sel {
                p.line_segment([egui::pos2(tx, ry), egui::pos2(tx + tw, ry)], egui::Stroke::new(1.0, FOCUS_YELLOW));
                p.line_segment([egui::pos2(tx, ry + 29.0), egui::pos2(tx + tw, ry + 29.0)], egui::Stroke::new(1.0, FOCUS_YELLOW));
            }
            text(p, tx + 8.0, ry + 6.0, "≡", 13.0, egui::Color32::from_gray(120));
            text(p, tx + 21.0, ry + 6.0, name, 13.0, egui::Color32::BLACK);
            text(p, tx + 417.0, ry + 6.0, code, 13.0, egui::Color32::BLACK);
            p.line_segment([egui::pos2(tx, ry + 28.0), egui::pos2(tx + tw, ry + 28.0)], egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE6, 0xE6, 0xE6)));
        }
        let table_bottom = thy + 30.0 + (items.len() as f32) * 29.0;
        p.line_segment([egui::pos2(tx, table_bottom), egui::pos2(tx + tw, table_bottom)], egui::Stroke::new(1.0, BTN_BORDER_A0));
        // 4 nav buttons below table right (measured live: ~24px wide, ~33 high at dialog bottom-right)
        for i in 0..4 {
            let nb = egui::Rect::from_min_size(egui::pos2(tx + tw - 96.0 + (i as f32) * 24.0, dy + dh - 34.0), egui::vec2(24.0, 33.0));
            p.rect_stroke(nb, 0.0, egui::Stroke::new(1.0, BTN_BORDER_A0), egui::StrokeKind::Inside);
        }
        if clicked {
            if let Some(pos) = pointer {
                let close_x = egui::Rect::from_min_size(egui::pos2(dx + dw - 35.0, dy), egui::vec2(35.0, 35.0));
                if close_x.contains(pos) {
                    self.pickall_open = false;
                    return;
                }
                if b_choose.contains(pos) {
                    let items = self.catalog_rows();
                    if self.pickall_sel < items.len() {
                        let nm = items[self.pickall_sel].0.clone();
                        self.apply_pick(&nm);
                        self.focus_col = 2;
                        let idx2 = self.line_sel.max(0) as usize;
                        self.edit_buf = self.cell_text(idx2, 2);
                        self.editing = true;
                    }
                    self.pickall_open = false;
                    return;
                }
                if b_create.contains(pos) || b_doc.contains(pos) {
                    self.pickall_open = false;
                    if self.begin_catalog_gui(None) {
                        self.field_focus = 3;
                        self.field_buf = String::new();
                        self.editing = false;
                    }
                    return;
                }
                for (i, rr) in row_rects.iter().enumerate() {
                    if rr.contains(pos) {
                        self.pickall_sel = i;
                        break;
                    }
                }
            }
        }
    }

    pub(super) fn draw_catalog_list(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, bottom: f32, pointer: Option<egui::Pos2>, clicked: bool, dbl_clicked: bool, now: f64) {
        self.sync_current_list_settings();
        let x = base.x;
        let top = base.y + CONTENT_Y;
        let title = self.list_display_title(&self.session.title());
        form_header(p, x, top, w, &title);
        let cmd_y = top + 52.0;
        let create_rect = egui::Rect::from_min_size(egui::pos2(x + 12.0, cmd_y), egui::vec2(92.0, 26.0));
        btn(p, create_rect, "Создать", egui::Color32::WHITE, BTN_BORDER_A0, false);
        // post icon button (same as docList, C# PaintCatalogList)
        let post = egui::Rect::from_min_size(egui::pos2(x + 98.0, cmd_y), egui::vec2(30.0, 26.0));
        btn(p, post, "", egui::Color32::WHITE, BTN_BORDER_A0, false);
        p.line_segment(
            [egui::pos2(post.left() + 8.0, post.top() + 14.0), egui::pos2(post.left() + 13.0, post.top() + 19.0)],
            egui::Stroke::new(2.0, GREEN),
        );
        p.line_segment(
            [egui::pos2(post.left() + 13.0, post.top() + 19.0), egui::pos2(post.left() + 22.0, post.top() + 8.0)],
            egui::Stroke::new(2.0, GREEN),
        );
        let search_rect = egui::Rect::from_min_size(egui::pos2(x + w - 400.0, cmd_y), egui::vec2(238.0, 26.0));
        let search_clear = search_field(p, search_rect, &self.doc_search, "поиск (Ctrl+F)");
        let find_btn = egui::Rect::from_min_size(egui::pos2(x + w - 162.0, cmd_y), egui::vec2(21.0, 26.0));
        btn(p, find_btn, "⌕", egui::Color32::WHITE, BTN_BORDER_A0, false);
        let filter_btn = egui::Rect::from_min_size(egui::pos2(x + w - 131.0, cmd_y), egui::vec2(41.0, 26.0));
        let filter_active = self.catalog_filter_marked
            || self.doc_filter_menu
            || self
                .current_list_ref()
                .map(|l| !l.filters.is_empty())
                .unwrap_or(false);
        btn(
            p,
            filter_btn,
            "▽▾",
            if filter_active {
                SEL_FILL
            } else {
                egui::Color32::WHITE
            },
            BTN_BORDER_A0,
            false,
        );
        let more_btn = egui::Rect::from_min_size(egui::pos2(x + w - 80.0, cmd_y), egui::vec2(60.0, 26.0));
        btn(p, more_btn, "Еще ▾", egui::Color32::WHITE, BTN_BORDER_A0, false);
        // Layout command buttons of a configured list form (all buttons,
        // wrapped into rows); generated default forms have no layout here.
        let list_layout_buttons = self.list_layout_buttons();
        let list_layout_flow = flow_layout_buttons(
            &list_layout_buttons,
            x + 12.0,
            cmd_y + 30.0,
            (w - 24.0).max(80.0),
        );
        let layout_extra_h = if list_layout_flow.is_empty() {
            0.0
        } else {
            list_layout_flow
                .iter()
                .map(|(r, _)| r.bottom())
                .fold(cmd_y + 30.0, f32::max)
                - (cmd_y + 30.0)
                + 8.0
        };
        for (rect, button) in &list_layout_flow {
            btn(p, *rect, &button.title, egui::Color32::WHITE, BTN_BORDER, false);
        }
        // table header/columns from the list form model (layout columns and
        // titles for configured forms; default identity columns otherwise).
        // Geometry is cached per list instance/revision/width; the marked-only
        // filtered index list is cached behind the shared base indices and
        // the rows' marked-flag fingerprint.
        let ty = cmd_y + 30.0 + layout_extra_h;
        let table_w = (w - 16.0).max(80.0);
        if let Some(list) = self.session.list.as_mut() {
            list.search = self.doc_search.clone();
        }
        let (layout, indices, sort_dirs): (
            std::sync::Arc<view_cache::ListTableLayout>,
            std::sync::Arc<Vec<usize>>,
            Vec<(String, Option<bool>)>,
        ) = if let Some(list) = self.session.list.as_ref() {
            let key = (list.instance_id(), list.layout_revision(), table_w.to_bits());
            let layout = self
                .list_layout_cache
                .get_or_build(key, || view_cache::build_list_table_layout(&list.model, table_w));
            let base_indices = list.filtered_indices_view();
            let indices = if self.catalog_filter_marked {
                let marked_hash = view_cache::marked_rows_fingerprint(&list.rows);
                let rows = &list.rows;
                self.marked_filter_cache.get_or_build(
                    list.instance_id(),
                    &base_indices,
                    marked_hash,
                    || {
                        base_indices
                            .iter()
                            .copied()
                            .filter(|&i| rows.get(i).map(|r| r.marked).unwrap_or(false))
                            .collect()
                    },
                )
            } else {
                base_indices
            };
            let dirs = layout
                .columns
                .iter()
                .map(|c| (c.key.clone(), list.sort_direction(&c.key)))
                .collect();
            (layout, indices, dirs)
        } else {
            let columns = standard_list_column_specs();
            let widths = list_column_widths(&columns, table_w);
            let offsets: Vec<f32> = widths
                .iter()
                .scan(0.0f32, |acc, width| {
                    let at = *acc;
                    *acc += *width;
                    Some(at)
                })
                .collect();
            let layout = std::sync::Arc::new(view_cache::ListTableLayout {
                columns,
                widths,
                offsets,
                table_names: Vec::new(),
            });
            (layout, std::sync::Arc::new(Vec::new()), Vec::new())
        };
        let columns = &layout.columns;
        let widths = &layout.widths;
        let offsets = &layout.offsets;
        let table_names = &layout.table_names;
        let header_hits = paint_list_header(
            p,
            x,
            ty,
            table_w,
            columns,
            widths,
            |key| {
                sort_dirs
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(key))
                    .and_then(|(_, dir)| *dir)
            },
        );
        // Virtualized table: a real catalog can hold tens of thousands of
        // items, so only rows intersecting the viewport are drawn and shaped.
        // The search text filters rows through ListForm::filtered_rows().
        let visible_top = ty + 28.0 + 2.0;
        let view_bottom = (bottom - 6.0).max(visible_top + 28.0);
        let total = indices.len();
        let content_h = total as f32 * 28.0;
        let view_h = view_bottom - visible_top;
        let max_scroll = (content_h - view_h).max(0.0);
        if let Some(pt) = pointer {
            if pt.x >= x && pt.x < x + w && pt.y >= visible_top && pt.y < view_bottom {
                let dy = p.ctx().input(|i| i.smooth_scroll_delta.y);
                if dy != 0.0 {
                    self.list_scroll -= dy;
                }
            }
        }
        self.list_scroll = self.list_scroll.clamp(0.0, max_scroll);
        let first = (self.list_scroll / 28.0).floor().max(0.0) as usize;
        let visible_count = (view_h / 28.0).ceil() as usize + 1;
        let last = (first + visible_count).min(total);
        let table_clip = egui::Rect::from_min_max(
            egui::pos2(x, visible_top),
            egui::pos2(x + w - 16.0, view_bottom),
        );
        let tp = p.with_clip_rect(table_clip);
        let first_w = widths.first().copied().unwrap_or(table_w);
        if let Some(list) = self.session.list.as_ref() {
            for vi in first..last {
                let row_index = indices[vi];
                let Some(row) = list.rows.get(row_index) else {
                    continue;
                };
                let ry = visible_top + (vi as f32) * 28.0 - self.list_scroll;
                let row_appearance = list_row_appearance(&list.model, table_names, &row.values);
                let cell_appearances: Vec<AppearanceFormat> = columns
                    .iter()
                    .map(|column| {
                        list_cell_appearance(&list.model, table_names, column, &row.values)
                    })
                    .collect();
                let row_hidden = appearance_hidden(&row_appearance);
                if row_index == self.cat_sel {
                    tp.rect_filled(
                        egui::Rect::from_min_max(egui::pos2(x + 1.0, ry), egui::pos2(x + first_w, ry + 28.0)),
                        0.0, SEL_DATE,
                    );
                    tp.rect_filled(
                        egui::Rect::from_min_max(egui::pos2(x + first_w, ry), egui::pos2(x + w - 1.0, ry + 28.0)),
                        0.0, SEL_FILL,
                    );
                } else if let Some(back) = appearance_back_color(&row_appearance) {
                    tp.rect_filled(
                        egui::Rect::from_min_size(egui::pos2(x, ry), egui::vec2(w, 28.0)),
                        0.0,
                        back,
                    );
                }
                if !row_hidden {
                    let icon = egui::Rect::from_min_size(egui::pos2(x + 10.0, ry + 3.0), egui::vec2(12.0, 14.0));
                    tp.rect_filled(icon, 0.0, egui::Color32::WHITE);
                    tp.rect_stroke(icon, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0x9D, 0xA9, 0xB3)), egui::StrokeKind::Inside);
                    if row.marked {
                        // small red cross marks items flagged for deletion
                        tp.line_segment(
                            [egui::pos2(icon.left() + 2.0, icon.top() + 3.0), egui::pos2(icon.right() - 2.0, icon.bottom() - 3.0)],
                            egui::Stroke::new(1.5, egui::Color32::from_rgb(0xC0, 0x20, 0x20)),
                        );
                        tp.line_segment(
                            [egui::pos2(icon.right() - 2.0, icon.top() + 3.0), egui::pos2(icon.left() + 2.0, icon.bottom() - 3.0)],
                            egui::Stroke::new(1.5, egui::Color32::from_rgb(0xC0, 0x20, 0x20)),
                        );
                    }
                    for (ci, column) in columns.iter().enumerate() {
                        let cx = x + offsets.get(ci).copied().unwrap_or(0.0);
                        let cw = widths.get(ci).copied().unwrap_or(0.0);
                        let cell_appearance = cell_appearances.get(ci);
                        if cell_appearance.map(appearance_hidden).unwrap_or(false) {
                            continue;
                        }
                        if row_index != self.cat_sel {
                            if let Some(back) = cell_appearance.and_then(appearance_back_color) {
                                tp.rect_filled(
                                    egui::Rect::from_min_size(
                                        egui::pos2(cx, ry),
                                        egui::vec2(cw, 28.0),
                                    ),
                                    0.0,
                                    back,
                                );
                            }
                        }
                        let left_pad = if ci == 0 { 36.0 } else { 8.0 };
                        let cell_text = list_row_cell(row, column);
                        if cell_text.is_empty() || cw <= left_pad + 4.0 {
                            continue;
                        }
                        let shown_text = cell_appearance
                            .map(|fmt| enterprise_appearance_text(fmt, &row.values, &cell_text))
                            .unwrap_or_else(|| cell_text.clone());
                        let text_color = cell_appearance
                            .and_then(appearance_text_color)
                            .unwrap_or(egui::Color32::BLACK);
                        let clip = tp.with_clip_rect(egui::Rect::from_min_max(
                            egui::pos2(cx, ry),
                            egui::pos2(cx + cw - 2.0, ry + 28.0),
                        ));
                        let label = super::fit_text_ellipsis(
                            &clip,
                            &shown_text,
                            (cw - left_pad - 6.0).max(8.0),
                        );
                        text(&clip, cx + left_pad, ry + 2.0, &label, 13.0, text_color);
                    }
                }
            }
        }
        if total == 0 {
            let has_filters = self
                .current_list_ref()
                .map(|l| !l.filters.is_empty())
                .unwrap_or(false);
            text(
                p,
                x + 12.0,
                visible_top + 8.0,
                if self.doc_search.trim().is_empty()
                    && !self.catalog_filter_marked
                    && !has_filters
                {
                    "Список пуст"
                } else {
                    "Ничего не найдено"
                },
                13.0,
                egui::Color32::from_rgb(0x80, 0x80, 0x80),
            );
        }
        // vertical scrollbar in the right gutter
        let sb_x = x + w - 15.0;
        let track = egui::Rect::from_min_size(egui::pos2(sb_x, visible_top), egui::vec2(13.0, view_h));
        p.rect_filled(track, 0.0, egui::Color32::from_rgb(0xF0, 0xF0, 0xF0));
        if max_scroll > 0.0 && content_h > 0.0 {
            let thumb_h = (view_h * view_h / content_h).clamp(24.0, view_h);
            let thumb_y = visible_top + (self.list_scroll / max_scroll) * (view_h - thumb_h);
            let thumb = egui::Rect::from_min_size(egui::pos2(sb_x + 2.0, thumb_y), egui::vec2(9.0, thumb_h));
            p.rect_filled(thumb, egui::CornerRadius::same(2), egui::Color32::from_rgb(0xC2, 0xC2, 0xC2));
        }
        if self.del_confirm {
            return;
        }
        if clicked {
            if let Some(pos) = pointer {
                for (rect, key) in &header_hits {
                    if rect.contains(pos) {
                        let multi = p.ctx().input(|i| i.modifiers.shift);
                        if let Some(list) = self.session.list.as_mut() {
                            if multi {
                                list.toggle_sort_multi(key);
                            } else {
                                list.toggle_sort(key);
                            }
                        }
                        self.save_current_list_settings();
                        self.list_scroll = 0.0;
                        return;
                    }
                }
                if let Some(cr) = search_clear {
                    if cr.contains(pos) {
                        self.doc_search.clear();
                        self.doc_search_focus = true;
                        self.save_current_list_settings();
                        return;
                    }
                }
                if search_rect.contains(pos) || find_btn.contains(pos) {
                    self.doc_search_focus = true;
                    return;
                }
                self.doc_search_focus = false;
                if filter_btn.contains(pos) {
                    self.open_filter_panel();
                    return;
                }
                if more_btn.contains(pos) {
                    self.menu = Some(3);
                    self.menu_scroll = 0.0;
                    self.menu_hover = None;
                    return;
                }
                if create_rect.contains(pos) {
                    if self.begin_catalog_gui(None) {
                        self.field_focus = 3;
                        self.field_buf = String::new();
                        self.editing = false;
                    }
                    return;
                }
                if post.contains(pos) {
                    if let Some((obj, _)) = self.current_list_object() {
                        if self.deny_right(&obj, Right::Delete, Some(now)) {
                            return;
                        }
                    }
                    let info = self.session.list.as_ref().and_then(|l| {
                        l.rows
                            .get(self.cat_sel)
                            .map(|r| (l.object.clone(), r.key.clone()))
                    });
                    match info {
                        Some((object, key)) => {
                            let next = self
                                .session
                                .db
                                .catalog_item(&object, &key)
                                .map(|i| !i.marked)
                                .unwrap_or(false);
                            if let Some(item) = self.session.db.catalog_item_mut(&object, &key) {
                                item.marked = next;
                            }
                            self.persist_data_snapshot();
                            self.reload_current_list();
                            self.toast_lines = Some((
                                if next { "Помечен на удаление" } else { "Пометка снята" }.to_string(),
                                key,
                                now,
                            ));
                        }
                        None => self.notify("Выберите элемент справочника", now),
                    }
                    return;
                }
                for (rect, button) in &list_layout_flow {
                    if rect.contains(pos) {
                        self.invoke_list_layout_command(
                            &button.name,
                            &button.title,
                            &button.action,
                            now,
                        );
                        return;
                    }
                }
                if pos.y >= visible_top && pos.y < view_bottom {
                    let vidx = ((pos.y - visible_top + self.list_scroll) / 28.0).floor() as i32;
                    if vidx >= 0 && (vidx as usize) < indices.len() {
                        let row_index = indices[vidx as usize];
                        let dbl = dbl_clicked
                            || (row_index == self.cat_sel
                                && (now - self.last_click) < 1.0
                                && self.last_row == vidx);
                        self.last_click = now;
                        self.last_row = vidx;
                        self.cat_sel = row_index;
                        if dbl {
                            let (name, code) = self
                                .session
                                .list
                                .as_ref()
                                .and_then(|l| l.rows.get(row_index))
                                .map(|r| (r.description.clone(), r.key.clone()))
                                .unwrap_or_default();
                            if self.begin_catalog_gui(Some(&code)) {
                                self.field_focus = 3;
                                self.field_buf = name;
                                self.editing = false;
                                self.picker_open = false;
                            }
                        }
                    }
                }
            }
        }
    }

    pub(super) fn draw_catalog_item(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, pointer: Option<egui::Pos2>, clicked: bool, now: f64) {
        // measured live agent-a (1024x768): title y12-30 star x15-32, icons link/-121, dots/-82, restore/-51, close/-21; buttons y43-69; Код field (109,79,101x25); Наименование (106,110,416x31) focused yellow 2px + blue selected text
        let x = base.x;
        let top = base.y + CONTENT_Y;
        let (name, code, is_new) = if let Some(item) = &self.session.item {
            let name = item
                .fields
                .get("Наименование")
                .map(|v| v.to_1c_string())
                .unwrap_or_default();
            (name, item.number.clone(), item.is_new)
        } else {
            (String::new(), String::new(), false)
        };
        // header star (outline approximation)
        let star = egui::Rect::from_min_size(egui::pos2(x + 15.0, top + 12.0), egui::vec2(18.0, 16.0));
        p.rect_stroke(star, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0xCA, 0xCE, 0xD1)), egui::StrokeKind::Inside);
        let title = if is_new {
            "Номенклатура (создание)".to_string()
        } else {
            format!("{} (Номенклатура)", name)
        };
        text(p, x + 43.0, top + 13.0, &title, 16.0, egui::Color32::BLACK);
        let icon_close = egui::Rect::from_min_size(egui::pos2(x + w - 28.0, top + 8.0), egui::vec2(28.0, 28.0));
        for (off, glyph) in [(-121.0, "🔗"), (-82.0, "⋮"), (-51.0, "▢"), (-21.0, "✕")] {
            let cx = x + w + off;
            p.text(egui::pos2(cx, top + 19.0), egui::Align2::CENTER_CENTER, glyph, egui::FontId::proportional(14.0), egui::Color32::BLACK);
        }
        // command buttons y+43 h27
        let by = top + 43.0;
        let b_primary = egui::Rect::from_min_size(egui::pos2(x + 12.0, by), egui::vec2(160.0, 27.0));
        // vertical gradient approximation: 3 bands #FFE83C -> #FCE41E -> #EDD100
        for (i, col) in [
            egui::Color32::from_rgb(0xFF, 0xE8, 0x3C),
            egui::Color32::from_rgb(0xFC, 0xE4, 0x1E),
            egui::Color32::from_rgb(0xED, 0xD1, 0x00),
        ]
        .iter()
        .enumerate()
        {
            let hh = 26.0 / 3.0;
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(b_primary.left(), by + (i as f32) * hh), egui::vec2(b_primary.width(), hh + 1.0)),
                0.0,
                *col,
            );
        }
        p.rect_stroke(b_primary, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0xAA, 0x96, 0x00)), egui::StrokeKind::Inside);
        p.text(b_primary.center(), egui::Align2::CENTER_CENTER, "Записать и закрыть", egui::FontId::proportional(13.0), egui::Color32::from_rgb(0x47, 0x47, 0x47));
        let b_write = egui::Rect::from_min_size(egui::pos2(x + 181.0, by), egui::vec2(83.0, 27.0));
        btn(p, b_write, "Записать", egui::Color32::WHITE, BTN_BORDER, false);
        let b_more = egui::Rect::from_min_size(egui::pos2(x + w - 80.0, by), egui::vec2(61.0, 27.0));
        btn(p, b_more, "Еще ▾", egui::Color32::WHITE, BTN_BORDER, false);
        // fields
        text(p, x + 12.0, top + 86.0, "Код:", 13.0, egui::Color32::BLACK);
        let f_code = egui::Rect::from_min_size(egui::pos2(x + 109.0, top + 79.0), egui::vec2(101.0, 25.0));
        p.rect_filled(f_code, 0.0, egui::Color32::WHITE);
        p.rect_stroke(f_code, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0xD7, 0xD7, 0xD7)), egui::StrokeKind::Inside);
        text(p, f_code.left() + 5.0, f_code.top() + 5.0, &code, 13.0, egui::Color32::BLACK);
        text(p, x + 12.0, top + 120.0, "Наименование:", 13.0, egui::Color32::BLACK);
        let f_name = egui::Rect::from_min_size(egui::pos2(x + 106.0, top + 110.0), egui::vec2(416.0, 31.0));
        p.rect_filled(f_name, 0.0, egui::Color32::WHITE);
        let focused = self.field_focus == 3;
        p.rect_stroke(
            f_name,
            0.0,
            egui::Stroke::new(if focused { 2.0 } else { 1.0 }, if focused { FOCUS_YELLOW } else { egui::Color32::from_rgb(0xD7, 0xD7, 0xD7) }),
            egui::StrokeKind::Inside,
        );
        let shown = if focused { self.field_buf.clone() } else { name.clone() };
        if focused {
            let tw = (shown.chars().count() as f32) * 7.5 + 10.0;
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(f_name.left() + 7.0, f_name.top() + 7.0), egui::vec2(tw, 17.0)),
                0.0,
                egui::Color32::from_rgb(0x53, 0x6A, 0xC2),
            );
            text(p, f_name.left() + 7.0, f_name.top() + 7.0, &shown, 13.0, egui::Color32::WHITE);
        } else {
            text(p, f_name.left() + 7.0, f_name.top() + 7.0, &shown, 13.0, egui::Color32::BLACK);
        }
        if clicked {
            if let Some(pos) = pointer {
                if b_primary.contains(pos) {
                    if self.deny_item_write(Some(now)) {
                        return;
                    }
                    let focused = self.field_focus == 3;
                    let was_new = self
                        .session
                        .item
                        .as_ref()
                        .map(|i| i.is_new)
                        .unwrap_or(false);
                    let new_name = self.field_buf.clone();
                    if focused && self.session.item.is_some() {
                        let _ = self
                            .session
                            .item_set_field("Наименование", Value::String(new_name.clone()));
                    }
                    if self.session.item.is_some() {
                        match self.session.write_item_and_close() {
                            Ok(_) => self.persist_data_snapshot(),
                            Err(e) => {
                                self.show_error(format!("Не удалось записать: {}", e), now);
                                return;
                            }
                        }
                    }
                    if was_new && focused {
                        self.toast_lines = Some(("Создание:".to_string(), new_name, now));
                    }
                    self.field_focus = 0;
                    self.field_buf.clear();
                    return;
                }
                if b_write.contains(pos) {
                    if self.deny_item_write(Some(now)) {
                        return;
                    }
                    let focused = self.field_focus == 3;
                    let new_name = self.field_buf.clone();
                    if focused && self.session.item.is_some() {
                        let _ = self
                            .session
                            .item_set_field("Наименование", Value::String(new_name));
                    }
                    if self.session.item.is_some() {
                        match self.session.write_item() {
                            Ok(()) => {
                                self.persist_data_snapshot();
                                self.sync_dirty();
                                let written = self
                                    .session
                                    .item
                                    .as_ref()
                                    .map(|i| i.number.clone())
                                    .unwrap_or_default();
                                self.toast_lines =
                                    Some(("Записано".to_string(), written, now));
                            }
                            Err(e) => {
                                self.show_error(format!("Не удалось записать: {}", e), now);
                                return;
                            }
                        }
                    }
                    self.field_focus = 0;
                    self.field_buf.clear();
                    return;
                }
                if b_more.contains(pos) {
                    self.menu = Some(1);
                    self.menu_scroll = 0.0;
                    self.menu_hover = Some(0);
                    return;
                }
                if icon_close.contains(pos) {
                    self.session.close_item_without_save();
                    self.field_focus = 0;
                    self.field_buf.clear();
                    return;
                }
                if f_name.contains(pos) {
                    self.field_focus = 3;
                    self.field_buf = name.clone();
                    self.editing = false;
                    return;
                }
            }
        }
    }


    /// Whether the open item belongs to the measured demo pair (the specialized
    /// docItem/catalogItem drawing).
    pub(super) fn is_demo_item(&self, kind: ObjectKind) -> bool {
        // The measured demo forms are only used by the built-in demo
        // configuration; a real base with a catalog «Номенклатура» or a
        // document «Заказы» must get the generic metadata-driven form.
        if self.session.db.config.objects.len() > 10 {
            return false;
        }
        self.session
            .item
            .as_ref()
            .map(|i| match kind {
                ObjectKind::Document => i.object == "Заказы",
                ObjectKind::Catalog => i.object == "Номенклатура",
                _ => false,
            })
            .unwrap_or(false)
    }


    /// Read-only register list (RegisterListForm) with a Back command.
    pub(super) fn draw_register_list(
        &mut self,
        p: &egui::Painter,
        base: egui::Pos2,
        w: f32,
        bottom: f32,
        pointer: Option<egui::Pos2>,
        clicked: bool,
        _now: f64,
    ) {
        self.sync_current_list_settings();
        if let Some(reg) = self.register_list.as_mut() {
            reg.list.search = self.doc_search.clone();
        }
        let Some(reg) = self.register_list.as_ref() else {
            return;
        };
        let x = base.x;
        let top = base.y + CONTENT_Y;
        let reg_title = self.list_display_title(reg.title());
        form_header(p, x, top, w, &reg_title);
        let back = egui::Rect::from_min_size(egui::pos2(x + 12.0, top + 52.0), egui::vec2(77.0, 26.0));
        btn(p, back, "Назад", egui::Color32::WHITE, BTN_BORDER_A0, false);
        let search_rect = register_list_search_rect(base, w);
        let search_clear = search_field(p, search_rect, &self.doc_search, "поиск (Ctrl+F)");
        let list_report_btn = egui::Rect::from_min_size(
            egui::pos2(x + 97.0, top + 52.0),
            egui::vec2(130.0, 26.0),
        );
        btn(
            p,
            list_report_btn,
            "Вывести список…",
            egui::Color32::WHITE,
            BTN_BORDER_A0,
            false,
        );
        let filter_btn = egui::Rect::from_min_size(
            egui::pos2(x + 236.0, top + 52.0),
            egui::vec2(90.0, 26.0),
        );
        let reg_filter_active = self.doc_filter_menu || !reg.list.filters.is_empty();
        btn(
            p,
            filter_btn,
            "Отбор",
            if reg_filter_active {
                SEL_FILL
            } else {
                egui::Color32::WHITE
            },
            BTN_BORDER_A0,
            false,
        );
        text(
            p,
            x + 336.0,
            top + 59.0,
            "только просмотр",
            13.0,
            egui::Color32::from_gray(110),
        );
        let ty = top + 82.0;
        let table_w = (w - 16.0).max(80.0);
        let key = (
            reg.list.instance_id(),
            reg.list.layout_revision(),
            table_w.to_bits(),
        );
        let layout = self
            .list_layout_cache
            .get_or_build(key, || view_cache::build_list_table_layout(&reg.list.model, table_w));
        let columns = &layout.columns;
        let widths = &layout.widths;
        let offsets = &layout.offsets;
        let table_names = &layout.table_names;
        let indices = reg.list.filtered_indices_view();
        let sort_dirs: Vec<(String, Option<bool>)> = columns
            .iter()
            .map(|c| (c.key.clone(), reg.list.sort_direction(&c.key)))
            .collect();
        let header_hits = paint_list_header(
            p,
            x,
            ty,
            table_w,
            columns,
            widths,
            |key| {
                sort_dirs
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(key))
                    .and_then(|(_, dir)| *dir)
            },
        );
        // Virtualized rows: information registers hold 100k+ records, so only
        // rows intersecting the viewport are converted to strings and drawn.
        let rows_top = ty + 28.0;
        let view_bottom = (bottom - 6.0).max(rows_top + 28.0);
        let view_h = view_bottom - rows_top;
        let content_h = indices.len() as f32 * 28.0;
        let max_scroll = (content_h - view_h).max(0.0);
        if let Some(pt) = pointer {
            if pt.x >= x && pt.x < x + w && pt.y >= ty && pt.y < view_bottom {
                let dy = p.ctx().input(|i| i.smooth_scroll_delta.y);
                if dy != 0.0 {
                    self.list_scroll -= dy;
                }
            }
        }
        self.list_scroll = self.list_scroll.clamp(0.0, max_scroll);
        let first = (self.list_scroll / 28.0).floor().max(0.0) as usize;
        let shown_count = (view_h / 28.0).ceil() as usize + 1;
        let last = (first + shown_count).min(indices.len());
        let table_clip = egui::Rect::from_min_max(
            egui::pos2(x, rows_top),
            egui::pos2(x + w - 16.0, view_bottom),
        );
        let tp = p.with_clip_rect(table_clip);
        let mut hit_rows: Vec<(f32, usize)> = Vec::new();
        for vi in first..last {
            let ri = indices[vi];
            let ry = rows_top + (vi as f32) * 28.0 - self.list_scroll;
            hit_rows.push((ry, ri));
            let rr = egui::Rect::from_min_size(egui::pos2(x, ry), egui::vec2(w, 28.0));
            let (row_appearance, cell_appearances) = match reg.list.rows.get(ri) {
                Some(row) => (
                    list_row_appearance(&reg.list.model, table_names, &row.values),
                    columns
                        .iter()
                        .map(|column| {
                            list_cell_appearance(
                                &reg.list.model,
                                table_names,
                                column,
                                &row.values,
                            )
                        })
                        .collect::<Vec<AppearanceFormat>>(),
                ),
                None => (AppearanceFormat::default(), Vec::new()),
            };
            let row_hidden = appearance_hidden(&row_appearance);
            if reg.list.selected == Some(ri) {
                tp.rect_filled(rr, 0.0, SEL_FILL);
            } else {
                let zebra = if vi % 2 == 1 {
                    egui::Color32::from_rgb(0xFA, 0xFA, 0xFA)
                } else {
                    egui::Color32::WHITE
                };
                tp.rect_filled(rr, 0.0, appearance_back_color(&row_appearance).unwrap_or(zebra));
            }
            let Some(row) = reg.list.rows.get(ri) else {
                continue;
            };
            if !row_hidden {
                for (ci, column) in columns.iter().enumerate() {
                    let cx = x + offsets.get(ci).copied().unwrap_or(0.0);
                    let cw = widths.get(ci).copied().unwrap_or(0.0);
                    let cell_appearance = cell_appearances.get(ci);
                    if cell_appearance.map(appearance_hidden).unwrap_or(false) {
                        continue;
                    }
                    let cell_text = list_row_cell(row, column);
                    if cell_text.is_empty() || cw <= 12.0 {
                        continue;
                    }
                    if reg.list.selected != Some(ri) {
                        if let Some(back) = cell_appearance.and_then(appearance_back_color) {
                            tp.rect_filled(
                                egui::Rect::from_min_size(
                                    egui::pos2(cx, ry),
                                    egui::vec2(cw, 28.0),
                                ),
                                0.0,
                                back,
                            );
                        }
                    }
                    let shown_text = cell_appearance
                        .map(|fmt| enterprise_appearance_text(fmt, &row.values, &cell_text))
                        .unwrap_or_else(|| cell_text.clone());
                    if shown_text.is_empty() {
                        continue;
                    }
                    let text_color = cell_appearance
                        .and_then(appearance_text_color)
                        .unwrap_or(egui::Color32::BLACK);
                    let clip = tp.with_clip_rect(egui::Rect::from_min_max(
                        egui::pos2(cx, ry),
                        egui::pos2(cx + cw - 2.0, ry + 28.0),
                    ));
                    let label = super::fit_text_ellipsis(
                        &clip,
                        &shown_text,
                        (cw - 12.0).max(8.0),
                    );
                    text(&clip, cx + 8.0, ry + 5.0, &label, 13.0, text_color);
                }
            }
            tp.line_segment(
                [egui::pos2(x + 1.0, ry + 27.0), egui::pos2(x + w - 1.0, ry + 27.0)],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE6, 0xE6, 0xE6)),
            );
        }
        let sb_x = x + w - 15.0;
        let track = egui::Rect::from_min_size(egui::pos2(sb_x, rows_top), egui::vec2(13.0, view_h));
        p.rect_filled(track, 0.0, egui::Color32::from_rgb(0xF0, 0xF0, 0xF0));
        if max_scroll > 0.0 && content_h > 0.0 {
            let thumb_h = (view_h * view_h / content_h).clamp(24.0, view_h);
            let thumb_y = rows_top + (self.list_scroll / max_scroll) * (view_h - thumb_h);
            let thumb = egui::Rect::from_min_size(egui::pos2(sb_x + 2.0, thumb_y), egui::vec2(9.0, thumb_h));
            p.rect_filled(thumb, egui::CornerRadius::same(2), egui::Color32::from_rgb(0xC2, 0xC2, 0xC2));
        }
        if indices.is_empty() {
            let has_filters = !reg.list.filters.is_empty();
            text(
                p,
                x + 12.0,
                rows_top + 8.0,
                if reg.list.rows.is_empty() {
                    "Нет записей"
                } else if self.doc_search.trim().is_empty() && !has_filters {
                    "Нет записей"
                } else {
                    "Ничего не найдено"
                },
                13.0,
                egui::Color32::from_rgb(0x80, 0x80, 0x80),
            );
        }
        if clicked {
            if let Some(pos) = pointer {
                for (rect, key) in &header_hits {
                    if rect.contains(pos) {
                        let multi = p.ctx().input(|i| i.modifiers.shift);
                        if let Some(reg) = self.register_list.as_mut() {
                            if multi {
                                reg.list.toggle_sort_multi(key);
                            } else {
                                reg.list.toggle_sort(key);
                            }
                        }
                        self.save_current_list_settings();
                        self.list_scroll = 0.0;
                        return;
                    }
                }
                if let Some(cr) = search_clear {
                    if cr.contains(pos) {
                        self.doc_search.clear();
                        self.doc_search_focus = true;
                        self.save_current_list_settings();
                        self.list_scroll = 0.0;
                        return;
                    }
                }
                if search_rect.contains(pos) {
                    self.doc_search_focus = true;
                    return;
                }
                self.doc_search_focus = false;
                if back.contains(pos) {
                    self.register_list = None;
                    return;
                }
                if list_report_btn.contains(pos) {
                    if !self.open_report_preview() {
                        self.notify("Нет данных для вывода списка", _now);
                    }
                    return;
                }
                if filter_btn.contains(pos) {
                    self.open_filter_panel();
                    return;
                }
                if pos.y >= rows_top && pos.y < view_bottom {
                    for (ry, ri) in &hit_rows {
                        if pos.y >= *ry && pos.y < *ry + 28.0 {
                            if let Some(reg) = self.register_list.as_mut() {
                                reg.list.select(*ri);
                            }
                            break;
                        }
                    }
                }
            }
        }
    }

    /// Render a [`ChoiceForm`] (list picker) using the form model's columns
    /// and conditional appearance. Returns the row index clicked in this
    /// frame (hidden rows cannot be clicked).
    #[allow(dead_code)]
    pub(super) fn draw_choice_form_view(
        choice: &ChoiceForm,
        selected: Option<usize>,
        p: &egui::Painter,
        base: egui::Pos2,
        w: f32,
        bottom: f32,
        pointer: Option<egui::Pos2>,
        clicked: bool,
    ) -> Option<usize> {
        let x = base.x;
        let top = base.y + CONTENT_Y;
        form_header(p, x, top, w, &choice.list.model.title);
        let columns = list_column_specs(&choice.list.model);
        let table_names = choice.list.model.list_table_names();
        let indices = choice.list.filtered_indices_view();
        let ty = top + 52.0;
        let table_w = (w - 16.0).max(80.0);
        let widths = list_column_widths(&columns, table_w);
        let offsets: Vec<f32> = widths
            .iter()
            .scan(0.0f32, |acc, width| {
                let at = *acc;
                *acc += *width;
                Some(at)
            })
            .collect();
        let sort_dirs: Vec<(String, Option<bool>)> = columns
            .iter()
            .map(|c| (c.key.clone(), choice.list.sort_direction(&c.key)))
            .collect();
        paint_list_header(
            p,
            x,
            ty,
            table_w,
            &columns,
            &widths,
            |key| {
                sort_dirs
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(key))
                    .and_then(|(_, dir)| *dir)
            },
        );
        let rows_top = ty + 28.0;
        let view_bottom = (bottom - 6.0).max(rows_top + 28.0);
        let row_h = 28.0;
        let view_h = view_bottom - rows_top;
        let content_h = indices.len() as f32 * row_h;
        let max_scroll = (content_h - view_h).max(0.0);
        let scroll = if let Some(pt) = pointer {
            if pt.x >= x && pt.x < x + w && pt.y >= rows_top && pt.y < view_bottom {
                (-p.ctx().input(|i| i.smooth_scroll_delta.y)).clamp(0.0, max_scroll)
            } else {
                0.0
            }
        } else {
            0.0
        };
        let first = (scroll / row_h).floor().max(0.0) as usize;
        let shown_count = (view_h / row_h).ceil() as usize + 1;
        let last = (first + shown_count).min(indices.len());
        let table_clip = egui::Rect::from_min_max(
            egui::pos2(x, rows_top),
            egui::pos2(x + w - 16.0, view_bottom),
        );
        let tp = p.with_clip_rect(table_clip);
        let mut clicked_row = None;
        for vi in first..last {
            let ri = indices[vi];
            let ry = rows_top + (vi as f32) * row_h - scroll;
            let rr = egui::Rect::from_min_size(egui::pos2(x, ry), egui::vec2(w, row_h));
            let Some(row) = choice.list.rows.get(ri) else {
                continue;
            };
            let row_appearance = list_row_appearance(&choice.list.model, &table_names, &row.values);
            let cell_appearances: Vec<AppearanceFormat> = columns
                .iter()
                .map(|column| {
                    list_cell_appearance(&choice.list.model, &table_names, column, &row.values)
                })
                .collect();
            let row_hidden = appearance_hidden(&row_appearance);
            if selected == Some(ri) {
                tp.rect_filled(rr, 0.0, SEL_FILL);
            } else {
                let zebra = if vi % 2 == 1 {
                    egui::Color32::from_rgb(0xFA, 0xFA, 0xFA)
                } else {
                    egui::Color32::WHITE
                };
                tp.rect_filled(rr, 0.0, appearance_back_color(&row_appearance).unwrap_or(zebra));
            }
            if !row_hidden {
                for (ci, column) in columns.iter().enumerate() {
                    let cx = x + offsets.get(ci).copied().unwrap_or(0.0);
                    let cw = widths.get(ci).copied().unwrap_or(0.0);
                    let cell_appearance = cell_appearances.get(ci);
                    if cell_appearance.map(appearance_hidden).unwrap_or(false) {
                        continue;
                    }
                    let cell_text = list_row_cell(row, column);
                    if cell_text.is_empty() || cw <= 12.0 {
                        continue;
                    }
                    if selected != Some(ri) {
                        if let Some(back) = cell_appearance.and_then(appearance_back_color) {
                            tp.rect_filled(
                                egui::Rect::from_min_size(
                                    egui::pos2(cx, ry),
                                    egui::vec2(cw, row_h),
                                ),
                                0.0,
                                back,
                            );
                        }
                    }
                    let shown_text = cell_appearance
                        .map(|fmt| enterprise_appearance_text(fmt, &row.values, &cell_text))
                        .unwrap_or_else(|| cell_text.clone());
                    if shown_text.is_empty() {
                        continue;
                    }
                    let text_color = cell_appearance
                        .and_then(appearance_text_color)
                        .unwrap_or(egui::Color32::BLACK);
                    let clip = tp.with_clip_rect(egui::Rect::from_min_max(
                        egui::pos2(cx, ry),
                        egui::pos2(cx + cw - 2.0, ry + row_h),
                    ));
                    let label = super::fit_text_ellipsis(
                        &clip,
                        &shown_text,
                        (cw - 12.0).max(8.0),
                    );
                    text(&clip, cx + 8.0, ry + 5.0, &label, 13.0, text_color);
                }
                if clicked && pointer.map(|pt| rr.contains(pt)).unwrap_or(false) {
                    clicked_row = Some(ri);
                }
            }
            tp.line_segment(
                [egui::pos2(x + 1.0, ry + row_h - 1.0), egui::pos2(x + w - 1.0, ry + row_h - 1.0)],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE6, 0xE6, 0xE6)),
            );
        }
        clicked_row
    }

    pub(super) fn debug_send(&mut self, command: DebugCommand) {
        if let Some(session) = &self.debug_session {
            session.send_command(command);
            self.debug_paused = false;
        }
    }


    /// Overlay window of the interactive debugger (toggled with F3).
    pub(super) fn draw_debug_window(&mut self, ctx: &egui::Context) {
        let mut events = Vec::new();
        if let Some(session) = &self.debug_session {
            while let Some(event) = session.try_recv() {
                events.push(event);
            }
        }
        for event in events {
            match event {
                DebugEvent::Paused { pause, locals } => {
                    self.debug_paused = true;
                    let stack: Vec<String> = pause
                        .stack
                        .iter()
                        .map(|f| {
                            format!(
                                "{}:{}",
                                f.routine.clone().unwrap_or_else(|| "<модуль>".into()),
                                f.line
                            )
                        })
                        .collect();
                    self.debug_status = format!(
                        "Пауза: строка {} ({:?}), стек: {}",
                        pause.position.line,
                        pause.reason,
                        stack.join(" > ")
                    );
                    let mut lines: Vec<String> = locals
                        .iter()
                        .map(|(k, v)| format!("{} = {}", k, v.to_1c_string()))
                        .collect();
                    lines.sort();
                    self.debug_locals = lines.join("\n");
                }
                DebugEvent::Finished(result) => {
                    self.debug_paused = false;
                    self.debug_session = None;
                    match result {
                        Ok(run) => {
                            self.debug_status = "Завершено".to_string();
                            self.module_messages = run.output.clone();
                            self.debug_result = format!("{:?}", run);
                        }
                        Err(e) => {
                            self.debug_status = format!("Ошибка: {}", e);
                        }
                    }
                }
            }
        }
        if !self.debug_window_open {
            return;
        }
        let mut open = self.debug_window_open;
        egui::Window::new("Отладчик")
            .open(&mut open)
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.label("Модуль:");
                ui.add(
                    egui::TextEdit::multiline(&mut self.debug_source)
                        .desired_rows(6)
                        .code_editor(),
                );
                ui.horizontal(|ui| {
                    ui.label("Breakpoint строки:");
                    ui.text_edit_singleline(&mut self.debug_breakpoints);
                    if ui.button("Запустить").clicked() {
                        let breakpoints: Vec<(usize, Option<String>)> = self
                            .debug_breakpoints
                            .split(|c: char| c == ',' || c.is_whitespace())
                            .filter_map(|s| s.trim().parse::<usize>().ok())
                            .map(|line| (line, None))
                            .collect();
                        match DebugSession::spawn(&self.debug_source, breakpoints) {
                            Ok(session) => {
                                self.debug_session = Some(session);
                                self.debug_paused = false;
                                self.debug_status = "Запущен".to_string();
                                self.debug_locals.clear();
                                self.debug_result.clear();
                            }
                            Err(e) => self.debug_status = format!("Ошибка запуска: {}", e),
                        }
                    }
                });
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(self.debug_paused, egui::Button::new("Продолжить"))
                        .clicked()
                    {
                        self.debug_send(DebugCommand::Continue);
                    }
                    if ui
                        .add_enabled(self.debug_paused, egui::Button::new("Шаг"))
                        .clicked()
                    {
                        self.debug_send(DebugCommand::StepInto);
                    }
                    if ui
                        .add_enabled(self.debug_paused, egui::Button::new("Через"))
                        .clicked()
                    {
                        self.debug_send(DebugCommand::StepOver);
                    }
                    if ui
                        .add_enabled(self.debug_paused, egui::Button::new("Выйти"))
                        .clicked()
                    {
                        self.debug_send(DebugCommand::StepOut);
                    }
                    if ui
                        .add_enabled(self.debug_session.is_some(), egui::Button::new("Стоп"))
                        .clicked()
                    {
                        self.debug_send(DebugCommand::Stop);
                    }
                });
                ui.label(&self.debug_status);
                ui.label("Локальные переменные:");
                ui.add(
                    egui::TextEdit::multiline(&mut self.debug_locals)
                        .desired_rows(4)
                        .interactive(false),
                );
                if !self.debug_result.is_empty() {
                    ui.label(format!("Результат: {}", self.debug_result));
                }
            });
        self.debug_window_open = open;
    }


    /// Overlay window with recent event-log messages (toggled with F4).
    pub(super) fn draw_messages_window(&mut self, ctx: &egui::Context) {
        if !self.messages_window_open {
            return;
        }
        let rows: Vec<String> = self
            .session
            .db
            .event_log
            .recent(200)
            .into_iter()
            .rev()
            .map(|e| {
                let mut line = format!("{} [{}] {}", e.date, e.level.as_str(), e.event);
                if !e.metadata.is_empty() {
                    line.push(' ');
                    line.push_str(&e.metadata);
                }
                if !e.data.is_empty() {
                    line.push(' ');
                    line.push_str(&e.data);
                }
                if !e.comment.is_empty() {
                    line.push_str(" — ");
                    line.push_str(&e.comment);
                }
                line
            })
            .collect();
        let mut open = self.messages_window_open;
        egui::Window::new("Сообщения")
            .open(&mut open)
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.label(format!(
                    "Записей журнала: {}, сообщений модуля: {}",
                    rows.len(),
                    self.module_messages.len()
                ));
                if !self.module_messages.is_empty() {
                    ui.label("Вывод модуля (Сообщить):");
                    egui::ScrollArea::vertical()
                        .id_salt("module_messages")
                        .max_height(120.0)
                        .show(ui, |ui| {
                            for message in &self.module_messages {
                                ui.label(message);
                            }
                        });
                    ui.separator();
                }
                egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                    if rows.is_empty() {
                        ui.label("Журнал событий пуст");
                    }
                    for row in &rows {
                        ui.label(row);
                    }
                });
                if ui.button("Очистить").clicked() {
                    self.session.db.event_log.clear();
                    self.module_messages.clear();
                }
            });
        self.messages_window_open = open;
    }


    /// Overlay window of the visual query constructor (toggled with F2).
    pub(super) fn draw_query_constructor(&mut self, ctx: &egui::Context) {
        if !self.query_window_open {
            return;
        }
        let mut open = self.query_window_open;
        egui::Window::new("Конструктор запросов")
            .open(&mut open)
            .default_width(520.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Источник:");
                    ui.text_edit_singleline(&mut self.query_from_input);
                    if ui.button("Установить").clicked() {
                        let source = self.query_from_input.trim().to_string();
                        if !source.is_empty() {
                            self.query_ctor.from(source);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Соединение:");
                    egui::ComboBox::from_id_salt("query_join_kind")
                        .selected_text(match self.query_join_kind {
                            JoinKind::Inner => "Внутреннее",
                            JoinKind::Left => "Левое",
                            JoinKind::Right => "Правое",
                            JoinKind::Full => "Полное",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.query_join_kind, JoinKind::Inner, "Внутреннее");
                            ui.selectable_value(&mut self.query_join_kind, JoinKind::Left, "Левое");
                            ui.selectable_value(&mut self.query_join_kind, JoinKind::Right, "Правое");
                            ui.selectable_value(&mut self.query_join_kind, JoinKind::Full, "Полное");
                        });
                    ui.text_edit_singleline(&mut self.query_join_table_input);
                    ui.label("ПО:");
                    ui.text_edit_singleline(&mut self.query_join_on_input);
                    if ui.button("+ Соединение").clicked() {
                        let table = self.query_join_table_input.trim().to_string();
                        let on = self.query_join_on_input.trim().to_string();
                        if !table.is_empty() && !on.is_empty() {
                            self.query_ctor
                                .add_join(self.query_join_kind, table, on);
                            self.query_join_table_input.clear();
                            self.query_join_on_input.clear();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Поле:");
                    ui.text_edit_singleline(&mut self.query_field_input);
                    if ui.button("+ Поле").clicked() {
                        let field = self.query_field_input.trim().to_string();
                        if !field.is_empty() {
                            self.query_ctor.add_field(field);
                            self.query_field_input.clear();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Условие:");
                    ui.text_edit_singleline(&mut self.query_condition_input);
                    if ui.button("+ Условие").clicked() {
                        let cond = self.query_condition_input.trim().to_string();
                        if !cond.is_empty() {
                            self.query_ctor.add_condition(cond);
                            self.query_condition_input.clear();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Группировка:");
                    ui.text_edit_singleline(&mut self.query_group_input);
                    if ui.button("+ Группа").clicked() {
                        let group = self.query_group_input.trim().to_string();
                        if !group.is_empty() {
                            self.query_ctor.add_group(group);
                            self.query_group_input.clear();
                        }
                    }
                    ui.label("Имеющие:");
                    ui.text_edit_singleline(&mut self.query_having_input);
                    if ui.button("+ Имеющие").clicked() {
                        let having = self.query_having_input.trim().to_string();
                        if !having.is_empty() {
                            self.query_ctor.add_having(having);
                            self.query_having_input.clear();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Сортировка:");
                    ui.text_edit_singleline(&mut self.query_order_input);
                    if ui.button("+ Порядок").clicked() {
                        let order = self.query_order_input.trim().to_string();
                        if !order.is_empty() {
                            self.query_ctor.add_order(order, false);
                            self.query_order_input.clear();
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.query_ctor.distinct, "Различные");
                    if ui.button("Собрать запрос").clicked() {
                        match self.query_ctor.build() {
                            Ok(text) => {
                                self.query_output = text;
                                self.query_error.clear();
                            }
                            Err(e) => self.query_error = e.to_string(),
                        }
                    }
                });
                ui.label(format!(
                    "Соединений: {}, полей: {}, условий: {}, группировок: {}, сортировок: {}",
                    self.query_ctor.joins.len(),
                    self.query_ctor.select.len(),
                    self.query_ctor.conditions.len(),
                    self.query_ctor.group_by.len(),
                    self.query_ctor.order_by.len()
                ));
                if !self.query_error.is_empty() {
                    ui.colored_label(egui::Color32::RED, &self.query_error);
                }
                ui.add(
                    egui::TextEdit::multiline(&mut self.query_output)
                        .desired_rows(6)
                        .interactive(false),
                );
            });
        self.query_window_open = open;
    }


    /// Item form of any configuration object, driven by the ItemForm model:
    /// header, command bar, attributes and tabular sections, with Back.
    pub(super) fn draw_generic_item(
        &mut self,
        p: &egui::Painter,
        base: egui::Pos2,
        w: f32,
        pointer: Option<egui::Pos2>,
        clicked: bool,
        now: f64,
    ) {
        // Prepared display data is cached behind the item's content
        // fingerprint and screen width: field strings, conditional
        // appearance, reference targets, panels and buttons are rebuilt only
        // when the item changes, not on every repaint.
        let item_cache: std::rc::Rc<ItemViewCache> = {
            let Some(item) = self.session.item.as_ref() else {
                return;
            };
            let fp = item.view_fingerprint();
            let width_bits = w.to_bits();
            if let Some(cached) = self.item_view_cache.as_ref() {
                if cached.fingerprint == fp && cached.width_bits == width_bits {
                    std::rc::Rc::clone(cached)
                } else {
                    let built = std::rc::Rc::new(build_item_view_cache(&self.session.db, item, w));
                    self.item_view_cache = Some(std::rc::Rc::clone(&built));
                    built
                }
            } else {
                let built = std::rc::Rc::new(build_item_view_cache(&self.session.db, item, w));
                self.item_view_cache = Some(std::rc::Rc::clone(&built));
                built
            }
        };
        let cache = &*item_cache;
        let title = cache.title.as_str();
        let appearance_text = cache.appearance_text;
        let appearance_back = cache.appearance_back;
        let is_doc = cache.is_doc;
        let number = cache.number.as_str();
        let date = cache.date.as_str();
        let fields = &cache.fields;
        let tables = &cache.tables;
        let groups = &cache.groups;
        let root_buttons = &cache.root_buttons;
        let buttons_height = cache.buttons_height;
        let field_values = &cache.field_values;
        let appearance_values = &cache.appearance_values;
        let item_object = self
            .session
            .item
            .as_ref()
            .map(|it| it.object.clone())
            .unwrap_or_default();
        let x = base.x;
        let top = base.y + CONTENT_Y;
        form_header(p, x, top, w, &title);
        let close_rect = egui::Rect::from_min_size(egui::pos2(x + w - 28.0, top + 8.0), egui::vec2(28.0, 28.0));
        for (off, glyph) in [(-121.0, "🔗"), (-82.0, "⋮"), (-51.0, "▢"), (-21.0, "✕")] {
            let cx = x + w + off;
            p.text(
                egui::pos2(cx, top + 19.0),
                egui::Align2::CENTER_CENTER,
                glyph,
                egui::FontId::proportional(14.0),
                egui::Color32::BLACK,
            );
        }
        let by = top + 44.0;
        let b_save_close = egui::Rect::from_min_size(egui::pos2(x + 12.0, by), egui::vec2(160.0, 27.0));
        for (i, col) in [
            egui::Color32::from_rgb(0xFF, 0xE8, 0x3C),
            egui::Color32::from_rgb(0xFC, 0xE4, 0x1E),
            egui::Color32::from_rgb(0xED, 0xD1, 0x00),
        ]
        .iter()
        .enumerate()
        {
            let hh = 26.0 / 3.0;
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(b_save_close.left(), by + (i as f32) * hh), egui::vec2(b_save_close.width(), hh + 1.0)),
                0.0,
                *col,
            );
        }
        p.rect_stroke(b_save_close, 0.0, egui::Stroke::new(1.0, egui::Color32::from_rgb(0xAA, 0x96, 0x00)), egui::StrokeKind::Inside);
        p.text(
            b_save_close.center(),
            egui::Align2::CENTER_CENTER,
            if is_doc { "Провести и закрыть" } else { "Записать и закрыть" },
            egui::FontId::proportional(13.0),
            egui::Color32::from_rgb(0x47, 0x47, 0x47),
        );
        let b_save = egui::Rect::from_min_size(egui::pos2(x + 181.0, by), egui::vec2(83.0, 27.0));
        btn(p, b_save, "Записать", egui::Color32::WHITE, BTN_BORDER, false);
        let b_post = egui::Rect::from_min_size(egui::pos2(x + 272.0, by), egui::vec2(75.0, 27.0));
        if is_doc {
            btn(p, b_post, "Провести", egui::Color32::WHITE, BTN_BORDER, false);
        }
        let b_back = egui::Rect::from_min_size(egui::pos2(x + w - 150.0, by), egui::vec2(61.0, 27.0));
        btn(p, b_back, "Назад", egui::Color32::WHITE, BTN_BORDER, false);
        let b_more = egui::Rect::from_min_size(egui::pos2(x + w - 80.0, by), egui::vec2(60.0, 27.0));
        btn(p, b_more, "Еще ▾", egui::Color32::WHITE, BTN_BORDER, false);

        // Scrollable content area below the fixed toolbar. Both the layout
        // command buttons/panels and the editable fields/tables live here.
        let content_top = top + 82.0;
        let content_bottom = p.clip_rect().bottom().max(content_top + 80.0);
        let content_rect = egui::Rect::from_min_size(
            egui::pos2(x, content_top),
            egui::vec2(w, (content_bottom - content_top).max(40.0)),
        );
        let mut pred_h = 8.0 + buttons_height;
        if is_doc {
            pred_h += 66.0;
        }
        pred_h += fields.len() as f32 * 30.0;
        for t in tables {
            let rows_len = self
                .session
                .item
                .as_ref()
                .and_then(|it| it.tables.get(&t.section))
                .map(|r| r.len())
                .unwrap_or(0);
            pred_h += 8.0 + 24.0;
            if t.cols.is_empty() && rows_len == 0 {
                continue;
            }
            pred_h += 24.0 + rows_len as f32 * 24.0;
        }
        for (gi, group) in groups.iter().enumerate() {
            if !group.visible {
                continue;
            }
            if let Some(panel) = cache.panels.get(gi) {
                pred_h += panel.rect.height() + 8.0;
            }
        }
        pred_h += 12.0;
        let max_scroll = (pred_h - content_rect.height()).max(0.0);
        if let Some(pt) = pointer {
            if content_rect.contains(pt) {
                let dy = p.ctx().input(|i| i.smooth_scroll_delta.y);
                if dy != 0.0 {
                    self.list_scroll -= dy;
                }
            }
        }
        self.list_scroll = self.list_scroll.clamp(0.0, max_scroll);
        let scroll = self.list_scroll;
        let cp = p.with_clip_rect(content_rect);
        let mut fy = content_top - scroll + 8.0;

        // All root layout command buttons (no 8-button limit) wrap in rows.
        let mut layout_buttons: Vec<(egui::Rect, String, String, String)> = Vec::new();
        if !root_buttons.is_empty() {
            let shift = egui::vec2(x + 12.0, fy);
            for (rel, idx) in &cache.root_flow {
                let Some(button) = root_buttons.get(*idx) else {
                    continue;
                };
                let rect = rel.translate(shift);
                btn(
                    &cp,
                    rect,
                    &button.title,
                    egui::Color32::WHITE,
                    BTN_BORDER,
                    false,
                );
                layout_buttons.push((
                    rect,
                    button.name.clone(),
                    button.title.clone(),
                    button.action.clone(),
                ));
            }
            fy += buttons_height;
        }

        let mut field_rects: Vec<(egui::Rect, String, String, u8)> = Vec::new();
        let mut choice_hits: Vec<(egui::Rect, ChoiceTarget, String)> = Vec::new();
        if is_doc {
            text(&cp, x + 12.0, fy + 4.0, "Номер:", 13.0, egui::Color32::BLACK);
            let nf = egui::Rect::from_min_size(egui::pos2(x + 60.0, fy), egui::vec2(101.0, 25.0));
            cp.rect_filled(nf, 0.0, egui::Color32::WHITE);
            cp.rect_stroke(nf, 0.0, egui::Stroke::new(1.0, BTN_BORDER_A0), egui::StrokeKind::Inside);
            let shown = if self.field_focus == 1 { self.field_buf.as_str() } else { number };
            text(&cp, nf.left() + 6.0, nf.top() + 4.0, shown, 13.0, egui::Color32::BLACK);
            field_rects.push((nf, "Номер".into(), number.to_string(), 1));
            fy += 33.0;
            text(&cp, x + 12.0, fy + 4.0, "Дата:", 13.0, egui::Color32::BLACK);
            let df = egui::Rect::from_min_size(egui::pos2(x + 57.0, fy), egui::vec2(188.0, 25.0));
            cp.rect_filled(df, 0.0, egui::Color32::WHITE);
            cp.rect_stroke(df, 0.0, egui::Stroke::new(1.0, BTN_BORDER_A0), egui::StrokeKind::Inside);
            let shown = if self.field_focus == 2 { self.field_buf.as_str() } else { date };
            text(&cp, df.left() + 6.0, df.top() + 4.0, shown, 13.0, egui::Color32::BLACK);
            field_rects.push((df, "Дата".into(), date.to_string(), 2));
            fy += 33.0;
        }
        for f in fields.iter() {
            let name = &f.name;
            let title = &f.title;
            let value = &f.value;
            let field_text = f.field_text;
            let field_back = f.field_back;
            let shown_value = f.shown_value.as_str();
            if fy + 30.0 >= content_rect.top() && fy <= content_rect.bottom() {
                text(
                    &cp,
                    x + 12.0,
                    fy + 4.0,
                    &format!("{}:", title),
                    13.0,
                    field_text,
                );
                let fw = (w - 160.0).max(120.0);
                let fr = egui::Rect::from_min_size(egui::pos2(x + 150.0, fy), egui::vec2(fw, 25.0));
                cp.rect_filled(fr, 0.0, field_back);
                let focused = self.field_focus == 3
                    && self.generic_field.as_deref() == Some(name.as_str());
                cp.rect_stroke(
                    fr,
                    0.0,
                    egui::Stroke::new(
                        if focused { 2.0 } else { 1.0 },
                        if focused { FOCUS_YELLOW } else { BTN_BORDER_A0 },
                    ),
                    egui::StrokeKind::Inside,
                );
                let shown = if focused { self.field_buf.as_str() } else { shown_value };
                text(&cp, fr.left() + 6.0, fr.top() + 4.0, shown, 13.0, field_text);
                field_rects.push((fr, name.clone(), value.clone(), 3));
                if let Some(ref_obj) = &f.ref_object {
                    let pick = egui::Rect::from_min_size(
                        egui::pos2(fr.right() - 26.0, fr.top() + 2.0),
                        egui::vec2(23.0, 21.0),
                    );
                    btn(
                        &cp,
                        pick,
                        "…",
                        if focused {
                            PRIMARY_YELLOW
                        } else {
                            egui::Color32::WHITE
                        },
                        BTN_BORDER_A0,
                        false,
                    );
                    choice_hits.push((
                        pick,
                        ChoiceTarget::Field(name.clone()),
                        ref_obj.clone(),
                    ));
                }
            }
            fy += 30.0;
        }
        // Editable tabular sections of the generic item form.
        let mut table_add_rects: Vec<(egui::Rect, String)> = Vec::new();
        let mut table_cell_rects: Vec<(egui::Rect, String, usize, String, String)> = Vec::new();
        let mut table_del_rects: Vec<(egui::Rect, String, usize)> = Vec::new();
        for t in tables {
            let section = &t.section;
            let label = &t.label;
            let cols = &t.cols;
            let col_refs = &t.col_refs;
            let rows = self
                .session
                .item
                .as_ref()
                .and_then(|it| it.tables.get(section))
                .map(|r| r.as_slice())
                .unwrap_or(&[]);
            fy += 8.0;
            text(&cp, x + 12.0, fy, label, 13.0, egui::Color32::from_gray(90));
            let add_rect = egui::Rect::from_min_size(
                egui::pos2(x + 20.0 + (label.chars().count() as f32) * 8.0, fy - 2.0),
                egui::vec2(84.0, 21.0),
            );
            btn(&cp, add_rect, "Добавить", egui::Color32::WHITE, BTN_BORDER, false);
            table_add_rects.push((add_rect, section.clone()));
            fy += 24.0;
            if cols.is_empty() && rows.is_empty() {
                continue;
            }
            let usable_w = (w - 34.0).max(100.0);
            let col_w = if cols.is_empty() { usable_w } else { usable_w / cols.len() as f32 };
            if fy + 24.0 >= content_rect.top() && fy <= content_rect.bottom() {
                cp.rect_filled(
                    egui::Rect::from_min_size(egui::pos2(x, fy), egui::vec2(w, 24.0)),
                    0.0,
                    HDR_FILL,
                );
                for (i, c) in cols.iter().enumerate() {
                    text(&cp, x + (i as f32) * col_w + 8.0, fy + 4.0, c, 13.0, egui::Color32::BLACK);
                }
            }
            fy += 24.0;
            for (ri, row) in rows.iter().enumerate() {
                // Large tabular sections: skip rows outside the scrolled
                // viewport instead of shaping every cell each frame.
                let row_visible =
                    fy + 24.0 >= content_rect.top() && fy <= content_rect.bottom();
                if !row_visible {
                    fy += 24.0;
                    continue;
                }
                let mut row_values = appearance_values.clone();
                for (k, val) in row {
                    row_values.insert(k.to_string(), val.clone());
                }
                for (i, c) in cols.iter().enumerate() {
                    let v = row.get(c).map(|v| v.to_1c_string()).unwrap_or_default();
                    let cell = egui::Rect::from_min_size(
                        egui::pos2(x + (i as f32) * col_w, fy),
                        egui::vec2(col_w, 24.0),
                    );
                    let cell_appearance = self
                        .session
                        .item
                        .as_ref()
                        .map(|it| {
                            let mut names = vec![
                                section.clone(),
                                format!("{}.{}", section, c),
                                c.clone(),
                            ];
                            if let Some(table_el) = it.model.find_element_named(section) {
                                if !table_el.name.eq_ignore_ascii_case(section) {
                                    names.push(table_el.name.clone());
                                }
                                if !table_el.data_path.trim().is_empty() {
                                    names.push(table_el.data_path.clone());
                                }
                                if let Some(col_el) = table_el.children.iter().find(|child| {
                                    child
                                        .data_path
                                        .rsplit('.')
                                        .next()
                                        .map(|tail| tail.eq_ignore_ascii_case(c))
                                        .unwrap_or(false)
                                        || child.name.eq_ignore_ascii_case(c)
                                }) {
                                    names.push(col_el.name.clone());
                                    if !col_el.data_path.trim().is_empty() {
                                        names.push(col_el.data_path.clone());
                                    }
                                }
                            }
                            it.model
                                .appearance_format_for_names(&names, &row_values)
                        })
                        .unwrap_or_default();
                    if appearance_hidden(&cell_appearance) {
                        continue;
                    }
                    if let Some(back) = appearance_back_color(&cell_appearance) {
                        cp.rect_filled(cell, 0.0, back);
                    }
                    let cell_text_color = appearance_text_color(&cell_appearance)
                        .unwrap_or(egui::Color32::BLACK);
                    let shown_cell =
                        enterprise_appearance_text(&cell_appearance, &row_values, &v);
                    let key = format!("table:{}:{}:{}", section, ri, c);
                    let focused = self.field_focus == 3
                        && self.generic_field.as_deref() == Some(key.as_str());
                    if focused {
                        cp.rect_filled(cell, 0.0, egui::Color32::WHITE);
                        cp.rect_stroke(
                            cell,
                            0.0,
                            egui::Stroke::new(2.0, FOCUS_YELLOW),
                            egui::StrokeKind::Inside,
                        );
                        text(&cp, cell.left() + 8.0, fy + 4.0, &self.field_buf, 13.0, cell_text_color);
                    } else {
                        text(&cp, cell.left() + 8.0, fy + 4.0, &shown_cell, 13.0, cell_text_color);
                    }
                    table_cell_rects.push((cell, section.clone(), ri, c.clone(), v));
                    if let Some(Some(ref_obj)) = col_refs.get(i) {
                        let pick = egui::Rect::from_min_size(
                            egui::pos2(cell.right() - 22.0, fy + 3.0),
                            egui::vec2(19.0, 18.0),
                        );
                        btn(
                            &cp,
                            pick,
                            "…",
                            egui::Color32::WHITE,
                            BTN_BORDER_A0,
                            false,
                        );
                        choice_hits.push((
                            pick,
                            ChoiceTarget::Cell {
                                section: section.clone(),
                                row: ri,
                                col: c.clone(),
                            },
                            ref_obj.clone(),
                        ));
                    }
                }
                let del = egui::Rect::from_min_size(egui::pos2(x + w - 24.0, fy + 2.0), egui::vec2(20.0, 20.0));
                btn(&cp, del, "×", egui::Color32::WHITE, BTN_BORDER, false);
                table_del_rects.push((del, section.clone(), ri));
                cp.line_segment(
                    [egui::pos2(x, fy + 23.0), egui::pos2(x + w, fy + 23.0)],
                    egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE6, 0xE6, 0xE6)),
                );
                fy += 24.0;
            }
        }
        // Managed element groups/pages (including tag-22 groups from the real
        // form layout): panels with tabs, texts and clickable child buttons.
        let mut page_tab_rects: Vec<(egui::Rect, usize, String)> = Vec::new();
        let mut group_button_rects: Vec<(egui::Rect, String, String, String)> = Vec::new();
        let mut checkbox_rects: Vec<(egui::Rect, String, bool, String)> = Vec::new();
        for (gi, group) in groups.iter().enumerate() {
            if !group.visible {
                continue;
            }
            let group_appearance = self
                .session
                .item
                .as_ref()
                .map(|it| {
                    let names = [group.name.as_str(), group.title.as_str()];
                    it.model
                        .appearance_format_for_names(&names, &appearance_values)
                })
                .unwrap_or_default();
            if appearance_hidden(&group_appearance) {
                continue;
            }
            let Some(panel) = cache.panels.get(gi) else {
                continue;
            };
            let shift = egui::vec2(x + 8.0, fy);
            let panel_rect = panel.rect.translate(shift);
            cp.rect_filled(panel_rect, 2.0, egui::Color32::from_rgb(0xF7, 0xF7, 0xF7));
            cp.rect_stroke(
                panel_rect,
                2.0,
                egui::Stroke::new(1.0, BTN_BORDER_A0),
                egui::StrokeKind::Inside,
            );
            text(
                &cp,
                panel_rect.left() + 8.0,
                panel_rect.top() + 6.0,
                &panel.title,
                13.0,
                egui::Color32::from_gray(60),
            );
            for (rect, page_name, page_title, active) in &panel.tabs {
                let rect = rect.translate(shift);
                cp.rect_filled(
                    rect,
                    0.0,
                    if *active {
                        egui::Color32::from_rgb(0xFF, 0xE8, 0x3C)
                    } else {
                        egui::Color32::WHITE
                    },
                );
                cp.rect_stroke(
                    rect,
                    0.0,
                    egui::Stroke::new(1.0, BTN_BORDER_A0),
                    egui::StrokeKind::Inside,
                );
                text(&cp, rect.left() + 6.0, rect.top() + 3.0, page_title, 13.0, egui::Color32::BLACK);
                page_tab_rects.push((rect, gi, page_name.clone()));
            }
            for (rect, nested_title) in panel.nested.iter().rev() {
                let rect = rect.translate(shift);
                cp.rect_filled(rect, 2.0, egui::Color32::from_rgb(0xEF, 0xEF, 0xEF));
                cp.rect_stroke(
                    rect,
                    2.0,
                    egui::Stroke::new(1.0, BTN_BORDER_A0),
                    egui::StrokeKind::Inside,
                );
                text(
                    &cp,
                    rect.left() + 8.0,
                    rect.top() + 4.0,
                    nested_title,
                    13.0,
                    egui::Color32::from_gray(80),
                );
            }
            for (pos, line) in &panel.texts {
                text(&cp, pos.x + shift.x, pos.y + shift.y, line, 13.0, appearance_text);
            }
            for field in &panel.fields {
                let field_rect = field.rect.translate(shift);
                let label_pos = field.label_pos + shift;
                let key = resolve_item_field_key(&field.name, &field.data_path, &field_values);
                let value = field_values.get(&key).cloned().unwrap_or_default();
                let field_appearance = self
                    .session
                    .item
                    .as_ref()
                    .map(|it| {
                        let names = [
                            field.name.as_str(),
                            field.data_path.as_str(),
                            key.as_str(),
                            field.title.as_str(),
                        ];
                        it.model
                            .appearance_format_for_names(&names, &appearance_values)
                    })
                    .unwrap_or_default();
                if appearance_hidden(&field_appearance) {
                    continue;
                }
                let field_text = appearance_text_color(&field_appearance)
                    .unwrap_or(appearance_text);
                let field_back = appearance_back_color(&field_appearance)
                    .unwrap_or(appearance_back);
                let shown_value = enterprise_appearance_text(
                    &field_appearance,
                    &appearance_values,
                    &value,
                );
                if field.checkbox {
                    let checked = matches!(
                        value.trim().to_lowercase().as_str(),
                        "true" | "да" | "1" | "yes"
                    );
                    cp.rect_filled(field_rect, 2.0, field_back);
                    cp.rect_stroke(
                        field_rect,
                        2.0,
                        egui::Stroke::new(1.0, BTN_BORDER_A0),
                        egui::StrokeKind::Inside,
                    );
                    if checked {
                        text(
                            &cp,
                            field_rect.left() + 3.0,
                            field_rect.top() + 1.0,
                            "✓",
                            14.0,
                            field_text,
                        );
                    }
                    text(
                        &cp,
                        label_pos.x,
                        label_pos.y,
                        &field.title,
                        13.0,
                        field_text,
                    );
                    checkbox_rects.push((field_rect, key, checked, field.name.clone()));
                } else {
                    text(
                        &cp,
                        label_pos.x,
                        label_pos.y,
                        &format!("{}:", field.title.trim_end_matches(':')),
                        13.0,
                        field_text,
                    );
                    cp.rect_filled(field_rect, 0.0, field_back);
                    let focused = self.field_focus == 3
                        && self.generic_field.as_deref() == Some(key.as_str());
                    cp.rect_stroke(
                        field_rect,
                        0.0,
                        egui::Stroke::new(
                            if focused { 2.0 } else { 1.0 },
                            if focused { FOCUS_YELLOW } else { BTN_BORDER_A0 },
                        ),
                        egui::StrokeKind::Inside,
                    );
                    let shown = if focused { self.field_buf.as_str() } else { shown_value.as_str() };
                    text(
                        &cp,
                        field_rect.left() + 6.0,
                        field_rect.top() + 4.0,
                        shown,
                        13.0,
                        field_text,
                    );
                    field_rects.push((field_rect, key.clone(), value, 3));
                    if let Some(ref_obj) = self.session.item.as_ref().and_then(|it| {
                        form_field_ref_target(
                            &self.session.db.config,
                            &it.model,
                            &item_object,
                            &key,
                        )
                    }) {
                        let pick = egui::Rect::from_min_size(
                            egui::pos2(field_rect.right() - 26.0, field_rect.top() + 2.0),
                            egui::vec2(23.0, 21.0),
                        );
                        btn(
                            &cp,
                            pick,
                            "…",
                            if focused {
                                PRIMARY_YELLOW
                            } else {
                                egui::Color32::WHITE
                            },
                            BTN_BORDER_A0,
                            false,
                        );
                        choice_hits.push((
                            pick,
                            ChoiceTarget::Field(key),
                            ref_obj,
                        ));
                    }
                }
            }
            for table in &panel.tables {
                // Resolve the layout table element to a real tabular section
                // of the open item form. The section may be referenced by the
                // element name, the data path (`Товары` or `Товары.Колонка`)
                // or be the only section of a one-table document.
                let matched = tables
                    .iter()
                    .find(|t| {
                        t.section.eq_ignore_ascii_case(&table.data_path)
                            || t.section.eq_ignore_ascii_case(&table.name)
                            || table
                                .data_path
                                .split('.')
                                .next()
                                .map(|p| t.section.eq_ignore_ascii_case(p))
                                .unwrap_or(false)
                    })
                    .or_else(|| if tables.len() == 1 { tables.first() } else { None });
                let section = matched
                    .map(|t| t.section.clone())
                    .unwrap_or_else(|| {
                        table
                            .data_path
                            .split('.')
                            .next()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or(table.name.as_str())
                            .to_string()
                    });
                let rows: &[remove_1c::core::TabularRow] = self
                    .session
                    .item
                    .as_ref()
                    .and_then(|it| it.tables.get(&section))
                    .map(|r| r.as_slice())
                    .unwrap_or(&[]);
                let meta_cols: &[String] = matched
                    .map(|t| t.cols.as_slice())
                    .unwrap_or(&[]);
                let trect = table.rect.translate(shift);
                let layout_cols = &table.columns;
                let layout_matches_rows = !layout_cols.is_empty()
                    && (rows.is_empty()
                        || layout_cols
                            .iter()
                            .any(|(c, _)| rows[0].contains_key(c)));
                let cols: Vec<(String, String)> = if layout_matches_rows {
                    layout_cols.clone()
                } else if !meta_cols.is_empty() {
                    meta_cols
                        .iter()
                        .map(|c| (c.clone(), c.clone()))
                        .collect()
                } else if !layout_cols.is_empty() {
                    layout_cols.clone()
                } else {
                    vec![(table.name.clone(), table.name.clone())]
                };
                let table_names = [
                    table.name.clone(),
                    table.data_path.clone(),
                    section.clone(),
                ];
                let table_appearance = self
                    .session
                    .item
                    .as_ref()
                    .map(|it| {
                        it.model
                            .appearance_format_for_names(&table_names, &appearance_values)
                    })
                    .unwrap_or_default();
                if appearance_hidden(&table_appearance) {
                    continue;
                }

                // Mouse wheel over the table scrolls its rows (and cancels
                // the page scroll already applied for this frame).
                let section_key = section.to_lowercase();
                let total = rows.len();
                let max_start = total.saturating_sub(GROUP_TABLE_VISIBLE_ROWS);
                {
                    let dy = p.ctx().input(|i| i.smooth_scroll_delta.y);
                    if dy != 0.0 {
                        if let Some(pt) = pointer {
                            if trect.contains(pt) {
                                let before = self
                                    .group_table_scroll
                                    .get(&section_key)
                                    .copied()
                                    .unwrap_or(0)
                                    .min(max_start);
                                let after = if dy < 0.0 {
                                    (before + 1).min(max_start)
                                } else {
                                    before.saturating_sub(1)
                                };
                                if after != before {
                                    self.group_table_scroll
                                        .insert(section_key.clone(), after);
                                    self.list_scroll =
                                        (self.list_scroll + dy).clamp(0.0, max_scroll);
                                }
                            }
                        }
                    }
                }
                let start = self
                    .group_table_scroll
                    .get(&section_key)
                    .copied()
                    .unwrap_or(0)
                    .min(max_start);

                cp.rect_filled(trect, 0.0, egui::Color32::WHITE);
                cp.rect_stroke(
                    trect,
                    0.0,
                    egui::Stroke::new(1.0, BTN_BORDER_A0),
                    egui::StrokeKind::Inside,
                );
                let del_w = 26.0;
                let usable_w = (trect.width() - del_w).max(40.0);
                let col_w = (usable_w / cols.len().max(1) as f32).max(20.0);
                let header = egui::Rect::from_min_size(
                    trect.min,
                    egui::vec2(trect.width(), 22.0),
                );
                cp.rect_filled(header, 0.0, HDR_FILL);
                for (ci, (_, col_title)) in cols.iter().enumerate() {
                    text(
                        &cp,
                        header.left() + ci as f32 * col_w + 6.0,
                        header.top() + 4.0,
                        col_title,
                        12.5,
                        egui::Color32::BLACK,
                    );
                }
                let visible = GROUP_TABLE_VISIBLE_ROWS.min(total.saturating_sub(start));
                for slot in 0..visible {
                    let ri = start + slot;
                    let Some(row) = rows.get(ri) else { continue };
                    let mut row_values = appearance_values.clone();
                    for (k, val) in row {
                        row_values.insert(k.to_string(), val.clone());
                    }
                    let ry = trect.top() + 22.0 + slot as f32 * 22.0;
                    for (ci, (col_name, _)) in cols.iter().enumerate() {
                        let value = row
                            .get(col_name)
                            .map(|v| v.to_1c_string())
                            .unwrap_or_default();
                        let cell = egui::Rect::from_min_size(
                            egui::pos2(
                                trect.left() + ci as f32 * col_w,
                                ry,
                            ),
                            egui::vec2(col_w, 22.0),
                        );
                        let mut cell_names = vec![
                            col_name.clone(),
                            format!("{}.{}", section, col_name),
                            table.name.clone(),
                            table.data_path.clone(),
                            section.clone(),
                        ];
                        if let Some((el_name, data_path)) = table.column_elements.get(ci) {
                            cell_names.push(el_name.clone());
                            if !data_path.trim().is_empty() {
                                cell_names.push(data_path.clone());
                            }
                        }
                        let cell_appearance = self
                            .session
                            .item
                            .as_ref()
                            .map(|it| {
                                it.model
                                    .appearance_format_for_names(&cell_names, &row_values)
                            })
                            .unwrap_or_default();
                        if appearance_hidden(&cell_appearance) {
                            continue;
                        }
                        if let Some(back) = appearance_back_color(&cell_appearance) {
                            cp.rect_filled(cell, 0.0, back);
                        }
                        let cell_text_color = appearance_text_color(&cell_appearance)
                            .unwrap_or(egui::Color32::BLACK);
                        let shown_value = enterprise_appearance_text(
                            &cell_appearance,
                            &row_values,
                            &value,
                        );
                        let key = format!("table:{}:{}:{}", section, ri, col_name);
                        let focused = self.field_focus == 3
                            && self.generic_field.as_deref() == Some(key.as_str());
                        if focused {
                            cp.rect_filled(cell, 0.0, egui::Color32::WHITE);
                            cp.rect_stroke(
                                cell,
                                0.0,
                                egui::Stroke::new(2.0, FOCUS_YELLOW),
                                egui::StrokeKind::Inside,
                            );
                            text(
                                &cp,
                                cell.left() + 6.0,
                                ry + 4.0,
                                &self.field_buf,
                                12.5,
                                cell_text_color,
                            );
                        } else {
                            text(
                                &cp,
                                cell.left() + 6.0,
                                ry + 4.0,
                                &shown_value,
                                12.5,
                                cell_text_color,
                            );
                        }
                        table_cell_rects.push((
                            cell,
                            section.clone(),
                            ri,
                            col_name.clone(),
                            value,
                        ));
                        if let Some(ref_obj) = tabular_field_ref_target(
                            &self.session.db.config,
                            &item_object,
                            &section,
                            col_name,
                        ) {
                            let pick = egui::Rect::from_min_size(
                                egui::pos2(cell.right() - 21.0, ry + 2.0),
                                egui::vec2(18.0, 18.0),
                            );
                            btn(
                                &cp,
                                pick,
                                "…",
                                egui::Color32::WHITE,
                                BTN_BORDER_A0,
                                false,
                            );
                            choice_hits.push((
                                pick,
                                ChoiceTarget::Cell {
                                    section: section.clone(),
                                    row: ri,
                                    col: col_name.clone(),
                                },
                                ref_obj,
                            ));
                        }
                    }
                    let del = egui::Rect::from_min_size(
                        egui::pos2(trect.right() - 24.0, ry + 1.0),
                        egui::vec2(20.0, 20.0),
                    );
                    btn(
                        &cp,
                        del,
                        "×",
                        egui::Color32::WHITE,
                        BTN_BORDER,
                        false,
                    );
                    table_del_rects.push((del, section.clone(), ri));
                    cp.line_segment(
                        [
                            egui::pos2(trect.left(), ry + 21.0),
                            egui::pos2(trect.right(), ry + 21.0),
                        ],
                        egui::Stroke::new(1.0, egui::Color32::from_rgb(0xE6, 0xE6, 0xE6)),
                    );
                }
                if rows.is_empty() {
                    text(
                        &cp,
                        trect.left() + 6.0,
                        trect.top() + 26.0,
                        "нет данных",
                        12.0,
                        egui::Color32::from_gray(120),
                    );
                }
                // Inline footer: «Добавить» plus a row-range hint when the
                // section has more rows than the visible window.
                let footer_y = trect.bottom() - 24.0;
                let add_rect = egui::Rect::from_min_size(
                    egui::pos2(trect.left() + 6.0, footer_y + 1.0),
                    egui::vec2(82.0, 20.0),
                );
                btn(
                    &cp,
                    add_rect,
                    "Добавить",
                    egui::Color32::WHITE,
                    BTN_BORDER,
                    false,
                );
                table_add_rects.push((add_rect, section.clone()));
                if total > 0 {
                    let hint = if total > GROUP_TABLE_VISIBLE_ROWS {
                        format!(
                            "строки {}–{} из {} (колесо мыши)",
                            start + 1,
                            (start + GROUP_TABLE_VISIBLE_ROWS).min(total),
                            total
                        )
                    } else {
                        format!("строк: {}", total)
                    };
                    text(
                        &cp,
                        add_rect.right() + 8.0,
                        footer_y + 4.0,
                        &hint,
                        12.0,
                        egui::Color32::from_gray(110),
                    );
                }
            }
            for (rect, name, button_title, action) in &panel.buttons {
                let rect = rect.translate(shift);
                btn(
                    &cp,
                    rect,
                    button_title,
                    egui::Color32::WHITE,
                    BTN_BORDER,
                    false,
                );
                group_button_rects.push((
                    rect,
                    name.clone(),
                    button_title.clone(),
                    action.clone(),
                ));
            }
            fy = panel.rect.bottom() + shift.y + 8.0;
        }
        let mut command_rects = layout_buttons;
        command_rects.extend(group_button_rects);
        LAST_CHOICE_BUTTON_HITS.with(|cell| {
            *cell.borrow_mut() = choice_hits.clone();
        });

        if clicked {
            if let Some(pos) = pointer {
                if close_rect.contains(pos) || b_back.contains(pos) {
                    self.session.close_item_without_save();
                    self.field_focus = 0;
                    self.field_buf.clear();
                    self.generic_field = None;
                    return;
                }
                if b_save_close.contains(pos) {
                    if self.deny_item_write(Some(now))
                        || (is_doc && self.deny_item_post(Some(now)))
                    {
                        return;
                    }
                    let result = if is_doc {
                        self.session.post_item_and_close().map(|_| ())
                    } else {
                        self.session.write_item_and_close().map(|_| ())
                    };
                    match result {
                        Ok(()) => self.persist_data_snapshot(),
                        Err(e) => {
                            self.show_error(format!("Не удалось записать: {}", e), now);
                            return;
                        }
                    }
                    self.field_focus = 0;
                    self.field_buf.clear();
                    self.generic_field = None;
                    return;
                }
                if b_save.contains(pos) {
                    if self.deny_item_write(Some(now)) {
                        return;
                    }
                    match self.session.write_item() {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.sync_dirty();
                        }
                        Err(e) => self.show_error(format!("Не удалось записать: {}", e), now),
                    }
                    return;
                }
                if is_doc && b_post.contains(pos) {
                    if self.deny_item_write(Some(now)) || self.deny_item_post(Some(now)) {
                        return;
                    }
                    match self.session.post_item() {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.sync_dirty();
                            self.toast_lines = Some((
                                "Документ проведён".to_string(),
                                self.session.item_number(),
                                now,
                            ));
                        }
                        Err(e) => self.show_error(format!("Не удалось провести: {}", e), now),
                    }
                    return;
                }
                if b_more.contains(pos) {
                    self.menu = Some(1);
                    self.menu_scroll = 0.0;
                    self.menu_hover = None;
                    return;
                }
                if !content_rect.contains(pos) {
                    return;
                }
                for (rect, target, ref_obj) in &choice_hits {
                    if rect.contains(pos) {
                        self.open_choice_dialog(target.clone(), ref_obj, now);
                        return;
                    }
                }
                for (rect, name, button_title, action) in &command_rects {
                    if rect.contains(pos) {
                        self.invoke_item_command(name, button_title, action, now);
                        return;
                    }
                }
                for (rect, gi, page_name) in &page_tab_rects {
                    if rect.contains(pos) {
                        if let Some(item_form) = self.session.item.as_mut() {
                            if let Some(group) = item_form.model.groups.get_mut(*gi) {
                                group.show_page(page_name);
                            }
                        }
                        return;
                    }
                }
                for (r, section) in &table_add_rects {
                    if r.contains(pos) {
                        if self.deny_row_add(Some(now)) {
                            return;
                        }
                        match self.session.item_add_row(section) {
                            Ok(_) => self.sync_dirty(),
                            Err(e) => {
                                self.show_error(format!("Не удалось добавить строку: {}", e), now)
                            }
                        }
                        return;
                    }
                }
                for (r, section, ri) in &table_del_rects {
                    if r.contains(pos) {
                        if self.deny_row_delete(Some(now)) {
                            return;
                        }
                        let res = match self.session.item.as_mut() {
                            Some(f) => f
                                .remove_table_row(section, *ri)
                                .map_err(|e| e.to_string()),
                            None => Err("нет открытой формы".to_string()),
                        };
                        match res {
                            Ok(()) => self.sync_dirty(),
                            Err(e) => {
                                self.show_error(format!("Не удалось удалить строку: {}", e), now)
                            }
                        }
                        return;
                    }
                }
                for (r, section, ri, col, value) in &table_cell_rects {
                    if r.contains(pos) {
                        self.field_focus = 3;
                        self.generic_field =
                            Some(format!("table:{}:{}:{}", section, ri, col));
                        self.field_buf = value.clone();
                        self.editing = false;
                        return;
                    }
                }
                for (r, name, value, focus) in &field_rects {
                    if r.contains(pos) {
                        self.field_focus = *focus;
                        self.field_buf = value.clone();
                        self.generic_field = if *focus == 3 { Some(name.clone()) } else { None };
                        return;
                    }
                }
                for (r, key, checked, elem_name) in &checkbox_rects {
                    if r.contains(pos) {
                        if let Some(item_form) = self.session.item.as_mut() {
                            if item_form
                                .set_field(key, Value::Bool(!checked))
                                .is_err()
                            {
                                item_form.fields.insert(key.clone(), Value::Bool(!checked));
                                item_form.dirty = true;
                            }
                        }
                        let candidates = change_event_candidates(&[
                            key.as_str(),
                            elem_name.as_str(),
                        ]);
                        if let Err(e) =
                            self.session.item_run_change_handlers(&candidates)
                        {
                            self.show_error(
                                format!("Ошибка обработчика изменения: {}", e),
                                now,
                            );
                        }
                        self.sync_dirty();
                        return;
                    }
                }
            }
        }
    }

    // ---- list filter / settings panel ---------------------------------------
    // Opened by the «Отбор» (▽▾) button of document, catalog and register
    // lists. Replaces the old measured stub dropdown with a working panel:
    // add/remove structured filters, hide/show and reorder columns, reset
    // filters/sort/view. Every change is applied live to the open list and
    // saved per (current user, metadata object) for the session.

    pub(super) fn current_list_ref(&self) -> Option<&ListForm> {
        if let Some(reg) = self.register_list.as_ref() {
            Some(&reg.list)
        } else {
            self.session.list.as_ref()
        }
    }

    pub(super) fn current_list_mut(&mut self) -> Option<&mut ListForm> {
        if let Some(reg) = self.register_list.as_mut() {
            Some(&mut reg.list)
        } else {
            self.session.list.as_mut()
        }
    }

    fn current_list_settings_object(&self) -> Option<String> {
        self.current_list_ref().map(|l| l.object.clone())
    }

    pub(super) fn current_user_key(&self) -> String {
        self.session
            .current_user()
            .map(str::to_string)
            .or_else(|| {
                self.enterprise_shell
                    .as_ref()
                    .and_then(|s| s.user.clone())
            })
            .unwrap_or_else(|| "anonymous".to_string())
    }

    fn current_list_instance(&self) -> Option<u64> {
        self.current_list_ref().map(|l| l.instance_id())
    }

    /// Apply the stored settings of `(current user, current object)` to a
    /// freshly opened list screen (once per opened list instance). Changes
    /// made later by the user are never overwritten on subsequent frames.
    pub(super) fn sync_current_list_settings(&mut self) {
        ensure_list_settings_loaded();
        let Some(object) = self.current_list_settings_object() else {
            return;
        };
        let Some(instance) = self.current_list_instance() else {
            return;
        };
        let user = self.current_user_key();
        let key = (user, object);
        let need = LIST_VIEW_STORE.with(|cell| {
            cell.borrow().applied.get(&key).copied() != Some(instance)
        });
        if !need {
            return;
        }
        let stored = LIST_VIEW_STORE.with(|cell| {
            cell.borrow().settings.get(&key).cloned()
        });
        let settings = stored.clone().unwrap_or_default();
        if let Some(reg) = self.register_list.as_mut() {
            reg.list.apply_settings(&settings);
        } else if let Some(list) = self.session.list.as_mut() {
            list.apply_settings(&settings);
        }
        if stored.is_some() {
            self.doc_search = settings.search.clone();
        }
        LIST_VIEW_STORE.with(|cell| {
            cell.borrow_mut().applied.insert(key, instance);
        });
    }

    /// Store the current list view under `(current user, object)` and persist
    /// it to disk. Empty settings are not kept as an entry (the default view is
    /// the absence of a record).
    pub(super) fn save_current_list_settings(&mut self) {
        ensure_list_settings_loaded();
        let Some(object) = self.current_list_settings_object() else {
            return;
        };
        let user = self.current_user_key();
        if self.register_list.is_none() {
            let search = self.doc_search.clone();
            if let Some(list) = self.session.list.as_mut() {
                list.search = search;
            }
        } else {
            let search = self.doc_search.clone();
            if let Some(reg) = self.register_list.as_mut() {
                reg.list.search = search;
            }
        }
        let settings = match self.current_list_ref() {
            Some(list) => list.settings(),
            None => return,
        };
        let key = (user, object);
        LIST_VIEW_STORE.with(|cell| {
            let mut store = cell.borrow_mut();
            if settings.is_empty() {
                store.settings.remove(&key);
            } else {
                store.settings.insert(key, settings);
            }
        });
        persist_list_settings();
    }

    /// Delete the saved view of `(current user, object)` and persist the
    /// deletion, so a reset survives an application restart.
    fn remove_current_list_settings(&mut self) {
        ensure_list_settings_loaded();
        let Some(object) = self.current_list_settings_object() else {
            return;
        };
        let user = self.current_user_key();
        LIST_VIEW_STORE.with(|cell| {
            cell.borrow_mut()
                .settings
                .remove(&(user, object));
        });
        persist_list_settings();
    }

    pub(super) fn open_filter_panel(&mut self) {
        self.sync_current_list_settings();
        self.doc_filter_menu = true;
        self.menu = None;
        self.doc_search_focus = false;
        LIST_VIEW_STORE.with(|cell| {
            let mut store = cell.borrow_mut();
            store.panel.value.clear();
            store.panel.error = None;
            store.panel.value_focus = true;
            store.panel.filter_scroll = 0;
            store.panel.col_scroll = 0;
        });
    }

    fn close_filter_panel(&mut self) {
        self.doc_filter_menu = false;
        LIST_VIEW_STORE.with(|cell| {
            cell.borrow_mut().panel.value_focus = false;
        });
    }

    fn handle_filter_panel_keys(&mut self, ctx: &egui::Context) {
        let events = ctx.input(|i| i.events.clone());
        let mut close = false;
        let mut submit = false;
        LIST_VIEW_STORE.with(|cell| {
            let mut store = cell.borrow_mut();
            let panel = &mut store.panel;
            for ev in events {
                match ev {
                    egui::Event::Text(t) => {
                        if panel.value_focus && !t.chars().any(|c| c.is_control()) {
                            panel.value.push_str(&t);
                            panel.error = None;
                        }
                    }
                    egui::Event::Paste(t) => {
                        if panel.value_focus {
                            panel.value.push_str(&t);
                            panel.error = None;
                        }
                    }
                    egui::Event::Key {
                        key: egui::Key::Escape,
                        pressed: true,
                        ..
                    } => {
                        close = true;
                    }
                    egui::Event::Key {
                        key: egui::Key::Enter,
                        pressed: true,
                        ..
                    } => {
                        if panel.value_focus {
                            submit = true;
                        }
                    }
                    egui::Event::Key {
                        key: egui::Key::Backspace,
                        pressed: true,
                        ..
                    } => {
                        if panel.value_focus {
                            panel.value.pop();
                            panel.error = None;
                        }
                    }
                    _ => {}
                }
            }
        });
        if close {
            self.close_filter_panel();
            return;
        }
        if submit {
            self.commit_filter_panel_value();
        }
    }

    fn set_filter_panel_error(&self, message: &str) {
        LIST_VIEW_STORE.with(|cell| {
            let mut store = cell.borrow_mut();
            store.panel.error = Some(message.to_string());
            store.panel.value_focus = true;
        });
    }

    /// Parse the panel's value according to the selected column type and add
    /// the resulting filter to the open list (live) + save the settings.
    pub(super) fn commit_filter_panel_value(&mut self) {
        let columns = match self.current_list_ref() {
            Some(list) => {
                let cols = list.all_columns();
                if cols.is_empty() {
                    standard_list_column_specs()
                } else {
                    cols
                }
            }
            None => standard_list_column_specs(),
        };
        if columns.is_empty() {
            self.set_filter_panel_error("Нет колонок для отбора");
            return;
        }
        let state = filter_panel_state();
        let raw = state.value.clone();
        if raw.trim().is_empty() {
            self.set_filter_panel_error("Введите значение");
            return;
        }
        let col = columns[state.field_idx % columns.len()].clone();
        let op = CompareOp::ALL[state.op_idx % CompareOp::ALL.len()];
        let kind = match self.current_list_ref() {
            Some(list) => filter_field_kind(list, &col),
            None => FilterFieldKind::String,
        };
        let value = match kind {
            FilterFieldKind::Bool => match gui_parse_bool(&raw) {
                Some(b) => Value::Bool(b),
                None => {
                    self.set_filter_panel_error("Укажите Да или Нет");
                    return;
                }
            },
            FilterFieldKind::Number => {
                let parsed = raw.trim().replace(',', ".").parse::<f64>();
                match parsed {
                    Ok(n) if n.is_finite() => Value::Number(n),
                    _ => {
                        self.set_filter_panel_error("Некорректное число");
                        return;
                    }
                }
            }
            FilterFieldKind::Date => {
                if !gui_date_valid(&raw) {
                    self.set_filter_panel_error("Некорректная дата (ДД.ММ.ГГГГ)");
                    return;
                }
                Value::Date(raw.trim().to_string())
            }
            FilterFieldKind::String => Value::String(raw.trim().to_string()),
        };
        let field = col.key.clone();
        if let Some(list) = self.current_list_mut() {
            list.add_filter(&field, value, op);
        }
        LIST_VIEW_STORE.with(|cell| {
            let mut store = cell.borrow_mut();
            store.panel.value.clear();
            store.panel.error = None;
            store.panel.value_focus = true;
            store.panel.filter_scroll = 0;
        });
        self.save_current_list_settings();
    }

    fn toggle_panel_column(&mut self, key: &str) {
        let Some(list) = self.current_list_mut() else {
            return;
        };
        let mut settings = list.settings();
        let currently_hidden = list
            .all_columns()
            .iter()
            .find(|c| column_matches_key(c, key))
            .map(|c| !c.visible)
            .unwrap_or(false);
        if currently_hidden {
            settings
                .hidden_columns
                .retain(|h| !name_eq_ci(h, key));
            // Also handle a hidden entry stored under another alias of the column.
            let aliases: Vec<String> = list
                .all_columns()
                .iter()
                .filter(|c| column_matches_key(c, key))
                .flat_map(|c| [c.key.clone(), c.name.clone()])
                .collect();
            settings
                .hidden_columns
                .retain(|h| !aliases.iter().any(|a| name_eq_ci(a, h)));
        } else {
            let col = list
                .all_columns()
                .into_iter()
                .find(|c| column_matches_key(c, key));
            if let Some(col) = col {
                if !settings.hidden_columns.iter().any(|h| name_eq_ci(h, &col.key)) {
                    settings.hidden_columns.push(col.key);
                }
            }
        }
        list.apply_settings(&settings);
        self.save_current_list_settings();
    }

    fn move_panel_column(&mut self, key: &str, delta: i32) {
        let Some(list) = self.current_list_mut() else {
            return;
        };
        let mut settings = list.settings();
        let all = list.all_columns();
        let mut order: Vec<String> = if settings.column_order.is_empty() {
            all.iter().map(|c| c.key.clone()).collect()
        } else {
            settings.column_order.clone()
        };
        for col in &all {
            if !order.iter().any(|k| column_matches_key(col, k)) {
                order.push(col.key.clone());
            }
        }
        let Some(pos) = order
            .iter()
            .position(|k| {
                all.iter()
                    .find(|c| name_eq_ci(&c.key, k))
                    .map(|c| column_matches_key(c, key))
                    .unwrap_or_else(|| name_eq_ci(k, key))
            })
        else {
            return;
        };
        let target = pos as i32 + delta;
        if target < 0 || target as usize >= order.len() {
            return;
        }
        order.swap(pos, target as usize);
        settings.column_order = order;
        list.apply_settings(&settings);
        self.save_current_list_settings();
    }

    fn reset_list_view_settings(&mut self) {
        if let Some(list) = self.current_list_mut() {
            list.reset_settings();
            list.search.clear();
        }
        self.doc_search.clear();
        self.doc_search_focus = false;
        self.catalog_filter_marked = false;
        self.list_scroll = 0.0;
        LIST_VIEW_STORE.with(|cell| {
            let mut store = cell.borrow_mut();
            store.panel.value.clear();
            store.panel.error = None;
            store.panel.filter_scroll = 0;
            store.panel.col_scroll = 0;
        });
        self.remove_current_list_settings();
    }

    pub(super) fn draw_filter_menu(
        &mut self,
        p: &egui::Painter,
        base: egui::Pos2,
        w: f32,
        pointer: Option<egui::Pos2>,
        clicked: bool,
    ) {
        self.sync_current_list_settings();
        let Some(list) = self.current_list_ref() else {
            self.close_filter_panel();
            return;
        };
        let all_columns = list.all_columns();
        let filters = list.filters.clone();
        let sorts = list.sort_keys();
        let user = self.current_user_key();
        let obj_title = self.list_display_title(&list.model.title);
        let object_key = list.object.clone();
        let current_empty = list.settings().is_empty();
        let columns: Vec<ListColumn> = if all_columns.is_empty() {
            standard_list_column_specs()
        } else {
            all_columns
        };
        let column_keys: Vec<String> = columns.iter().map(|c| c.key.clone()).collect();

        let (field_idx, op_idx, draft, value_focus, error, filter_scroll, col_scroll) =
            LIST_VIEW_STORE.with(|cell| {
                let mut store = cell.borrow_mut();
                let panel = &mut store.panel;
                panel.field_idx %= columns.len().max(1);
                panel.op_idx %= CompareOp::ALL.len();
                let max_f = filters.len().saturating_sub(FILTER_PANEL_ROWS);
                if panel.filter_scroll > max_f {
                    panel.filter_scroll = max_f;
                }
                let max_c = columns.len().saturating_sub(FILTER_PANEL_ROWS);
                if panel.col_scroll > max_c {
                    panel.col_scroll = max_c;
                }
                (
                    panel.field_idx,
                    panel.op_idx,
                    panel.value.clone(),
                    panel.value_focus,
                    panel.error.clone(),
                    panel.filter_scroll,
                    panel.col_scroll,
                )
            });
        let layout = build_filter_panel_layout(
            base,
            w,
            filters.len(),
            columns.len(),
            filter_scroll,
            col_scroll,
            &column_keys,
        );
        LAST_FILTER_PANEL_LAYOUT.with(|cell| {
            *cell.borrow_mut() = Some(layout.clone());
        });

        let mr = layout.rect;
        let inner_l = mr.left() + 10.0;
        let inner_r = mr.right() - 10.0;
        let inner_w = (inner_r - inner_l).max(20.0);
        let top = mr.top();
        p.rect_filled(mr, 0.0, egui::Color32::WHITE);
        // subtle shadow line + border so the panel reads as a floating popup
        p.rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(mr.left() + 3.0, mr.bottom()),
                egui::vec2(mr.width(), 2.0),
            ),
            0.0,
            egui::Color32::from_rgb(0xD0, 0xD0, 0xD0),
        );
        p.rect_stroke(mr, 0.0, egui::Stroke::new(1.0, MENU_BORDER), egui::StrokeKind::Inside);
        let black = egui::Color32::BLACK;
        let gray = egui::Color32::from_rgb(0x80, 0x80, 0x80);
        let title = format!("Отбор и настройки: {}", obj_title);
        let label = fit_text_ellipsis(p, &title, (inner_w - 30.0).max(20.0));
        text(p, inner_l, top + 9.0, &label, 13.0, black);
        btn(p, layout.close, "✕", egui::Color32::WHITE, BTN_BORDER_A0, false);

        // condition builder: field / operator / value / add
        let field_col = columns.get(field_idx);
        let field_label = field_col
            .map(|c| format!("Поле: {}", c.header()))
            .unwrap_or_else(|| "Поле: —".to_string());
        let field_label = fit_text_ellipsis(p, &field_label, (layout.field.width() - 8.0).max(8.0));
        btn(p, layout.field, &field_label, egui::Color32::WHITE, BTN_BORDER_A0, false);
        let op = CompareOp::ALL[op_idx % CompareOp::ALL.len()];
        let op_label = format!("Условие: {}", op.label_ru());
        let op_label = fit_text_ellipsis(p, &op_label, (layout.op.width() - 8.0).max(8.0));
        btn(p, layout.op, &op_label, egui::Color32::WHITE, BTN_BORDER_A0, false);
        p.rect_filled(layout.value, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            layout.value,
            0.0,
            egui::Stroke::new(
                if value_focus { 2.0 } else { 1.0 },
                if value_focus { FOCUS_YELLOW } else { BTN_BORDER_A0 },
            ),
            egui::StrokeKind::Inside,
        );
        if draft.is_empty() {
            text(
                p,
                layout.value.left() + 6.0,
                layout.value.top() + 6.0,
                "Значение",
                13.0,
                egui::Color32::from_rgb(0xA6, 0xA6, 0xA6),
            );
        } else {
            let shown = fit_text_ellipsis(
                p,
                &draft,
                (layout.value.width() - 12.0).max(8.0),
            );
            let shown = if value_focus {
                format!("{}|", shown)
            } else {
                shown
            };
            text(
                p,
                layout.value.left() + 6.0,
                layout.value.top() + 6.0,
                &shown,
                13.0,
                black,
            );
        }
        btn(
            p,
            layout.add,
            "Добавить",
            PRIMARY_YELLOW,
            PRIMARY_BORDER,
            false,
        );
        // status / validation line
        if let Some(err) = &error {
            let msg = fit_text_ellipsis(p, err, inner_w);
            text(p, inner_l, top + 102.0, &msg, 12.0, egui::Color32::from_rgb(0xC0, 0x20, 0x20));
        } else {
            let status = format!("Сохраняется для пользователя: {}", user);
            let shown = fit_text_ellipsis(p, &status, inner_w);
            text(p, inner_l, top + 102.0, &shown, 12.0, gray);
        }

        // active filters
        let filters_title = if sorts.is_empty() {
            format!("Активные отборы ({})", filters.len())
        } else {
            let parts: Vec<String> = sorts
                .iter()
                .map(|s| format!("{}{}", s.field, if s.ascending { "↑" } else { "↓" }))
                .collect();
            format!("Активные отборы ({})   Сортировка: {}", filters.len(), parts.join(", "))
        };
        let filters_title = fit_text_ellipsis(
            p,
            &filters_title,
            if layout.filters_prev.is_some() {
                inner_w - 56.0
            } else {
                inner_w
            },
        );
        text(p, inner_l, top + 122.0, &filters_title, 12.0, black);
        if layout.filters_prev.is_some() {
            btn(
                p,
                layout.filters_prev.unwrap(),
                "▲",
                egui::Color32::WHITE,
                BTN_BORDER_A0,
                false,
            );
            btn(
                p,
                layout.filters_next.unwrap(),
                "▼",
                egui::Color32::WHITE,
                BTN_BORDER_A0,
                false,
            );
        }
        let shown_filters = filters
            .len()
            .saturating_sub(filter_scroll)
            .min(FILTER_PANEL_ROWS);
        if filters.is_empty() {
            text(p, inner_l + 2.0, top + 146.0, "Нет отборов", 12.0, gray);
        } else {
            for row in 0..shown_filters {
                let fi = filter_scroll + row;
                let Some(filter) = filters.get(fi) else {
                    continue;
                };
                let y = top + 143.0 + row as f32 * FILTER_PANEL_ROW_H;
                let col_title = columns
                    .iter()
                    .find(|c| column_matches_key(c, &filter.field))
                    .map(|c| c.header().to_string())
                    .unwrap_or_else(|| filter.field.clone());
                let summary = format!(
                    "{} {} {}",
                    col_title,
                    filter.cmp.label_ru(),
                    filter.value.to_1c_string()
                );
                let remove = layout.filter_remove.get(row).copied();
                let max_w = remove
                    .map(|r| r.left() - inner_l - 6.0)
                    .unwrap_or(inner_w);
                let shown = fit_text_ellipsis(p, &summary, max_w.max(8.0));
                text(p, inner_l, y + 3.0, &shown, 12.0, black);
                if let Some(rr) = remove {
                    btn(p, rr, "✕", egui::Color32::WHITE, BTN_BORDER_A0, false);
                }
            }
        }

        // columns visibility / order
        let visible_count = columns.iter().filter(|c| c.visible).count();
        let cols_title = format!("Колонки ({} из {})", visible_count, columns.len());
        let cols_title = fit_text_ellipsis(
            p,
            &cols_title,
            if layout.cols_prev.is_some() {
                inner_w - 56.0
            } else {
                inner_w
            },
        );
        text(p, inner_l, top + 242.0, &cols_title, 12.0, black);
        if layout.cols_prev.is_some() {
            btn(
                p,
                layout.cols_prev.unwrap(),
                "▲",
                egui::Color32::WHITE,
                BTN_BORDER_A0,
                false,
            );
            btn(
                p,
                layout.cols_next.unwrap(),
                "▼",
                egui::Color32::WHITE,
                BTN_BORDER_A0,
                false,
            );
        }
        let shown_cols = columns
            .len()
            .saturating_sub(col_scroll)
            .min(FILTER_PANEL_ROWS);
        for row in 0..shown_cols {
            let ci = col_scroll + row;
            let Some(col) = columns.get(ci) else {
                continue;
            };
            let y = top + 262.0 + row as f32 * FILTER_PANEL_ROW_H;
            let Some((toggle_rect, _)) = layout.col_toggle.get(row) else {
                continue;
            };
            let cb = egui::Rect::from_min_size(
                egui::pos2(toggle_rect.left() + 2.0, y + 4.0),
                egui::vec2(14.0, 14.0),
            );
            p.rect_filled(cb, 0.0, egui::Color32::WHITE);
            p.rect_stroke(
                cb,
                0.0,
                egui::Stroke::new(1.0, BTN_BORDER_A0),
                egui::StrokeKind::Inside,
            );
            if col.visible {
                p.line_segment(
                    [egui::pos2(cb.left() + 3.0, cb.center().y), egui::pos2(cb.left() + 6.0, cb.bottom() - 3.0)],
                    egui::Stroke::new(2.0, egui::Color32::from_rgb(0x2E, 0x7D, 0x32)),
                );
                p.line_segment(
                    [egui::pos2(cb.left() + 6.0, cb.bottom() - 3.0), egui::pos2(cb.right() - 2.0, cb.top() + 3.0)],
                    egui::Stroke::new(2.0, egui::Color32::from_rgb(0x2E, 0x7D, 0x32)),
                );
            }
            let col_label = fit_text_ellipsis(p, col.header(), (toggle_rect.width() - 26.0).max(8.0));
            text(
                p,
                toggle_rect.left() + 22.0,
                y + 3.0,
                &col_label,
                12.0,
                if col.visible { black } else { gray },
            );
            if let Some((r, _)) = layout.col_up.get(row) {
                btn(p, *r, "↑", egui::Color32::WHITE, BTN_BORDER_A0, false);
            }
            if let Some((r, _)) = layout.col_down.get(row) {
                btn(p, *r, "↓", egui::Color32::WHITE, BTN_BORDER_A0, false);
            }
        }

        // footer actions
        btn(
            p,
            layout.clear_filters,
            "Очистить отбор",
            egui::Color32::WHITE,
            BTN_BORDER_A0,
            false,
        );
        btn(
            p,
            layout.reset_sort,
            "Сбросить сорт.",
            egui::Color32::WHITE,
            BTN_BORDER_A0,
            false,
        );
        btn(
            p,
            layout.reset_all,
            "Сбросить всё",
            egui::Color32::WHITE,
            BTN_BORDER_A0,
            false,
        );
        let persisted = stored_list_settings(&user, &object_key).is_some();
        let saved_note = if persisted || !current_empty {
            "✓ Сохранено автоматически"
        } else {
            "Изменения сохраняются автоматически"
        };
        let saved_color = if persisted || !current_empty {
            egui::Color32::from_rgb(0x20, 0x80, 0x20)
        } else {
            gray
        };
        text(
            p,
            inner_l,
            top + 397.0,
            &fit_text_ellipsis(p, saved_note, inner_w),
            11.0,
            saved_color,
        );

        if clicked {
            let Some(pt) = pointer else {
                return;
            };
            if !mr.contains(pt) || layout.close.contains(pt) {
                self.close_filter_panel();
                return;
            }
            if layout.field.contains(pt) {
                LIST_VIEW_STORE.with(|cell| {
                    let mut store = cell.borrow_mut();
                    let panel = &mut store.panel;
                    if !columns.is_empty() {
                        panel.field_idx = (panel.field_idx + 1) % columns.len();
                    }
                    panel.value_focus = false;
                    panel.error = None;
                });
                return;
            }
            if layout.op.contains(pt) {
                LIST_VIEW_STORE.with(|cell| {
                    let mut store = cell.borrow_mut();
                    let panel = &mut store.panel;
                    panel.op_idx = (panel.op_idx + 1) % CompareOp::ALL.len();
                    panel.value_focus = false;
                    panel.error = None;
                });
                return;
            }
            if layout.value.contains(pt) {
                LIST_VIEW_STORE.with(|cell| {
                    let mut store = cell.borrow_mut();
                    store.panel.value_focus = true;
                    store.panel.error = None;
                });
                return;
            }
            if layout.add.contains(pt) {
                LIST_VIEW_STORE.with(|cell| {
                    cell.borrow_mut().panel.value_focus = false;
                });
                self.commit_filter_panel_value();
                return;
            }
            if layout.filters_prev.map(|r| r.contains(pt)).unwrap_or(false) {
                LIST_VIEW_STORE.with(|cell| {
                    let mut store = cell.borrow_mut();
                    let panel = &mut store.panel;
                    panel.filter_scroll = panel.filter_scroll.saturating_sub(1);
                    panel.value_focus = false;
                });
                return;
            }
            if layout.filters_next.map(|r| r.contains(pt)).unwrap_or(false) {
                LIST_VIEW_STORE.with(|cell| {
                    let mut store = cell.borrow_mut();
                    let panel = &mut store.panel;
                    let max_f = filters.len().saturating_sub(FILTER_PANEL_ROWS);
                    panel.filter_scroll = (panel.filter_scroll + 1).min(max_f);
                    panel.value_focus = false;
                });
                return;
            }
            if layout.cols_prev.map(|r| r.contains(pt)).unwrap_or(false) {
                LIST_VIEW_STORE.with(|cell| {
                    let mut store = cell.borrow_mut();
                    let panel = &mut store.panel;
                    panel.col_scroll = panel.col_scroll.saturating_sub(1);
                    panel.value_focus = false;
                });
                return;
            }
            if layout.cols_next.map(|r| r.contains(pt)).unwrap_or(false) {
                LIST_VIEW_STORE.with(|cell| {
                    let mut store = cell.borrow_mut();
                    let panel = &mut store.panel;
                    let max_c = columns.len().saturating_sub(FILTER_PANEL_ROWS);
                    panel.col_scroll = (panel.col_scroll + 1).min(max_c);
                    panel.value_focus = false;
                });
                return;
            }
            for (row, rr) in layout.filter_remove.iter().enumerate() {
                if rr.contains(pt) {
                    let fi = filter_scroll + row;
                    if let Some(list) = self.current_list_mut() {
                        list.remove_filter(fi);
                    }
                    LIST_VIEW_STORE.with(|cell| {
                        let mut store = cell.borrow_mut();
                        store.panel.value_focus = false;
                        store.panel.error = None;
                        let max_f = filters.len().saturating_sub(1).saturating_sub(FILTER_PANEL_ROWS);
                        if store.panel.filter_scroll > max_f {
                            store.panel.filter_scroll = max_f;
                        }
                    });
                    self.save_current_list_settings();
                    return;
                }
            }
            for (r, key) in &layout.col_toggle {
                if r.contains(pt) {
                    LIST_VIEW_STORE.with(|cell| {
                        cell.borrow_mut().panel.value_focus = false;
                    });
                    self.toggle_panel_column(key);
                    return;
                }
            }
            for (r, key) in &layout.col_up {
                if r.contains(pt) {
                    LIST_VIEW_STORE.with(|cell| {
                        cell.borrow_mut().panel.value_focus = false;
                    });
                    self.move_panel_column(key, -1);
                    return;
                }
            }
            for (r, key) in &layout.col_down {
                if r.contains(pt) {
                    LIST_VIEW_STORE.with(|cell| {
                        cell.borrow_mut().panel.value_focus = false;
                    });
                    self.move_panel_column(key, 1);
                    return;
                }
            }
            if layout.clear_filters.contains(pt) {
                if let Some(list) = self.current_list_mut() {
                    list.clear_filters();
                }
                LIST_VIEW_STORE.with(|cell| {
                    let mut store = cell.borrow_mut();
                    store.panel.value_focus = false;
                    store.panel.filter_scroll = 0;
                    store.panel.error = None;
                });
                self.save_current_list_settings();
                return;
            }
            if layout.reset_sort.contains(pt) {
                if let Some(list) = self.current_list_mut() {
                    list.clear_sort();
                }
                LIST_VIEW_STORE.with(|cell| {
                    cell.borrow_mut().panel.value_focus = false;
                });
                self.save_current_list_settings();
                return;
            }
            if layout.reset_all.contains(pt) {
                LIST_VIEW_STORE.with(|cell| {
                    cell.borrow_mut().panel.value_focus = false;
                });
                self.reset_list_view_settings();
                return;
            }
            LIST_VIEW_STORE.with(|cell| {
                cell.borrow_mut().panel.value_focus = false;
            });
        }
    }

    // ---- "Еще" dropdown menu overlay ----------------------------------------
    // Modal: drawn above all other UI; underlying clicks are suppressed while
    // open (ui() passes clicked=false to the forms). Handles its own clicks.

    pub(super) fn draw_menu(&mut self, p: &egui::Painter, base: egui::Pos2, w: f32, h: f32, pointer: Option<egui::Pos2>, clicked: bool, now: f64) {
        let kind = match self.menu {
            Some(k) => k,
            None => return,
        };
        let entries = menu_entries(kind);
        let content_h = menu_content_h(entries);
        let mr = menu_rect(kind, base, w, h, content_h);
        p.rect_filled(mr, 0.0, egui::Color32::WHITE);
        p.rect_stroke(mr, 0.0, egui::Stroke::new(1.0, MENU_BORDER), egui::StrokeKind::Inside);
        // interior inside the 1px border + 1px white padding ring
        let interior = mr.shrink(2.0);
        let overflow = content_h > interior.height() + 0.5;
        let viewport = if overflow {
            egui::Rect::from_min_max(
                egui::pos2(interior.left(), interior.top() + MENU_STRIP_H),
                egui::pos2(interior.right(), interior.bottom() - MENU_STRIP_H),
            )
        } else {
            interior
        };
        let max_scroll = (content_h - viewport.height()).max(0.0);
        self.menu_scroll = self.menu_scroll.clamp(0.0, max_scroll);
        let cp = p.with_clip_rect(viewport);

        let mut y = viewport.top() - self.menu_scroll;
        let mut item_rects: Vec<(usize, egui::Rect)> = Vec::new();
        let mut hover: Option<usize> = None;
        for (i, e) in entries.iter().enumerate() {
            if e.sep {
                let ly = y + MENU_SEP_H / 2.0;
                if ly >= viewport.top() && ly <= viewport.bottom() {
                    cp.line_segment(
                        [egui::pos2(interior.left(), ly), egui::pos2(interior.right(), ly)],
                        egui::Stroke::new(1.0, MENU_SEP),
                    );
                }
                y += MENU_SEP_H;
                continue;
            }
            let r = egui::Rect::from_min_size(egui::pos2(interior.left(), y), egui::vec2(interior.width(), MENU_ROW_H));
            item_rects.push((i, r));
            if let Some(pt) = pointer {
                if r.contains(pt) && viewport.contains(pt) {
                    hover = Some(i);
                }
            }
            y += MENU_ROW_H;
        }
        if let Some(hv) = hover {
            self.menu_hover = Some(hv);
        }
        for (i, r) in &item_rects {
            let e = &entries[*i];
            let hl = self.menu_hover == Some(*i);
            if hl {
                cp.rect_filled(*r, 0.0, FOCUS_YELLOW);
            }
            let col = if e.disabled { MENU_DISABLED } else { egui::Color32::BLACK };
            let ir = egui::Rect::from_min_size(
                egui::pos2(r.left() + 6.0, r.top() + (MENU_ROW_H - 16.0) / 2.0),
                egui::vec2(16.0, 16.0),
            );
            menu_icon(&cp, ir, e.icon, col);
            cp.text(
                egui::pos2(r.left() + 28.0, r.top() + 7.0),
                egui::Align2::LEFT_TOP,
                e.label,
                egui::FontId::proportional(13.0),
                col,
            );
            if e.submenu {
                cp.text(
                    egui::pos2(r.right() - 9.0, r.center().y),
                    egui::Align2::RIGHT_CENTER,
                    "▶",
                    egui::FontId::proportional(9.0),
                    egui::Color32::BLACK,
                );
            }
            if !e.hint.is_empty() {
                cp.text(
                    egui::pos2(r.right() - 8.0, r.center().y),
                    egui::Align2::RIGHT_CENTER,
                    e.hint,
                    egui::FontId::proportional(12.0),
                    if e.disabled { MENU_DISABLED } else { MENU_HINT },
                );
            }
        }
        // #EEEEEE scroll-arrow strips when content overflows
        if overflow {
            for up in [true, false] {
                let top = if up { interior.top() } else { interior.bottom() - MENU_STRIP_H };
                let sr = egui::Rect::from_min_size(egui::pos2(interior.left(), top), egui::vec2(interior.width(), MENU_STRIP_H));
                p.rect_filled(sr, 0.0, MENU_STRIP);
                let can = if up { self.menu_scroll > 0.0 } else { self.menu_scroll < max_scroll };
                p.text(
                    sr.center(),
                    egui::Align2::CENTER_CENTER,
                    if up { "▲" } else { "▼" },
                    egui::FontId::proportional(9.0),
                    if can { egui::Color32::from_rgb(0x60, 0x60, 0x60) } else { egui::Color32::from_rgb(0xB5, 0xB5, 0xB5) },
                );
            }
        }

        if clicked {
            if let Some(pt) = pointer {
                // click outside (incl. the "Еще" button itself -> toggle) closes
                if !mr.contains(pt) {
                    self.menu = None;
                    return;
                }
                for (i, r) in item_rects {
                    if r.contains(pt) && viewport.contains(pt) {
                        let (disabled, action) = (entries[i].disabled, entries[i].action);
                        if disabled {
                            return; // disabled: no action, menu stays open
                        }
                        self.menu = None;
                        self.activate_menu_item(action, now);
                        return;
                    }
                }
                return; // inside menu but not on an item (separator/padding)
            }
        }
    }

    pub(super) fn selected_doc_row(&self) -> Option<DocRowView> {
        self.doc_rows().get(self.doc_sel).cloned()
    }


    /// Reopen the current list form from the database, keeping search text and
    /// selection (used after posting, marking and «Обновить»).
    pub(super) fn reload_current_list(&mut self) {
        let Some((name, kind)) = self.current_list_object() else {
            return;
        };
        let search = self.doc_search.clone();
        let sort = self.session.list.as_ref().and_then(|l| l.sort.clone());
        let sorts = self
            .session
            .list
            .as_ref()
            .map(|l| l.sorts.clone())
            .unwrap_or_default();
        let prior_settings = self.session.list.as_ref().map(|l| {
            let mut st = l.settings();
            st.search = search.clone();
            st
        });
        let (ok, detail) = self.session.apply_op("enterprise.openSection", "", &name);
        if !ok {
            self.report_error(format!("Не удалось открыть список «{}»: {}", name, detail), None);
            return;
        }
        if let Some(list) = self.session.list.as_mut() {
            list.search = search;
            if let Some(settings) = prior_settings {
                list.apply_settings(&settings);
            } else {
                list.sort = sort;
                list.sorts = sorts;
            }
            if kind == ObjectKind::Document {
                let idx = self.doc_sel.min(list.rows.len().saturating_sub(1));
                list.select(idx);
            } else {
                let idx = self.cat_sel.min(list.rows.len().saturating_sub(1));
                list.select(idx);
            }
        }
        self.save_current_list_settings();
    }

    pub(super) fn activate_menu_item(&mut self, action: MAct, now: f64) {
        match action {
            MAct::None => {}
            MAct::Create => {
                if matches!(
                    self.current_list_object().map(|(_, k)| k),
                    Some(ObjectKind::Catalog)
                ) {
                    if self.begin_catalog_gui(None) {
                        self.field_focus = 3;
                        self.field_buf.clear();
                        self.editing = false;
                    }
                } else {
                    self.create_doc_gui();
                }
            }
            MAct::Add => {
                if self.deny_row_add(Some(now)) {
                    return;
                }
                match self.session.item_add_row("Товары") {
                    Ok(row) => {
                        self.line_sel = row as i32;
                        self.sync_dirty();
                    }
                    Err(e) => self.show_error(format!("Не удалось добавить строку: {}", e), now),
                }
            }
            MAct::PostClose => {
                if self
                    .session
                    .item
                    .as_ref()
                    .map(|i| i.model.object_kind == ObjectKind::Catalog)
                    .unwrap_or(false)
                {
                    if self.deny_item_write(Some(now)) {
                        return;
                    }
                    match self.session.write_item_and_close() {
                        Ok(_) => {
                            self.persist_data_snapshot();
                            self.doc_dirty = false;
                            self.close_confirm = false;
                            self.editing = false;
                            self.picker_open = false;
                            self.field_focus = 0;
                            self.field_buf.clear();
                            self.generic_field = None;
                        }
                        Err(e) => {
                            self.show_error(format!("Не удалось записать: {}", e), now)
                        }
                    }
                    return;
                }
                if self.session.item.is_some()
                    && (self.deny_item_write(Some(now)) || self.deny_item_post(Some(now)))
                {
                    return;
                }
                let res = if self.session.item.is_some() {
                    self.session.post_item_and_close().map(|_| ())
                } else {
                    let (ok, detail) = self.session.apply_op("enterprise.docPostClose", "", "");
                    if ok { Ok(()) } else { Err(detail) }
                };
                match res {
                    Ok(()) => {
                        self.persist_data_snapshot();
                        self.doc_dirty = false;
                        self.close_confirm = false;
                        self.editing = false;
                        self.picker_open = false;
                    }
                    Err(e) => self.show_error(format!("Не удалось провести документ: {}", e), now),
                }
            }
            MAct::Write => {
                if self.deny_item_write(Some(now)) {
                    return;
                }
                match self.session.write_item() {
                    Ok(()) => {
                        self.persist_data_snapshot();
                        self.sync_dirty();
                    }
                    Err(e) => {
                        self.show_error(format!("Не удалось записать документ: {}", e), now)
                    }
                }
            }
            MAct::Post => {
                if self
                    .session
                    .item
                    .as_ref()
                    .map(|i| i.model.object_kind == ObjectKind::Catalog)
                    .unwrap_or(false)
                {
                    self.notify("Справочники не проводятся", now);
                    return;
                }
                if self.session.item.is_some() {
                    if self.deny_item_write(Some(now)) || self.deny_item_post(Some(now)) {
                        return;
                    }
                    match self.session.post_item() {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.sync_dirty();
                        }
                        Err(e) => {
                            self.show_error(format!("Не удалось провести документ: {}", e), now)
                        }
                    }
                } else {
                    if let Some((obj, _)) = self.current_list_object() {
                        if self.deny_right(&obj, Right::Post, Some(now)) {
                            return;
                        }
                    }
                    let res = match self.session.list.as_mut() {
                        Some(list) if list.object_kind == ObjectKind::Document => {
                            list.select(self.doc_sel);
                            list.post_selected(&mut self.session.db)
                                .map_err(|e| e.to_string())
                        }
                        _ => Err("нет открытого списка документов".to_string()),
                    };
                    match res {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.reload_current_list();
                            self.toast_lines = Some((
                                "Документ проведён".to_string(),
                                "Проведение выполнено".to_string(),
                                now,
                            ));
                        }
                        Err(e) => {
                            self.show_error(format!("Не удалось провести документ: {}", e), now)
                        }
                    }
                }
            }
            MAct::Unpost => {
                if let Some(item) = self.session.item.as_ref() {
                    let obj = item.object.clone();
                    let number = item.number.clone();
                    if self.deny_right(&obj, Right::Post, Some(now)) {
                        return;
                    }
                    if number.is_empty() {
                        self.notify("Документ ещё не записан", now);
                    } else {
                        match self.session.db.unpost_document(&obj, &number) {
                            Ok(()) => {
                                match ItemForm::open_document(&self.session.db, &obj, &number) {
                                    Ok(form) => self.session.item = Some(form),
                                    Err(e) => self.show_error(
                                        format!("Не удалось открыть документ: {}", e),
                                        now,
                                    ),
                                }
                                self.doc_dirty = false;
                                self.persist_data_snapshot();
                                self.toast_lines = Some((
                                    "Проведение отменено".to_string(),
                                    number,
                                    now,
                                ));
                            }
                            Err(e) => self.show_error(
                                format!("Не удалось отменить проведение: {}", e),
                                now,
                            ),
                        }
                    }
                } else if let (Some(row), Some(obj)) = (
                    self.selected_doc_row(),
                    self.current_list_object().map(|(n, _)| n),
                ) {
                    if self.deny_right(&obj, Right::Post, Some(now)) {
                        return;
                    }
                    match self.session.db.unpost_document(&obj, &row.number) {
                        Ok(()) => {
                            self.persist_data_snapshot();
                            self.reload_current_list();
                            self.toast_lines = Some((
                                "Проведение отменено".to_string(),
                                row.number,
                                now,
                            ));
                        }
                        Err(e) => self.show_error(
                            format!("Не удалось отменить проведение: {}", e),
                            now,
                        ),
                    }
                }
            }
            MAct::ToggleMark => {
                let catalog_item = self
                    .session
                    .item
                    .as_ref()
                    .map(|i| i.model.object_kind == ObjectKind::Catalog)
                    .unwrap_or(false);
                let catalog_list = matches!(
                    self.current_list_object().map(|(_, k)| k),
                    Some(ObjectKind::Catalog)
                );
                if catalog_item || catalog_list {
                    let (obj, key) = if let Some(i) = self.session.item.as_ref() {
                        (i.object.clone(), i.number.clone())
                    } else if let (Some((obj, _)), Some(row)) = (
                        self.current_list_object(),
                        self.session
                            .list
                            .as_ref()
                            .and_then(|l| l.rows.get(self.cat_sel)),
                    ) {
                        (obj, row.key.clone())
                    } else {
                        (String::new(), String::new())
                    };
                    if obj.is_empty() || key.is_empty() {
                        self.notify("Выберите элемент справочника", now);
                    } else if !self.deny_right(&obj, Right::Delete, Some(now)) {
                        let next = self
                            .session
                            .db
                            .catalog_item(&obj, &key)
                            .map(|i| !i.marked)
                            .unwrap_or(false);
                        if let Some(item) = self.session.db.catalog_item_mut(&obj, &key) {
                            item.marked = next;
                        }
                        self.persist_data_snapshot();
                        if catalog_list {
                            self.reload_current_list();
                        }
                        self.toast_lines = Some((
                            if next { "Помечен на удаление" } else { "Пометка снята" }.to_string(),
                            key,
                            now,
                        ));
                    }
                    return;
                }
                if let Some(item) = self.session.item.as_ref() {
                    let obj = item.object.clone();
                    let number = item.number.clone();
                    if self.deny_right(&obj, Right::Delete, Some(now)) {
                        return;
                    }
                    if number.is_empty() {
                        self.notify("Сначала запишите документ", now);
                    } else {
                        let next = self
                            .session
                            .db
                            .document(&obj, &number)
                            .map(|d| !d.marked)
                            .unwrap_or(false);
                        if let Some(doc) = self.session.db.document_mut(&obj, &number) {
                            doc.marked = next;
                        }
                        self.persist_data_snapshot();
                        self.toast_lines = Some((
                            if next { "Помечен на удаление" } else { "Пометка снята" }.to_string(),
                            number,
                            now,
                        ));
                    }
                } else if let (Some(row), Some(obj)) = (
                    self.selected_doc_row(),
                    self.current_list_object().map(|(n, _)| n),
                ) {
                    if self.deny_right(&obj, Right::Delete, Some(now)) {
                        return;
                    }
                    let next = self
                        .session
                        .db
                        .document(&obj, &row.number)
                        .map(|d| !d.marked)
                        .unwrap_or(false);
                    if let Some(doc) = self.session.db.document_mut(&obj, &row.number) {
                        doc.marked = next;
                    }
                    self.persist_data_snapshot();
                    self.reload_current_list();
                    self.toast_lines = Some((
                        if next { "Помечен на удаление" } else { "Пометка снята" }.to_string(),
                        row.number,
                        now,
                    ));
                }
            }
            MAct::DeleteDoc => {
                let catalog_item = self
                    .session
                    .item
                    .as_ref()
                    .map(|i| i.model.object_kind == ObjectKind::Catalog)
                    .unwrap_or(false);
                let catalog_list = matches!(
                    self.current_list_object().map(|(_, k)| k),
                    Some(ObjectKind::Catalog)
                );
                if catalog_item || catalog_list {
                    let obj_for_rights = if catalog_item {
                        self.session.item.as_ref().map(|i| i.object.clone())
                    } else {
                        self.current_list_object().map(|(n, _)| n)
                    };
                    if let Some(obj) = obj_for_rights {
                        if self.deny_right(&obj, Right::Delete, Some(now)) {
                            return;
                        }
                    }
                    let res: Result<(String, String), String> =
                        if let Some(item) = self.session.item.as_ref() {
                            let obj = item.object.clone();
                            let key = item.number.clone();
                            if key.is_empty() {
                                Ok((String::new(), obj))
                            } else {
                                match self.session.db.delete_catalog_item(&obj, &key) {
                                    Ok(()) => {
                                        self.persist_data_snapshot();
                                        Ok((key, String::new()))
                                    }
                                    Err(e) => Err(e.to_string()),
                                }
                            }
                        } else if let (Some((obj, _)), Some(row)) = (
                            self.current_list_object(),
                            self.session
                                .list
                                .as_ref()
                                .and_then(|l| l.rows.get(self.cat_sel)),
                        ) {
                            let key = row.key.clone();
                            match self.session.db.delete_catalog_item(&obj, &key) {
                                Ok(()) => {
                                    self.persist_data_snapshot();
                                    Ok((key, String::new()))
                                }
                                Err(e) => Err(e.to_string()),
                            }
                        } else {
                            Err("Выберите элемент справочника".to_string())
                        };
                    match res {
                        Ok((key, obj)) => {
                            self.session.item = None;
                            self.doc_dirty = false;
                            self.close_confirm = false;
                            self.editing = false;
                            self.picker_open = false;
                            self.reload_current_list();
                            self.toast_lines = Some((
                                "Удалён элемент справочника".to_string(),
                                if key.is_empty() { obj } else { key },
                                now,
                            ));
                        }
                        Err(e) => self.show_error(format!("Не удалось удалить: {}", e), now),
                    }
                    return;
                }
                if let Some(item) = self.session.item.as_ref() {
                    let obj = item.object.clone();
                    let number = item.number.clone();
                    if self.deny_right(&obj, Right::Delete, Some(now)) {
                        return;
                    }
                    if !number.is_empty() {
                        if let Some(doc) = self.session.db.document_mut(&obj, &number) {
                            doc.marked = true;
                        }
                        self.persist_data_snapshot();
                    }
                    self.session.item = None;
                    self.doc_dirty = false;
                    self.close_confirm = false;
                    self.editing = false;
                    self.picker_open = false;
                    self.reload_current_list();
                    self.toast_lines = Some((
                        "Помечен на удаление".to_string(),
                        if number.is_empty() { obj } else { number },
                        now,
                    ));
                } else if let (Some(row), Some(obj)) = (
                    self.selected_doc_row(),
                    self.current_list_object().map(|(n, _)| n),
                ) {
                    if self.deny_right(&obj, Right::Delete, Some(now)) {
                        return;
                    }
                    if let Some(doc) = self.session.db.document_mut(&obj, &row.number) {
                        doc.marked = true;
                    }
                    self.persist_data_snapshot();
                    self.reload_current_list();
                    self.toast_lines = Some((
                        "Помечен на удаление".to_string(),
                        row.number,
                        now,
                    ));
                }
            }
            MAct::RefreshList => {
                self.reload_current_list();
                self.notify("Список обновлён", now);
            }
            MAct::EditDoc => {
                if matches!(
                    self.current_list_object().map(|(_, k)| k),
                    Some(ObjectKind::Catalog)
                ) {
                    let row = self
                        .session
                        .list
                        .as_ref()
                        .and_then(|l| l.rows.get(self.cat_sel))
                        .map(|r| (r.description.clone(), r.key.clone()));
                    match row {
                        Some((name, code)) => {
                            if self.begin_catalog_gui(Some(&code)) {
                                self.field_buf = name;
                            }
                        }
                        None => self.notify("Выберите элемент справочника", now),
                    }
                } else if let Some(row) = self.selected_doc_row() {
                    self.open_doc_gui(&row.number);
                } else {
                    self.notify("Выберите документ в списке", now);
                }
            }
            MAct::CopyDoc => {
                type RowMap = std::collections::BTreeMap<String, Value>;
                let is_catalog = self
                    .session
                    .item
                    .as_ref()
                    .map(|i| i.model.object_kind == ObjectKind::Catalog)
                    .unwrap_or_else(|| {
                        matches!(
                            self.current_list_object().map(|(_, k)| k),
                            Some(ObjectKind::Catalog)
                        )
                    });
                let target_obj = if let Some(item) = self.session.item.as_ref() {
                    item.object.clone()
                } else {
                    self.current_list_object()
                        .map(|(n, _)| n)
                        .unwrap_or_default()
                };
                if !target_obj.is_empty()
                    && self.deny_right(&target_obj, Right::Insert, Some(now))
                {
                    return;
                }
                let template: Option<(String, Vec<(String, Value)>, Vec<(String, Vec<RowMap>)>)> =
                    if let Some(item) = self.session.item.as_ref() {
                        Some((
                            item.object.clone(),
                            item.fields
                                .iter()
                                .map(|(k, v)| (k.to_string(), v.clone()))
                                .collect(),
                            item.tables
                                .iter()
                                .map(|(s, rows)| {
                                    (
                                        s.to_string(),
                                        rows.iter().map(|r| r.to_btree_map()).collect(),
                                    )
                                })
                                .collect(),
                        ))
                    } else if is_catalog {
                        let obj = target_obj.clone();
                        let code = self
                            .session
                            .list
                            .as_ref()
                            .and_then(|l| l.rows.get(self.cat_sel))
                            .map(|r| r.key.clone());
                        match code {
                            Some(code) => match ItemForm::open_catalog(&self.session.db, &obj, &code)
                            {
                                Ok(src) => Some((
                                    obj,
                                    src.fields
                                        .iter()
                                        .map(|(k, v)| (k.to_string(), v.clone()))
                                        .collect(),
                                    src.tables
                                        .iter()
                                        .map(|(s, rows)| {
                                            (
                                                s.to_string(),
                                                rows.iter().map(|r| r.to_btree_map()).collect(),
                                            )
                                        })
                                        .collect(),
                                )),
                                Err(e) => {
                                    self.show_error(
                                        format!("Не удалось открыть элемент: {}", e),
                                        now,
                                    );
                                    return;
                                }
                            },
                            None => None,
                        }
                    } else if let Some(row) = self.selected_doc_row() {
                        let obj = target_obj.clone();
                        match ItemForm::open_document(&self.session.db, &obj, &row.number) {
                            Ok(src) => Some((
                                obj,
                                src.fields
                                    .iter()
                                    .map(|(k, v)| (k.to_string(), v.clone()))
                                    .collect(),
                                src.tables
                                    .iter()
                                    .map(|(s, rows)| {
                                        (
                                            s.to_string(),
                                            rows.iter().map(|r| r.to_btree_map()).collect(),
                                        )
                                    })
                                    .collect(),
                            )),
                            Err(e) => {
                                self.show_error(
                                    format!("Не удалось открыть документ: {}", e),
                                    now,
                                );
                                return;
                            }
                        }
                    } else {
                        None
                    };
                match template {
                    Some((obj, fields, tables)) => {
                        let new_form = if is_catalog {
                            ItemForm::new_catalog(&self.session.db, &obj)
                        } else {
                            ItemForm::new_document(&self.session.db, &obj)
                        };
                        match new_form {
                            Ok(mut form) => {
                                for (k, v) in fields {
                                    if k == "Номер" || k == "Дата" || k == "Проведен" || k == "Код"
                                    {
                                        continue;
                                    }
                                    let v = if is_catalog && k == "Наименование" {
                                        match v {
                                            Value::String(s) => {
                                                Value::String(format!("{} (копия)", s))
                                            }
                                            other => other,
                                        }
                                    } else {
                                        v
                                    };
                                    let _ = form.set_field(&k, v);
                                }
                                for (section, rows) in tables {
                                    for _ in &rows {
                                        let _ = form.add_table_row(&section);
                                    }
                                    for (ri, row) in rows.iter().enumerate() {
                                        for (col, val) in row {
                                            let _ = form.set_cell(&section, ri, col, val.clone());
                                        }
                                    }
                                }
                                self.session.item = Some(form);
                                self.doc_dirty = false;
                                self.close_confirm = false;
                                self.editing = false;
                                self.picker_open = false;
                                self.field_focus = 0;
                                self.field_buf.clear();
                                self.line_sel = 0;
                                self.toast_lines = Some((
                                    if is_catalog {
                                        "Создана копия элемента".to_string()
                                    } else {
                                        "Создана копия документа".to_string()
                                    },
                                    "Объект ещё не записан".to_string(),
                                    now,
                                ));
                            }
                            Err(e) => {
                                self.show_error(format!("Не удалось создать копию: {}", e), now)
                            }
                        }
                    }
                    None => self.notify("Выберите объект для копирования", now),
                }
            }
            MAct::RefreshItem => {
                let info = self.session.item.as_ref().map(|i| {
                    (
                        i.object.clone(),
                        i.number.clone(),
                        i.is_new,
                        i.model.object_kind.clone(),
                    )
                });
                match info {
                    Some((obj, number, false, kind)) if !number.is_empty() => {
                        let reopened = if kind == ObjectKind::Catalog {
                            ItemForm::open_catalog(&self.session.db, &obj, &number)
                        } else {
                            ItemForm::open_document(&self.session.db, &obj, &number)
                        };
                        match reopened {
                            Ok(form) => {
                                self.session.item = Some(form);
                                self.doc_dirty = false;
                                self.field_focus = 0;
                                self.field_buf.clear();
                                self.toast_lines = Some((
                                    "Объект перечитан".to_string(),
                                    number,
                                    now,
                                ));
                            }
                            Err(e) => {
                                self.show_error(format!("Не удалось перечитать: {}", e), now)
                            }
                        }
                    }
                    _ => self.notify("Новый объект ещё не записан", now),
                }
            }
            MAct::ShowInList => {
                self.session.close_item_without_save();
                self.doc_dirty = false;
                self.close_confirm = false;
                self.editing = false;
                self.picker_open = false;
                self.field_focus = 0;
                self.field_buf.clear();
            }
            MAct::CopyLink => {
                let is_catalog_list = matches!(
                    self.current_list_object().map(|(_, k)| k),
                    Some(ObjectKind::Catalog)
                );
                let link = if let Some(item) = self.session.item.as_ref() {
                    let kind = if item.model.object_kind == ObjectKind::Catalog {
                        "Catalog"
                    } else {
                        "Document"
                    };
                    format!("e1c://local/{}.{}/{}", kind, item.object, item.number)
                } else if is_catalog_list {
                    let obj = self
                        .current_list_object()
                        .map(|(n, _)| n)
                        .unwrap_or_default();
                    let key = self
                        .session
                        .list
                        .as_ref()
                        .and_then(|l| l.rows.get(self.cat_sel))
                        .map(|r| r.key.clone())
                        .unwrap_or_default();
                    format!("e1c://local/Catalog.{}/{}", obj, key)
                } else if let Some(row) = self.selected_doc_row() {
                    let obj = self
                        .current_list_object()
                        .map(|(n, _)| n)
                        .unwrap_or_default();
                    format!("e1c://local/Document.{}/{}", obj, row.number)
                } else {
                    String::new()
                };
                if link.is_empty() || link.ends_with('/') {
                    self.notify("Нет выбранного документа", now);
                } else {
                    self.designer_clipboard = link.clone();
                    self.toast_lines =
                        Some(("Ссылка скопирована:".to_string(), link, now));
                }
            }
            MAct::Find => {
                self.doc_search_focus = true;
                self.editing = false;
                self.picker_open = false;
                self.field_focus = 0;
                self.field_buf.clear();
            }
            MAct::Help => {
                self.module_messages = vec![
                    "Справка по работе с документами:".to_string(),
                    "Ins — создать документ; F2 — изменить; F9 — скопировать.".to_string(),
                    "Del — пометить на удаление; Shift+Del — удалить.".to_string(),
                    "F5 — обновить список; Ctrl+F — перейти к поиску.".to_string(),
                    "В табличной части: Ins — добавить строку, F9 — скопировать строку,".to_string(),
                    "Del — удалить строку, Ctrl+Shift+Up/Down — переместить строку.".to_string(),
                    "«Провести и закрыть» записывает и проводит документ.".to_string(),
                ];
                self.messages_window_open = true;
            }
            MAct::CopyRow => {
                if self.deny_row_add(Some(now)) {
                    return;
                }
                let row = self.session.item.as_ref().and_then(|item| {
                    item.tables
                        .get("Товары")
                        .and_then(|rows| rows.get(self.line_sel.max(0) as usize))
                        .cloned()
                });
                match row {
                    Some(row) => match self.session.item_add_row("Товары") {
                        Ok(new_idx) => {
                            for (col, val) in row {
                                if let Err(e) =
                                    self.session.item_set_cell("Товары", new_idx, &col, val)
                                {
                                    self.show_error(
                                        format!("Не удалось скопировать строку: {}", e),
                                        now,
                                    );
                                    break;
                                }
                            }
                            self.line_sel = new_idx as i32;
                            self.sync_dirty();
                        }
                        Err(e) => {
                            self.show_error(format!("Не удалось скопировать строку: {}", e), now)
                        }
                    },
                    None => self.notify("Нет строки для копирования", now),
                }
            }
            MAct::DeleteRow => {
                if self.deny_row_delete(Some(now)) {
                    return;
                }
                let idx = self.line_sel.max(0) as usize;
                let res = match self.session.item.as_mut() {
                    Some(item) => item
                        .remove_table_row("Товары", idx)
                        .map_err(|e| e.to_string()),
                    None => Err("нет открытого документа".to_string()),
                };
                match res {
                    Ok(()) => {
                        let n = self.item_line_count();
                        self.line_sel = if n == 0 { 0 } else { idx.min(n - 1) as i32 };
                        self.sync_dirty();
                    }
                    Err(e) => self.show_error(format!("Не удалось удалить строку: {}", e), now),
                }
            }
            MAct::MoveRowUp | MAct::MoveRowDown => {
                if self.deny_item_write(Some(now)) {
                    return;
                }
                let up = matches!(action, MAct::MoveRowUp);
                let idx = self.line_sel.max(0) as usize;
                let mut moved = false;
                if let Some(item) = self.session.item.as_mut() {
                    if let Some(rows) = item.tables.get_mut("Товары") {
                        if up && idx > 0 && idx < rows.len() {
                            rows.swap(idx, idx - 1);
                            moved = true;
                            self.line_sel = (idx - 1) as i32;
                        } else if !up && idx + 1 < rows.len() {
                            rows.swap(idx, idx + 1);
                            moved = true;
                            self.line_sel = (idx + 1) as i32;
                        }
                    }
                    if moved {
                        item.dirty = true;
                    }
                }
                if moved {
                    self.sync_dirty();
                } else {
                    self.notify("Перемещение строки невозможно", now);
                }
            }
            MAct::SaveCopy => {
                let target = save_copy_target();
                self.save_notice = Some(save_copy_notice(&self.session, &target));
            }
            MAct::PrintList => {
                if !self.open_report_preview() {
                    self.notify("Нет данных для вывода списка", now);
                }
            }
            MAct::PrintTable => {
                if !self.open_table_report_preview() {
                    self.notify("Нет данных для вывода списка", now);
                }
            }
        }
    }

    // ---- Reference choice form dialog --------------------------------------

    /// Open the modal choice form for `target` (a reference field/cell that
    /// points at `ref_object`). Starts with the first visible row selected so
    /// Enter/«Выбрать» works immediately (quick selection).
    pub(super) fn open_choice_dialog(
        &mut self,
        target: ChoiceTarget,
        ref_object: &str,
        now: f64,
    ) -> bool {
        match ChoiceForm::open(&self.session.db, ref_object) {
            Ok(mut form) => {
                sync_choice_selection(&mut form);
                CHOICE_DIALOG.with(|cell| {
                    *cell.borrow_mut() = Some(ChoiceDialogState {
                        form,
                        target,
                        object: ref_object.to_string(),
                        search: String::new(),
                        error: None,
                    });
                });
                true
            }
            Err(e) => {
                self.show_error(
                    format!("Не удалось открыть форму выбора «{}»: {}", ref_object, e),
                    now,
                );
                false
            }
        }
    }

    #[allow(dead_code)]
    pub(super) fn choice_dialog_set_search(&mut self, text: &str) {
        CHOICE_DIALOG.with(|cell| {
            if let Some(st) = cell.borrow_mut().as_mut() {
                st.search = text.to_string();
                st.form.set_search(text);
                st.error = None;
                sync_choice_selection(&mut st.form);
            }
        });
    }

    #[allow(dead_code)]
    pub(super) fn choice_dialog_select_key(&mut self, key: &str) -> bool {
        CHOICE_DIALOG.with(|cell| {
            let mut guard = cell.borrow_mut();
            match guard.as_mut() {
                Some(st) => st.form.list.select_by_key(key),
                None => false,
            }
        })
    }

    /// Confirm the selected row (the same path as the «Выбрать» button) and
    /// write the chosen reference into the item field/cell.
    #[allow(dead_code)]
    pub(super) fn confirm_choice_dialog(&mut self, now: f64) -> bool {
        let chosen = CHOICE_DIALOG.with(|cell| {
            let mut guard = cell.borrow_mut();
            let Some(st) = guard.as_mut() else {
                return None;
            };
            match st.form.choose() {
                Ok(reference) => Some((st.target.clone(), reference)),
                Err(e) => {
                    st.error = Some(format!("Выберите элемент списка: {}", e));
                    None
                }
            }
        });
        let Some((target, reference)) = chosen else {
            return false;
        };
        close_choice_dialog();
        self.apply_choice_reference(&target, reference, now)
    }

    fn apply_choice_reference(
        &mut self,
        target: &ChoiceTarget,
        reference: remove_1c::core::Ref,
        now: f64,
    ) -> bool {
        let value = Value::Ref(reference);
        match target {
            ChoiceTarget::Field(name) => match self.session.item_set_field(name, value) {
                Ok(()) => {
                    let candidates = change_event_candidates(&[name.as_str()]);
                    if let Err(e) = self.session.item_run_change_handlers(&candidates) {
                        self.show_error(
                            format!("Ошибка обработчика изменения: {}", e),
                            now,
                        );
                    }
                    self.sync_dirty();
                    true
                }
                Err(e) => {
                    self.show_error(
                        format!("Не удалось заполнить поле «{}»: {}", name, e),
                        now,
                    );
                    false
                }
            },
            ChoiceTarget::Cell { section, row, col } => {
                match self.session.item_set_cell(section, *row, col, value) {
                    Ok(()) => {
                        let candidates = row_change_event_candidates(section, col);
                        if let Err(e) = self.session.item_run_change_handlers(&candidates) {
                            self.show_error(
                                format!("Ошибка обработчика изменения: {}", e),
                                now,
                            );
                        }
                        self.sync_dirty();
                        true
                    }
                    Err(e) => {
                        self.show_error(
                            format!("Не удалось заполнить ячейку: {}", e),
                            now,
                        );
                        false
                    }
                }
            }
        }
    }

    /// Draw the modal choice form window. Search filters the list live
    /// through `ChoiceForm`; hidden rows/cells and conditional formatting are
    /// respected; click or double-click selects, «Выбрать»/Enter/двойной клик
    /// applies the reference, Esc/«Отмена» closes without changes.
    pub(super) fn draw_choice_dialog(&mut self, ctx: &egui::Context, now: f64) {
        let Some(mut state) = CHOICE_DIALOG.with(|cell| cell.borrow_mut().take()) else {
            return;
        };
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            return;
        }
        let enter = ctx.input(|i| i.key_pressed(egui::Key::Enter));
        let mut keep = true;
        let mut cancel = false;
        let mut confirm = false;
        let title = format!("Выбор: {}", state.form.title());
        egui::Window::new(title)
            .collapsible(false)
            .resizable(true)
            .default_size([640.0, 430.0])
            .min_size([360.0, 220.0])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut keep)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Поиск:");
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut state.search)
                            .desired_width(240.0)
                            .hint_text("имя или код"),
                    );
                    if resp.changed() {
                        state.form.set_search(&state.search);
                        state.error = None;
                        sync_choice_selection(&mut state.form);
                    }
                    if ui.button("✕").clicked() {
                        state.search.clear();
                        state.form.set_search("");
                        state.error = None;
                        sync_choice_selection(&mut state.form);
                    }
                });
                let total = state.form.filtered_indices_view().len();
                ui.label(format!("Объект: {}   Найдено: {}", state.object, total));
                ui.separator();
                let columns = state.form.columns();
                let indices = state.form.filtered_indices_view();
                egui::ScrollArea::both()
                    .max_height(280.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Grid::new("choice_dialog_grid")
                            .striped(true)
                            .min_col_width(80.0)
                            .show(ui, |ui| {
                                for column in &columns {
                                    ui.strong(column.header());
                                }
                                ui.end_row();
                                if indices.is_empty() {
                                    ui.label("Ничего не найдено");
                                    ui.end_row();
                                }
                                for &ri in indices.iter() {
                                    if !state.form.row_visible(ri) {
                                        continue;
                                    }
                                    let is_sel = state.form.list.selected == Some(ri);
                                    let mut row_clicked = false;
                                    let mut row_dbl = false;
                                    for column in &columns {
                                        if state.form.cell_visible(ri, column) {
                                            let text =
                                                state.form.cell_display_text(ri, column);
                                            let resp = ui.selectable_label(is_sel, text);
                                            if resp.clicked() {
                                                row_clicked = true;
                                            }
                                            if resp.double_clicked() {
                                                row_dbl = true;
                                            }
                                        } else {
                                            ui.label("");
                                        }
                                    }
                                    ui.end_row();
                                    if row_clicked {
                                        state.form.list.select(ri);
                                    }
                                    if row_dbl {
                                        state.form.list.select(ri);
                                        confirm = true;
                                    }
                                }
                            });
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    let can_choose = state.form.selected_row().is_some();
                    if ui
                        .add_enabled(can_choose, egui::Button::new("Выбрать"))
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button("Отмена").clicked() {
                        cancel = true;
                    }
                    if enter && can_choose {
                        confirm = true;
                    }
                });
                if let Some(err) = &state.error {
                    ui.colored_label(egui::Color32::from_rgb(0xC0, 0x20, 0x20), err);
                }
            });
        if cancel || !keep {
            return;
        }
        if confirm {
            match state.form.choose() {
                Ok(reference) => {
                    let target = state.target.clone();
                    self.apply_choice_reference(&target, reference, now);
                    return;
                }
                Err(e) => {
                    state.error = Some(format!("Выберите элемент списка: {}", e));
                }
            }
        }
        CHOICE_DIALOG.with(|cell| {
            *cell.borrow_mut() = Some(state);
        });
    }

    // ---- Legacy enterprise shell title-bar search --------------------------

    pub(super) fn begin_legacy_search(&mut self) {
        LEGACY_SEARCH.with(|cell| {
            let mut st = cell.borrow_mut();
            st.active = true;
            st.query.clear();
            st.selected = 0;
        });
    }

    /// Handle the legacy title-bar search keys. Returns `true` while the
    /// search is active (or was just opened with Ctrl+Shift+F) so the caller
    /// suppresses other enterprise shortcuts.
    pub(super) fn handle_legacy_search_keys(
        &mut self,
        ctx: &egui::Context,
        _now: f64,
    ) -> bool {
        let active = legacy_search_is_active();
        let events = ctx.input(|i| i.events.clone());
        if !active {
            let open = events.iter().any(|ev| {
                matches!(
                    ev,
                    egui::Event::Key {
                        key: egui::Key::F,
                        pressed: true,
                        modifiers,
                        ..
                    } if (modifiers.ctrl || modifiers.command) && modifiers.shift
                )
            });
            if open {
                self.begin_legacy_search();
                return true;
            }
            return false;
        }
        let mut open_index: Option<usize> = None;
        let mut escaped = false;
        LEGACY_SEARCH.with(|cell| {
            let mut st = cell.borrow_mut();
            let hits = legacy_search_hits(&self.enterprise_commands, &st.query);
            let n = hits.len();
            if n == 0 || st.selected >= n {
                st.selected = 0;
            }
            for ev in events {
                match ev {
                    egui::Event::Text(t) => {
                        if !t.chars().any(|c| c.is_control()) {
                            st.query.push_str(&t);
                            st.selected = 0;
                        }
                    }
                    egui::Event::Paste(t) => {
                        st.query.push_str(&t);
                        st.selected = 0;
                    }
                    egui::Event::Key {
                        key,
                        pressed: true,
                        ..
                    } => match key {
                        egui::Key::Backspace => {
                            st.query.pop();
                            st.selected = 0;
                        }
                        egui::Key::Escape => {
                            *st = LegacySearchUi::default();
                            escaped = true;
                        }
                        egui::Key::ArrowDown => {
                            if n > 0 {
                                st.selected = (st.selected + 1) % n;
                            }
                        }
                        egui::Key::ArrowUp => {
                            if n > 0 {
                                st.selected = (st.selected + n - 1) % n;
                            }
                        }
                        egui::Key::Enter => {
                            if let Some(&idx) = hits.get(st.selected) {
                                open_index = Some(idx);
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
                if escaped {
                    break;
                }
            }
        });
        if escaped {
            LEGACY_SEARCH_LAYOUT.with(|cell| *cell.borrow_mut() = None);
            return true;
        }
        if let Some(idx) = open_index {
            if let Some(cmd) = self.enterprise_commands.get(idx).cloned() {
                reset_legacy_search();
                self.open_enterprise_object(&cmd);
            }
            return true;
        }
        true
    }

    /// Draw the legacy title-bar search results popup (modal while active) and
    /// handle clicks: a result opens its list/register, a click outside closes
    /// and clears the search.
    pub(super) fn draw_legacy_search_popup(
        &mut self,
        p: &egui::Painter,
        base: egui::Pos2,
        w: f32,
        pointer: Option<egui::Pos2>,
        clicked: bool,
        _now: f64,
    ) -> bool {
        if !legacy_search_is_active() {
            LEGACY_SEARCH_LAYOUT.with(|cell| *cell.borrow_mut() = None);
            return false;
        }
        let box_rect = legacy_title_search_rect(base, w);
        let (query, selected) = LEGACY_SEARCH.with(|cell| {
            let st = cell.borrow();
            (st.query.clone(), st.selected)
        });
        let hits = legacy_search_hits(&self.enterprise_commands, &query);
        let row_h = 24.0;
        let popup_w = 360.0f32.min(w - 8.0).max(220.0);
        let x = (box_rect.right() - popup_w).max(base.x + 4.0);
        let top = box_rect.bottom() + 2.0;
        let rows_h = (hits.len().max(1) as f32) * row_h;
        let popup = egui::Rect::from_min_size(
            egui::pos2(x, top),
            egui::vec2(popup_w, rows_h + 8.0),
        );
        p.rect_filled(popup, 0.0, egui::Color32::WHITE);
        p.rect_stroke(
            popup,
            0.0,
            egui::Stroke::new(1.0, MENU_BORDER),
            egui::StrokeKind::Inside,
        );
        let mut rows: Vec<(egui::Rect, usize)> = Vec::new();
        if hits.is_empty() {
            text(
                p,
                popup.left() + 10.0,
                popup.top() + 8.0,
                if query.trim().is_empty() {
                    "Введите запрос для поиска"
                } else {
                    "Ничего не найдено"
                },
                12.0,
                egui::Color32::from_gray(120),
            );
        }
        for (row, &cmd_idx) in hits.iter().enumerate() {
            let ry = popup.top() + 4.0 + row as f32 * row_h;
            let rr = egui::Rect::from_min_size(
                egui::pos2(popup.left() + 2.0, ry),
                egui::vec2(popup_w - 4.0, row_h),
            );
            rows.push((rr, cmd_idx));
            if row == selected {
                p.rect_filled(rr, 0.0, SEL_FILL);
            }
            if let Some(cmd) = self.enterprise_commands.get(cmd_idx) {
                let kind = legacy_command_kind_label(cmd.kind);
                let label = fit_text_ellipsis(p, &cmd.title, (popup_w - 110.0).max(40.0));
                text(p, rr.left() + 8.0, rr.top() + 4.0, &label, 13.0, egui::Color32::BLACK);
                text(
                    p,
                    rr.right() - 76.0,
                    rr.top() + 5.0,
                    kind,
                    11.0,
                    egui::Color32::from_gray(120),
                );
            }
        }
        let layout = LegacySearchLayout {
            popup,
            rows: rows.clone(),
        };
        LEGACY_SEARCH_LAYOUT.with(|cell| *cell.borrow_mut() = Some(layout));
        if clicked {
            if let Some(pt) = pointer {
                for (rr, cmd_idx) in &rows {
                    if rr.contains(pt) {
                        if let Some(cmd) = self.enterprise_commands.get(*cmd_idx).cloned() {
                            reset_legacy_search();
                            self.open_enterprise_object(&cmd);
                        }
                        return true;
                    }
                }
                if !popup.contains(pt) && !box_rect.contains(pt) {
                    reset_legacy_search();
                    return true;
                }
                if box_rect.contains(pt) {
                    return true;
                }
            }
        }
        true
    }
}
